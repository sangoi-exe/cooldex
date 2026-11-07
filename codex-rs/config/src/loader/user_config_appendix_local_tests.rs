use super::is_user_config_appendix_error;
use super::read_existing_config;
use super::read_local_base_user_config;
use super::user_config_appendix_path;
use crate::CONFIG_TOML_FILE;
use crate::ConfigLoadError;
use pretty_assertions::assert_eq;
use std::fs;
use std::io;
use tempfile::tempdir;
use toml::Value as TomlValue;

#[test]
fn local_observation_distinguishes_absence_and_empty_appendix_and_keeps_raw_paths() -> io::Result<()>
{
    let temp = tempdir()?;
    let missing_home = temp.path().join("missing-home");
    assert_eq!(
        read_local_base_user_config(&missing_home)?,
        TomlValue::Table(toml::Table::new())
    );
    assert!(!missing_home.exists());

    let home = temp.path().join("home");
    fs::create_dir(&home)?;
    let main = home.join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(&home);
    let original = "model = 'base'\n[skills]\ninclude_instructions = false\n[[skills.config]]\npath = './old/SKILL.md'\nenabled = true\n[plugins._default]\nenabled = false\n[plugins.\"old@market\"]\nenabled = 'superseded-invalid'\n";
    fs::write(&main, original)?;
    assert_eq!(
        read_local_base_user_config(&home)?,
        toml::from_str::<TomlValue>(original).unwrap()
    );
    assert!(read_existing_config(&appendix)?.is_none());
    assert!(!appendix.exists());
    assert_eq!(fs::read_to_string(&main)?, original);

    fs::write(&appendix, "")?;
    let empty = read_local_base_user_config(&home)?;
    assert!(empty["skills"].get("config").is_none());
    assert!(empty["plugins"].get("old@market").is_none());
    assert_eq!(
        empty["skills"]["include_instructions"].as_bool(),
        Some(false)
    );
    assert_eq!(
        empty["plugins"]["_default"]["enabled"].as_bool(),
        Some(false)
    );

    let contents = "[[skills.config]]\npath = './new/SKILL.md'\nenabled = true\n[plugins.\"new@market\"]\nenabled = false\n";
    fs::write(&appendix, contents)?;
    let composed = read_local_base_user_config(&home)?;
    assert_eq!(
        composed["skills"]["config"][0]["path"].as_str(),
        Some("./new/SKILL.md")
    );
    assert_eq!(
        composed["plugins"]["new@market"]["enabled"].as_bool(),
        Some(false)
    );
    assert!(composed["plugins"].get("old@market").is_none());
    assert_eq!(fs::read_to_string(main)?, original);
    assert_eq!(fs::read_to_string(appendix)?, contents);
    Ok(())
}

#[test]
fn local_observation_retains_physical_appendix_diagnostics() -> io::Result<()> {
    let home = tempdir()?;
    let main = home.path().join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(home.path());
    fs::write(&main, "model = 'base'\n")?;
    let invalid = "# heading\n[[skills.config]]\nname = 'demo'\nenabled = 'invalid'\n";
    fs::write(&appendix, invalid)?;

    let error = read_local_base_user_config(home.path()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(is_user_config_appendix_error(&error));
    let diagnostic = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ConfigLoadError>())
        .expect("physical appendix diagnostic");
    assert_eq!(diagnostic.config_error().path, appendix);
    assert_eq!(diagnostic.config_error().range.start.line, 4);
    assert_eq!(read_existing_config(&appendix)?.as_deref(), Some(invalid));
    let invalid_syntax = "# heading\n[plugins\n";
    fs::write(&appendix, invalid_syntax)?;
    let error = read_local_base_user_config(home.path()).unwrap_err();
    assert!(is_user_config_appendix_error(&error));
    let diagnostic = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ConfigLoadError>())
        .expect("physical appendix syntax diagnostic");
    assert_eq!(diagnostic.config_error().path, appendix);
    assert_eq!(diagnostic.config_error().range.start.line, 2);
    assert_eq!(
        read_existing_config(&appendix)?.as_deref(),
        Some(invalid_syntax)
    );
    assert_eq!(fs::read_to_string(main)?, "model = 'base'\n");
    Ok(())
}

#[cfg(unix)]
#[test]
fn local_observation_treats_dangling_appendix_and_main_differently() -> io::Result<()> {
    use std::os::unix::fs::symlink;

    let home = tempdir()?;
    let main = home.path().join(CONFIG_TOML_FILE);
    let appendix = user_config_appendix_path(home.path());
    fs::write(&main, "model = 'base'\n")?;
    let missing = home.path().join("missing-target");
    symlink(&missing, &appendix)?;
    let error = read_local_base_user_config(home.path()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(is_user_config_appendix_error(&error));
    assert!(error.to_string().contains(&appendix.display().to_string()));
    assert_eq!(
        read_existing_config(&appendix).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert_eq!(fs::read_to_string(&main)?, "model = 'base'\n");
    assert!(!missing.exists());

    fs::remove_file(&appendix)?;
    fs::remove_file(&main)?;
    symlink(&missing, &main)?;
    assert_eq!(
        read_local_base_user_config(home.path())?,
        TomlValue::Table(toml::Table::new())
    );
    assert_eq!(
        read_existing_config(&main).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert!(fs::symlink_metadata(&main)?.file_type().is_symlink());
    assert!(!appendix.exists());
    assert!(!missing.exists());
    Ok(())
}
