use super::*;
use crate::AbsolutePathBuf;
use crate::ConfigLayerEntry;
use crate::config_toml::ConfigToml;
use std::fs;

fn document(number: &str, chromium_path: &Path, include: Option<bool>) -> TomlValue {
    let mut whatsapp = toml::Table::new();
    whatsapp.insert("target_number".into(), number.into());
    whatsapp.insert(
        "chromium_path".into(),
        chromium_path.to_str().expect("UTF-8 test path").into(),
    );
    if let Some(include) = include {
        whatsapp.insert("include_subagent_messages".into(), include.into());
    }
    TomlValue::Table(toml::Table::from_iter([(
        "whatsapp".into(),
        TomlValue::Table(whatsapp),
    )]))
}

fn stack(
    home: &Path,
    base: TomlValue,
    profile: TomlValue,
    project: TomlValue,
    flags: TomlValue,
) -> io::Result<ConfigLayerStack> {
    ConfigLayerStack::new(
        vec![
            ConfigLayerEntry::new(
                ConfigLayerSource::User {
                    file: AbsolutePathBuf::from_absolute_path(home.join("config.toml"))?,
                    profile: None,
                },
                base,
            ),
            ConfigLayerEntry::new(
                ConfigLayerSource::User {
                    file: AbsolutePathBuf::from_absolute_path(home.join("profile.toml"))?,
                    profile: Some("other".into()),
                },
                profile,
            ),
            ConfigLayerEntry::new(
                ConfigLayerSource::Project {
                    dot_codex_folder: AbsolutePathBuf::from_absolute_path(home.join("project"))?,
                },
                project,
            ),
            ConfigLayerEntry::new(ConfigLayerSource::SessionFlags, flags),
        ],
        Default::default(),
        Default::default(),
    )
}

fn empty() -> TomlValue {
    TomlValue::Table(toml::Table::new())
}

#[test]
fn only_the_base_user_layer_can_opt_in_or_change_settings() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let chromium = home.path().join("chromium-not-installed");
    let mut higher = document("+442071838750", &chromium, Some(true));
    higher["whatsapp"]
        .as_table_mut()
        .unwrap()
        .insert("enabled".into(), false.into());
    for (profile, project, flags) in [
        (higher.clone(), empty(), empty()),
        (empty(), higher.clone(), empty()),
        (empty(), empty(), higher.clone()),
    ] {
        let stack = stack(home.path(), empty(), profile, project, flags)?;
        assert!(WhatsAppConfig::from_layers(&stack, home.path())?.is_none());
    }

    let base = document("+15551234567", &chromium, None);
    let stack = stack(home.path(), base, higher.clone(), higher.clone(), higher)?;
    assert_eq!(
        stack.effective_config()["whatsapp"]["target_number"].as_str(),
        Some("+442071838750")
    );
    assert_eq!(
        stack.effective_config()["whatsapp"]["enabled"].as_bool(),
        Some(false)
    );
    assert_eq!(
        WhatsAppConfig::from_layers(&stack, home.path())?,
        Some(WhatsAppConfig {
            target_number: "15551234567".into(),
            chromium_path: chromium,
            enabled: true,
            include_subagent_messages: false,
        })
    );
    Ok(())
}

#[test]
fn base_user_file_loading_and_visibility_default() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let chromium = home.path().join("not-yet-installed-chromium");
    assert!(!chromium.exists());
    assert!(WhatsAppConfig::load_base(home.path())?.is_none());

    let user = document("15551234567", &chromium, None);
    fs::write(home.path().join("config.toml"), toml::to_string(&user)?)?;
    let expected = WhatsAppConfig {
        target_number: "15551234567".into(),
        chromium_path: chromium.clone(),
        enabled: true,
        include_subagent_messages: false,
    };
    assert_eq!(WhatsAppConfig::load_base(home.path())?, Some(expected));

    let mut user = document("+15551234567", &chromium, Some(true));
    user["whatsapp"]
        .as_table_mut()
        .unwrap()
        .insert("enabled".into(), false.into());
    fs::write(home.path().join("config.toml"), toml::to_string(&user)?)?;
    let loaded = WhatsAppConfig::load_base(home.path())?.expect("configured channel");
    assert_eq!(loaded.target_number, "15551234567");
    assert!(!loaded.enabled);
    assert!(loaded.include_subagent_messages);

    user["whatsapp"]["enabled"] = true.into();
    fs::write(home.path().join("config.toml"), toml::to_string(&user)?)?;
    assert!(WhatsAppConfig::load_base(home.path())?.unwrap().enabled);

    fs::write(home.path().join("config.toml"), "[whatsapp]\n")?;
    assert_eq!(
        WhatsAppConfig::load_base(home.path()).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    Ok(())
}

#[test]
fn alternate_unprofiled_user_file_is_not_the_base() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let chromium = home.path().join("chromium");
    let base_file = AbsolutePathBuf::from_absolute_path(home.path().join("config.toml"))?;
    let alternate_file = AbsolutePathBuf::from_absolute_path(home.path().join("alternate.toml"))?;
    let base = ConfigLayerEntry::new(
        ConfigLayerSource::User {
            file: base_file,
            profile: None,
        },
        document("15551234567", &chromium, None),
    );
    let alternate = ConfigLayerEntry::new(
        ConfigLayerSource::User {
            file: alternate_file,
            profile: None,
        },
        document("442071838750", &chromium, Some(true)),
    );
    let no_base = ConfigLayerStack::new(
        vec![alternate.clone()],
        Default::default(),
        Default::default(),
    )?;
    assert!(WhatsAppConfig::from_layers(&no_base, home.path())?.is_none());
    let both = ConfigLayerStack::new(
        vec![base, alternate],
        Default::default(),
        Default::default(),
    )?;
    let selected = WhatsAppConfig::from_layers(&both, home.path())?.expect("base channel");
    assert_eq!(selected.target_number, "15551234567");
    assert!(selected.enabled);
    assert!(!selected.include_subagent_messages);
    Ok(())
}

#[test]
fn schema_marks_base_setup_fields_required() {
    let schema = schemars::schema_for!(WhatsAppToml);
    let required = &schema.schema.object.expect("object schema").required;
    assert!(required.contains("target_number"));
    assert!(required.contains("chromium_path"));
    assert!(!required.contains("enabled"));
    assert!(!required.contains("include_subagent_messages"));
    assert!(WhatsAppToml::default().enabled);
}

#[test]
fn invalid_base_opt_ins_are_errors_not_disabled_or_redirected() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let chromium = home.path().join("chromium");
    let higher = document("+442071838750", &chromium, Some(true));
    for invalid in [
        "",
        "+",
        "++15551234567",
        "05551234567",
        "+1 5551234567",
        "15551234567-42",
        "15551234567@g.us",
        "١٥٥٥١٢٣٤٥٦٧",
        "1234567890123456",
    ] {
        let base = document(invalid, &chromium, None);
        let stack = stack(home.path(), base, higher.clone(), empty(), empty())?;
        assert_eq!(
            WhatsAppConfig::from_layers(&stack, home.path())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData,
            "invalid number {invalid:?}"
        );
    }

    for base in [
        toml::from_str("[whatsapp]\n")?,
        toml::from_str("[whatsapp]\ntarget_number = '+15551234567'\n")?,
        toml::from_str("[whatsapp]\nchromium_path = 'relative/chromium'\n")?,
        toml::from_str(
            "[whatsapp]\ntarget_number = '+15551234567'\nchromium_path = 'relative/chromium'\n",
        )?,
        toml::from_str(
            "[whatsapp]\ntarget_number = '+15551234567'\nchromium_path = '/usr/bin/chromium'\nenabled = 'false'\n",
        )?,
        toml::from_str("whatsapp = 'not-a-table'")?,
    ] {
        let stack = stack(home.path(), base, higher.clone(), empty(), empty())?;
        assert_eq!(
            WhatsAppConfig::from_layers(&stack, home.path())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
    Ok(())
}

#[test]
fn typed_config_preserves_relative_path_for_base_validation() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let value: TomlValue = toml::from_str(
        "[whatsapp]\ntarget_number = '+15551234567'\nchromium_path = 'relative/chromium'\n",
    )?;
    let typed: ConfigToml = value.clone().try_into()?;
    assert_eq!(
        typed.whatsapp.unwrap().chromium_path.as_deref(),
        Some(Path::new("relative/chromium"))
    );
    let resolved = crate::loader::resolve_relative_paths_in_config_toml(value, home.path())?;
    let stack = stack(home.path(), resolved, empty(), empty(), empty())?;
    assert_eq!(
        WhatsAppConfig::from_layers(&stack, home.path())
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    Ok(())
}
