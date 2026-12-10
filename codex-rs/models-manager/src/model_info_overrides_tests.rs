use crate::ModelOrigin;
use crate::ModelsManagerConfig;
use crate::manager::ModelsManager;
use crate::manager::RefreshStrategy;
use codex_protocol::config_types::ResponsesFormat;
use codex_protocol::openai_models::ModelsResponse;
use codex_protocol::openai_models::TruncationPolicyConfig;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::DEFAULT_HTTP_CLIENT_FACTORY;
use super::TestModelsEndpoint;
use super::openai_manager_for_tests;
use super::remote_model;
use super::static_manager_for_tests;

#[tokio::test]
async fn catalog_responses_format_preserves_effective_metadata_and_raw_catalog() {
    let mut astra = remote_model("gpt-6-astra", "GPT-6 Astra", /*priority*/ 1);
    astra.use_responses_lite = true;
    let mut full_model = remote_model("model-full", "Full", /*priority*/ 2);
    full_model.use_responses_lite = false;
    let candidates = vec![astra.clone(), full_model.clone()];
    let manager = static_manager_for_tests(ModelsResponse {
        models: candidates.clone(),
    });
    assert_eq!(
        manager
            .raw_model_catalog(RefreshStrategy::InMemory, DEFAULT_HTTP_CLIENT_FACTORY)
            .await
            .models,
        candidates
    );

    for config in [
        ModelsManagerConfig::default(),
        ModelsManagerConfig {
            responses_format: ResponsesFormat::Catalog,
            ..Default::default()
        },
    ] {
        for (slug, metadata) in [
            ("gpt-6-astra", &astra),
            ("openai/gpt-6-astra-version", &astra),
            ("model-full", &full_model),
        ] {
            let mut expected = metadata.clone();
            expected.slug = slug.to_string();
            let resolved = manager.get_model_info(slug, &config).await;
            assert_eq!(resolved.model.as_ref(), &expected);
            assert_eq!(resolved.origin, ModelOrigin::ExplicitConfig);
        }
    }

    let forced = ModelsManagerConfig {
        responses_format: ResponsesFormat::Full,
        ..Default::default()
    };
    assert!(
        !manager
            .get_model_info("gpt-6-astra", &forced)
            .await
            .use_responses_lite
    );
    assert_eq!(
        manager
            .raw_model_catalog(RefreshStrategy::InMemory, DEFAULT_HTTP_CLIENT_FACTORY)
            .await
            .models,
        candidates
    );
}

#[tokio::test]
async fn forced_responses_formats_override_catalog_and_synthetic_defaults() {
    let mut lite_model = remote_model("model-lite", "Lite", /*priority*/ 1);
    lite_model.use_responses_lite = true;
    let mut full_model = remote_model("model-full", "Full", /*priority*/ 2);
    full_model.use_responses_lite = false;
    let candidates = vec![lite_model, full_model];
    let manager = static_manager_for_tests(ModelsResponse {
        models: candidates.clone(),
    });

    for (format, slug, expected_lite, expected_origin) in [
        (
            ResponsesFormat::Lite,
            "model-full",
            true,
            ModelOrigin::ExplicitConfig,
        ),
        (
            ResponsesFormat::Full,
            "model-lite",
            false,
            ModelOrigin::ExplicitConfig,
        ),
        (
            ResponsesFormat::Lite,
            "unknown-model",
            true,
            ModelOrigin::Synthetic,
        ),
        (
            ResponsesFormat::Full,
            "unknown-model",
            false,
            ModelOrigin::Synthetic,
        ),
    ] {
        let config = ModelsManagerConfig {
            responses_format: format,
            ..Default::default()
        };
        let resolved = manager.get_model_info(slug, &config).await;
        assert_eq!(
            resolved.use_responses_lite, expected_lite,
            "{format:?}: {slug}"
        );
        assert_eq!(resolved.origin, expected_origin);
    }
    for config in [
        ModelsManagerConfig::default(),
        ModelsManagerConfig {
            responses_format: ResponsesFormat::Catalog,
            ..Default::default()
        },
    ] {
        let synthetic = manager.get_model_info("unknown-model", &config).await;
        assert!(!synthetic.use_responses_lite);
        assert_eq!(synthetic.origin, ModelOrigin::Synthetic);
    }
    assert_eq!(
        manager
            .raw_model_catalog(RefreshStrategy::InMemory, DEFAULT_HTTP_CLIENT_FACTORY)
            .await
            .models,
        candidates
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_model_info_without_tool_output_override() {
    let codex_home = TempDir::new().expect("create temp dir");
    let config = ModelsManagerConfig::default();
    let manager = openai_manager_for_tests(
        codex_home.path().to_path_buf(),
        TestModelsEndpoint::new(Vec::new()),
    );

    let model_info = manager.get_model_info("unknown-model", &config).await;

    assert_eq!(
        model_info.truncation_policy,
        TruncationPolicyConfig::bytes(/*limit*/ 10_000)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_model_info_with_tool_output_override() {
    let codex_home = TempDir::new().expect("create temp dir");
    let config = ModelsManagerConfig {
        tool_output_token_limit: Some(123),
        ..Default::default()
    };
    let manager = openai_manager_for_tests(
        codex_home.path().to_path_buf(),
        TestModelsEndpoint::new(Vec::new()),
    );

    let model_info = manager.get_model_info("gpt-5.5", &config).await;

    assert_eq!(
        model_info.truncation_policy,
        TruncationPolicyConfig::tokens(/*limit*/ 123)
    );
}
