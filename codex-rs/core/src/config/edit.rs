use crate::path_utils::resolve_symlink_write_paths;
use crate::path_utils::write_atomically;
use anyhow::Context;
use codex_config::CONFIG_TOML_FILE;
use codex_config::is_structured_feature_path;
use codex_config::loader::UserConfigPathOwner;
use codex_config::loader::ensure_user_config_write_targets_distinct;
use codex_config::loader::initialize_user_config_appendix;
use codex_config::loader::user_config_appendix_path;
use codex_config::loader::user_config_path_owner;
use codex_config::types::McpServerConfig;
use codex_config::types::ResumeCwdMode;
use codex_config::types::SessionPickerViewMode;
use codex_config::types::ToolSuggestDisabledTool;
use codex_features::FEATURES;
use codex_protocol::config_types::ServiceTier;
use codex_protocol::config_types::TrustLevel;
use codex_protocol::openai_models::ReasoningEffort;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use tokio::task;
use toml_edit::ArrayOfTables;
use toml_edit::DocumentMut;
use toml_edit::InlineTable;
use toml_edit::Item as TomlItem;
use toml_edit::Table as TomlTable;
use toml_edit::TableLike;
use toml_edit::Value as TomlValue;
use toml_edit::value;

const NOTICE_TABLE_KEY: &str = "notice";

mod bedrock;
mod document_helpers;

/// Discrete config mutations supported by the persistence engine.
#[derive(Clone, Debug)]
pub enum ConfigEdit {
    /// Update the active (or default) model selection and optional reasoning effort.
    SetModel {
        model: Option<String>,
        effort: Option<ReasoningEffort>,
    },
    /// Update the service tier preference for future turns.
    SetServiceTier { service_tier: Option<String> },
    /// Toggle the acknowledgement flag under `[notice]`.
    SetNoticeHideFullAccessWarning(bool),
    /// Toggle the rate limit model nudge acknowledgement flag.
    SetNoticeHideRateLimitModelNudge(bool),
    /// Toggle the model migration prompt acknowledgement flag.
    SetNoticeHideModelMigrationPrompt(String, bool),
    /// Toggle the home external config migration prompt acknowledgement flag.
    SetNoticeHideExternalConfigMigrationPromptHome(bool),
    /// Record when the home external config migration prompt was last shown.
    SetNoticeExternalConfigMigrationPromptHomeLastPromptedAt(i64),
    /// Toggle the project external config migration prompt acknowledgement flag.
    SetNoticeHideExternalConfigMigrationPromptProject(String, bool),
    /// Record when the project external config migration prompt was last shown.
    SetNoticeExternalConfigMigrationPromptProjectLastPromptedAt(String, i64),
    /// Record that a migration prompt was shown for an old->new model mapping.
    RecordModelMigrationSeen { from: String, to: String },
    /// Replace the entire `[mcp_servers]` table.
    ReplaceMcpServers(BTreeMap<String, McpServerConfig>),
    /// Add a disabled tool suggestion under `[tool_suggest].disabled_tools`.
    AddToolSuggestDisabledTool(ToolSuggestDisabledTool),
    /// Set a skill config entry under `[[skills.config]]` by path.
    SetSkillConfig { path: PathBuf, enabled: bool },
    /// Set a skill config entry under `[[skills.config]]` by name.
    SetSkillConfigByName { name: String, enabled: bool },
    /// Enable or disable TUI notifications without replacing custom event filters.
    SetTuiNotificationsEnabled { enabled: bool },
    /// Set the configured personal channel's master switch.
    SetWhatsAppEnabled(bool),
    /// Set whether the configured personal channel includes spawned agents.
    SetWhatsAppIncludeSubagentMessages(bool),
    /// Set `trust_level` for a project while preserving other project settings.
    SetProjectTrustLevel { path: PathBuf, level: TrustLevel },
    /// Set the value stored at the exact dotted path.
    SetPath {
        segments: Vec<String>,
        value: TomlItem,
    },
    /// Remove the value stored at the exact dotted path.
    ClearPath { segments: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SkillConfigSelector {
    Name(String),
    Path(String),
}

/// Produces a config edit that sets `[tui].theme = "<name>"`.
pub fn syntax_theme_edit(name: &str) -> ConfigEdit {
    ConfigEdit::SetPath {
        segments: vec!["tui".to_string(), "theme".to_string()],
        value: value(name.to_string()),
    }
}

/// Produces a config edit that sets [tui].pet = "<name>".
pub fn tui_pet_edit(name: &str) -> ConfigEdit {
    ConfigEdit::SetPath {
        segments: vec!["tui".to_string(), "pet".to_string()],
        value: value(name.to_string()),
    }
}

/// Produces a config edit that sets `[tui].session_picker_view = "<mode>"`.
pub fn session_picker_view_edit(mode: SessionPickerViewMode) -> ConfigEdit {
    ConfigEdit::SetPath {
        segments: vec!["tui".to_string(), "session_picker_view".to_string()],
        value: value(mode.to_string()),
    }
}

/// Produces a config edit that sets `[tui].status_line` to an explicit ordered list.
///
/// The array is written even when it is empty so "hide the status line" stays
/// distinct from "unset, so use defaults".
pub fn status_line_items_edit(items: &[String]) -> ConfigEdit {
    let array = items.iter().cloned().collect::<toml_edit::Array>();

    ConfigEdit::SetPath {
        segments: vec!["tui".to_string(), "status_line".to_string()],
        value: TomlItem::Value(array.into()),
    }
}

/// Produces a config edit that sets `[tui].status_line_use_colors`.
pub fn status_line_use_colors_edit(enabled: bool) -> ConfigEdit {
    ConfigEdit::SetPath {
        segments: vec!["tui".to_string(), "status_line_use_colors".to_string()],
        value: value(enabled),
    }
}

/// Produces a config edit that sets `[tui].terminal_title` to an explicit ordered list.
///
/// The array is written even when it is empty so "disabled title updates" stays
/// distinct from "unset, so use defaults".
pub fn terminal_title_items_edit(items: &[String]) -> ConfigEdit {
    let array = items.iter().cloned().collect::<toml_edit::Array>();

    ConfigEdit::SetPath {
        segments: vec!["tui".to_string(), "terminal_title".to_string()],
        value: TomlItem::Value(array.into()),
    }
}

fn keymap_binding_value(keys: &[String]) -> TomlItem {
    if let [key] = keys {
        value(key.to_string())
    } else {
        let array = keys.iter().cloned().collect::<toml_edit::Array>();
        TomlItem::Value(array.into())
    }
}

/// Produces a config edit that replaces one root-level TUI keymap binding list.
pub fn keymap_bindings_edit(context: &str, action: &str, keys: &[String]) -> ConfigEdit {
    ConfigEdit::SetPath {
        segments: vec![
            "tui".to_string(),
            "keymap".to_string(),
            context.to_string(),
            action.to_string(),
        ],
        value: keymap_binding_value(keys),
    }
}

/// Produces a config edit that replaces one root-level TUI keymap binding.
pub fn keymap_binding_edit(context: &str, action: &str, key: &str) -> ConfigEdit {
    keymap_bindings_edit(context, action, &[key.to_string()])
}

/// Produces a config edit that removes one root-level TUI keymap binding.
pub fn keymap_binding_clear_edit(context: &str, action: &str) -> ConfigEdit {
    ConfigEdit::ClearPath {
        segments: vec![
            "tui".to_string(),
            "keymap".to_string(),
            context.to_string(),
            action.to_string(),
        ],
    }
}

pub fn model_availability_nux_count_edits(shown_count: &HashMap<String, u32>) -> Vec<ConfigEdit> {
    let mut shown_count_entries: Vec<_> = shown_count.iter().collect();
    shown_count_entries.sort_unstable_by_key(|(left, _)| *left);

    let mut edits = vec![ConfigEdit::ClearPath {
        segments: vec!["tui".to_string(), "model_availability_nux".to_string()],
    }];
    for (model_slug, count) in shown_count_entries {
        edits.push(ConfigEdit::SetPath {
            segments: vec![
                "tui".to_string(),
                "model_availability_nux".to_string(),
                model_slug.clone(),
            ],
            value: value(i64::from(*count)),
        });
    }

    edits
}

struct ConfigDocument {
    doc: DocumentMut,
}

#[derive(Copy, Clone)]
enum TraversalMode {
    Create,
    Existing,
}

impl ConfigDocument {
    fn new(doc: DocumentMut) -> Self {
        Self { doc }
    }

    fn apply(&mut self, edit: &ConfigEdit) -> anyhow::Result<bool> {
        match edit {
            ConfigEdit::SetModel { model, effort } => Ok({
                let mut mutated = false;
                mutated |= self.write_optional_value(
                    &["model"],
                    model.as_ref().map(|model_value| value(model_value.clone())),
                );
                mutated |= self.write_optional_value(
                    &["model_reasoning_effort"],
                    effort.as_ref().map(|effort| value(effort.to_string())),
                );
                mutated
            }),
            ConfigEdit::SetServiceTier { service_tier } => Ok(self.write_optional_value(
                &["service_tier"],
                service_tier.as_ref().map(|service_tier| {
                    // Keep the legacy config spelling stable. Runtime values use
                    // `priority`, but config.toml continues to store it as `fast`.
                    let config_value = match ServiceTier::from_request_value(service_tier) {
                        Some(ServiceTier::Fast) => "fast",
                        Some(ServiceTier::Flex) => "flex",
                        None => service_tier.as_str(),
                    };
                    value(config_value)
                }),
            )),
            ConfigEdit::SetNoticeHideFullAccessWarning(acknowledged) => Ok(self.write_value(
                &[NOTICE_TABLE_KEY, "hide_full_access_warning"],
                value(*acknowledged),
            )),
            ConfigEdit::SetNoticeHideRateLimitModelNudge(acknowledged) => Ok(self.write_value(
                &[NOTICE_TABLE_KEY, "hide_rate_limit_model_nudge"],
                value(*acknowledged),
            )),
            ConfigEdit::SetNoticeHideModelMigrationPrompt(migration_config, acknowledged) => {
                Ok(self.write_value(
                    &[NOTICE_TABLE_KEY, migration_config.as_str()],
                    value(*acknowledged),
                ))
            }
            ConfigEdit::SetNoticeHideExternalConfigMigrationPromptHome(acknowledged) => Ok(self
                .write_value(
                    &[
                        NOTICE_TABLE_KEY,
                        "external_config_migration_prompts",
                        "home",
                    ],
                    value(*acknowledged),
                )),
            ConfigEdit::SetNoticeExternalConfigMigrationPromptHomeLastPromptedAt(timestamp) => {
                Ok(self.write_value(
                    &[
                        NOTICE_TABLE_KEY,
                        "external_config_migration_prompts",
                        "home_last_prompted_at",
                    ],
                    value(*timestamp),
                ))
            }
            ConfigEdit::SetNoticeHideExternalConfigMigrationPromptProject(
                project,
                acknowledged,
            ) => Ok(self.write_value(
                &[
                    NOTICE_TABLE_KEY,
                    "external_config_migration_prompts",
                    "projects",
                    project.as_str(),
                ],
                value(*acknowledged),
            )),
            ConfigEdit::SetNoticeExternalConfigMigrationPromptProjectLastPromptedAt(
                project,
                timestamp,
            ) => Ok(self.write_value(
                &[
                    NOTICE_TABLE_KEY,
                    "external_config_migration_prompts",
                    "project_last_prompted_at",
                    project.as_str(),
                ],
                value(*timestamp),
            )),
            ConfigEdit::RecordModelMigrationSeen { from, to } => Ok(self.write_value(
                &[NOTICE_TABLE_KEY, "model_migrations", from.as_str()],
                value(to.clone()),
            )),
            ConfigEdit::ReplaceMcpServers(servers) => self.replace_mcp_servers(servers),
            ConfigEdit::AddToolSuggestDisabledTool(disabled_tool) => {
                Ok(self.add_tool_suggest_disabled_tool(disabled_tool))
            }
            ConfigEdit::SetSkillConfig { path, enabled } => self.set_skill_config(
                SkillConfigSelector::Path(path.to_string_lossy().into_owned()),
                *enabled,
            ),
            ConfigEdit::SetSkillConfigByName { name, enabled } => {
                self.set_skill_config(SkillConfigSelector::Name(name.clone()), *enabled)
            }
            ConfigEdit::SetTuiNotificationsEnabled { enabled } => {
                let segments = ["tui", "notifications"];
                let custom_filters = segments
                    .iter()
                    .try_fold(self.doc.as_item(), |item, segment| {
                        item.as_table_like()?.get(segment)
                    })
                    .and_then(TomlItem::as_array)
                    .is_some();
                if custom_filters {
                    anyhow::bail!(
                        "Event-specific notifications are configured. Edit those filters in the config file."
                    );
                }
                Ok(self.write_value(&segments, value(*enabled)))
            }
            ConfigEdit::SetWhatsAppEnabled(enabled) => {
                self.set_whatsapp_setting("enabled", *enabled)
            }
            ConfigEdit::SetWhatsAppIncludeSubagentMessages(enabled) => {
                self.set_whatsapp_setting("include_subagent_messages", *enabled)
            }
            ConfigEdit::SetPath { segments, value } => {
                if is_structured_feature_path(segments) && value.as_bool().is_some() {
                    let mut existing = Some(self.doc.as_item());
                    for segment in segments {
                        existing = existing.and_then(|item| item.as_table_like()?.get(segment));
                    }
                    if existing.and_then(TomlItem::as_table_like).is_some() {
                        let mut enabled_segments = segments.clone();
                        enabled_segments.push("enabled".to_string());
                        return Ok(self.insert(&enabled_segments, value.clone()));
                    }
                }
                Ok(self.insert(segments, value.clone()))
            }
            ConfigEdit::ClearPath { segments } => {
                let preserves_broker_settings = is_structured_feature_path(segments)
                    && segments
                        .last()
                        .is_some_and(|feature| feature == "network_proxy")
                    && segments
                        .iter()
                        .try_fold(self.doc.as_item(), |item, segment| {
                            item.as_table_like()?.get(segment)
                        })
                        .and_then(TomlItem::as_table_like)
                        .is_some_and(|feature| {
                            feature.contains_key("credential_broker")
                                || feature.contains_key("credentials")
                        });
                if preserves_broker_settings {
                    let mut enabled_segments = segments.clone();
                    enabled_segments.push("enabled".to_string());
                    Ok(self.insert(&enabled_segments, value(false)))
                } else {
                    Ok(self.clear_owned(segments))
                }
            }
            ConfigEdit::SetProjectTrustLevel { path, level } => {
                // Preserve the existing project settings and table representation.
                crate::config::set_project_trust_level_inner(
                    &mut self.doc,
                    path.as_path(),
                    *level,
                )?;
                Ok(true)
            }
        }
    }

    // Merge-safety anchor: personal-channel switches validate the existing table and preserve inline decoration in the base-user edit route.
    fn set_whatsapp_setting(&mut self, key: &str, enabled: bool) -> anyhow::Result<bool> {
        let base: toml::Value = toml::from_str(&self.doc.to_string())?;
        codex_config::whatsapp::WhatsAppConfig::from_base_value(&base)?
            .context("wpp-server requires [whatsapp] in the base user config")?;
        let table = self
            .doc
            .get_mut("whatsapp")
            .and_then(TomlItem::as_table_like_mut)
            .context("[whatsapp] must be a table")?;
        let mut replacement = value(enabled);
        if let Some(existing) = table.get_mut(key) {
            Self::preserve_decor(existing, &mut replacement);
            *existing = replacement;
        } else {
            table.insert(key, replacement);
        }
        Ok(true)
    }

    fn write_optional_value(&mut self, segments: &[&str], value: Option<TomlItem>) -> bool {
        match value {
            Some(item) => self.write_value(segments, item),
            None => self.clear(segments),
        }
    }

    fn write_value(&mut self, segments: &[&str], value: TomlItem) -> bool {
        let resolved = segments
            .iter()
            .map(|segment| (*segment).to_string())
            .collect::<Vec<_>>();
        self.insert(&resolved, value)
    }

    fn clear(&mut self, segments: &[&str]) -> bool {
        let resolved = segments
            .iter()
            .map(|segment| (*segment).to_string())
            .collect::<Vec<_>>();
        self.remove(&resolved)
    }

    fn add_tool_suggest_disabled_tool(&mut self, disabled_tool: &ToolSuggestDisabledTool) -> bool {
        let disabled_tools_item = self
            .doc
            .get("tool_suggest")
            .and_then(|item| item.as_table_like())
            .and_then(|table| table.get("disabled_tools"));
        let existing_from_array = disabled_tools_item
            .and_then(|item| item.as_value())
            .and_then(|value| value.as_array())
            .into_iter()
            .flat_map(|array| array.iter())
            .filter_map(document_helpers::parse_tool_suggest_disabled_tool);
        let existing_from_tables = disabled_tools_item
            .and_then(|item| match item {
                TomlItem::ArrayOfTables(array) => Some(array),
                _ => None,
            })
            .into_iter()
            .flat_map(|array| array.iter())
            .filter_map(document_helpers::parse_tool_suggest_disabled_tool_table);

        let mut seen = HashSet::new();
        let disabled_tools = existing_from_array
            .chain(existing_from_tables)
            .chain(std::iter::once(disabled_tool.clone()))
            .filter_map(|disabled_tool| disabled_tool.normalized())
            .filter(|disabled_tool| seen.insert(disabled_tool.clone()))
            .collect::<Vec<_>>();
        self.write_value(
            &["tool_suggest", "disabled_tools"],
            document_helpers::tool_suggest_disabled_tools_value(&disabled_tools),
        )
    }

    fn clear_owned(&mut self, segments: &[String]) -> bool {
        self.remove(segments)
    }

    fn reject_incompatible_multi_agent_v2_configuration(&self) -> anyhow::Result<()> {
        let Some(multi_agent_v2) = self
            .doc
            .get("features")
            .and_then(TomlItem::as_table_like)
            .and_then(|features| features.get("multi_agent_v2"))
            .and_then(TomlItem::as_table_like)
        else {
            return Ok(());
        };

        if multi_agent_v2.get("enabled").and_then(TomlItem::as_bool) == Some(false)
            && multi_agent_v2.contains_key("subagent_instructions_file")
        {
            anyhow::bail!(
                "cannot disable features.multi_agent_v2 while features.multi_agent_v2.subagent_instructions_file is configured"
            );
        }

        Ok(())
    }

    fn replace_mcp_servers(
        &mut self,
        servers: &BTreeMap<String, McpServerConfig>,
    ) -> anyhow::Result<bool> {
        if servers.is_empty() {
            return Ok(self.clear(&["mcp_servers"]));
        }

        let root = self.doc.as_table_mut();
        if !root.contains_key("mcp_servers") {
            root.insert(
                "mcp_servers",
                TomlItem::Table(document_helpers::new_implicit_table()),
            );
        }

        let Some(item) = root.get_mut("mcp_servers") else {
            return Ok(false);
        };

        if document_helpers::ensure_table_for_write(item).is_none() {
            *item = TomlItem::Table(document_helpers::new_implicit_table());
        }

        let Some(table) = item.as_table_mut() else {
            return Ok(false);
        };

        let keys_to_remove: Vec<String> = table
            .iter()
            .map(|(key, _)| key.to_string())
            .filter(|key| !servers.contains_key(key.as_str()))
            .collect();

        for key in keys_to_remove {
            table.remove(&key);
        }

        for (name, config) in servers {
            if let Some(existing) = table.get_mut(name.as_str()) {
                if let TomlItem::Value(value) = existing
                    && let Some(inline) = value.as_inline_table_mut()
                {
                    let replacement = document_helpers::serialize_mcp_server_inline(config)?;
                    document_helpers::merge_inline_table(inline, replacement);
                } else {
                    *existing = document_helpers::serialize_mcp_server(config)?;
                }
            } else {
                table.insert(name, document_helpers::serialize_mcp_server(config)?);
            }
        }

        Ok(true)
    }

    // Merge-safety anchor: explicit skill edits retain earlier rules and write the requested selector last in the edited layer without resolving paths against the process cwd.
    fn set_skill_config(
        &mut self,
        selector: SkillConfigSelector,
        enabled: bool,
    ) -> anyhow::Result<bool> {
        let selector = match selector {
            SkillConfigSelector::Name(name) => SkillConfigSelector::Name(name.trim().to_string()),
            SkillConfigSelector::Path(path) => SkillConfigSelector::Path(path),
        };
        if matches!(&selector, SkillConfigSelector::Name(name) if name.is_empty()) {
            return Ok(false);
        }

        let root = self.doc.as_table_mut();
        if !root.contains_key("skills") {
            root.insert(
                "skills",
                TomlItem::Table(document_helpers::new_implicit_table()),
            );
        }
        let skills_item = root.get_mut("skills").expect("skills was inserted");
        let inline_skills = matches!(skills_item, TomlItem::Value(TomlValue::InlineTable(_)));
        let Some(skills_table) = skills_item.as_table_like_mut() else {
            anyhow::bail!("cannot edit skills configuration: skills is not a table");
        };
        if !skills_table.contains_key("config") {
            let config = if inline_skills {
                TomlItem::Value(TomlValue::Array(Default::default()))
            } else {
                TomlItem::ArrayOfTables(ArrayOfTables::new())
            };
            skills_table.insert("config", config);
        }
        let config_item = skills_table
            .get_mut("config")
            .expect("skill config was inserted");

        match config_item {
            TomlItem::ArrayOfTables(overrides) => {
                let last = overrides.iter_mut().last().filter(|table| {
                    skill_config_selector_from_table(&**table).as_ref() == Some(&selector)
                });
                if let Some(entry) = last {
                    set_skill_config_enabled(entry, enabled)?;
                } else {
                    let mut entry = TomlTable::new();
                    entry.set_implicit(false);
                    write_skill_config_selector(&mut entry, &selector);
                    set_skill_config_enabled(&mut entry, enabled)?;
                    overrides.push(entry);
                }
            }
            TomlItem::Value(TomlValue::Array(overrides)) => {
                if overrides.iter().any(|entry| !entry.is_inline_table()) {
                    anyhow::bail!("cannot edit skills.config: expected an array of tables");
                }
                let last = overrides.iter_mut().last().and_then(|entry| {
                    let table = entry.as_inline_table_mut().expect("checked inline table");
                    (skill_config_selector_from_table(table).as_ref() == Some(&selector))
                        .then_some(table)
                });
                if let Some(entry) = last {
                    set_skill_config_enabled(entry, enabled)?;
                } else {
                    let mut entry = InlineTable::new();
                    write_skill_config_selector(&mut entry, &selector);
                    set_skill_config_enabled(&mut entry, enabled)?;
                    if overrides.trailing_comma() && !overrides.is_empty() {
                        let trailing = overrides
                            .trailing()
                            .as_str()
                            .context("cannot preserve skills.config trailing comments")?
                            .to_string();
                        let closing = trailing
                            .rfind('\n')
                            .map(|index| {
                                let start = if index > 0 && trailing.as_bytes()[index - 1] == b'\r'
                                {
                                    index - 1
                                } else {
                                    index
                                };
                                trailing[start..].to_string()
                            })
                            .unwrap_or_else(|| trailing.clone());
                        entry.decor_mut().set_prefix(trailing);
                        overrides.set_trailing(closing);
                    }
                    overrides.push_formatted(TomlValue::InlineTable(entry));
                }
            }
            _ => anyhow::bail!("cannot edit skills.config: expected an array of tables"),
        }

        Ok(true)
    }

    fn insert(&mut self, segments: &[String], value: TomlItem) -> bool {
        let Some((last, parents)) = segments.split_last() else {
            return false;
        };

        let Some(parent) = self.descend(parents, TraversalMode::Create) else {
            return false;
        };

        let mut value = value;
        if let Some(existing) = parent.get(last) {
            Self::preserve_decor(existing, &mut value);
        }
        parent[last] = value;
        true
    }

    fn remove(&mut self, segments: &[String]) -> bool {
        let Some((last, parents)) = segments.split_last() else {
            return false;
        };

        let Some(parent) = self.descend(parents, TraversalMode::Existing) else {
            return false;
        };

        parent.remove(last).is_some()
    }

    fn descend(&mut self, segments: &[String], mode: TraversalMode) -> Option<&mut TomlTable> {
        let mut current = self.doc.as_table_mut();

        for (index, segment) in segments.iter().enumerate() {
            match mode {
                TraversalMode::Create => {
                    if !current.contains_key(segment.as_str()) {
                        current.insert(
                            segment.as_str(),
                            TomlItem::Table(document_helpers::new_implicit_table()),
                        );
                    }

                    let item = current.get_mut(segment.as_str())?;
                    if is_structured_feature_path(&segments[..=index])
                        && let Some(enabled) = item.as_bool()
                    {
                        let mut feature = document_helpers::new_implicit_table();
                        feature.insert("enabled", value(enabled));
                        *item = TomlItem::Table(feature);
                    }
                    current = document_helpers::ensure_table_for_write(item)?;
                }
                TraversalMode::Existing => {
                    let item = current.get_mut(segment.as_str())?;
                    current = document_helpers::ensure_table_for_read(item)?;
                }
            }
        }

        Some(current)
    }

    fn preserve_decor(existing: &TomlItem, replacement: &mut TomlItem) {
        match (existing, replacement) {
            (TomlItem::Table(existing_table), TomlItem::Table(replacement_table)) => {
                replacement_table
                    .decor_mut()
                    .clone_from(existing_table.decor());
                for (key, existing_item) in existing_table.iter() {
                    if let (Some(existing_key), Some(mut replacement_key)) =
                        (existing_table.key(key), replacement_table.key_mut(key))
                    {
                        replacement_key
                            .leaf_decor_mut()
                            .clone_from(existing_key.leaf_decor());
                        replacement_key
                            .dotted_decor_mut()
                            .clone_from(existing_key.dotted_decor());
                    }
                    if let Some(replacement_item) = replacement_table.get_mut(key) {
                        Self::preserve_decor(existing_item, replacement_item);
                    }
                }
            }
            (TomlItem::Value(existing_value), TomlItem::Value(replacement_value)) => {
                replacement_value
                    .decor_mut()
                    .clone_from(existing_value.decor());
            }
            _ => {}
        }
    }
}

fn skill_config_selector_from_table(table: &dyn TableLike) -> Option<SkillConfigSelector> {
    let path = table
        .get("path")
        .and_then(|item| item.as_str())
        .map(|path| SkillConfigSelector::Path(path.to_string()));
    let name = table
        .get("name")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| SkillConfigSelector::Name(name.to_string()));

    match (path, name) {
        (Some(selector), None) | (None, Some(selector)) => Some(selector),
        _ => None,
    }
}

fn write_skill_config_selector(table: &mut dyn TableLike, selector: &SkillConfigSelector) {
    match selector {
        SkillConfigSelector::Name(name) => {
            table.remove("path");
            table.insert("name", value(name.clone()));
        }
        SkillConfigSelector::Path(path) => {
            table.remove("name");
            table.insert("path", value(path.clone()));
        }
    }
}

fn set_skill_config_enabled(table: &mut dyn TableLike, enabled: bool) -> anyhow::Result<()> {
    let mut updated = value(enabled);
    if let Some(existing) = table.get_mut("enabled") {
        let Some(existing_value) = existing
            .as_value()
            .filter(|value| value.as_bool().is_some())
        else {
            anyhow::bail!("cannot edit skills.config: enabled is not a boolean");
        };
        *updated.as_value_mut().expect("boolean value").decor_mut() =
            existing_value.decor().clone();
        *existing = updated;
    } else {
        table.insert("enabled", updated);
    }
    Ok(())
}

/// Persist edits using a blocking strategy.
/// For base appendix edits, do not call while an `AbsolutePathBufGuard` is active on this thread.
pub fn apply_blocking(codex_home: &Path, edits: &[ConfigEdit]) -> anyhow::Result<()> {
    apply_blocking_to_base_user(codex_home, edits)
}

// Merge-safety anchor: base user edits use one physical owner; mixed main/appendix batches never mutate either file.
fn apply_blocking_to_base_user(codex_home: &Path, edits: &[ConfigEdit]) -> anyhow::Result<()> {
    if edits.is_empty() {
        return Ok(());
    }

    let mut owner = None;
    for edit in edits {
        let edit_owner = match edit {
            ConfigEdit::SetSkillConfig { .. } | ConfigEdit::SetSkillConfigByName { .. } => {
                UserConfigPathOwner::Appendix
            }
            ConfigEdit::SetPath { segments, .. } | ConfigEdit::ClearPath { segments } => {
                user_config_path_owner(segments)
            }
            ConfigEdit::SetModel { .. }
            | ConfigEdit::SetServiceTier { .. }
            | ConfigEdit::SetNoticeHideFullAccessWarning(_)
            | ConfigEdit::SetNoticeHideRateLimitModelNudge(_)
            | ConfigEdit::SetNoticeHideModelMigrationPrompt(_, _)
            | ConfigEdit::SetNoticeHideExternalConfigMigrationPromptHome(_)
            | ConfigEdit::SetNoticeExternalConfigMigrationPromptHomeLastPromptedAt(_)
            | ConfigEdit::SetNoticeHideExternalConfigMigrationPromptProject(_, _)
            | ConfigEdit::SetNoticeExternalConfigMigrationPromptProjectLastPromptedAt(_, _)
            | ConfigEdit::RecordModelMigrationSeen { .. }
            | ConfigEdit::ReplaceMcpServers(_)
            | ConfigEdit::AddToolSuggestDisabledTool(_)
            | ConfigEdit::SetTuiNotificationsEnabled { .. }
            | ConfigEdit::SetWhatsAppEnabled(_)
            | ConfigEdit::SetWhatsAppIncludeSubagentMessages(_)
            | ConfigEdit::SetProjectTrustLevel { .. } => UserConfigPathOwner::Main,
        };
        if edit_owner == UserConfigPathOwner::Mixed
            || owner.is_some_and(|owner| owner != edit_owner)
        {
            anyhow::bail!("base config edits must have a single physical owner");
        }
        owner = Some(edit_owner);
    }

    ensure_user_config_write_targets_distinct(codex_home)?;
    let config_path = match owner.expect("nonempty edits have an owner") {
        UserConfigPathOwner::Main => codex_home.join(CONFIG_TOML_FILE),
        UserConfigPathOwner::Appendix => {
            initialize_user_config_appendix(codex_home)?;
            user_config_appendix_path(codex_home)
        }
        UserConfigPathOwner::Mixed => unreachable!("mixed ownership was rejected"),
    };
    apply_blocking_to_resolved_file(&config_path, edits)
}

fn apply_blocking_to_resolved_file(
    resolved_config_file: &Path,
    edits: &[ConfigEdit],
) -> anyhow::Result<()> {
    if edits.is_empty() {
        return Ok(());
    }

    let write_paths = resolve_symlink_write_paths(resolved_config_file)?;
    let serialized = match write_paths.read_path {
        Some(path) => match std::fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => return Err(err.into()),
        },
        None => String::new(),
    };

    let doc = if serialized.is_empty() {
        DocumentMut::new()
    } else {
        serialized.parse::<DocumentMut>()?
    };

    let mut document = ConfigDocument::new(doc);
    let mut mutated = false;

    for edit in edits {
        mutated |= document.apply(edit)?;
    }

    if mutated {
        document.reject_incompatible_multi_agent_v2_configuration()?;
    }

    if !mutated {
        return Ok(());
    }

    write_atomically(&write_paths.write_path, &document.doc.to_string()).with_context(|| {
        format!(
            "failed to persist config at {}",
            write_paths.write_path.display()
        )
    })?;

    Ok(())
}

/// Fluent builder to batch config edits and apply them atomically.
#[derive(Default)]
pub struct ConfigEditsBuilder {
    config_path: PathBuf,
    base_user_home: Option<PathBuf>,
    edits: Vec<ConfigEdit>,
}

impl ConfigEditsBuilder {
    pub fn new(codex_home: &Path) -> Self {
        Self {
            config_path: codex_home.join(CONFIG_TOML_FILE),
            base_user_home: Some(codex_home.to_path_buf()),
            edits: Vec::new(),
        }
    }

    pub fn for_config(config: &crate::config::Config) -> Self {
        let codex_home = config.codex_home.as_path();
        let base_path = codex_home.join(CONFIG_TOML_FILE);
        let config_path = config
            .config_layer_stack
            .get_user_config_file()
            .map(codex_utils_absolute_path::AbsolutePathBuf::to_path_buf)
            .unwrap_or_else(|| base_path.clone());
        if config_path == base_path {
            Self::new(codex_home)
        } else {
            Self::for_config_path(&config_path)
        }
    }

    /// Edit this exact physical file without inferring base user ownership from its name.
    pub fn for_config_path(config_path: &Path) -> Self {
        Self {
            config_path: config_path.to_path_buf(),
            base_user_home: None,
            edits: Vec::new(),
        }
    }

    pub fn set_model(mut self, model: Option<&str>, effort: Option<ReasoningEffort>) -> Self {
        self.edits.push(ConfigEdit::SetModel {
            model: model.map(ToOwned::to_owned),
            effort,
        });
        self
    }

    pub fn set_service_tier(mut self, service_tier: Option<String>) -> Self {
        self.edits.push(ConfigEdit::SetServiceTier { service_tier });
        self
    }

    pub fn set_hide_full_access_warning(mut self, acknowledged: bool) -> Self {
        self.edits
            .push(ConfigEdit::SetNoticeHideFullAccessWarning(acknowledged));
        self
    }

    pub fn set_hide_rate_limit_model_nudge(mut self, acknowledged: bool) -> Self {
        self.edits
            .push(ConfigEdit::SetNoticeHideRateLimitModelNudge(acknowledged));
        self
    }

    pub fn record_model_migration_seen(mut self, from: &str, to: &str) -> Self {
        self.edits.push(ConfigEdit::RecordModelMigrationSeen {
            from: from.to_string(),
            to: to.to_string(),
        });
        self
    }

    pub fn set_model_availability_nux_count(mut self, shown_count: &HashMap<String, u32>) -> Self {
        self.edits
            .extend(model_availability_nux_count_edits(shown_count));
        self
    }

    pub fn replace_mcp_servers(mut self, servers: &BTreeMap<String, McpServerConfig>) -> Self {
        self.edits
            .push(ConfigEdit::ReplaceMcpServers(servers.clone()));
        self
    }

    pub fn set_project_trust_level<P: Into<PathBuf>>(
        mut self,
        project_path: P,
        trust_level: TrustLevel,
    ) -> Self {
        self.edits.push(ConfigEdit::SetProjectTrustLevel {
            path: project_path.into(),
            level: trust_level,
        });
        self
    }

    // Merge-safety anchor: structured feature toggles preserve nested settings; network_proxy
    // retains its credential-broker exception when disabled, while MultiAgentV2 rejects a
    // disabled configuration that retains its instruction-file setting.
    /// Enable or disable a feature flag by key under the `[features]` table.
    ///
    /// Disabling a default-false feature clears the key instead of
    /// persisting `false`, so the config does not pin the feature once it
    /// graduates to globally enabled. Structured feature-table settings can
    /// preserve compatible nested options by writing `enabled = false` when needed.
    pub fn set_feature_enabled(mut self, key: &str, enabled: bool) -> Self {
        let mut segments = vec!["features".to_string(), key.to_string()];
        if !enabled && key != "network_proxy" && is_structured_feature_path(&segments) {
            segments.push("enabled".to_string());
            self.edits.push(ConfigEdit::SetPath {
                segments,
                value: value(false),
            });
            return self;
        }
        let is_default_false_feature = FEATURES
            .iter()
            .find(|spec| spec.key == key)
            .is_some_and(|spec| !spec.default_enabled);
        if enabled || !is_default_false_feature {
            self.edits.push(ConfigEdit::SetPath {
                segments,
                value: value(enabled),
            });
        } else {
            self.edits.push(ConfigEdit::ClearPath { segments });
        }
        self
    }

    pub fn set_windows_sandbox_mode(mut self, mode: &str) -> Self {
        self.edits.push(ConfigEdit::SetPath {
            segments: vec!["windows".to_string(), "sandbox".to_string()],
            value: value(mode),
        });
        self
    }

    pub fn set_realtime_microphone(mut self, microphone: Option<&str>) -> Self {
        let segments = vec!["audio".to_string(), "microphone".to_string()];
        match microphone {
            Some(microphone) => self.edits.push(ConfigEdit::SetPath {
                segments,
                value: value(microphone),
            }),
            None => self.edits.push(ConfigEdit::ClearPath { segments }),
        }
        self
    }

    pub fn set_realtime_speaker(mut self, speaker: Option<&str>) -> Self {
        let segments = vec!["audio".to_string(), "speaker".to_string()];
        match speaker {
            Some(speaker) => self.edits.push(ConfigEdit::SetPath {
                segments,
                value: value(speaker),
            }),
            None => self.edits.push(ConfigEdit::ClearPath { segments }),
        }
        self
    }

    pub fn set_realtime_voice(mut self, voice: Option<&str>) -> Self {
        let segments = vec!["realtime".to_string(), "voice".to_string()];
        match voice {
            Some(voice) => self.edits.push(ConfigEdit::SetPath {
                segments,
                value: value(voice),
            }),
            None => self.edits.push(ConfigEdit::ClearPath { segments }),
        }
        self
    }

    pub fn clear_legacy_windows_sandbox_keys(mut self) -> Self {
        for key in [
            "experimental_windows_sandbox",
            "elevated_windows_sandbox",
            "enable_experimental_windows_sandbox",
        ] {
            let segments = vec!["features".to_string(), key.to_string()];
            self.edits.push(ConfigEdit::ClearPath { segments });
        }
        self
    }

    pub fn set_session_picker_view(mut self, mode: SessionPickerViewMode) -> Self {
        self.edits.push(ConfigEdit::SetPath {
            segments: vec!["tui".to_string(), "session_picker_view".to_string()],
            value: value(mode.to_string()),
        });
        self
    }

    pub fn set_resume_cwd(mut self, mode: ResumeCwdMode) -> Self {
        self.edits.push(ConfigEdit::SetPath {
            segments: vec!["tui".to_string(), "resume_cwd".to_string()],
            value: value(mode.as_str()),
        });
        self
    }

    pub fn with_edits<I>(mut self, edits: I) -> Self
    where
        I: IntoIterator<Item = ConfigEdit>,
    {
        self.edits.extend(edits);
        self
    }

    /// Apply edits on a blocking thread.
    /// For base appendix edits, do not call while an `AbsolutePathBufGuard` is active on this thread.
    pub fn apply_blocking(self) -> anyhow::Result<()> {
        match self.base_user_home {
            Some(codex_home) => apply_blocking_to_base_user(&codex_home, &self.edits),
            None => apply_blocking_to_resolved_file(&self.config_path, &self.edits),
        }
    }

    /// Apply edits asynchronously via a blocking offload.
    pub async fn apply(self) -> anyhow::Result<()> {
        task::spawn_blocking(move || self.apply_blocking())
            .await
            .context("config persistence task panicked")?
    }
}

#[cfg(test)]
#[path = "edit_tests.rs"]
mod tests;
