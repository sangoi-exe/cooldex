//! Exercises project-key precedence and map matching across path conventions.

use super::*;
use codex_protocol::config_types::SandboxMode;
use codex_protocol::config_types::TrustLevel;
use pretty_assertions::assert_eq;

fn config_with_projects(entries: &[(&str, Option<TrustLevel>)]) -> ConfigToml {
    ConfigToml {
        projects: Some(crate::config_toml::ProjectsConfig {
            projects: entries
                .iter()
                .map(|(key, trust_level)| {
                    (
                        key.to_string(),
                        ProjectConfig {
                            trust_level: *trust_level,
                            permissions: Default::default(),
                        },
                    )
                })
                .collect(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn assert_lookup_order(lookup: &ProjectTrustLookup, entries: &[(&str, Option<TrustLevel>)]) {
    let mut config = config_with_projects(entries);
    for (key, trust_level) in entries {
        assert_eq!(
            config.get_active_project_for_lookup(lookup),
            Some(ProjectConfig {
                trust_level: *trust_level,
                permissions: Default::default(),
            }),
        );
        config.projects.as_mut().unwrap().projects.remove(*key);
    }
    assert_eq!(config.get_active_project_for_lookup(lookup), None);
    assert_eq!(
        ConfigToml::default().get_active_project_for_lookup(lookup),
        None
    );
}

#[test]
fn posix_lookup_preserves_cwd_root_alias_order_and_case() {
    let lookup = ProjectTrustLookup::from_paths(
        PathConvention::Posix,
        ProjectTrustPath {
            original: "/alias/src".into(),
            canonical: Some("/repo/src".into()),
        },
        Some(ProjectTrustPath {
            original: "/alias".into(),
            canonical: Some("/repo".into()),
        }),
    );
    assert_lookup_order(
        &lookup,
        &[
            ("/repo/src", None),
            ("/alias/src", Some(TrustLevel::Trusted)),
            ("/repo", Some(TrustLevel::Untrusted)),
            ("/alias", Some(TrustLevel::Trusted)),
        ],
    );
    assert_eq!(
        config_with_projects(&[("/Repo/src", Some(TrustLevel::Trusted))])
            .get_active_project_for_lookup(&lookup),
        None,
    );
}

#[test]
fn windows_prefers_exact_normalized_key_then_sorted_aliases() {
    let lookup = ProjectTrustLookup::from_paths(
        PathConvention::Windows,
        ProjectTrustPath {
            original: r"C:\Repo".into(),
            canonical: None,
        },
        /*repo_root*/ None,
    );
    assert_lookup_order(
        &lookup,
        &[
            (r"c:\repo", Some(TrustLevel::Trusted)),
            (r"C:\REPO", Some(TrustLevel::Untrusted)),
            (r"C:\Repo", Some(TrustLevel::Trusted)),
        ],
    );
}

#[test]
fn global_default_follows_explicit_path_decisions() {
    let lookup = ProjectTrustLookup::from_paths(
        PathConvention::Posix,
        ProjectTrustPath {
            original: "/repo/src".into(),
            canonical: None,
        },
        Some(ProjectTrustPath {
            original: "/repo".into(),
            canonical: None,
        }),
    );
    let mut config =
        config_with_projects(&[("/repo/src", None), ("/repo", Some(TrustLevel::Untrusted))]);
    config.projects.as_mut().unwrap().trust_level = Some(TrustLevel::Trusted);
    assert_eq!(
        config
            .get_active_project_for_lookup(&lookup)
            .unwrap()
            .trust_level,
        Some(TrustLevel::Untrusted),
    );
    config.projects.as_mut().unwrap().projects.remove("/repo");
    assert_eq!(
        config
            .get_active_project_for_lookup(&lookup)
            .unwrap()
            .trust_level,
        Some(TrustLevel::Trusted),
    );
    config.projects.as_mut().unwrap().trust_level = None;
    assert_eq!(
        config
            .get_active_project_for_lookup(&lookup)
            .unwrap()
            .trust_level,
        None,
    );
}

#[test]
fn projects_toml_supports_global_default_and_existing_path_tables() {
    for global in ["", "[projects]\ntrust_level = \"trusted\"\n"] {
        let input = format!("{global}[projects.\"/repo\"]\ntrust_level = \"untrusted\"\n");
        let config: ConfigToml = toml::from_str(&input).unwrap();
        let projects = config.projects.as_ref().unwrap();
        assert_eq!(
            projects.trust_level,
            (!global.is_empty()).then_some(TrustLevel::Trusted)
        );
        assert_eq!(
            projects.projects["/repo"].trust_level,
            Some(TrustLevel::Untrusted)
        );
        let serialized = toml::to_string(&config).unwrap();
        let roundtrip: ConfigToml = toml::from_str(&serialized).unwrap();
        assert_eq!(roundtrip.projects, config.projects);
    }
}

#[test]
fn project_permission_settings_roundtrip_as_direct_toml_keys() {
    let input = r#"
[projects]
trust_level = "trusted"

[projects."/repo"]
sandbox_mode = "workspace-write"
network_access = false
inherit_global_writable_roots = false
"#;
    let config: ConfigToml = toml::from_str(input).unwrap();
    assert_eq!(
        config.projects.as_ref().unwrap().projects["/repo"].permissions,
        ProjectPermissionOverrides {
            sandbox_mode: Some(SandboxMode::WorkspaceWrite),
            network_access: Some(false),
            inherit_global_writable_roots: Some(false),
        },
    );

    let serialized = toml::to_string(&config).unwrap();
    let roundtrip: ConfigToml = toml::from_str(&serialized).unwrap();
    assert_eq!(roundtrip.projects, config.projects);
    let document: toml::Value = toml::from_str(&serialized).unwrap();
    let project = document["projects"]["/repo"].as_table().unwrap();
    assert_eq!(project["sandbox_mode"].as_str(), Some("workspace-write"));
    assert_eq!(project["network_access"].as_bool(), Some(false));
    assert_eq!(
        project["inherit_global_writable_roots"].as_bool(),
        Some(false)
    );
    assert!(!project.contains_key("permissions"));
}

#[test]
fn permission_only_project_does_not_change_global_trust_fallback() {
    let mut config: ConfigToml = toml::from_str(
        r#"
[projects]
trust_level = "trusted"

[projects."/repo/src"]
network_access = false
"#,
    )
    .unwrap();
    let lookup = ProjectTrustLookup::from_paths(
        PathConvention::Posix,
        ProjectTrustPath {
            original: "/repo/src".into(),
            canonical: None,
        },
        Some(ProjectTrustPath {
            original: "/repo".into(),
            canonical: None,
        }),
    );
    assert_eq!(
        config.get_active_project_for_lookup(&lookup),
        Some(ProjectConfig {
            trust_level: Some(TrustLevel::Trusted),
            permissions: Default::default(),
        }),
    );
    assert_eq!(
        config
            .projects
            .as_ref()
            .unwrap()
            .permission_overrides_for_lookup(&lookup)
            .values(),
        ProjectPermissionOverrides {
            network_access: Some(false),
            ..Default::default()
        },
    );

    let projects = config.projects.as_mut().unwrap();
    projects.projects.insert(
        "/repo".into(),
        ProjectConfig {
            trust_level: Some(TrustLevel::Untrusted),
            permissions: Default::default(),
        },
    );
    assert_eq!(
        config
            .get_active_project_for_lookup(&lookup)
            .unwrap()
            .trust_level,
        Some(TrustLevel::Untrusted),
    );
    config.projects.as_mut().unwrap().trust_level = None;
    assert_eq!(
        config.get_active_project_for_lookup(&lookup),
        Some(ProjectConfig {
            trust_level: None,
            permissions: ProjectPermissionOverrides {
                network_access: Some(false),
                ..Default::default()
            },
        }),
    );
}

#[test]
fn project_permissions_inherit_each_field_across_discovered_keys() {
    let mut config: ConfigToml = toml::from_str(
        r#"
[projects."/repo/work/src"]
sandbox_mode = "workspace-write"

[projects."/alias/work/src"]
sandbox_mode = "read-only"
network_access = false

[projects."/repo/work"]
network_access = true
inherit_global_writable_roots = false

[projects."/alias/work"]
inherit_global_writable_roots = true

[projects."/repo"]
sandbox_mode = "read-only"
network_access = true
inherit_global_writable_roots = true
"#,
    )
    .unwrap();
    let mut lookup = ProjectTrustLookup::from_paths(
        PathConvention::Posix,
        ProjectTrustPath {
            original: "/alias/work/src".into(),
            canonical: Some("/repo/work/src".into()),
        },
        Some(ProjectTrustPath {
            original: "/alias/work".into(),
            canonical: Some("/repo/work".into()),
        }),
    );
    lookup.keys.extend(
        ProjectTrustLookup::from_paths(
            PathConvention::Posix,
            ProjectTrustPath {
                original: "/alias".into(),
                canonical: Some("/repo".into()),
            },
            /*repo_root*/ None,
        )
        .keys,
    );
    let legacy_lookup = ProjectTrustLookup::from_paths(
        PathConvention::Posix,
        ProjectTrustPath {
            original: "/alias/work/src".into(),
            canonical: Some("/repo/work/src".into()),
        },
        /*repo_root*/ None,
    );
    let cwd = AbsolutePathBuf::current_dir().unwrap();
    let discovery = ProjectTrustDiscovery {
        cwd: cwd.clone(),
        project_root: cwd,
        repo_root: None,
        admission: ProjectTrustDecision {
            trust_level: None,
            source: None,
            trust_target: String::new(),
        },
        lookup,
        legacy_lookup,
    };
    let projects = config.projects.as_mut().unwrap();
    let matched = discovery.permission_overrides(projects);
    assert_eq!(
        matched,
        ProjectPermissionMatches {
            sandbox_mode: Some(ProjectPermissionMatch {
                key: "/repo/work/src".into(),
                value: SandboxMode::WorkspaceWrite,
            }),
            network_access: Some(ProjectPermissionMatch {
                key: "/alias/work/src".into(),
                value: false,
            }),
            inherit_global_writable_roots: Some(ProjectPermissionMatch {
                key: "/repo/work".into(),
                value: false,
            }),
        },
    );
    assert_eq!(
        matched.values(),
        ProjectPermissionOverrides {
            sandbox_mode: Some(SandboxMode::WorkspaceWrite),
            network_access: Some(false),
            inherit_global_writable_roots: Some(false),
        },
    );

    projects.projects.remove("/repo/work/src");
    projects.projects.remove("/alias/work/src");
    projects.projects.remove("/repo/work");
    projects.projects.remove("/alias/work");
    assert_eq!(
        discovery.permission_overrides(projects).values(),
        ProjectPermissionOverrides {
            sandbox_mode: Some(SandboxMode::ReadOnly),
            network_access: Some(true),
            inherit_global_writable_roots: Some(true),
        },
    );
}

#[test]
fn project_permissions_follow_native_exact_and_case_matching() {
    let mut config: ConfigToml = toml::from_str(
        r#"
[projects.'c:\repo']
sandbox_mode = "read-only"

[projects.'C:\REPO']
sandbox_mode = "workspace-write"
network_access = true

[projects.'C:\Repo']
network_access = false
"#,
    )
    .unwrap();
    let lookup = ProjectTrustLookup::from_paths(
        PathConvention::Windows,
        ProjectTrustPath {
            original: r"C:\Repo".into(),
            canonical: None,
        },
        /*repo_root*/ None,
    );
    let projects = config.projects.as_mut().unwrap();
    let matched = projects.permission_overrides_for_lookup(&lookup);
    assert_eq!(matched.sandbox_mode.as_ref().unwrap().key, r"c:\repo");
    assert_eq!(matched.network_access.as_ref().unwrap().key, r"C:\REPO");
    assert_eq!(
        matched.values(),
        ProjectPermissionOverrides {
            sandbox_mode: Some(SandboxMode::ReadOnly),
            network_access: Some(true),
            ..Default::default()
        },
    );
    projects.projects.remove(r"c:\repo");
    assert_eq!(
        projects.permission_overrides_for_lookup(&lookup).values(),
        ProjectPermissionOverrides {
            sandbox_mode: Some(SandboxMode::WorkspaceWrite),
            network_access: Some(true),
            ..Default::default()
        },
    );
    projects.projects.remove(r"C:\REPO");
    assert_eq!(
        projects.permission_overrides_for_lookup(&lookup).values(),
        ProjectPermissionOverrides {
            network_access: Some(false),
            ..Default::default()
        },
    );

    let posix_lookup = ProjectTrustLookup::from_paths(
        PathConvention::Posix,
        ProjectTrustPath {
            original: r"c:\repo".into(),
            canonical: None,
        },
        /*repo_root*/ None,
    );
    assert_eq!(
        projects
            .permission_overrides_for_lookup(&posix_lookup)
            .values(),
        ProjectPermissionOverrides::default(),
    );
}
