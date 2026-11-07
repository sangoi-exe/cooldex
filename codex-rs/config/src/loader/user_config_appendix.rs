use super::LoadedTomlFile;
use super::MissingConfigFileBehavior;
use super::config_file_error;
use super::load_config_toml_for_required_layer_raw;
use super::parse_config_toml_source;
use super::validate_config_toml_strictly;
use crate::CONFIG_TOML_FILE;
use crate::config_toml::ConfigToml;
use crate::diagnostics::ConfigError;
use crate::diagnostics::config_error_from_extracted_typed_toml;
use crate::diagnostics::config_error_from_toml;
use crate::diagnostics::config_error_from_typed_toml;
use crate::diagnostics::default_range;
use crate::diagnostics::io_error_from_config_error;
use crate::diagnostics::mark_user_config_appendix_error;
use crate::diagnostics::span_for_toml_key_path;
use crate::diagnostics::text_range_from_span;
use codex_file_system::ExecutorFileSystem;
use codex_file_system::GetMetadataOptions;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_absolute_path::AbsolutePathBufGuard;
use codex_utils_path::resolve_symlink_write_paths;
use codex_utils_path_uri::PathUri;
use std::fmt;
use std::fs;
use std::io;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use tempfile::NamedTempFile;
use toml::Value as TomlValue;
use toml_edit::DocumentMut;

#[cfg(test)]
#[path = "user_config_appendix_tests.rs"]
mod tests;

const USER_CONFIG_APPENDIX_FILE: &str = "config-extensions.toml";

/// Physical ownership of an already-parsed base user configuration path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserConfigPathOwner {
    /// A global setting in the main user configuration.
    Main,
    /// A skill rule or individual plugin setting in the appendix.
    Appendix,
    /// The path addresses a namespace containing both main and appendix settings.
    Mixed,
}

/// Classifies key segments without interpreting dots inside individual keys. An empty path addresses the whole user configuration.
pub fn user_config_path_owner<S: AsRef<str>>(segments: &[S]) -> UserConfigPathOwner {
    use UserConfigPathOwner::Appendix;
    use UserConfigPathOwner::Main;
    use UserConfigPathOwner::Mixed;

    let first = segments.first().map(AsRef::as_ref);
    let second = segments.get(1).map(AsRef::as_ref);
    match (first, second) {
        (None, _) | (Some("skills"), None) | (Some("plugins"), None) => Mixed,
        (Some("skills"), Some("config")) => Appendix,
        (Some("plugins"), Some("_default")) => Main,
        (Some("plugins"), Some(_)) => Appendix,
        _ => Main,
    }
}

/// Returns the fixed appendix path for a caller-supplied Codex home.
pub fn user_config_appendix_path(codex_home: &Path) -> PathBuf {
    codex_home.join(USER_CONFIG_APPENDIX_FILE)
}

/// Rejects base files whose native write paths resolve to the same physical pathname.
pub fn ensure_user_config_write_targets_distinct(codex_home: &Path) -> io::Result<()> {
    fn resolved_target(path: &Path) -> io::Result<PathBuf> {
        let path = resolve_symlink_write_paths(path)?.write_path;
        // Keep the final name distinct for hard links. A missing or inaccessible parent is left to the native writer and initializer to report.
        if let Some(parent) = path
            .parent()
            .and_then(|parent| fs::canonicalize(parent).ok())
            && let Some(name) = path.file_name()
        {
            return Ok(parent.join(name));
        }
        Ok(path)
    }

    let main = resolved_target(&codex_home.join(CONFIG_TOML_FILE))?;
    let appendix = resolved_target(&user_config_appendix_path(codex_home))?;
    if main == appendix {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "base user config and appendix resolve to the same write target",
        ));
    }
    Ok(())
}

pub(super) async fn load_base_user_config_raw(
    fs: &dyn ExecutorFileSystem,
    user_file: &AbsolutePathBuf,
    ignore_user_config: bool,
    strict_config: bool,
) -> io::Result<LoadedTomlFile> {
    let base_dir = user_file.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Config file {} has no parent directory",
                user_file.display()
            ),
        )
    })?;
    if ignore_user_config {
        return Ok(LoadedTomlFile {
            toml: TomlValue::Table(toml::Table::new()),
            base_dir,
            contents: None,
        });
    }

    let appendix_file =
        AbsolutePathBuf::from_absolute_path(user_config_appendix_path(base_dir.as_path()))?;
    let base_dir_uri = PathUri::from_abs_path(&base_dir);
    let inspect_error =
        |err| mark_user_config_appendix_error(config_file_error("inspect", &appendix_file, err));
    // Canonicalize only the parent: strict no-follow metadata rejects links in any component,
    // while the logical file path and its relative-path base remain unchanged.
    let metadata = match fs.canonicalize(&base_dir_uri, /*sandbox*/ None).await {
        Ok(parent_uri) => {
            let parent = parent_uri.to_abs_path().map_err(&inspect_error)?;
            let inspection_uri = PathUri::from_abs_path(&parent.join(USER_CONFIG_APPENDIX_FILE));
            match fs
                .get_metadata(
                    &inspection_uri,
                    GetMetadataOptions {
                        follow_symlinks: false,
                    },
                    /*sandbox*/ None,
                )
                .await
            {
                Ok(metadata) => Some(metadata),
                Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                // The parent is canonical and the leaf is fixed, so native no-follow's
                // InvalidInput is the final-link branch; follow errors stay authoritative.
                Err(err) if err.kind() == io::ErrorKind::InvalidInput => Some(
                    fs.get_metadata(
                        &inspection_uri,
                        GetMetadataOptions::default(),
                        /*sandbox*/ None,
                    )
                    .await
                    .map_err(&inspect_error)?,
                ),
                Err(err) => return Err(inspect_error(err)),
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(inspect_error(err)),
    };
    let Some(metadata) = metadata else {
        return load_config_toml_for_required_layer_raw(
            fs,
            user_file,
            strict_config,
            MissingConfigFileBehavior::UseEmptyTable,
        )
        .await;
    };
    if !metadata.is_file {
        return Err(mark_user_config_appendix_error(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Config file {} is not a regular file",
                appendix_file.display()
            ),
        )));
    }

    let mut base = load_config_toml_for_required_layer_raw(
        fs,
        user_file,
        /*strict_config*/ false,
        MissingConfigFileBehavior::UseEmptyTable,
    )
    .await?;
    let appendix = load_config_toml_for_required_layer_raw(
        fs,
        &appendix_file,
        /*strict_config*/ false,
        MissingConfigFileBehavior::RequireExisting,
    )
    .await
    .map_err(mark_user_config_appendix_error)?;
    compose_loaded_user_config(
        &mut base,
        user_file.as_path(),
        appendix,
        appendix_file.as_path(),
        strict_config,
    )?;
    Ok(base)
}

fn compose_loaded_user_config(
    base: &mut LoadedTomlFile,
    user_file: &Path,
    appendix: LoadedTomlFile,
    appendix_file: &Path,
    strict_config: bool,
) -> io::Result<()> {
    compose_user_config_appendix(&mut base.toml, TomlValue::Table(toml::Table::new())).map_err(
        |err| shape_error_at_source(err, user_file, base.contents.as_deref().unwrap_or_default()),
    )?;
    if strict_config && let Some(contents) = base.contents.as_deref() {
        validate_config_toml_strictly(user_file, contents, &base.toml, base.base_dir.as_path())?;
    }
    let contents = appendix
        .contents
        .as_deref()
        .expect("required file has contents");
    if strict_config {
        validate_config_toml_strictly(
            appendix_file,
            contents,
            &appendix.toml,
            appendix.base_dir.as_path(),
        )
        .map_err(mark_user_config_appendix_error)?;
    } else {
        let _guard = AbsolutePathBufGuard::new(appendix.base_dir.as_path());
        if let Some(error) = config_error_from_typed_toml::<ConfigToml>(appendix_file, contents) {
            return Err(mark_user_config_appendix_error(io_error_from_config_error(
                io::ErrorKind::InvalidData,
                error,
                None,
            )));
        }
    }
    compose_user_config_appendix(&mut base.toml, appendix.toml).map_err(|err| {
        mark_user_config_appendix_error(shape_error_at_source(err, appendix_file, contents))
    })?;
    Ok(())
}

/// Observes the local, unresolved base user layer without creating or changing either file.
/// Do not call while an `AbsolutePathBufGuard` is active on the same thread; its nested base is not restored.
pub fn read_local_base_user_config(codex_home: &Path) -> io::Result<TomlValue> {
    let base_dir = AbsolutePathBuf::from_absolute_path(codex_home)?;
    let user_file = base_dir.join(CONFIG_TOML_FILE);
    let appendix_file = base_dir.join(USER_CONFIG_APPENDIX_FILE);
    let appendix_present = inspect_existing_config(appendix_file.as_path()).map_err(|err| {
        mark_user_config_appendix_error(config_file_error("inspect", &appendix_file, err))
    })?;
    let contents = match fs::read_to_string(user_file.as_path()) {
        Ok(contents) => Some(contents),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(config_file_error("read", &user_file, err)),
    };
    let toml = match contents.as_deref() {
        Some(contents) => parse_config_toml_source(user_file.as_path(), contents)?,
        None => TomlValue::Table(toml::Table::new()),
    };
    let mut base = LoadedTomlFile {
        toml,
        base_dir: base_dir.clone(),
        contents,
    };
    if !appendix_present {
        return Ok(base.toml);
    }

    let contents = fs::read_to_string(appendix_file.as_path()).map_err(|err| {
        mark_user_config_appendix_error(config_file_error("read", &appendix_file, err))
    })?;
    let toml = parse_config_toml_source(appendix_file.as_path(), &contents)
        .map_err(mark_user_config_appendix_error)?;
    let appendix = LoadedTomlFile {
        toml,
        base_dir,
        contents: Some(contents),
    };
    compose_loaded_user_config(
        &mut base,
        user_file.as_path(),
        appendix,
        appendix_file.as_path(),
        /*strict_config*/ false,
    )?;
    Ok(base.toml)
}

/// Reads an existing appendix or creates it once from the unmodified base config.
///
/// The returned value is always read from the published appendix, including when another initializer wins the no-clobber publication race. This blocking operation is not invoked by the config loader itself.
/// Do not call while an `AbsolutePathBufGuard` is active on the same thread; the existing guard does not restore a nested caller's path base.
pub fn initialize_user_config_appendix(codex_home: &Path) -> io::Result<TomlValue> {
    let path = user_config_appendix_path(codex_home);
    if let Some(contents) = read_existing_config(&path).map_err(mark_user_config_appendix_error)? {
        return parse_appendix(codex_home, &contents, &path, &contents)
            .map_err(mark_user_config_appendix_error);
    }

    let base_path = codex_home.join(CONFIG_TOML_FILE);
    let base = read_existing_config(&base_path)?.unwrap_or_default();
    let contents = extract_appendix(codex_home, &base)?;
    publish_appendix(codex_home, &path, &contents).map_err(mark_user_config_appendix_error)
}

/// Reads a physical config file without treating a dangling link as absent.
pub fn read_existing_config(path: &Path) -> io::Result<Option<String>> {
    if !inspect_existing_config(path)? {
        return Ok(None);
    }
    fs::read_to_string(path).map(Some)
}

fn inspect_existing_config(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    }
    // Follow a valid link, but never mistake a dangling link for an absent entry.
    if !fs::metadata(path)?.is_file() {
        return Err(invalid_config(format!(
            "configuration path is not a regular file: {}",
            path.display()
        )));
    }
    Ok(true)
}

fn extract_appendix(codex_home: &Path, base: &str) -> io::Result<String> {
    // Validate with the same TOML parser used by the composer as well as the editing parser, which preserves the original representation and decor.
    let base_path = codex_home.join(CONFIG_TOML_FILE);
    let _: TomlValue = toml::from_str(base).map_err(|err: toml::de::Error| {
        let diagnostic = config_error_from_toml(&base_path, base, err.clone());
        io_error_from_config_error(io::ErrorKind::InvalidData, diagnostic, Some(err))
    })?;
    let mut doc = base.parse::<DocumentMut>().map_err(|err| {
        let range = err
            .span()
            .map(|span| text_range_from_span(base, span))
            .unwrap_or_else(default_range);
        io_error_from_config_error(
            io::ErrorKind::InvalidData,
            ConfigError::new(base_path.clone(), range, err.message()),
            None,
        )
    })?;
    let root = doc.as_table_mut();

    if let Some(skills) = root.get_mut("skills") {
        let skills = skills.as_table_like_mut().ok_or_else(|| {
            shape_error_at_source(
                invalid_shape("base user config skills must be a table", &["skills"]),
                &base_path,
                base,
            )
        })?;
        let unrelated: Vec<_> = skills
            .iter()
            .filter_map(|(key, _)| (key != "config").then_some(key.to_owned()))
            .collect();
        for key in unrelated {
            skills.remove(&key);
        }
        if skills.is_empty() {
            root.remove("skills");
        }
    }

    if let Some(plugins) = root.get_mut("plugins") {
        let plugins = plugins.as_table_like_mut().ok_or_else(|| {
            shape_error_at_source(
                invalid_shape("base user config plugins must be a table", &["plugins"]),
                &base_path,
                base,
            )
        })?;
        plugins.remove("_default");
        if plugins.is_empty() {
            root.remove("plugins");
        }
    }

    root.retain(|key, _| matches!(key, "skills" | "plugins"));
    let contents = doc.to_string();
    parse_appendix(codex_home, &contents, &base_path, base)?;
    Ok(contents)
}

fn publish_appendix(codex_home: &Path, path: &Path, contents: &str) -> io::Result<TomlValue> {
    fs::create_dir_all(codex_home)?;
    let mut temporary = NamedTempFile::new_in(codex_home)?;
    temporary.write_all(contents.as_bytes())?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(path) {
        Ok(_) => {}
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err.error),
    }

    let contents = read_existing_config(path)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("published appendix is missing: {}", path.display()),
        )
    })?;
    parse_appendix(codex_home, &contents, path, &contents)
}

fn parse_appendix(
    codex_home: &Path,
    contents: &str,
    source_path: &Path,
    source_contents: &str,
) -> io::Result<TomlValue> {
    let appendix: TomlValue = toml::from_str(contents).map_err(|err: toml::de::Error| {
        let (diagnostic, source) = if contents == source_contents {
            (
                config_error_from_toml(source_path, source_contents, err.clone()),
                Some(err),
            )
        } else {
            (
                ConfigError::new(source_path.to_path_buf(), default_range(), err.message()),
                None,
            )
        };
        io_error_from_config_error(io::ErrorKind::InvalidData, diagnostic, source)
    })?;
    let mut empty_base = TomlValue::Table(toml::Table::new());
    compose_user_config_appendix(&mut empty_base, appendix.clone())
        .map_err(|err| shape_error_at_source(err, source_path, source_contents))?;
    let _guard = AbsolutePathBufGuard::new(codex_home);
    if let Err(err) = ConfigToml::try_from(appendix.clone()) {
        let error = config_error_from_extracted_typed_toml::<ConfigToml>(
            source_path,
            contents,
            source_contents,
        )
        .unwrap_or_else(|| {
            ConfigError::new(source_path.to_path_buf(), default_range(), err.message())
        });
        return Err(io_error_from_config_error(
            io::ErrorKind::InvalidData,
            error,
            Some(err),
        ));
    }
    Ok(appendix)
}

pub(super) fn compose_user_config_appendix(
    base: &mut TomlValue,
    appendix: TomlValue,
) -> io::Result<()> {
    let TomlValue::Table(mut appendix) = appendix else {
        return Err(invalid_shape("appendix must be a table", &[]));
    };

    let skills_config = match appendix.remove("skills") {
        None => None,
        Some(TomlValue::Table(mut skills)) => {
            let config = skills.remove("config");
            if let Some((key, _)) = skills.into_iter().next() {
                return Err(invalid_shape(
                    format!("appendix does not support skills.{key}"),
                    &["skills", &key],
                ));
            }
            match config {
                None => None,
                Some(TomlValue::Array(rules)) if rules.iter().all(TomlValue::is_table) => {
                    Some(TomlValue::Array(rules))
                }
                Some(_) => {
                    return Err(invalid_shape(
                        "appendix skills.config must be an array of tables",
                        &["skills", "config"],
                    ));
                }
            }
        }
        Some(_) => {
            return Err(invalid_shape(
                "appendix skills must be a table",
                &["skills"],
            ));
        }
    };

    let plugins = match appendix.remove("plugins") {
        None => toml::Table::new(),
        Some(TomlValue::Table(plugins)) => plugins,
        Some(_) => {
            return Err(invalid_shape(
                "appendix plugins must be a table",
                &["plugins"],
            ));
        }
    };
    for (plugin_id, settings) in &plugins {
        if plugin_id == "_default" {
            return Err(invalid_shape(
                "appendix does not support plugins._default",
                &["plugins", "_default"],
            ));
        }
        if !settings.is_table() {
            return Err(invalid_shape(
                format!("appendix plugins.{plugin_id} must be a table"),
                &["plugins", plugin_id],
            ));
        }
    }
    if let Some((key, _)) = appendix.into_iter().next() {
        return Err(invalid_shape(
            format!("appendix does not support {key}"),
            &[&key],
        ));
    }

    let Some(base) = base.as_table_mut() else {
        return Err(invalid_shape("base user config must be a table", &[]));
    };
    for key in ["skills", "plugins"] {
        if base.get(key).is_some_and(|value| !value.is_table()) {
            return Err(invalid_shape(
                format!("base user config {key} must be a table"),
                &[key],
            ));
        }
    }

    if let Some(skills) = base.get_mut("skills").and_then(TomlValue::as_table_mut) {
        skills.remove("config");
        if let Some(config) = skills_config {
            skills.insert("config".to_string(), config);
        }
    } else if let Some(config) = skills_config {
        let mut skills = toml::Table::new();
        skills.insert("config".to_string(), config);
        base.insert("skills".to_string(), TomlValue::Table(skills));
    }

    if let Some(base_plugins) = base.get_mut("plugins").and_then(TomlValue::as_table_mut) {
        base_plugins.retain(|key, _| key == "_default");
        base_plugins.extend(plugins);
    } else if !plugins.is_empty() {
        base.insert("plugins".to_string(), TomlValue::Table(plugins));
    }
    Ok(())
}

#[derive(Debug)]
struct AppendixShapeError {
    message: String,
    path: Vec<String>,
}

impl fmt::Display for AppendixShapeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AppendixShapeError {}

fn invalid_shape(message: impl Into<String>, path: &[&str]) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        AppendixShapeError {
            message: message.into(),
            path: path.iter().map(|segment| (*segment).to_owned()).collect(),
        },
    )
}

fn shape_error_at_source(error: io::Error, path: &Path, contents: &str) -> io::Error {
    let shape = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<AppendixShapeError>())
        .expect("composition returns an appendix shape error");
    let range = span_for_toml_key_path(contents, &shape.path)
        .map(|span| text_range_from_span(contents, span))
        .unwrap_or_else(default_range);
    io_error_from_config_error(
        error.kind(),
        ConfigError::new(path.to_path_buf(), range, &shape.message),
        None,
    )
}

fn invalid_config(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
