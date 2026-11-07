//! Match merged project settings against ordered native path spellings.

use crate::config_toml::ConfigToml;
use crate::config_toml::ProjectConfig;
use crate::config_toml::ProjectPermissionOverrides;
use crate::config_toml::ProjectsConfig;
use codex_protocol::config_types::SandboxMode;
use codex_protocol::config_types::TrustLevel;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path::normalize_for_path_comparison;
use codex_utils_path_uri::PathConvention;
use std::path::Path;

/// Original and executor-normalized canonical spellings of one native path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectTrustPath {
    pub original: String,
    pub canonical: Option<String>,
}

/// Ordered project lookup keys for one executor working directory.
///
/// Resolve this independently of configuration layers, then apply it after all
/// local and cloud projects maps have been merged. Without a global default,
/// cwd entries, including those without trust, precede repository-root entries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectTrustLookup {
    convention: PathConvention,
    keys: Vec<String>,
}

/// A project setting and the stored path key that supplied it.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectPermissionMatch<T> {
    pub key: String,
    pub value: T,
}

/// Independently matched project permission settings and their path keys.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectPermissionMatches {
    pub sandbox_mode: Option<ProjectPermissionMatch<SandboxMode>>,
    pub network_access: Option<ProjectPermissionMatch<bool>>,
    pub inherit_global_writable_roots: Option<ProjectPermissionMatch<bool>>,
}

impl ProjectPermissionMatches {
    pub fn values(&self) -> ProjectPermissionOverrides {
        ProjectPermissionOverrides {
            sandbox_mode: self.sandbox_mode.as_ref().map(|matched| matched.value),
            network_access: self.network_access.as_ref().map(|matched| matched.value),
            inherit_global_writable_roots: self
                .inherit_global_writable_roots
                .as_ref()
                .map(|matched| matched.value),
        }
    }
}

/// Origin of an applicable project trust decision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectTrustSource {
    Project { key: String },
    GlobalDefault,
}

/// Trust at one stage and the target used for an explicit trust update.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectTrustDecision {
    pub trust_level: Option<TrustLevel>,
    pub source: Option<ProjectTrustSource>,
    pub trust_target: String,
}

impl ProjectTrustDecision {
    pub(crate) fn is_trusted(&self) -> bool {
        self.trust_level == Some(TrustLevel::Trusted)
    }
}

/// The identity and pre-project admission decision captured by the loader.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectTrustDiscovery {
    pub cwd: AbsolutePathBuf,
    pub project_root: AbsolutePathBuf,
    pub repo_root: Option<AbsolutePathBuf>,
    pub admission: ProjectTrustDecision,
    pub(crate) lookup: ProjectTrustLookup,
    pub(crate) legacy_lookup: ProjectTrustLookup,
}

impl ProjectTrustDiscovery {
    /// Resolve the final decision against the accepted configuration layers.
    pub fn effective_decision(&self, config: &ConfigToml) -> ProjectTrustDecision {
        let lookup = if config
            .projects
            .as_ref()
            .and_then(|projects| projects.trust_level)
            .is_some()
        {
            &self.lookup
        } else {
            &self.legacy_lookup
        };
        config.project_trust_decision(lookup, &self.admission.trust_target)
    }

    /// Resolve project permissions using the identity retained during discovery.
    pub fn permission_overrides(&self, projects: &ProjectsConfig) -> ProjectPermissionMatches {
        projects.permission_overrides_for_lookup(&self.lookup)
    }
}

impl ProjectTrustLookup {
    pub(crate) fn from_native_path(path: &Path) -> Self {
        Self::from_paths(
            PathConvention::native(),
            ProjectTrustPath {
                original: path.to_string_lossy().into_owned(),
                canonical: normalize_for_path_comparison(path)
                    .ok()
                    .map(|path| path.to_string_lossy().into_owned()),
            },
            /*repo_root*/ None,
        )
    }

    /// Build the native cwd and optional repository-root lookup.
    pub fn from_native_paths(cwd: &Path, repo_root: Option<&Path>) -> Self {
        let mut lookup = Self::from_native_path(cwd);
        if let Some(repo_root) = repo_root {
            lookup.keys.extend(Self::from_native_path(repo_root).keys);
        }
        lookup
    }

    pub(crate) fn from_native_keys(keys: impl IntoIterator<Item = String>) -> Self {
        Self {
            convention: PathConvention::native(),
            keys: keys.into_iter().collect(),
        }
    }

    /// Build lookup keys for a cwd and optional repository root.
    ///
    /// Cwd keys always take precedence over repository-root keys. Each
    /// canonical spelling is tried before its original spelling; `None` uses
    /// only the original. This method performs no filesystem access or path
    /// resolution. Callers must supply executor-normalized canonical spellings,
    /// including Windows extended-length prefixes and WSL mounted-drive folding
    /// where applicable. Original spellings remain literal. Windows keys are
    /// matched without ASCII case distinctions; POSIX keys remain case-sensitive.
    pub fn from_paths(
        convention: PathConvention,
        cwd: ProjectTrustPath,
        repo_root: Option<ProjectTrustPath>,
    ) -> Self {
        let mut keys = Vec::new();
        for ProjectTrustPath {
            original,
            canonical,
        } in std::iter::once(cwd).chain(repo_root)
        {
            let original = normalize_lookup_key(&original, convention);
            let canonical = canonical
                .map(|key| normalize_lookup_key(&key, convention))
                .unwrap_or_else(|| original.clone());
            if canonical != original {
                keys.push(canonical);
            }
            keys.push(original);
        }
        Self { convention, keys }
    }

    fn find_matching_project<'a>(
        &self,
        projects: &'a ProjectsConfig,
        eligible: impl Fn(&ProjectConfig) -> bool,
    ) -> Option<(&'a str, &'a ProjectConfig)> {
        for key in &self.keys {
            if let Some((candidate, project)) = projects
                .projects
                .get_key_value(key)
                .filter(|(_, project)| eligible(project))
            {
                return Some((candidate.as_str(), project));
            }
            // Preserve native exact-key preference and deterministic selection
            // when multiple Windows keys differ only in ASCII case.
            if let Some((candidate, project)) = projects
                .projects
                .iter()
                .filter(|(candidate, project)| {
                    normalize_lookup_key(candidate, self.convention) == *key && eligible(project)
                })
                .min_by_key(|(candidate, _)| *candidate)
            {
                return Some((candidate.as_str(), project));
            }
        }
        None
    }

    fn find_project_value<T>(
        &self,
        projects: &ProjectsConfig,
        select: impl Fn(&ProjectConfig) -> Option<T>,
    ) -> Option<ProjectPermissionMatch<T>> {
        self.find_matching_project(projects, |project| select(project).is_some())
            .and_then(|(key, project)| {
                select(project).map(|value| ProjectPermissionMatch {
                    key: key.to_owned(),
                    value,
                })
            })
    }
}

impl ProjectsConfig {
    /// Resolve each permission field from the first matching key that supplies it.
    pub fn permission_overrides_for_lookup(
        &self,
        lookup: &ProjectTrustLookup,
    ) -> ProjectPermissionMatches {
        // Merge-safety anchor: permission-only entries stay eligible independently of trust and each field follows the native project-key order.
        ProjectPermissionMatches {
            sandbox_mode: lookup
                .find_project_value(self, |project| project.permissions.sandbox_mode),
            network_access: lookup
                .find_project_value(self, |project| project.permissions.network_access),
            inherit_global_writable_roots: lookup.find_project_value(self, |project| {
                project.permissions.inherit_global_writable_roots
            }),
        }
    }
}

impl ConfigToml {
    /// Select an applicable project, falling back to the global trust default.
    pub fn get_active_project_for_lookup(
        &self,
        lookup: &ProjectTrustLookup,
    ) -> Option<ProjectConfig> {
        self.get_matching_project_for_lookup(lookup)
            .map(|(_, project)| project)
            .or_else(|| self.default_project())
    }

    pub(crate) fn get_matching_project_for_lookup(
        &self,
        lookup: &ProjectTrustLookup,
    ) -> Option<(String, ProjectConfig)> {
        let projects = self.projects.as_ref()?;
        // Merge-safety anchor: explicit path decisions precede the optional global default without changing legacy empty-entry precedence.
        lookup
            .find_matching_project(projects, |project| {
                projects.trust_level.is_none() || project.trust_level.is_some()
            })
            .map(|(key, project)| (key.to_owned(), project.clone()))
    }

    fn project_trust_decision(
        &self,
        lookup: &ProjectTrustLookup,
        default_target: &str,
    ) -> ProjectTrustDecision {
        if let Some((key, project)) = self.get_matching_project_for_lookup(lookup) {
            return ProjectTrustDecision {
                trust_level: project.trust_level,
                source: Some(ProjectTrustSource::Project { key: key.clone() }),
                trust_target: key,
            };
        }
        let trust_level = self
            .projects
            .as_ref()
            .and_then(|projects| projects.trust_level);
        ProjectTrustDecision {
            trust_level,
            source: trust_level.map(|_| ProjectTrustSource::GlobalDefault),
            trust_target: default_target.to_string(),
        }
    }

    pub(crate) fn default_project(&self) -> Option<ProjectConfig> {
        Some(ProjectConfig {
            trust_level: Some(self.projects.as_ref()?.trust_level?),
            permissions: Default::default(),
        })
    }
}

fn normalize_lookup_key(key: &str, convention: PathConvention) -> String {
    match convention {
        PathConvention::Windows => key.to_ascii_lowercase(),
        PathConvention::Posix => key.to_owned(),
    }
}

#[cfg(test)]
#[path = "project_trust_tests.rs"]
mod tests;
