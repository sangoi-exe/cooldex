//! Verify plugin-list output handling and remote activation presentation.

use super::ListPluginsArgs;
use super::PluginListMarketplace;
use super::write_plugin_list;
use codex_app_server_protocol::PluginAuthPolicy;
use codex_app_server_protocol::PluginAvailability;
use codex_app_server_protocol::PluginInstallPolicy;
use codex_config::types::PluginsConfigToml;
use codex_core_plugins::remote::RemoteMarketplace;
use codex_core_plugins::remote::RemotePluginSummary;
use pretty_assertions::assert_eq;
use std::io;
use std::io::Write;

#[test]
fn remote_plugin_list_uses_effective_activation() {
    let marketplace = RemoteMarketplace {
        name: "remote".to_string(),
        display_name: "Remote".to_string(),
        plugins: vec![RemotePluginSummary {
            id: "sample@remote".to_string(),
            remote_plugin_id: "remote-id".to_string(),
            version: Some("1.2.3".to_string()),
            local_version: None,
            name: "sample".to_string(),
            share_context: None,
            installed: true,
            installed_at: None,
            enabled: true,
            install_policy: PluginInstallPolicy::Available,
            install_policy_source: None,
            must_show_installation_interstitial: None,
            auth_policy: PluginAuthPolicy::OnUse,
            availability: PluginAvailability::Available,
            disabled_reason: None,
            eligible_plan_types: None,
            interface: None,
            keywords: Vec::new(),
        }],
    };
    let default_policy = PluginsConfigToml::default();
    let enabled_policy: PluginsConfigToml =
        toml::from_str("[\"sample@remote\"]\nenabled = true\n").unwrap();

    let default = PluginListMarketplace::from_remote(marketplace.clone(), &default_policy);
    assert!(default.plugins[0].installed);
    assert!(!default.plugins[0].enabled);

    let enabled = PluginListMarketplace::from_remote(marketplace.clone(), &enabled_policy);
    assert!(enabled.plugins[0].enabled);

    let mut denied = marketplace;
    denied.plugins[0].enabled = false;
    let denied = PluginListMarketplace::from_remote(denied, &enabled_policy);
    assert!(!denied.plugins[0].enabled);
}

#[derive(Clone, Copy)]
enum Failure {
    Write,
    Flush,
}

struct FailingWriter {
    failure: Failure,
    kind: io::ErrorKind,
}

impl Write for FailingWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self.failure {
            Failure::Write => Err(io::Error::new(self.kind, "output failed")),
            Failure::Flush => Ok(bytes.len()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.failure {
            Failure::Write => Ok(()),
            Failure::Flush => Err(io::Error::new(self.kind, "output failed")),
        }
    }
}

#[test]
fn plugin_list_treats_broken_pipe_as_success() {
    for json in [false, true] {
        for failure in [Failure::Write, Failure::Flush] {
            let mut writer = FailingWriter {
                failure,
                kind: io::ErrorKind::BrokenPipe,
            };
            let args = ListPluginsArgs {
                marketplace_name: None,
                json,
                available: true,
            };

            write_plugin_list(&mut writer, Vec::new(), args).unwrap();
        }
    }
}

#[test]
fn plugin_list_preserves_other_output_errors() {
    for json in [false, true] {
        for failure in [Failure::Write, Failure::Flush] {
            for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::WriteZero] {
                let mut writer = FailingWriter { failure, kind };
                let args = ListPluginsArgs {
                    marketplace_name: None,
                    json,
                    available: true,
                };

                let error = write_plugin_list(&mut writer, Vec::new(), args)
                    .unwrap_err()
                    .downcast::<io::Error>()
                    .unwrap();
                assert_eq!(error.kind(), kind);
                assert_eq!(error.to_string(), "output failed");
            }
        }
    }
}
