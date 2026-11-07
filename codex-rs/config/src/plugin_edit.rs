use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use codex_utils_path::resolve_symlink_write_paths;
use codex_utils_path::write_atomically;
use tokio::task;
use toml_edit::DocumentMut;
use toml_edit::Item as TomlItem;
use toml_edit::Table as TomlTable;
use toml_edit::value;

use crate::CONFIG_TOML_FILE;
use crate::loader::UserConfigPathOwner;
use crate::loader::ensure_user_config_write_targets_distinct;
use crate::loader::initialize_user_config_appendix;
use crate::loader::user_config_appendix_path;
use crate::loader::user_config_path_owner;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginConfigEdit {
    SetEnabled { plugin_key: String, enabled: bool },
    EnsurePresent { plugin_key: String },
    Clear { plugin_key: String },
}

pub async fn set_user_plugin_enabled(
    codex_home: &Path,
    plugin_key: String,
    enabled: bool,
) -> std::io::Result<()> {
    apply_user_plugin_config_edits(
        codex_home,
        vec![PluginConfigEdit::SetEnabled {
            plugin_key,
            enabled,
        }],
    )
    .await
}

pub async fn clear_user_plugin(codex_home: &Path, plugin_key: String) -> std::io::Result<()> {
    apply_user_plugin_config_edits(codex_home, vec![PluginConfigEdit::Clear { plugin_key }]).await
}

pub async fn apply_user_plugin_config_edits(
    codex_home: &Path,
    edits: Vec<PluginConfigEdit>,
) -> std::io::Result<()> {
    let codex_home = codex_home.to_path_buf();
    task::spawn_blocking(move || apply_user_plugin_config_edits_blocking(&codex_home, edits))
        .await
        .map_err(|err| std::io::Error::other(format!("config persistence task panicked: {err}")))?
}

fn apply_user_plugin_config_edits_blocking(
    codex_home: &Path,
    edits: Vec<PluginConfigEdit>,
) -> std::io::Result<()> {
    if edits.is_empty() {
        return Ok(());
    }

    // Merge-safety anchor: plugin defaults remain in the base file while individual plugin edits use the authoritative appendix.
    let mut owner = None;
    for edit in &edits {
        let plugin_key = match edit {
            PluginConfigEdit::SetEnabled { plugin_key, .. }
            | PluginConfigEdit::EnsurePresent { plugin_key }
            | PluginConfigEdit::Clear { plugin_key } => plugin_key,
        };
        let edit_owner = user_config_path_owner(&["plugins", plugin_key.as_str()]);
        if edit_owner == UserConfigPathOwner::Mixed
            || owner.is_some_and(|owner| owner != edit_owner)
        {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "plugin config edits must have a single physical owner",
            ));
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
    let write_paths = resolve_symlink_write_paths(&config_path)?;
    let mut doc = read_or_create_document(write_paths.read_path.as_deref())?;
    let mut mutated = false;
    for edit in edits {
        mutated |= match edit {
            PluginConfigEdit::SetEnabled {
                plugin_key,
                enabled,
            } => set_plugin_enabled(&mut doc, &plugin_key, enabled),
            PluginConfigEdit::EnsurePresent { plugin_key } => {
                ensure_plugin_present(&mut doc, &plugin_key)
            }
            PluginConfigEdit::Clear { plugin_key } => clear_plugin(&mut doc, &plugin_key),
        };
    }
    if !mutated {
        return Ok(());
    }
    write_atomically(&write_paths.write_path, &doc.to_string())
}

fn read_or_create_document(config_path: Option<&Path>) -> std::io::Result<DocumentMut> {
    let Some(config_path) = config_path else {
        return Ok(DocumentMut::new());
    };
    match fs::read_to_string(config_path) {
        Ok(raw) => raw
            .parse::<DocumentMut>()
            .map_err(|err| std::io::Error::new(ErrorKind::InvalidData, err)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(DocumentMut::new()),
        Err(err) => Err(err),
    }
}

fn set_plugin_enabled(doc: &mut DocumentMut, plugin_key: &str, enabled: bool) -> bool {
    let Some(plugins) = ensure_plugins_table(doc) else {
        return false;
    };
    let Some(plugin) = ensure_table_for_write(&mut plugins[plugin_key]) else {
        return false;
    };
    let mut replacement = value(enabled);
    if let Some(existing) = plugin.get("enabled") {
        preserve_decor(existing, &mut replacement);
    }
    plugin["enabled"] = replacement;
    true
}

// Merge-safety anchor: installation membership must survive serialization without changing an existing plugin entry.
fn ensure_plugin_present(doc: &mut DocumentMut, plugin_key: &str) -> bool {
    if let Some(plugins) = doc
        .get_mut("plugins")
        .and_then(TomlItem::as_inline_table_mut)
    {
        if plugins.contains_key(plugin_key) {
            return false;
        }
        plugins.insert(
            plugin_key,
            toml_edit::Value::InlineTable(toml_edit::InlineTable::new()),
        );
        return true;
    }

    let Some(plugins) = ensure_plugins_table(doc) else {
        return false;
    };
    if plugins.contains_key(plugin_key) {
        return false;
    }
    plugins.insert(plugin_key, TomlItem::Table(TomlTable::new()));
    true
}

fn clear_plugin(doc: &mut DocumentMut, plugin_key: &str) -> bool {
    let root = doc.as_table_mut();
    let Some(plugins_item) = root.get_mut("plugins") else {
        return false;
    };
    let Some(plugins) = ensure_table_for_read(plugins_item) else {
        return false;
    };
    plugins.remove(plugin_key).is_some()
}

fn ensure_plugins_table(doc: &mut DocumentMut) -> Option<&mut TomlTable> {
    let root = doc.as_table_mut();
    if !root.contains_key("plugins") {
        root.insert("plugins", TomlItem::Table(new_implicit_table()));
    }
    ensure_table_for_write(root.get_mut("plugins")?)
}

fn ensure_table_for_write(item: &mut TomlItem) -> Option<&mut TomlTable> {
    match item {
        TomlItem::Table(table) => Some(table),
        TomlItem::Value(value) => {
            let table = value
                .as_inline_table()
                .map_or_else(new_implicit_table, table_from_inline);
            *item = TomlItem::Table(table);
            item.as_table_mut()
        }
        TomlItem::None => {
            *item = TomlItem::Table(new_implicit_table());
            item.as_table_mut()
        }
        _ => None,
    }
}

fn ensure_table_for_read(item: &mut TomlItem) -> Option<&mut TomlTable> {
    match item {
        TomlItem::Table(_) => {}
        TomlItem::Value(value) => {
            let inline = value.as_inline_table()?.clone();
            *item = TomlItem::Table(table_from_inline(&inline));
        }
        _ => return None,
    }
    item.as_table_mut()
}

fn table_from_inline(inline: &toml_edit::InlineTable) -> TomlTable {
    let mut table = new_implicit_table();
    for (key, value) in inline.iter() {
        let mut value = value.clone();
        value.decor_mut().set_suffix("");
        table.insert(key, TomlItem::Value(value));
    }
    table
}

fn new_implicit_table() -> TomlTable {
    let mut table = TomlTable::new();
    table.set_implicit(true);
    table
}

fn preserve_decor(existing: &TomlItem, replacement: &mut TomlItem) {
    if let (TomlItem::Value(existing_value), TomlItem::Value(replacement_value)) =
        (existing, replacement)
    {
        replacement_value
            .decor_mut()
            .clone_from(existing_value.decor());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    #[tokio::test]
    async fn ensure_plugin_present_persists_empty_entry() {
        let codex_home = TempDir::new().unwrap();

        apply_user_plugin_config_edits(
            codex_home.path(),
            vec![PluginConfigEdit::EnsurePresent {
                plugin_key: "demo@market".to_string(),
            }],
        )
        .await
        .unwrap();

        let appendix = fs::read_to_string(user_config_appendix_path(codex_home.path())).unwrap();
        assert!(appendix.contains(r#"[plugins."demo@market"]"#));
        assert!(
            read_config(codex_home.path())["plugins"]["demo@market"]
                .as_table()
                .unwrap()
                .is_empty()
        );
        assert!(!codex_home.path().join(CONFIG_TOML_FILE).exists());
    }

    #[tokio::test]
    async fn ensure_plugin_present_preserves_existing_entry_bytes() {
        for appendix in [
            r#"[plugins."demo@market"] # retained header
enabled = false # retained activation
remote_plugin_id = "remote" # retained field
"#,
            r#"[plugins."demo@market"]
enabled = true # retained activation
release_id = "release" # retained field
"#,
            r#"plugins = { "demo@market" = { enabled = false, remote_plugin_id = "remote" } } # retained inline
"#,
        ] {
            let codex_home = TempDir::new().unwrap();
            let appendix_path = user_config_appendix_path(codex_home.path());
            fs::write(&appendix_path, appendix).unwrap();

            apply_user_plugin_config_edits(
                codex_home.path(),
                vec![PluginConfigEdit::EnsurePresent {
                    plugin_key: "demo@market".to_string(),
                }],
            )
            .await
            .unwrap();

            assert_eq!(fs::read_to_string(appendix_path).unwrap(), appendix);
        }
    }

    #[tokio::test]
    async fn ensure_plugin_present_preserves_existing_siblings() {
        for (initial, retained) in [
            (
                r#"plugins = { "existing@market" = { enabled = false } } # retained sibling
"#,
                r#""existing@market" = { enabled = false }"#,
            ),
            (
                r#"plugins."existing@market".enabled = false # retained sibling
"#,
                r#"plugins."existing@market".enabled = false"#,
            ),
        ] {
            let codex_home = TempDir::new().unwrap();
            let appendix_path = user_config_appendix_path(codex_home.path());
            fs::write(&appendix_path, initial).unwrap();

            apply_user_plugin_config_edits(
                codex_home.path(),
                vec![
                    PluginConfigEdit::EnsurePresent {
                        plugin_key: "existing@market".to_string(),
                    },
                    PluginConfigEdit::EnsurePresent {
                        plugin_key: "demo@market".to_string(),
                    },
                ],
            )
            .await
            .unwrap();

            let appendix = fs::read_to_string(appendix_path).unwrap();
            assert!(appendix.contains(retained));
            assert!(appendix.contains("# retained sibling"));
            let config = read_config(codex_home.path());
            assert_eq!(
                config["plugins"]["existing@market"]["enabled"].as_bool(),
                Some(false)
            );
            assert!(
                config["plugins"]["demo@market"]
                    .as_table()
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[tokio::test]
    async fn set_user_plugin_enabled_writes_plugin_entry() {
        let codex_home = TempDir::new().unwrap();

        set_user_plugin_enabled(
            codex_home.path(),
            "demo@market".to_string(),
            /*enabled*/ true,
        )
        .await
        .unwrap();

        let config = read_config(codex_home.path());
        let expected: toml::Value = toml::from_str(
            r#"
[plugins."demo@market"]
enabled = true
        "#,
        )
        .unwrap();
        assert_eq!(config, expected);
        assert!(!codex_home.path().join(CONFIG_TOML_FILE).exists());
    }

    #[tokio::test]
    async fn set_user_plugin_enabled_preserves_existing_plugin_fields() {
        let codex_home = TempDir::new().unwrap();
        let main = r#"
[plugins."demo@market"]
enabled = false # old activation
source = "/tmp/plugin" # retained field
"#;
        fs::write(codex_home.path().join(CONFIG_TOML_FILE), main).unwrap();

        set_user_plugin_enabled(
            codex_home.path(),
            "demo@market".to_string(),
            /*enabled*/ true,
        )
        .await
        .unwrap();

        let config = read_config(codex_home.path());
        let expected: toml::Value = toml::from_str(
            r#"
[plugins."demo@market"]
enabled = true
source = "/tmp/plugin"
        "#,
        )
        .unwrap();
        assert_eq!(config, expected);
        let appendix = fs::read_to_string(user_config_appendix_path(codex_home.path())).unwrap();
        assert!(appendix.contains("# old activation"));
        assert!(appendix.contains("# retained field"));
        assert_eq!(
            fs::read_to_string(codex_home.path().join(CONFIG_TOML_FILE)).unwrap(),
            main
        );
    }

    #[tokio::test]
    async fn clear_user_plugin_removes_empty_plugins_table() {
        let codex_home = TempDir::new().unwrap();
        let main = r#"
[plugins."demo@market"]
enabled = true
"#;
        fs::write(codex_home.path().join(CONFIG_TOML_FILE), main).unwrap();

        clear_user_plugin(codex_home.path(), "demo@market".to_string())
            .await
            .unwrap();

        assert_eq!(
            fs::read_to_string(user_config_appendix_path(codex_home.path())).unwrap(),
            ""
        );
        assert_eq!(
            fs::read_to_string(codex_home.path().join(CONFIG_TOML_FILE)).unwrap(),
            main
        );
    }

    #[tokio::test]
    async fn clear_user_plugin_missing_entry_does_not_create_main_config() {
        let codex_home = TempDir::new().unwrap();

        clear_user_plugin(codex_home.path(), "demo@market".to_string())
            .await
            .unwrap();

        assert!(!codex_home.path().join(CONFIG_TOML_FILE).exists());
        assert_eq!(
            fs::read_to_string(user_config_appendix_path(codex_home.path())).unwrap(),
            ""
        );
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn set_user_plugin_enabled_follows_appendix_symlink() {
        use std::os::unix::fs::symlink;

        let codex_home = TempDir::new().unwrap();
        let main = "[plugins.\"old@market\"]\nenabled = false\n";
        fs::write(codex_home.path().join(CONFIG_TOML_FILE), main).unwrap();
        let target_path = codex_home.path().join("target_appendix.toml");
        fs::write(&target_path, "").unwrap();
        let appendix = user_config_appendix_path(codex_home.path());
        symlink(&target_path, &appendix).unwrap();

        set_user_plugin_enabled(
            codex_home.path(),
            "demo@market".to_string(),
            /*enabled*/ true,
        )
        .await
        .unwrap();

        let config =
            toml::from_str::<toml::Value>(&fs::read_to_string(&target_path).unwrap()).unwrap();
        let expected: toml::Value = toml::from_str(
            r#"
[plugins."demo@market"]
enabled = true
        "#,
        )
        .unwrap();
        assert_eq!(config, expected);
        assert!(
            fs::symlink_metadata(appendix)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_to_string(codex_home.path().join(CONFIG_TOML_FILE)).unwrap(),
            main
        );
    }

    #[tokio::test]
    async fn plugin_default_edits_remain_in_main() {
        let home = TempDir::new().unwrap();
        let appendix = "[plugins.demo]\nenabled = false\n";
        fs::write(user_config_appendix_path(home.path()), appendix).unwrap();
        set_user_plugin_enabled(home.path(), "_default".to_string(), true)
            .await
            .unwrap();
        let main: toml::Value =
            toml::from_str(&fs::read_to_string(home.path().join(CONFIG_TOML_FILE)).unwrap())
                .unwrap();
        assert_eq!(main["plugins"]["_default"]["enabled"].as_bool(), Some(true));
        assert_eq!(
            fs::read_to_string(user_config_appendix_path(home.path())).unwrap(),
            appendix
        );
        clear_user_plugin(home.path(), "_default".to_string())
            .await
            .unwrap();
        let main: toml::Value =
            toml::from_str(&fs::read_to_string(home.path().join(CONFIG_TOML_FILE)).unwrap())
                .unwrap();
        assert!(
            main.get("plugins")
                .and_then(|plugins| plugins.get("_default"))
                .is_none()
        );
        assert_eq!(
            fs::read_to_string(user_config_appendix_path(home.path())).unwrap(),
            appendix
        );
    }

    #[tokio::test]
    async fn mixed_default_and_individual_edits_fail_without_side_effects() {
        for with_appendix in [false, true] {
            let home = TempDir::new().unwrap();
            let main_path = home.path().join(CONFIG_TOML_FILE);
            let appendix_path = user_config_appendix_path(home.path());
            let main = "[plugins._default]\nenabled = false\n";
            let appendix = "[plugins.demo]\nenabled = false\n";
            fs::write(&main_path, main).unwrap();
            if with_appendix {
                fs::write(&appendix_path, appendix).unwrap();
            }
            let error = apply_user_plugin_config_edits(
                home.path(),
                vec![
                    PluginConfigEdit::SetEnabled {
                        plugin_key: "demo".to_string(),
                        enabled: true,
                    },
                    PluginConfigEdit::Clear {
                        plugin_key: "_default".to_string(),
                    },
                ],
            )
            .await
            .expect_err("mixed owners must fail");
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            assert_eq!(fs::read_to_string(main_path).unwrap(), main);
            if with_appendix {
                assert_eq!(fs::read_to_string(appendix_path).unwrap(), appendix);
            } else {
                assert!(!appendix_path.exists());
            }
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn plugin_edit_rejects_a_dangling_main_link() {
        use std::os::unix::fs::symlink;

        let home = TempDir::new().unwrap();
        let main = home.path().join(CONFIG_TOML_FILE);
        symlink(home.path().join("missing"), &main).unwrap();
        let error = set_user_plugin_enabled(home.path(), "demo".to_string(), true)
            .await
            .expect_err("dangling main must fail");
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert!(!crate::loader::is_user_config_appendix_error(&error));
        assert!(
            fs::symlink_metadata(&main)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!user_config_appendix_path(home.path()).exists());
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn plugin_edits_reject_aliased_main_and_appendix_targets() {
        use std::os::unix::fs::symlink;

        for appendix_is_link in [true, false] {
            let home = TempDir::new().unwrap();
            let main = home.path().join(CONFIG_TOML_FILE);
            let appendix = user_config_appendix_path(home.path());
            let contents = "[plugins.demo]\nenabled = false\n";
            if appendix_is_link {
                fs::write(&main, contents).unwrap();
                symlink(&main, &appendix).unwrap();
            } else {
                fs::write(&appendix, contents).unwrap();
                symlink(&appendix, &main).unwrap();
            }
            let main_link = fs::read_link(&main).ok();
            let appendix_link = fs::read_link(&appendix).ok();
            for key in ["demo", "_default"] {
                let error = set_user_plugin_enabled(home.path(), key.to_string(), true)
                    .await
                    .expect_err("alias must fail");
                assert_eq!(error.kind(), ErrorKind::InvalidInput);
                assert_eq!(fs::read_to_string(&main).unwrap(), contents);
                assert_eq!(fs::read_to_string(&appendix).unwrap(), contents);
                assert_eq!(fs::read_link(&main).ok(), main_link);
                assert_eq!(fs::read_link(&appendix).ok(), appendix_link);
            }
        }
    }

    fn read_config(codex_home: &Path) -> toml::Value {
        toml::from_str(&fs::read_to_string(user_config_appendix_path(codex_home)).unwrap()).unwrap()
    }
}
