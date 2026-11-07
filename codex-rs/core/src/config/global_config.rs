//! Schema-backed global configuration candidates and finalized TOML rendering.

use std::collections::BTreeMap;

use anyhow::Context;
use anyhow::bail;
use codex_features::FeatureSpec;
use codex_features::Stage;
use serde_json::Value as SchemaValue;

mod features;
mod integrations;
mod runtime;
mod tui;
mod update;

pub use update::update_global_config;

/// A configuration path represented as TOML key segments, not a dotted string.
pub type OptionPath = Vec<String>;

/// A fixed schema candidate. Its schema is not an effective-default assertion.
/// References in the schema fragment resolve against `codex_config::schema::config_schema()`.
#[derive(Debug, Clone)]
pub struct FixedOption {
    pub path: OptionPath,
    pub schema: SchemaValue,
    pub feature: Option<&'static FeatureSpec>,
}

/// A source-backed disposition supplied by a configuration domain owner.
#[derive(Debug, Clone, PartialEq)]
pub enum Policy {
    Active(toml::Value),
    Commented {
        example: toml::Value,
        reason: String,
    },
    Excluded {
        reason: String,
    },
}

/// A candidate paired with an explicit disposition.
#[derive(Debug, Clone, PartialEq)]
pub struct FinalizedEntry {
    pub path: OptionPath,
    pub policy: Policy,
}

/// Enumerate fixed global candidates from the live configuration schema.
///
/// Candidates still require domain-owned dispositions before they can be rendered.
pub fn fixed_options() -> anyhow::Result<Vec<FixedOption>> {
    let schema = serde_json::to_value(codex_config::schema::config_schema())?;
    let mut options = BTreeMap::new();
    collect_options(&schema, &schema, &mut Vec::new(), &mut options)?;
    if options.is_empty() {
        bail!("config schema contains no fixed global options");
    }

    // Artifact is accepted as a boolean even though the editor schema omits it.
    for spec in codex_features::FEATURES {
        if !matches!(spec.stage, Stage::UnderDevelopment) {
            continue;
        }
        let path = vec!["features".to_string(), spec.key.to_string()];
        if options.keys().any(|candidate| candidate.starts_with(&path)) {
            continue;
        }
        if spec.id != codex_features::Feature::Artifact {
            bail!("development feature missing from schema: {}", spec.key);
        }
        options.insert(
            path.clone(),
            FixedOption {
                path,
                schema: serde_json::json!({ "type": "boolean" }),
                feature: Some(spec),
            },
        );
    }
    Ok(options.into_values().collect())
}

/// Require exactly one disposition for every candidate, including exclusions.
pub fn finalize_options(
    candidates: &[FixedOption],
    policies: impl IntoIterator<Item = (OptionPath, Policy)>,
) -> anyhow::Result<Vec<FinalizedEntry>> {
    let mut candidates_by_path = BTreeMap::new();
    for candidate in candidates {
        if candidates_by_path
            .insert(candidate.path.clone(), candidate)
            .is_some()
        {
            bail!(
                "duplicate config candidate: {}",
                display_path(&candidate.path)
            );
        }
    }

    let mut assigned = BTreeMap::new();
    for (path, policy) in policies {
        if !candidates_by_path.contains_key(&path) {
            bail!(
                "policy for unknown config candidate: {}",
                display_path(&path)
            );
        }
        if assigned.insert(path.clone(), policy).is_some() {
            bail!("duplicate config policy: {}", display_path(&path));
        }
    }

    let mut finalized = Vec::with_capacity(candidates.len());
    for path in candidates_by_path.into_keys() {
        let policy = assigned
            .remove(&path)
            .with_context(|| format!("unclassified config candidate: {}", display_path(&path)))?;
        validate_policy(&path, &policy)?;
        finalized.push(FinalizedEntry { path, policy });
    }
    Ok(finalized)
}

/// Classify every current fixed candidate without supplying defaults for unknown paths.
pub fn finalized_global_options() -> anyhow::Result<Vec<FinalizedEntry>> {
    let candidates = fixed_options()?;
    let mut policies = features::classify_features(&candidates)?;
    policies.extend(tui::policies(&candidates)?);
    policies.extend(runtime::policies(&candidates)?);
    policies.extend(integrations::policies(&candidates)?);
    finalize_options(&candidates, policies)
}

/// Render the complete source-backed catalog as a fresh TOML document.
pub fn render_global_config() -> anyhow::Result<String> {
    render_finalized(&finalized_global_options()?)
}

/// Render finalized entries as deterministic TOML without activating comment-only sections.
pub fn render_finalized(entries: &[FinalizedEntry]) -> anyhow::Result<String> {
    let mut sections: BTreeMap<OptionPath, BTreeMap<String, &Policy>> = BTreeMap::new();
    for entry in entries {
        validate_policy(&entry.path, &entry.policy)?;
        let (key, section) = entry.path.split_last().context("empty config path")?;
        if sections
            .entry(section.to_vec())
            .or_default()
            .insert(key.clone(), &entry.policy)
            .is_some()
        {
            bail!(
                "duplicate finalized config entry: {}",
                display_path(&entry.path)
            );
        }
    }

    let mut output = String::new();
    for (section, entries) in sections {
        let entries: Vec<_> = entries
            .into_iter()
            .filter(|(_, policy)| !matches!(policy, Policy::Excluded { .. }))
            .collect();
        if entries.is_empty() {
            continue;
        }
        if !output.is_empty() {
            output.push('\n');
        }
        if !section.is_empty() {
            if !entries
                .iter()
                .any(|(_, policy)| matches!(policy, Policy::Active(_)))
            {
                output.push_str("# ");
            }
            output.push('[');
            output.push_str(&display_path(&section));
            output.push_str("]\n");
        }
        for (key, policy) in entries {
            match policy {
                Policy::Active(value) => {
                    output.push_str(&format!("{} = {value}\n", toml_edit::Key::new(key)));
                }
                Policy::Commented { example, reason } => {
                    let mut path = section.clone();
                    path.push(key);
                    output.push_str(&commented_option(&path, example, reason));
                }
                Policy::Excluded { .. } => unreachable!("excluded entries were filtered"),
            }
        }
    }
    toml::from_str::<toml::Table>(&output).context("finalized config entries conflict")?;
    Ok(output)
}

fn commented_option(path: &[String], example: &toml::Value, reason: &str) -> String {
    let mut output = String::new();
    for (index, line) in reason.lines().enumerate() {
        output.push_str("# ");
        if index == 0 {
            output.push_str(&display_path(path));
            output.push_str(": ");
        }
        output.push_str(line);
        output.push('\n');
    }
    let key = toml_edit::Key::new(path.last().expect("nonempty config path"));
    for line in format!("{key} = {example}").lines() {
        output.push_str("# ");
        output.push_str(line);
        output.push('\n');
    }
    output
}

fn validate_policy(path: &[String], policy: &Policy) -> anyhow::Result<()> {
    if path.is_empty() {
        bail!("empty config path");
    }
    match policy {
        Policy::Commented { reason, .. } | Policy::Excluded { reason }
            if reason.trim().is_empty() =>
        {
            bail!("missing config policy reason: {}", display_path(path));
        }
        _ => Ok(()),
    }
}

fn display_path(path: &[String]) -> String {
    path.iter()
        .map(|key| toml_edit::Key::new(key).to_string())
        .collect::<Vec<_>>()
        .join(".")
}

#[derive(Default)]
struct SchemaShape<'a> {
    has_value: bool,
    has_map: bool,
    unknown: bool,
    known: bool,
    properties: BTreeMap<String, Vec<&'a SchemaValue>>,
}

fn collect_options(
    root: &SchemaValue,
    schema: &SchemaValue,
    path: &mut OptionPath,
    options: &mut BTreeMap<OptionPath, FixedOption>,
) -> anyhow::Result<()> {
    let mut shape = SchemaShape::default();
    inspect_schema(root, schema, &mut shape)
        .with_context(|| format!("unsupported schema at {}", display_path(path)))?;
    if shape.unknown || !shape.known {
        bail!("unsupported schema at {}", display_path(path));
    }

    let structured_feature = path.len() == 2
        && path[0] == "features"
        && !shape.properties.is_empty()
        && feature_for_path(path).is_some();
    let moved_paste_burst = path.len() == 1 && path[0] == "disable_paste_burst";
    let is_value = shape.has_value || (shape.has_map && shape.properties.is_empty());
    if !path.is_empty() && is_value && !structured_feature && !moved_paste_burst {
        options.insert(
            path.clone(),
            FixedOption {
                path: path.clone(),
                schema: schema.clone(),
                feature: feature_for_path(path),
            },
        );
    }

    for (key, variants) in shape.properties {
        path.push(key);
        if variants.len() == 1 {
            collect_options(root, variants[0], path, options)?;
        } else {
            let combined = serde_json::json!({ "anyOf": variants });
            collect_options(root, &combined, path, options)?;
        }
        path.pop();
    }
    Ok(())
}

fn feature_for_path(path: &[String]) -> Option<&'static FeatureSpec> {
    if path.first().map(String::as_str) != Some("features") || path.len() < 2 {
        return None;
    }
    let nested_key = path[1..].join(".");
    codex_features::FEATURES
        .iter()
        .find(|spec| spec.key == nested_key)
        .or_else(|| {
            let feature = codex_features::feature_for_key(&path[1])?;
            codex_features::FEATURES
                .iter()
                .find(|spec| spec.id == feature)
        })
}

fn inspect_schema<'a>(
    root: &'a SchemaValue,
    schema: &'a SchemaValue,
    shape: &mut SchemaShape<'a>,
) -> anyhow::Result<()> {
    if let Some(allow) = schema.as_bool() {
        shape.unknown |= allow;
        shape.known = true;
        return Ok(());
    }
    let object = schema
        .as_object()
        .context("schema must be an object or boolean")?;
    if let Some(reference) = object.get("$ref").and_then(SchemaValue::as_str) {
        let pointer = reference
            .strip_prefix('#')
            .context("external schema reference")?;
        let target = root
            .pointer(pointer)
            .with_context(|| format!("missing schema reference: {reference}"))?;
        inspect_schema(root, target, shape)?;
    }
    if let Some(properties) = object.get("properties") {
        let properties = properties
            .as_object()
            .context("schema properties must be an object")?;
        shape.known = true;
        for (key, value) in properties {
            shape.properties.entry(key.clone()).or_default().push(value);
        }
    }
    if let Some(additional) = object.get("additionalProperties") {
        shape.known = true;
        shape.has_map |= additional != &SchemaValue::Bool(false);
    }
    for keyword in ["allOf", "anyOf", "oneOf"] {
        if let Some(variants) = object.get(keyword) {
            let variants = variants
                .as_array()
                .with_context(|| format!("schema {keyword} must be an array"))?;
            for variant in variants {
                inspect_schema(root, variant, shape)?;
            }
        }
    }
    let types: Vec<_> = match object.get("type") {
        Some(SchemaValue::String(kind)) => vec![kind.as_str()],
        Some(SchemaValue::Array(kinds)) => kinds
            .iter()
            .map(|kind| kind.as_str().context("schema type must be a string"))
            .collect::<anyhow::Result<Vec<_>>>()?,
        Some(_) => bail!("schema type must be a string or array of strings"),
        None => Vec::new(),
    };
    for kind in types {
        shape.known = true;
        match kind {
            "boolean" | "integer" | "number" | "string" | "array" => shape.has_value = true,
            "object" | "null" => {}
            _ => bail!("unknown schema type: {kind}"),
        }
    }
    if let Some(values) = object.get("enum") {
        let values = values.as_array().context("schema enum must be an array")?;
        shape.known = true;
        shape.has_value |= values
            .iter()
            .any(|value| value.is_string() || value.is_number() || value.is_boolean());
    }
    if let Some(value) = object.get("const") {
        shape.known = true;
        shape.has_value |= value.is_string() || value.is_number() || value.is_boolean();
    }
    Ok(())
}

#[cfg(test)]
mod tests;
