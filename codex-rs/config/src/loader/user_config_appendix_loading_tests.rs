use super::local::load_local_config_layers_with_overrides;
use super::tests::TestFileSystem;
use super::*;
use crate::diagnostics::ConfigLoadError;
use codex_file_system::CopyOptions;
use codex_file_system::CreateDirectoryOptions;
use codex_file_system::ExecutorFileSystemFuture;
use codex_file_system::FileMetadata;
use codex_file_system::FileSystemReadStream;
use codex_file_system::FileSystemSandboxContext;
use codex_file_system::ReadDirectoryEntry;
use codex_file_system::ReadFileOptions;
use codex_file_system::RemoveOptions;
use codex_file_system::WalkOptions;
use codex_file_system::WalkOutcome;
use codex_file_system::WriteFileOptions;
use pretty_assertions::assert_eq;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    cwd: AbsolutePathBuf,
    overrides: LoaderOverrides,
}

impl Fixture {
    fn new() -> io::Result<Self> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("home");
        let cwd = AbsolutePathBuf::from_absolute_path(temp.path().join("project"))?;
        fs::create_dir_all(&home)?;
        fs::create_dir_all(cwd.as_path())?;
        let mut overrides = LoaderOverrides::without_managed_config_for_tests();
        overrides.managed_config_path = Some(temp.path().join("managed.toml"));
        overrides.system_config_path = Some(temp.path().join("system.toml"));
        overrides.system_requirements_path = Some(temp.path().join("requirements.toml"));
        Ok(Self {
            _temp: temp,
            home,
            cwd,
            overrides,
        })
    }

    fn base_path(&self) -> PathBuf {
        self.home.join(CONFIG_TOML_FILE)
    }

    fn appendix_path(&self) -> PathBuf {
        user_config_appendix_path(&self.home)
    }

    fn base(&self, contents: &str) -> io::Result<()> {
        fs::write(self.base_path(), contents)
    }

    fn appendix(&self, contents: &str) -> io::Result<()> {
        fs::write(self.appendix_path(), contents)
    }

    async fn normal(&self, strict: bool) -> io::Result<ConfigLayerStack> {
        self.normal_with(&TestFileSystem, strict, &[]).await
    }

    async fn normal_with(
        &self,
        fs: &dyn ExecutorFileSystem,
        strict: bool,
        cli: &[(String, TomlValue)],
    ) -> io::Result<ConfigLayerStack> {
        load_config_layers_state(
            fs,
            &self.home,
            /*cwd*/ None,
            cli,
            ConfigLoadOptions {
                loader_overrides: self.overrides.clone(),
                strict_config: strict,
                ..Default::default()
            },
            &crate::NoopThreadConfigLoader,
        )
        .await
    }

    async fn local(&self) -> io::Result<LocalConfigLayers> {
        self.local_with(&TestFileSystem).await
    }

    async fn local_with(&self, fs: &dyn ExecutorFileSystem) -> io::Result<LocalConfigLayers> {
        load_local_config_layers_with_overrides(fs, &self.home, &self.cwd, &self.overrides).await
    }
}

fn user_layer(stack: &ConfigLayerStack) -> &ConfigLayerEntry {
    stack
        .all_layers_low_to_high()
        .find(|layer| matches!(&layer.name, ConfigLayerSource::User { profile: None, .. }))
        .expect("base User layer")
}

fn local_user_layer(layers: &LocalConfigLayers) -> &LocalTomlLayer<ConfigLayerSource> {
    layers
        .config
        .layers
        .iter()
        .find(|layer| matches!(&layer.source, ConfigLayerSource::User { profile: None, .. }))
        .expect("base local User layer")
}

fn diagnostic(err: &io::Error) -> &ConfigError {
    err.get_ref()
        .and_then(|inner| inner.downcast_ref::<ConfigLoadError>())
        .expect("physical config diagnostic")
        .config_error()
}

const BASE: &str = r#"
model = "base-model"
[skills]
include_instructions = false
max_context_tokens = 123
[[skills.config]]
name = "old"
enabled = true
[plugins._default]
enabled = true
[plugins."old@market"]
enabled = true
[plugins."new@market"]
enabled = true
remote_plugin_id = "obsolete"
"#;

#[tokio::test]
async fn missing_appendix_keeps_base_and_observation_creates_no_files() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.base(BASE)?;
    let before = fs::read(fixture.base_path())?;
    let fs = AppendixTestFileSystem {
        inner: TestFileSystem,
        appendix: AbsolutePathBuf::from_absolute_path(fixture.appendix_path())?,
        read_error: None,
    };
    let normal = fixture.normal_with(&fs, true, &[]).await?;
    let local = fixture.local_with(&fs).await?;
    assert_eq!(user_layer(&normal).config, local_user_layer(&local).toml);
    assert_eq!(
        user_layer(&normal).config["skills"]["config"][0]["name"].as_str(),
        Some("old")
    );
    assert_eq!(
        user_layer(&normal).config["plugins"]["old@market"]["enabled"].as_bool(),
        Some(true)
    );
    assert!(!fixture.appendix_path().exists());
    assert_eq!(fs::read(fixture.base_path())?, before);

    fs::remove_file(fixture.base_path())?;
    let empty_normal = fixture.normal_with(&fs, true, &[]).await?;
    let empty_local = fixture.local_with(&fs).await?;
    assert_eq!(
        user_layer(&empty_normal).config,
        TomlValue::Table(toml::Table::new())
    );
    assert_eq!(
        local_user_layer(&empty_local).toml,
        TomlValue::Table(toml::Table::new())
    );
    assert!(!fixture.base_path().exists());
    assert!(!fixture.appendix_path().exists());

    let missing_home = fixture._temp.path().join("missing-home");
    let missing_main = AbsolutePathBuf::from_absolute_path(missing_home.join(CONFIG_TOML_FILE))?;
    let missing = load_base_user_config_raw(&fs, &missing_main, false, true).await?;
    assert_eq!(missing.toml, TomlValue::Table(toml::Table::new()));
    assert!(!missing_home.exists());
    Ok(())
}

#[tokio::test]
async fn present_empty_appendix_clears_collections_but_retains_globals() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.base(BASE)?;
    fixture.appendix("")?;
    let before_base = fs::read(fixture.base_path())?;
    let before_appendix = fs::read(fixture.appendix_path())?;
    let normal = fixture.normal(true).await?;
    let local = fixture.local().await?;
    let base = &user_layer(&normal).config;
    assert_eq!(*base, local_user_layer(&local).toml);
    assert_eq!(base["model"].as_str(), Some("base-model"));
    assert_eq!(
        base["skills"]["include_instructions"].as_bool(),
        Some(false)
    );
    assert_eq!(base["skills"]["max_context_tokens"].as_integer(), Some(123));
    assert!(base["skills"].get("config").is_none());
    assert_eq!(base["plugins"]["_default"]["enabled"].as_bool(), Some(true));
    assert!(base["plugins"].get("old@market").is_none());
    assert!(base["plugins"].get("new@market").is_none());
    assert_eq!(fs::read(fixture.base_path())?, before_base);
    assert_eq!(fs::read(fixture.appendix_path())?, before_appendix);
    Ok(())
}

#[tokio::test]
async fn composed_user_layer_preserves_paths_and_profile_and_session_precedence() -> io::Result<()>
{
    let mut fixture = Fixture::new()?;
    fixture.base(BASE)?;
    fixture.appendix(
        r#"[[skills.config]]
path = "./skills/new/SKILL.md"
enabled = true
[[skills.config]]
name = "new"
enabled = false
[plugins."new@market"]
enabled = false
"#,
    )?;
    let profile = fixture.home.join("work.config.toml");
    fs::write(
        &profile,
        r#"model = "profile-model"
[[skills.config]]
name = "new"
enabled = true
[plugins."new@market"]
enabled = true
[plugins."profile@market"]
enabled = true
"#,
    )?;
    fixture.overrides.user_config_profile = Some("work".parse().expect("profile name"));
    fixture.overrides.user_config_path = Some(AbsolutePathBuf::from_absolute_path(&profile)?);
    let cli = [(
        "model".to_string(),
        TomlValue::String("session-model".into()),
    )];
    let stack = fixture.normal_with(&TestFileSystem, true, &cli).await?;
    let base = user_layer(&stack);
    let local = fixture.local().await?;
    let raw = &local_user_layer(&local).toml;
    assert_eq!(
        base.name,
        ConfigLayerSource::User {
            file: AbsolutePathBuf::from_absolute_path(fixture.base_path())?,
            profile: None,
        }
    );
    assert_eq!(
        stack.get_user_config_file().map(AbsolutePathBuf::as_path),
        Some(profile.as_path())
    );
    assert_eq!(
        base.config["skills"]["config"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(
        raw["skills"]["config"][0]["path"].as_str(),
        Some("./skills/new/SKILL.md")
    );
    let resolved = fixture.home.join("skills/new/SKILL.md");
    assert_eq!(
        base.config["skills"]["config"][0]["path"].as_str(),
        resolved.to_str()
    );
    assert_eq!(raw["skills"]["config"][1]["name"].as_str(), Some("new"));
    assert!(base.config["plugins"].get("old@market").is_none());
    assert!(
        base.config["plugins"]["new@market"]
            .get("remote_plugin_id")
            .is_none()
    );
    assert_eq!(
        base.config["plugins"]["new@market"]["enabled"].as_bool(),
        Some(false)
    );
    assert_eq!(
        stack.effective_config()["plugins"]["new@market"]["enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(
        stack.effective_config()["plugins"]["profile@market"]["enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(
        stack.effective_config()["model"].as_str(),
        Some("session-model")
    );
    assert_eq!(raw["model"].as_str(), Some("base-model"));
    let rules = crate::skills_config::skill_config_rules_from_stack(
        &stack,
        crate::skills_config::SkillConfigPathIdentity::Configured,
    );
    assert!(rules.is_skill_enabled("new", std::iter::empty()));
    assert!(!rules.is_skill_enabled("old", std::iter::empty()));
    let session_skills: TomlValue =
        toml::from_str("[[skills.config]]\nname = 'new'\nenabled = false\n")
            .expect("session skills");
    let session = [(
        "skills.config".to_string(),
        session_skills["skills"]["config"].clone(),
    )];
    let overridden = fixture.normal_with(&TestFileSystem, true, &session).await?;
    let rules = crate::skills_config::skill_config_rules_from_stack(
        &overridden,
        crate::skills_config::SkillConfigPathIdentity::Configured,
    );
    assert!(!rules.is_skill_enabled("new", std::iter::empty()));
    Ok(())
}

#[tokio::test]
async fn trusted_project_layer_remains_above_the_composed_user_layer() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.base("project_root_markers = ['.project-root']\n[projects]\ntrust_level = 'trusted'\n[plugins.shared]\nenabled = false\n")?;
    fixture.appendix("[plugins.shared]\nenabled = true\n")?;
    fs::write(fixture.cwd.join(".project-root").as_path(), "")?;
    let project_config = fixture.cwd.join(".codex");
    fs::create_dir_all(project_config.as_path())?;
    fs::write(
        project_config.join(CONFIG_TOML_FILE).as_path(),
        "[plugins.shared]\nenabled = false\n",
    )?;
    let stack = load_config_layers_state(
        &TestFileSystem,
        &fixture.home,
        Some(fixture.cwd.clone()),
        &[],
        fixture.overrides.clone(),
        &crate::NoopThreadConfigLoader,
    )
    .await?;
    assert_eq!(
        user_layer(&stack).config["plugins"]["shared"]["enabled"].as_bool(),
        Some(true)
    );
    assert!(
        stack
            .layers_low_to_high()
            .any(|layer| matches!(layer.name, ConfigLayerSource::Project { .. }))
    );
    assert_eq!(
        stack.effective_config()["plugins"]["shared"]["enabled"].as_bool(),
        Some(false)
    );
    let local = fixture.local().await?;
    assert_eq!(
        local_user_layer(&local).toml["plugins"]["shared"]["enabled"].as_bool(),
        Some(true)
    );
    assert!(
        local
            .config
            .layers
            .iter()
            .any(|layer| matches!(layer.source, ConfigLayerSource::Project { .. }))
    );
    Ok(())
}

#[tokio::test]
async fn appendix_works_without_base_and_changes_logical_layer_version() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.appendix("[plugins.example]\nenabled = true\n")?;
    let first = fixture.normal(true).await?;
    let first_version = user_layer(&first).version.clone();
    assert_eq!(
        user_layer(&first).config["plugins"]["example"]["enabled"].as_bool(),
        Some(true)
    );
    assert!(!fixture.base_path().exists());
    fixture.appendix("[plugins.example]\nenabled = false\n")?;
    let second = fixture.normal(true).await?;
    assert_ne!(first_version, user_layer(&second).version);
    assert_eq!(user_layer(&first).name, user_layer(&second).name);
    assert_eq!(
        user_layer(&second).config["plugins"]["example"]["enabled"].as_bool(),
        Some(false)
    );
    assert_eq!(
        local_user_layer(&fixture.local().await?).toml["plugins"]["example"]["enabled"].as_bool(),
        Some(false)
    );
    assert!(!fixture.base_path().exists());
    Ok(())
}

#[tokio::test]
async fn normal_ignore_user_config_skips_both_files_without_reading_them() -> io::Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.base("invalid = [\n")?;
    fixture.appendix("invalid = [\n")?;
    fixture.overrides.ignore_user_config = true;
    let stack = fixture.normal(true).await?;
    assert_eq!(
        user_layer(&stack).config,
        TomlValue::Table(toml::Table::new())
    );
    assert_eq!(fs::read_to_string(fixture.base_path())?, "invalid = [\n");
    assert_eq!(
        fs::read_to_string(fixture.appendix_path())?,
        "invalid = [\n"
    );
    Ok(())
}

#[tokio::test]
async fn executor_local_retains_its_existing_user_override_policy() -> io::Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.base(BASE)?;
    fixture.appendix("[plugins.new]\nenabled = true\n")?;
    fixture.overrides.ignore_user_config = true;
    let normal = fixture.normal(false).await?;
    let local = fixture.local().await?;
    assert_eq!(
        user_layer(&normal).config,
        TomlValue::Table(toml::Table::new())
    );
    assert_eq!(
        local_user_layer(&local).toml["model"].as_str(),
        Some("base-model")
    );
    assert!(
        local_user_layer(&local).toml["plugins"]
            .get("old@market")
            .is_none()
    );
    assert_eq!(
        local_user_layer(&local).toml["plugins"]["new"]["enabled"].as_bool(),
        Some(true)
    );
    Ok(())
}

#[tokio::test]
async fn strict_checks_ignore_old_collections_but_report_active_file_and_line() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.base("[[skills.config]]\nname = 'old'\nenabled = 'invalid'\n[plugins.old]\nenabled = 'invalid'\n")?;
    let err = fixture
        .normal(true)
        .await
        .expect_err("old base remains active without appendix");
    assert_eq!(diagnostic(&err).path, fixture.base_path());
    fixture.appendix("[plugins.new]\nenabled = true\n")?;
    let stack = fixture.normal(true).await?;
    assert!(user_layer(&stack).config["skills"].get("config").is_none());
    assert!(user_layer(&stack).config["plugins"].get("old").is_none());
    assert_eq!(
        user_layer(&stack).config["plugins"]["new"]["enabled"].as_bool(),
        Some(true)
    );
    fixture.local().await?;

    fixture.base(
        "# heading\n\nbogus = true\n[[skills.config]]\nname = 'old'\nenabled = 'invalid'\n",
    )?;
    let err = fixture
        .normal(true)
        .await
        .expect_err("remaining unknown base field");
    assert_eq!(diagnostic(&err).path, fixture.base_path());
    assert_eq!(diagnostic(&err).range.start.line, 3);
    assert!(diagnostic(&err).message.contains("bogus"));
    assert!(!is_user_config_appendix_error(&err));
    Ok(())
}

#[tokio::test]
async fn late_diagnostic_ignores_superseded_invalid_base_entries() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.base(
        "# heading\nskills.config = [{ name = 'old', enabled = 'invalid' }]\nproject_root_markers = false\n",
    )?;
    fixture.appendix("[[skills.config]]\nname = 'new'\nenabled = true\n")?;

    let err = load_config_layers_state(
        &TestFileSystem,
        &fixture.home,
        Some(fixture.cwd.clone()),
        &[],
        ConfigLoadOptions {
            loader_overrides: fixture.overrides.clone(),
            strict_config: false,
            ..Default::default()
        },
        &crate::NoopThreadConfigLoader,
    )
    .await
    .expect_err("invalid active project markers must fail");

    let error = diagnostic(&err);
    assert_eq!(error.path, fixture.base_path());
    assert_eq!(error.range.start.line, 3);
    assert_eq!(error.range.start.column, 24);
    assert_eq!(error.range.end.line, 3);
    assert_eq!(error.range.end.column, 28);
    assert!(error.message.contains("boolean"));
    Ok(())
}

#[tokio::test]
async fn invalid_appendix_is_rejected_at_its_real_source_by_both_loaders() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.base(BASE)?;
    fixture.appendix("# heading\n[[skills.config]]\nname = 'new'\nenabled = 'invalid'\n")?;
    for strict in [false, true] {
        let err = fixture
            .normal(strict)
            .await
            .expect_err("invalid appendix must fail");
        assert_eq!(diagnostic(&err).path, fixture.appendix_path());
        assert_eq!(diagnostic(&err).range.start.line, 4);
        assert!(is_user_config_appendix_error(&err));
    }
    let err = fixture
        .local()
        .await
        .expect_err("invalid local appendix must fail");
    assert_eq!(diagnostic(&err).path, fixture.appendix_path());
    assert_eq!(diagnostic(&err).range.start.line, 4);
    assert!(is_user_config_appendix_error(&err));

    fixture
        .appendix("# heading\n[[skills.config]]\nname = 'new'\nenabled = true\nbogus = true\n")?;
    let err = fixture
        .normal(true)
        .await
        .expect_err("unknown appendix field in strict mode");
    assert_eq!(diagnostic(&err).path, fixture.appendix_path());
    assert_eq!(diagnostic(&err).range.start.line, 5);
    assert!(diagnostic(&err).message.contains("bogus"));
    assert!(is_user_config_appendix_error(&err));

    fixture.appendix("model = 'not allowed'\n")?;
    for err in [
        fixture
            .normal(false)
            .await
            .expect_err("out-of-scope appendix"),
        fixture
            .local()
            .await
            .expect_err("out-of-scope local appendix"),
    ] {
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(is_user_config_appendix_error(&err));
        assert_eq!(diagnostic(&err).range.start.line, 1);
        assert!(
            err.to_string()
                .contains(&fixture.appendix_path().display().to_string())
        );
    }
    fixture.appendix("[[skills.config]\n")?;
    for err in [
        fixture.normal(false).await.expect_err("malformed appendix"),
        fixture.local().await.expect_err("malformed local appendix"),
    ] {
        assert_eq!(diagnostic(&err).path, fixture.appendix_path());
        assert_eq!(diagnostic(&err).range.start.line, 1);
        assert!(is_user_config_appendix_error(&err));
    }
    Ok(())
}

#[tokio::test]
async fn authoritative_nonfile_and_unreadable_appendix_do_not_fall_back() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.base(BASE)?;
    fs::create_dir(fixture.appendix_path())?;
    for err in [
        fixture.normal(false).await.expect_err("directory appendix"),
        fixture.local().await.expect_err("directory local appendix"),
    ] {
        assert!(
            err.to_string()
                .contains(&fixture.appendix_path().display().to_string())
        );
    }
    fs::remove_dir(fixture.appendix_path())?;
    fixture.appendix("[plugins.new]\nenabled = true\n")?;
    for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::NotFound] {
        let fs = AppendixTestFileSystem {
            inner: TestFileSystem,
            appendix: AbsolutePathBuf::from_absolute_path(fixture.appendix_path())?,
            read_error: Some(kind),
        };
        for err in [
            fixture
                .normal_with(&fs, false, &[])
                .await
                .expect_err("appendix read failure"),
            fixture
                .local_with(&fs)
                .await
                .expect_err("local appendix read failure"),
        ] {
            assert_eq!(err.kind(), kind);
            assert!(is_user_config_appendix_error(&err));
            assert!(
                err.to_string()
                    .contains(&fixture.appendix_path().display().to_string())
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn dangling_appendix_is_not_treated_as_missing() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.base(BASE)?;
    std::os::unix::fs::symlink(
        fixture._temp.path().join("missing"),
        fixture.appendix_path(),
    )?;
    let fs = AppendixTestFileSystem {
        inner: TestFileSystem,
        appendix: AbsolutePathBuf::from_absolute_path(fixture.appendix_path())?,
        read_error: None,
    };
    for err in [
        fixture
            .normal_with(&fs, false, &[])
            .await
            .expect_err("dangling appendix"),
        fixture
            .local_with(&fs)
            .await
            .expect_err("dangling local appendix"),
    ] {
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(is_user_config_appendix_error(&err));
        assert!(
            err.to_string()
                .contains(&fixture.appendix_path().display().to_string())
        );
    }
    assert!(
        fs::symlink_metadata(fixture.appendix_path())?
            .file_type()
            .is_symlink()
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn valid_symlink_appendix_is_followed() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.base(BASE)?;
    let target = fixture._temp.path().join("appendix-target.toml");
    fs::write(&target, "[plugins.linked]\nenabled = true\n")?;
    std::os::unix::fs::symlink(target, fixture.appendix_path())?;
    let fs = AppendixTestFileSystem {
        inner: TestFileSystem,
        appendix: AbsolutePathBuf::from_absolute_path(fixture.appendix_path())?,
        read_error: None,
    };
    let normal = fixture.normal_with(&fs, false, &[]).await?;
    let local = fixture.local_with(&fs).await?;
    assert_eq!(
        user_layer(&normal).config["plugins"]["linked"]["enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(
        local_user_layer(&local).toml["plugins"]["linked"]["enabled"].as_bool(),
        Some(true)
    );
    Ok(())
}

struct AppendixTestFileSystem {
    inner: TestFileSystem,
    appendix: AbsolutePathBuf,
    read_error: Option<io::ErrorKind>,
}

impl ExecutorFileSystem for AppendixTestFileSystem {
    fn canonicalize<'a>(
        &'a self,
        path: &'a PathUri,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, PathUri> {
        self.inner.canonicalize(path, sandbox)
    }

    fn read_file<'a>(
        &'a self,
        path: &'a PathUri,
        options: ReadFileOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, Vec<u8>> {
        if let Some(kind) = self.read_error
            && path == &PathUri::from_abs_path(&self.appendix)
        {
            Box::pin(async move { Err(io::Error::new(kind, "synthetic read failure")) })
        } else {
            self.inner.read_file(path, options, sandbox)
        }
    }

    fn read_file_stream<'a>(
        &'a self,
        path: &'a PathUri,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, FileSystemReadStream> {
        self.inner.read_file_stream(path, sandbox)
    }

    fn write_file<'a>(
        &'a self,
        path: &'a PathUri,
        contents: Vec<u8>,
        options: WriteFileOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, ()> {
        self.inner.write_file(path, contents, options, sandbox)
    }

    fn create_directory<'a>(
        &'a self,
        path: &'a PathUri,
        options: CreateDirectoryOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, ()> {
        self.inner.create_directory(path, options, sandbox)
    }

    fn get_metadata<'a>(
        &'a self,
        path: &'a PathUri,
        options: GetMetadataOptions,
        _sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, FileMetadata> {
        Box::pin(async move {
            let path = path.to_abs_path()?;
            let (metadata, is_symlink) = if options.follow_symlinks {
                let entry = tokio::fs::symlink_metadata(path.as_path()).await?;
                let is_symlink = entry.is_symlink();
                let metadata = if is_symlink {
                    tokio::fs::metadata(path.as_path()).await?
                } else {
                    entry
                };
                (metadata, is_symlink)
            } else {
                let mut ancestors: Vec<_> = path.as_path().ancestors().collect();
                ancestors.reverse();
                let mut metadata = None;
                for ancestor in ancestors {
                    let entry = tokio::fs::symlink_metadata(ancestor).await?;
                    if entry.is_symlink() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "path contains a symbolic link",
                        ));
                    }
                    metadata = Some(entry);
                }
                (metadata.expect("absolute path has a root"), false)
            };
            Ok(FileMetadata {
                is_directory: metadata.is_dir(),
                is_file: metadata.is_file(),
                is_symlink,
                size: metadata.len(),
                created_at_ms: 0,
                modified_at_ms: 0,
            })
        })
    }

    fn read_directory<'a>(
        &'a self,
        path: &'a PathUri,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, Vec<ReadDirectoryEntry>> {
        self.inner.read_directory(path, sandbox)
    }

    fn walk<'a>(
        &'a self,
        path: &'a PathUri,
        options: WalkOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, WalkOutcome> {
        self.inner.walk(path, options, sandbox)
    }

    fn remove<'a>(
        &'a self,
        path: &'a PathUri,
        options: RemoveOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, ()> {
        self.inner.remove(path, options, sandbox)
    }

    fn copy<'a>(
        &'a self,
        source: &'a PathUri,
        destination: &'a PathUri,
        options: CopyOptions,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, ()> {
        self.inner.copy(source, destination, options, sandbox)
    }
}
