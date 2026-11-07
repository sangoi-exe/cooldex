use super::UserConfigPathOwner;
use super::compose_user_config_appendix;
use super::initialize_user_config_appendix;
use super::publish_appendix;
use super::user_config_appendix_path;
use super::user_config_path_owner;
use crate::CONFIG_TOML_FILE;
use crate::ConfigLoadError;
use crate::loader::is_user_config_appendix_error;
use pretty_assertions::assert_eq;
use std::fs;
use std::io;
use std::sync::Barrier;
use std::thread;
use tempfile::tempdir;
use toml::Value as TomlValue;

fn parse_toml(input: &str) -> TomlValue {
    toml::from_str(input).expect("synthetic TOML")
}

#[test]
fn base_user_path_ownership_follows_parsed_segments() {
    use UserConfigPathOwner::Appendix;
    use UserConfigPathOwner::Main;
    use UserConfigPathOwner::Mixed;

    for (path, owner) in [
        (vec![], Mixed),
        (vec!["model"], Main),
        (vec!["skills"], Mixed),
        (vec!["skills", "config"], Appendix),
        (vec!["skills", "config", "enabled"], Appendix),
        (vec!["skills", "include_instructions"], Main),
        (vec!["skills", "bundled", "enabled"], Main),
        (vec!["plugins"], Mixed),
        (vec!["plugins", "_default"], Main),
        (vec!["plugins", "_default", "enabled"], Main),
        (vec!["plugins", "demo.market"], Appendix),
        (vec!["plugins", "demo.market", "enabled"], Appendix),
        (vec!["plugins.demo.market"], Main),
    ] {
        assert_eq!(user_config_path_owner(&path), owner, "path: {path:?}");
    }
}

#[test]
fn appendix_replaces_collections_and_preserves_globals() -> io::Result<()> {
    let mut base = parse_toml(
        r#"
model = "base-model"
[unrelated]
keep = "value"
[skills]
include_instructions = false
max_context_tokens = 123
[skills.bundled]
enabled = false
[[skills.config]]
name = "old"
enabled = true
[plugins._default]
enabled = true
[plugins."shared@market"]
enabled = true
remote_plugin_id = "old-id"
[plugins."shared@market".mcp_servers.old]
enabled = false
[plugins."old@market"]
enabled = true
"#,
    );
    let appendix = parse_toml(
        r#"
[[skills.config]]
path = "./skills/demo/SKILL.md"
enabled = true
[[skills.config]]
name = "demo"
enabled = true
[[skills.config]]
path = "./skills/demo/SKILL.md"
enabled = false
[plugins."shared@market"]
enabled = false
[plugins."new@market".mcp_servers.example]
enabled = true
"#,
    );
    let expected = parse_toml(
        r#"
model = "base-model"
[unrelated]
keep = "value"
[skills]
include_instructions = false
max_context_tokens = 123
[skills.bundled]
enabled = false
[[skills.config]]
path = "./skills/demo/SKILL.md"
enabled = true
[[skills.config]]
name = "demo"
enabled = true
[[skills.config]]
path = "./skills/demo/SKILL.md"
enabled = false
[plugins._default]
enabled = true
[plugins."shared@market"]
enabled = false
[plugins."new@market".mcp_servers.example]
enabled = true
"#,
    );

    compose_user_config_appendix(&mut base, appendix)?;

    assert_eq!(base, expected);
    Ok(())
}

#[test]
fn present_empty_appendix_clears_both_collections() -> io::Result<()> {
    let original = parse_toml(
        r#"
model = "base-model"
[skills]
include_instructions = true
[[skills.config]]
name = "old"
enabled = true
[plugins._default]
enabled = false
[plugins."old@market"]
enabled = true
"#,
    );
    let expected = parse_toml(
        r#"
model = "base-model"
[skills]
include_instructions = true
[plugins._default]
enabled = false
"#,
    );

    for appendix in ["", "[skills]\n[plugins]\n"] {
        let mut base = original.clone();
        compose_user_config_appendix(&mut base, parse_toml(appendix))?;
        assert_eq!(base, expected, "appendix: {appendix:?}");
    }
    Ok(())
}

#[test]
fn explicit_empty_skill_array_clears_old_rules() -> io::Result<()> {
    let mut base = parse_toml(
        r#"
[[skills.config]]
name = "old"
enabled = true
[plugins.old]
enabled = true
"#,
    );
    let appendix = parse_toml("[skills]\nconfig = []\n[plugins]\n");
    let expected = parse_toml("[skills]\nconfig = []\n[plugins]\n");

    compose_user_config_appendix(&mut base, appendix)?;

    assert_eq!(base, expected);
    Ok(())
}

#[test]
fn each_absent_collection_is_empty_when_the_other_is_present() -> io::Result<()> {
    let original = parse_toml(
        r#"
[[skills.config]]
name = "old"
enabled = true
[plugins."old@market"]
enabled = true
"#,
    );
    let cases = [
        (
            r#"[[skills.config]]
name = "new"
enabled = true
"#,
            r#"[[skills.config]]
name = "new"
enabled = true
[plugins]
"#,
        ),
        (
            "[plugins.new]\nenabled = true\n",
            "[skills]\n[plugins.new]\nenabled = true\n",
        ),
    ];
    for (appendix, expected) in cases {
        let mut base = original.clone();
        compose_user_config_appendix(&mut base, parse_toml(appendix))?;
        assert_eq!(base, parse_toml(expected), "appendix: {appendix}");
    }
    Ok(())
}

#[test]
fn adds_collections_to_a_base_without_their_sections() -> io::Result<()> {
    let mut base = parse_toml("model = 'base-model'");
    let appendix = parse_toml(
        r#"
[[skills.config]]
name = "new"
enabled = true
[plugins.new]
enabled = true
"#,
    );
    let expected = parse_toml(
        r#"
model = "base-model"
[[skills.config]]
name = "new"
enabled = true
[plugins.new]
enabled = true
"#,
    );

    compose_user_config_appendix(&mut base, appendix)?;

    assert_eq!(base, expected);
    Ok(())
}

#[test]
fn rejects_unsupported_appendix_shapes_without_changing_base() {
    let original = parse_toml(
        r#"
[[skills.config]]
name = "old"
enabled = true
[plugins.old]
enabled = true
"#,
    );
    let cases = [
        ("model = 'other'", "appendix does not support model"),
        (
            "[skills]\ninclude_instructions = false",
            "appendix does not support skills.include_instructions",
        ),
        (
            "[[skills.config]]\nname = 'new'\nenabled = true\n[plugins._default]\nenabled = false",
            "appendix does not support plugins._default",
        ),
        ("skills = false", "appendix skills must be a table"),
        (
            "[skills]\nconfig = ['not a rule']",
            "appendix skills.config must be an array of tables",
        ),
        ("plugins = false", "appendix plugins must be a table"),
        (
            "[plugins]\nexample = false",
            "appendix plugins.example must be a table",
        ),
    ];
    for (appendix, message) in cases {
        let mut base = original.clone();
        let error = compose_user_config_appendix(&mut base, parse_toml(appendix))
            .expect_err("unsupported appendix must fail");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), message);
        assert_eq!(base, original, "appendix: {appendix}");
    }
}

#[test]
fn rejects_incompatible_base_sections_without_changing_base() {
    let appendix = parse_toml("[[skills.config]]\nname = 'new'\nenabled = true");
    for input in ["skills = false", "plugins = false"] {
        let original = parse_toml(input);
        let mut base = original.clone();
        let error = compose_user_config_appendix(&mut base, appendix.clone())
            .expect_err("incompatible base must fail");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(base, original);
    }
}

#[test]
fn initializes_from_base_without_changing_it_or_losing_decorations() -> io::Result<()> {
    let home = tempdir()?;
    let base_path = home.path().join(CONFIG_TOML_FILE);
    let base = r#"model = "example"

[skills]
include_instructions = false

# First rule
[[skills.config]] # skill header
path = './skills/../skills/demo/SKILL.md' # raw spelling
enabled = true

[[skills.config]]
path = './skills/../skills/demo/SKILL.md' # duplicate selector
enabled = false

[plugins._default]
enabled = true

# Individual plugin
[plugins."demo@local"] # plugin header
enabled = false # plugin value
[plugins."demo@local".mcp_servers.example]
enabled = true
"#;
    fs::write(&base_path, base)?;

    let appendix = initialize_user_config_appendix(home.path())?;
    let copied = fs::read_to_string(user_config_appendix_path(home.path()))?;
    assert_eq!(fs::read_to_string(&base_path)?, base);
    for decoration in [
        "# First rule",
        "# skill header",
        "# raw spelling",
        "# duplicate selector",
        "# Individual plugin",
        "# plugin header",
        "# plugin value",
        "'./skills/../skills/demo/SKILL.md'",
    ] {
        assert!(
            copied.contains(decoration),
            "missing {decoration:?}: {copied}"
        );
    }
    assert!(!copied.contains("include_instructions"));
    assert!(!copied.contains("_default"));
    let rules = appendix["skills"]["config"].as_array().unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(
        rules[0]["path"].as_str(),
        Some("./skills/../skills/demo/SKILL.md")
    );
    assert_eq!(rules[0]["path"], rules[1]["path"]);
    assert_eq!(rules[0]["enabled"].as_bool(), Some(true));
    assert_eq!(rules[1]["enabled"].as_bool(), Some(false));
    let mut composed = parse_toml(base);
    compose_user_config_appendix(&mut composed, appendix)?;
    assert_eq!(composed, parse_toml(base));
    Ok(())
}

#[test]
fn initializes_inline_and_dotted_collection_forms() -> io::Result<()> {
    let cases = [
        r#"[skills]
include_instructions = true
config = [
    { path = './a/../SKILL.md', enabled = true }, # first inline rule
    { path = './a/../SKILL.md', enabled = false }, # second inline rule
]
[plugins]
_default = { enabled = true }
'demo@local' = { enabled = true, remote_plugin_id = 'id' } # inline plugin
"#,
        r#"skills = { include_instructions = false, config = [{ name = 'demo', enabled = true }, { name = 'demo', enabled = false }] } # inline skills
plugins = { _default = { enabled = true }, 'demo@local' = { enabled = false } } # inline plugins
"#,
        r#"skills.config = [{ path = './raw/SKILL.md', enabled = true }] # dotted skills
plugins._default.enabled = true
plugins.'demo@local'.enabled = false # dotted plugin
"#,
    ];
    for base in cases {
        let home = tempdir()?;
        let base_path = home.path().join(CONFIG_TOML_FILE);
        fs::write(&base_path, base)?;
        let appendix = initialize_user_config_appendix(home.path())?;
        let copied = fs::read_to_string(user_config_appendix_path(home.path()))?;
        for marker in match base {
            s if s.contains("# first inline rule") => &[
                "# first inline rule",
                "# second inline rule",
                "# inline plugin",
            ][..],
            s if s.contains("# inline skills") => &["# inline skills", "# inline plugins"][..],
            _ => &["# dotted skills", "# dotted plugin"][..],
        } {
            assert!(copied.contains(marker), "missing {marker:?}: {copied}");
        }
        assert!(!copied.contains("include_instructions"));
        assert!(!copied.contains("_default"));
        assert_eq!(fs::read_to_string(&base_path)?, base);
        let mut composed = parse_toml(base);
        compose_user_config_appendix(&mut composed, appendix)?;
        assert_eq!(composed, parse_toml(base));
    }
    Ok(())
}

#[test]
fn absent_or_unrelated_base_initializes_an_empty_appendix() -> io::Result<()> {
    for base in [
        None,
        Some("model = 'example'\n[plugins._default]\nenabled = true\n"),
    ] {
        let home = tempdir()?;
        let base_path = home.path().join(CONFIG_TOML_FILE);
        if let Some(base) = base {
            fs::write(&base_path, base)?;
        }

        let appendix = initialize_user_config_appendix(home.path())?;
        assert_eq!(appendix, parse_toml(""));
        assert_eq!(
            parse_toml(&fs::read_to_string(user_config_appendix_path(home.path()))?),
            parse_toml("")
        );
        match base {
            Some(base) => assert_eq!(fs::read_to_string(base_path)?, base),
            None => assert!(!base_path.exists()),
        }
    }
    Ok(())
}

#[test]
fn existing_appendix_is_authoritative_and_never_overwritten() -> io::Result<()> {
    for existing in [
        "# intentionally empty\n",
        "[plugins.existing]\nenabled = false\n",
        "[[skills.config]]\npath = './relative/SKILL.md'\nenabled = true\n",
    ] {
        let home = tempdir()?;
        let path = user_config_appendix_path(home.path());
        fs::write(&path, existing)?;
        // A valid existing appendix must not depend on the base being readable or valid.
        fs::write(home.path().join(CONFIG_TOML_FILE), "invalid = [")?;

        assert_eq!(
            initialize_user_config_appendix(home.path())?,
            parse_toml(existing)
        );
        assert_eq!(fs::read_to_string(path)?, existing);
    }
    Ok(())
}

#[test]
fn invalid_or_non_file_inputs_fail_without_publication() -> io::Result<()> {
    for contents in [
        "[skills",
        "skills.config = false",
        "model = 'not allowed'",
        "[plugins.demo]\nenabled = 'bad'",
        "[[skills.config]]\nname = 'demo'\nenabled = 'bad'",
    ] {
        let home = tempdir()?;
        let path = user_config_appendix_path(home.path());
        fs::write(&path, contents)?;
        let error = initialize_user_config_appendix(home.path()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read_to_string(path)?, contents);
    }
    for contents in [
        "[skills",
        "skills.config = false",
        "plugins.example = false",
        "[plugins.demo]\nenabled = 'bad'",
        "[[skills.config]]\nname = 'demo'\nenabled = 'bad'",
    ] {
        let home = tempdir()?;
        let base_path = home.path().join(CONFIG_TOML_FILE);
        fs::write(&base_path, contents)?;
        let error = initialize_user_config_appendix(home.path()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read_to_string(base_path)?, contents);
        assert!(!user_config_appendix_path(home.path()).exists());
    }
    for appendix_is_directory in [true, false] {
        let home = tempdir()?;
        let path = if appendix_is_directory {
            user_config_appendix_path(home.path())
        } else {
            home.path().join(CONFIG_TOML_FILE)
        };
        fs::create_dir(&path)?;
        let error = initialize_user_config_appendix(home.path()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(path.is_dir());
        if !appendix_is_directory {
            assert!(!user_config_appendix_path(home.path()).exists());
        }
    }
    Ok(())
}

#[test]
fn initializer_reports_physical_appendix_diagnostics_and_main_extraction_errors() -> io::Result<()>
{
    let home = tempdir()?;
    let appendix_path = user_config_appendix_path(home.path());
    for (contents, line) in [
        ("# heading\n[[skills.config]\n", 2),
        (
            "# heading\n[[skills.config]]\nname = 'demo'\nenabled = 'bad'\n",
            4,
        ),
        ("# heading\nmodel = 'not allowed'\n", 2),
    ] {
        fs::write(&appendix_path, contents)?;
        let error = initialize_user_config_appendix(home.path()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(is_user_config_appendix_error(&error));
        let diagnostic = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<ConfigLoadError>())
            .expect("immediate physical diagnostic");
        assert!(diagnostic.is_user_config_appendix());
        assert_eq!(diagnostic.config_error().path, appendix_path);
        assert_eq!(diagnostic.config_error().range.start.line, line);
    }
    fs::remove_file(&appendix_path)?;

    let base_path = home.path().join(CONFIG_TOML_FILE);
    fs::write(&base_path, "# heading\n[tui\n")?;
    let error = initialize_user_config_appendix(home.path()).unwrap_err();
    assert!(!is_user_config_appendix_error(&error));
    let diagnostic = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ConfigLoadError>())
        .expect("immediate base syntax diagnostic");
    assert_eq!(diagnostic.config_error().path, base_path);
    assert_eq!(diagnostic.config_error().range.start.line, 2);

    let base = "model = 123\n# ignored top-level line\n\n[[skills.config]]\nname = 'demo'\nenabled = 'bad'\n";
    fs::write(&base_path, base)?;
    let error = initialize_user_config_appendix(home.path()).unwrap_err();
    assert!(!is_user_config_appendix_error(&error));
    let diagnostic = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ConfigLoadError>())
        .expect("immediate base diagnostic");
    assert_eq!(diagnostic.config_error().path, base_path);
    assert_eq!(diagnostic.config_error().range.start.line, 6);
    assert_eq!(fs::read_to_string(&base_path)?, base);
    assert!(!appendix_path.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn initializer_preserves_plain_appendix_io_kind_and_main_error_classification() -> io::Result<()> {
    let home = tempdir()?;
    let appendix = user_config_appendix_path(home.path());
    std::os::unix::fs::symlink(home.path().join("missing"), &appendix)?;
    let error = initialize_user_config_appendix(home.path()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(is_user_config_appendix_error(&error));
    assert!(
        error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<ConfigLoadError>())
            .is_none()
    );
    fs::remove_file(&appendix)?;

    let base = home.path().join(CONFIG_TOML_FILE);
    std::os::unix::fs::symlink(home.path().join("missing"), &base)?;
    let error = initialize_user_config_appendix(home.path()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(!is_user_config_appendix_error(&error));
    Ok(())
}

#[cfg(unix)]
#[test]
fn dangling_links_and_unreadable_files_are_not_treated_as_absent() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::fs::symlink;

    for appendix_input in [true, false] {
        let home = tempdir()?;
        let path = if appendix_input {
            user_config_appendix_path(home.path())
        } else {
            home.path().join(CONFIG_TOML_FILE)
        };
        symlink(home.path().join("missing-target"), &path)?;
        assert!(initialize_user_config_appendix(home.path()).is_err());
        assert!(fs::symlink_metadata(&path)?.file_type().is_symlink());
        if !appendix_input {
            assert!(!user_config_appendix_path(home.path()).exists());
        }
    }

    for appendix_input in [true, false] {
        let home = tempdir()?;
        let path = if appendix_input {
            user_config_appendix_path(home.path())
        } else {
            home.path().join(CONFIG_TOML_FILE)
        };
        fs::write(&path, "")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
        // Privileged test runners can still read mode-000 files, so permissions cannot demonstrate an unreadable file in that environment.
        if let Err(err) = fs::read_to_string(&path) {
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(
                initialize_user_config_appendix(home.path())
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::PermissionDenied
            );
            assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0);
            if !appendix_input {
                assert!(!user_config_appendix_path(home.path()).exists());
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn existing_symlinked_configs_are_read_without_overwriting_the_links() -> io::Result<()> {
    use std::os::unix::fs::symlink;

    for appendix_input in [true, false] {
        let home = tempdir()?;
        let path = if appendix_input {
            user_config_appendix_path(home.path())
        } else {
            home.path().join(CONFIG_TOML_FILE)
        };
        let target = home.path().join("linked-config.toml");
        let contents = "[[skills.config]]\npath = './linked/SKILL.md'\nenabled = true\n";
        fs::write(&target, contents)?;
        symlink(&target, &path)?;

        let appendix = initialize_user_config_appendix(home.path())?;
        assert_eq!(appendix, parse_toml(contents));
        assert_eq!(fs::read_to_string(&target)?, contents);
        assert!(fs::symlink_metadata(path)?.file_type().is_symlink());
    }
    Ok(())
}

#[test]
fn concurrent_initializers_read_the_published_appendix() -> io::Result<()> {
    let home = tempdir()?;
    let base = "[[skills.config]]\nname = 'demo'\nenabled = true\n";
    fs::write(home.path().join(CONFIG_TOML_FILE), base)?;
    let barrier = Barrier::new(8);
    let results = thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    initialize_user_config_appendix(home.path())
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<io::Result<Vec<_>>>()
    })?;
    let winner = parse_toml(&fs::read_to_string(user_config_appendix_path(home.path()))?);
    for result in results {
        assert_eq!(result, winner);
    }
    assert_eq!(
        fs::read_to_string(home.path().join(CONFIG_TOML_FILE))?,
        base
    );
    Ok(())
}

#[test]
fn concurrent_distinct_candidates_return_the_actual_winner() -> io::Result<()> {
    let home = tempdir()?;
    let path = user_config_appendix_path(home.path());
    let barrier = Barrier::new(2);
    let candidates = [
        "[plugins.first]\nenabled = true\n",
        "[plugins.second]\nenabled = false\n",
    ];
    let results = thread::scope(|scope| {
        let threads: Vec<_> = candidates
            .iter()
            .map(|candidate| {
                let barrier = &barrier;
                let path = &path;
                let home = home.path();
                scope.spawn(move || {
                    barrier.wait();
                    publish_appendix(home, path, candidate)
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<io::Result<Vec<_>>>()
    })?;
    let winner = parse_toml(&fs::read_to_string(path)?);
    assert!(
        candidates
            .iter()
            .any(|candidate| parse_toml(candidate) == winner)
    );
    assert_eq!(results, vec![winner.clone(), winner]);
    Ok(())
}
