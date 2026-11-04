//! Forward explicit programs while leaving entitlement and model policy to the server.

use codex_api::AccessPrograms;
use codex_features::Feature;
use codex_login::CodexAuth;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::turn_input::CyberAccessProgram;

/// Configured support for explicit Cyber programs on API-key requests.
#[derive(Clone, Copy, Debug)]
pub enum ApiKeyCyberAccessPrograms {
    UnsupportedProvider,
    Disabled,
    Enabled,
}

impl ApiKeyCyberAccessPrograms {
    /// Captures the same provider and feature policy used by ordinary model requests.
    pub fn from_config(config: &crate::config::Config) -> Self {
        if !config
            .model_provider
            .supports_cyber_access_programs(&config.model_provider_id)
        {
            Self::UnsupportedProvider
        } else if config.features.enabled(Feature::ApiKeyCyberAccessPrograms) {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

pub(crate) fn for_provider(
    config: &crate::config::Config,
    program: Option<CyberAccessProgram>,
) -> Option<CyberAccessProgram> {
    program.filter(|_| {
        config
            .model_provider
            .supports_cyber_access_programs(&config.model_provider_id)
    })
}

// Merge-safety anchor: recipient roles override incoming programs at the effective model boundary; Daybreak also requires provider Cyber capability and model support.
pub(crate) fn for_recipient_role(
    policy: Option<bool>,
    config: &crate::config::Config,
    model: &ModelInfo,
    incoming: Option<CyberAccessProgram>,
) -> Result<Option<CyberAccessProgram>> {
    match policy {
        None => Ok(for_provider(config, incoming)),
        Some(false) => Ok(for_provider(config, Some(CyberAccessProgram::Standard))),
        Some(true) => {
            if !config
                .model_provider
                .supports_cyber_access_programs(&config.model_provider_id)
            {
                return Err(CodexErr::InvalidRequest(format!(
                    "Daybreak is not supported by model provider `{}` for model `{}`.",
                    config.model_provider_id, model.slug,
                )));
            }
            model
                .available_access_programs
                .as_ref()
                .and_then(|programs| programs.daybreak())
                .map(Some)
                .ok_or_else(|| {
                    CodexErr::InvalidRequest(format!(
                        "Daybreak is not supported by model `{}`.",
                        model.slug,
                    ))
                })
        }
    }
}

/// Resolves an explicit program using the request's current authentication.
pub fn for_auth(
    auth: Option<&CodexAuth>,
    program: Option<CyberAccessProgram>,
    policy: ApiKeyCyberAccessPrograms,
) -> Result<Option<AccessPrograms>> {
    let Some(program) = program else {
        return Ok(None);
    };
    let Some(auth) = auth else {
        return Ok(None);
    };
    if auth.is_chatgpt_auth() {
        return Ok(Some(program.into()));
    }
    if !auth.is_api_key_auth() {
        return Ok(None);
    }
    match policy {
        ApiKeyCyberAccessPrograms::UnsupportedProvider => Ok(None),
        ApiKeyCyberAccessPrograms::Disabled => Err(CodexErr::InvalidRequest(
            "Cyber access programs are disabled for this API-key session.".to_owned(),
        )),
        ApiKeyCyberAccessPrograms::Enabled => Ok(Some(program.into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_model_provider_info::ModelProviderCapabilities;
    use codex_protocol::openai_models::ModelAccessPrograms;
    use pretty_assertions::assert_eq;

    #[tokio::test]
    async fn recipient_role_selects_native_daybreak_instead_of_incoming_program() {
        let config = crate::config::test_config().await;
        let mut model = codex_models_manager::test_support::construct_model_info_offline_for_tests(
            "test-model",
            &config.to_models_manager_config(),
        );
        for native in [
            CyberAccessProgram::DaybreakBlue,
            CyberAccessProgram::DaybreakRed,
        ] {
            model.available_access_programs = Some(ModelAccessPrograms {
                cyber: vec![native],
            });
            assert_eq!(
                for_recipient_role(
                    Some(true),
                    &config,
                    &model,
                    Some(CyberAccessProgram::Standard)
                )
                .expect("supported native program"),
                Some(native)
            );
            assert_eq!(
                for_recipient_role(Some(false), &config, &model, Some(native))
                    .expect("explicit standard"),
                Some(CyberAccessProgram::Standard)
            );
            assert_eq!(
                for_recipient_role(None, &config, &model, Some(native)).expect("inherit program"),
                Some(native)
            );
            assert_eq!(
                for_recipient_role(None, &config, &model, None).expect("inherit absence"),
                None
            );
        }
    }

    #[tokio::test]
    async fn recipient_role_rejects_unsupported_daybreak_without_fallback() {
        let mut config = crate::config::test_config().await;
        let mut model = codex_models_manager::test_support::construct_model_info_offline_for_tests(
            "test-model",
            &config.to_models_manager_config(),
        );
        for (provider_id, capability) in [("openai", None), ("custom", Some(true))] {
            config.model_provider_id = provider_id.to_owned();
            config.model_provider.capabilities =
                capability.map(|enabled| ModelProviderCapabilities {
                    cyber_access_programs: Some(enabled),
                    ..Default::default()
                });
            for programs in [
                None,
                Some(ModelAccessPrograms { cyber: Vec::new() }),
                Some(ModelAccessPrograms {
                    cyber: vec![CyberAccessProgram::Standard],
                }),
            ] {
                model.available_access_programs = programs;
                let error = for_recipient_role(
                    Some(true),
                    &config,
                    &model,
                    Some(CyberAccessProgram::Standard),
                )
                .expect_err("unsupported selection must fail");
                assert!(error.to_string().contains("Daybreak"));
                assert!(error.to_string().contains("test-model"));
            }
        }
    }

    #[tokio::test]
    async fn recipient_role_respects_provider_cyber_capability() {
        let mut config = crate::config::test_config().await;
        let mut model = codex_models_manager::test_support::construct_model_info_offline_for_tests(
            "test-model",
            &config.to_models_manager_config(),
        );
        model.available_access_programs = Some(ModelAccessPrograms {
            cyber: vec![CyberAccessProgram::DaybreakBlue],
        });

        config.model_provider_id = "custom".to_owned();
        config.model_provider.capabilities = Some(ModelProviderCapabilities {
            cyber_access_programs: Some(true),
            ..Default::default()
        });
        assert_eq!(
            for_recipient_role(
                Some(true),
                &config,
                &model,
                Some(CyberAccessProgram::Standard)
            )
            .expect("custom provider opted in"),
            Some(CyberAccessProgram::DaybreakBlue)
        );
        assert_eq!(
            for_recipient_role(
                None,
                &config,
                &model,
                Some(CyberAccessProgram::DaybreakBlue)
            )
            .expect("inherit program"),
            Some(CyberAccessProgram::DaybreakBlue)
        );
        assert_eq!(
            for_recipient_role(
                Some(false),
                &config,
                &model,
                Some(CyberAccessProgram::DaybreakBlue)
            )
            .expect("explicit standard"),
            Some(CyberAccessProgram::Standard)
        );

        for (provider_id, capability) in [
            ("custom", Some(false)),
            ("custom", None),
            ("openai", Some(false)),
        ] {
            config.model_provider_id = provider_id.to_owned();
            config.model_provider.capabilities =
                capability.map(|enabled| ModelProviderCapabilities {
                    cyber_access_programs: Some(enabled),
                    ..Default::default()
                });
            let error = for_recipient_role(Some(true), &config, &model, None)
                .expect_err("unsupported provider must reject forced Daybreak");
            assert!(error.to_string().contains("Daybreak"));
            assert!(error.to_string().contains(provider_id));
            assert!(error.to_string().contains("test-model"));
            assert_eq!(
                for_recipient_role(
                    None,
                    &config,
                    &model,
                    Some(CyberAccessProgram::DaybreakBlue)
                )
                .expect("unsupported provider filters inherited program"),
                None
            );
            assert_eq!(
                for_recipient_role(
                    Some(false),
                    &config,
                    &model,
                    Some(CyberAccessProgram::DaybreakBlue)
                )
                .expect("unsupported provider filters explicit standard"),
                None
            );
        }
    }
}
