//! Pure updates of an existing global configuration document.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use anyhow::Context;
use anyhow::bail;
use codex_config::AbsolutePathBuf;
use codex_config::ConfigLayerSource;
use codex_config::ConfigLayerStack;
use codex_config::merge_toml_values;
use codex_features::Feature;
use codex_features::FeaturesToml;
use codex_features::feature_for_key;
use toml_edit::DocumentMut;
use toml_edit::InlineTable;
use toml_edit::Item;
use toml_edit::Key;
use toml_edit::Table;
use toml_edit::TableLike;

use super::Policy;
use super::commented_option;
use super::display_path;
use super::finalized_global_options;

const PRESERVED_OWNER: &str =
    "An existing, inherited, or managed setting takes precedence; omission preserves it.";

/// Complete an existing base user document in its native global-layer context.
///
/// This operation performs no file access and does not include project or session layers.
pub fn update_global_config(
    existing: &str,
    stack: &ConfigLayerStack,
    base_user_file: &AbsolutePathBuf,
) -> anyhow::Result<String> {
    let mut document = existing
        .parse::<DocumentMut>()
        .context("invalid existing TOML")?;
    let main: toml::Value = toml::from_str(existing).context("invalid existing TOML")?;
    let (merged, _) = merge_global_layers(stack, base_user_file, &main)?;
    move_paste_burst(&mut document, &merged)?;

    let main: toml::Value = toml::from_str(&document.to_string())?;
    let (merged, configured) = merge_global_layers(stack, base_user_file, &main)?;
    let explicit_features = explicit_features(&merged)?;
    let required_features = stack
        .requirements()
        .feature_requirements
        .as_ref()
        .map(|requirements| {
            super::super::managed_features::parse_feature_requirements(
                requirements.value.clone(),
                &requirements.source,
                /*startup_warnings*/ None,
            )
        })
        .unwrap_or_default();
    let mut missing_comments: BTreeMap<Vec<String>, Vec<String>> = BTreeMap::new();

    for entry in finalized_global_options()? {
        if matches!(&entry.policy, Policy::Excluded { .. })
            || lookup(&main, &entry.path).is_present()
        {
            continue;
        }
        let (example, reason, active) = match &entry.policy {
            Policy::Active(value) => {
                let candidate = candidate_feature(&entry.path, value)?;
                let feature_owned =
                    candidate.is_some_and(|feature| explicit_features.contains(&feature));
                let feature_conflict = candidate
                    .and_then(|feature| required_features.get(&feature))
                    .is_some_and(|required| Some(*required) != value.as_bool());
                let inherited_or_blocked = match (
                    lookup(&configured, &entry.path),
                    lookup(&merged, &entry.path),
                ) {
                    (Lookup::Missing, Lookup::Missing) => false,
                    (Lookup::Missing, Lookup::Present(packaged)) => packaged != value,
                    _ => true,
                };
                let managed = stack
                    .requirements_toml()
                    .exact_requirement_for_config_path(&entry.path)
                    .is_some();
                (
                    value,
                    PRESERVED_OWNER,
                    !(feature_owned || feature_conflict || inherited_or_blocked || managed),
                )
            }
            Policy::Commented { example, reason } => (example, reason.as_str(), false),
            Policy::Excluded { .. } => unreachable!("excluded policies were skipped"),
        };
        if active && insert_missing(&mut document, &entry.path, example)? {
            continue;
        }
        let comment = commented_option(&entry.path, example, reason);
        if !existing.contains(&comment) {
            let (_, section) = entry
                .path
                .split_last()
                .expect("finalized paths are nonempty");
            missing_comments
                .entry(section.to_vec())
                .or_default()
                .push(comment);
        }
    }

    let mut position = 0;
    organize_table(document.as_table_mut(), &mut position);
    for (section, comments) in missing_comments {
        let mut block = String::new();
        if !section.is_empty() {
            block.push_str(&format!("# [{}]\n", display_path(&section)));
        }
        for comment in comments {
            block.push_str(&comment);
        }
        append_trailing(&mut document, &block)?;
    }
    let updated = document.to_string();
    toml::from_str::<toml::Table>(&updated).context("updated global TOML is invalid")?;
    Ok(updated)
}

fn merge_global_layers(
    stack: &ConfigLayerStack,
    base_user_file: &AbsolutePathBuf,
    main: &toml::Value,
) -> anyhow::Result<(toml::Value, toml::Value)> {
    let mut merged = toml::Value::Table(Default::default());
    let mut configured = toml::Value::Table(Default::default());
    let mut found_base = false;
    for layer in stack.layers_low_to_high() {
        let source = match &layer.name {
            ConfigLayerSource::User {
                file,
                profile: None,
            } if file == base_user_file => {
                if found_base {
                    bail!("multiple matching base user configuration layers");
                }
                found_base = true;
                main
            }
            ConfigLayerSource::User { .. }
            | ConfigLayerSource::Project { .. }
            | ConfigLayerSource::SessionFlags => continue,
            ConfigLayerSource::PackagedDefaults { .. }
            | ConfigLayerSource::Mdm { .. }
            | ConfigLayerSource::System { .. }
            | ConfigLayerSource::EnterpriseManaged { .. }
            | ConfigLayerSource::LegacyManagedConfigTomlFromFile { .. }
            | ConfigLayerSource::LegacyManagedConfigTomlFromMdm => &layer.config,
        };
        merge_toml_values(&mut merged, source);
        if !matches!(&layer.name, ConfigLayerSource::PackagedDefaults { .. }) {
            merge_toml_values(&mut configured, source);
        }
    }
    if !found_base {
        bail!("matching enabled base user configuration layer is missing");
    }
    Ok((merged, configured))
}

#[derive(Debug, PartialEq)]
enum Lookup<'a> {
    Present(&'a toml::Value),
    Missing,
    Blocked,
}

impl Lookup<'_> {
    fn is_present(&self) -> bool {
        matches!(self, Self::Present(_))
    }
}

fn lookup<'a>(value: &'a toml::Value, path: &[String]) -> Lookup<'a> {
    let mut current = value;
    for key in path {
        let Some(table) = current.as_table() else {
            return Lookup::Blocked;
        };
        let Some(next) = table.get(key) else {
            return Lookup::Missing;
        };
        current = next;
    }
    Lookup::Present(current)
}

fn explicit_features(merged: &toml::Value) -> anyhow::Result<BTreeSet<Feature>> {
    let mut enabled = BTreeSet::new();
    if let Some(value) = merged.get("features") {
        let features: FeaturesToml = value.clone().try_into().context("invalid features table")?;
        enabled.extend(
            features
                .entries()
                .keys()
                .filter_map(|key| feature_for_key(key)),
        );
    }
    let legacy = "experimental_use_unified_exec_tool";
    if merged.get(legacy).and_then(toml::Value::as_bool).is_some()
        && let Some(feature) = feature_for_key(legacy)
    {
        enabled.insert(feature);
    }
    Ok(enabled)
}

fn candidate_feature(path: &[String], value: &toml::Value) -> anyhow::Result<Option<Feature>> {
    if path.first().map(String::as_str) != Some("features") || !value.is_bool() {
        return Ok(None);
    }
    let Some(spec) = super::feature_for_path(path) else {
        return Ok(None);
    };
    let mut sparse = value.clone();
    for key in path[1..].iter().rev() {
        sparse = toml::Value::Table(toml::Table::from_iter([(key.clone(), sparse)]));
    }
    let features: FeaturesToml = sparse
        .try_into()
        .with_context(|| format!("invalid feature candidate {}", display_path(path)))?;
    Ok(features
        .entries()
        .keys()
        .filter_map(|key| feature_for_key(key))
        .find(|feature| *feature == spec.id))
}

fn insert_missing(
    document: &mut DocumentMut,
    path: &[String],
    value: &toml::Value,
) -> anyhow::Result<bool> {
    let value = value.to_string().parse::<toml_edit::Value>()?;
    insert_in_table(document.as_table_mut(), false, path, value)
}

fn insert_in_table(
    table: &mut dyn TableLike,
    inline: bool,
    path: &[String],
    value: toml_edit::Value,
) -> anyhow::Result<bool> {
    let Some((key, rest)) = path.split_first() else {
        bail!("empty config path");
    };
    if rest.is_empty() {
        if table.contains_key(key) {
            return Ok(false);
        }
        table.insert(key, Item::Value(value));
        return Ok(true);
    }
    if !table.contains_key(key) {
        let child = if inline {
            Item::Value(toml_edit::Value::InlineTable(InlineTable::new()))
        } else {
            let mut child = Table::new();
            child.set_implicit(true);
            Item::Table(child)
        };
        table.insert(key, child);
    }
    let child = table.get_mut(key).expect("inserted or existing child");
    let inline = child.is_inline_table();
    let Some(child) = child.as_table_like_mut() else {
        return Ok(false);
    };
    insert_in_table(child, inline, rest, value)
}

fn move_paste_burst(document: &mut DocumentMut, merged: &toml::Value) -> anyhow::Result<()> {
    let path = vec!["tui".to_string(), "disable_paste_burst".to_string()];
    let Some((mut key, value)) = document.as_table_mut().remove_entry("disable_paste_burst") else {
        return Ok(());
    };
    let comments = removed_comments(&key, &value)?;
    match lookup(merged, &path) {
        Lookup::Present(_) => {
            append_trailing(document, &comments)?;
            return Ok(());
        }
        Lookup::Blocked => bail!("cannot move disable_paste_burst into non-table effective tui"),
        Lookup::Missing => {}
    }
    if !document.as_table().contains_key("tui") {
        let mut tui = Table::new();
        tui.set_implicit(true);
        document.as_table_mut().insert("tui", Item::Table(tui));
    }
    let tui = document.as_table_mut().get_mut("tui").expect("tui exists");
    if let Some(table) = tui.as_table_mut() {
        table.insert_formatted(&key, value);
    } else if let Some(table) = tui.as_inline_table_mut() {
        key.leaf_decor_mut().clear();
        key.dotted_decor_mut().clear();
        let mut inline_value = value
            .into_value()
            .map_err(|_| anyhow::anyhow!("legacy paste preference is not a value"))?;
        inline_value.decor_mut().clear();
        table.insert_formatted(&key, inline_value);
        append_trailing(document, &comments)?;
    } else {
        bail!("cannot move disable_paste_burst into non-table tui");
    }
    Ok(())
}

fn removed_comments(key: &Key, value: &Item) -> anyhow::Result<String> {
    let mut comments = String::new();
    if let Some(prefix) = key.leaf_decor().prefix() {
        comments.push_str(prefix.as_str().context("unavailable key decoration")?);
    }
    if let Some(suffix) = value.as_value().and_then(|value| value.decor().suffix()) {
        let suffix = suffix
            .as_str()
            .context("unavailable value decoration")?
            .trim_start();
        if !suffix.is_empty() {
            comments.push('\n');
            comments.push_str(suffix);
            comments.push('\n');
        }
    }
    Ok(comments)
}

fn append_trailing(document: &mut DocumentMut, text: &str) -> anyhow::Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    let mut trailing = document
        .trailing()
        .as_str()
        .context("unavailable trailing decoration")?
        .to_string();
    if !trailing.ends_with('\n') {
        trailing.push('\n');
    }
    trailing.push_str(text);
    if !trailing.ends_with('\n') {
        trailing.push('\n');
    }
    document.set_trailing(trailing);
    Ok(())
}

fn organize_table(table: &mut Table, position: &mut isize) {
    table.sort_values();
    for (_, item) in table.iter_mut() {
        if let Some(child) = item.as_table_mut() {
            *position += 1;
            child.set_position(Some(*position));
            organize_table(child, position);
        } else if let Some(array) = item.as_array_of_tables_mut() {
            for child in array.iter_mut() {
                *position += 1;
                child.set_position(Some(*position));
                organize_table(child, position);
            }
        } else if let Some(inline) = item.as_inline_table_mut() {
            organize_inline(inline);
        }
    }
}

fn organize_inline(table: &mut InlineTable) {
    table.sort_values();
    for (_, value) in table.iter_mut() {
        if let Some(child) = value.as_inline_table_mut() {
            organize_inline(child);
        }
    }
}

#[cfg(test)]
#[path = "update_tests.rs"]
mod tests;
