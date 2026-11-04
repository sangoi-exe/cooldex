use crate::CatalogModel;
use crate::ModelOrigin;
use crate::ModelsManagerConfig;
use crate::manager::ModelsManager;
use crate::manager::OpenAiModelsManager;
use crate::manager::RefreshStrategy;
use crate::manager::construct_model_info_from_candidates;
use crate::model_info;
use codex_protocol::openai_models::TruncationPolicyConfig;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::DEFAULT_HTTP_CLIENT_FACTORY;
use super::TestModelsEndpoint;
use super::openai_manager_for_tests;
use super::remote_model;

#[tokio::test]
async fn catalog_resolved_full_responses_exceptions_preserve_raw_and_unrelated_models() {
    let mut astra = remote_model("gpt-6-astra", "GPT-6 Astra", /*priority*/ 12);
    astra.use_responses_lite = true;
    let mut sol_6_1 = remote_model("gpt-6.1-sol", "GPT-6.1 Sol", /*priority*/ 11);
    sol_6_1.use_responses_lite = true;
    let mut sol = remote_model("gpt-5.6-sol", "GPT-5.6 Sol", /*priority*/ 10);
    sol.use_responses_lite = true;
    let mut terra = remote_model("gpt-5.6-terra", "GPT-5.6 Terra", /*priority*/ 9);
    terra.use_responses_lite = true;
    let mut luna = remote_model("gpt-5.6-luna", "GPT-5.6 Luna", /*priority*/ 8);
    luna.use_responses_lite = true;
    let mut unrelated = remote_model("gpt-5.6-codex", "GPT-5.6 Codex", /*priority*/ 7);
    unrelated.use_responses_lite = true;
    let candidates = [
        astra.clone(),
        sol_6_1.clone(),
        sol.clone(),
        terra.clone(),
        luna.clone(),
        unrelated.clone(),
    ];
    let config = ModelsManagerConfig::default();
    let manager = OpenAiModelsManager::new_without_cache(
        TestModelsEndpoint::with_command_auth(vec![Ok(candidates.to_vec())]),
        /*auth_manager*/ None,
    )
    .with_provider_catalog();
    assert_eq!(
        manager
            .raw_model_catalog(RefreshStrategy::Online, DEFAULT_HTTP_CLIENT_FACTORY)
            .await
            .models,
        candidates.to_vec()
    );

    let actual = [
        "gpt-6-astra",
        "gpt-6-astra-2026-10-11",
        "openai/gpt-6-astra-2026-10-11",
        "gpt-6.1-sol",
        "gpt-6.1-sol-2026-10-11",
        "openai/gpt-6.1-sol-2026-10-11",
        "gpt-5.6-sol",
        "gpt-5.6-sol-2026-07-20",
        "openai/gpt-5.6-sol-2026-07-20",
        "gpt-5.6-terra",
        "gpt-5.6-terra-2026-07-20",
        "openai/gpt-5.6-terra-2026-07-20",
        "gpt-5.6-luna",
        "gpt-5.6-luna-2026-07-20",
        "openai/gpt-5.6-luna-2026-07-20",
        "gpt-5.6-codex-2026-07-20",
    ]
    .map(|slug| {
        construct_model_info_from_candidates(slug, &candidates, ModelOrigin::Provider, &config)
    });

    let mut longer_match = remote_model("gpt-6-astra-custom", "Custom", /*priority*/ 1);
    longer_match.use_responses_lite = true;
    for slug in [
        "gpt-6-astra-custom-version",
        "openai/gpt-6-astra-custom-version",
    ] {
        let mut expected = longer_match.clone();
        expected.slug = slug.to_string();
        assert_eq!(
            construct_model_info_from_candidates(
                slug,
                &[astra.clone(), longer_match.clone()],
                ModelOrigin::Provider,
                &config,
            ),
            CatalogModel {
                model: expected.into(),
                origin: ModelOrigin::Provider,
            }
        );
    }

    let mut expected_astra = astra;
    expected_astra.use_responses_lite = false;
    let mut expected_astra_versioned = expected_astra.clone();
    expected_astra_versioned.slug = "gpt-6-astra-2026-10-11".to_string();
    let mut expected_astra_namespaced = expected_astra.clone();
    expected_astra_namespaced.slug = "openai/gpt-6-astra-2026-10-11".to_string();

    let mut expected_sol_6_1 = sol_6_1;
    expected_sol_6_1.use_responses_lite = false;
    let mut expected_sol_6_1_versioned = expected_sol_6_1.clone();
    expected_sol_6_1_versioned.slug = "gpt-6.1-sol-2026-10-11".to_string();
    let mut expected_sol_6_1_namespaced = expected_sol_6_1.clone();
    expected_sol_6_1_namespaced.slug = "openai/gpt-6.1-sol-2026-10-11".to_string();

    let mut expected_sol = sol;
    expected_sol.use_responses_lite = false;
    let mut expected_sol_versioned = expected_sol.clone();
    expected_sol_versioned.slug = "gpt-5.6-sol-2026-07-20".to_string();
    let mut expected_sol_namespaced = expected_sol.clone();
    expected_sol_namespaced.slug = "openai/gpt-5.6-sol-2026-07-20".to_string();

    let mut expected_terra = terra;
    expected_terra.use_responses_lite = false;
    let mut expected_terra_versioned = expected_terra.clone();
    expected_terra_versioned.slug = "gpt-5.6-terra-2026-07-20".to_string();
    let mut expected_terra_namespaced = expected_terra.clone();
    expected_terra_namespaced.slug = "openai/gpt-5.6-terra-2026-07-20".to_string();

    let mut expected_luna = luna;
    expected_luna.use_responses_lite = false;
    let mut expected_luna_versioned = expected_luna.clone();
    expected_luna_versioned.slug = "gpt-5.6-luna-2026-07-20".to_string();
    let mut expected_luna_namespaced = expected_luna.clone();
    expected_luna_namespaced.slug = "openai/gpt-5.6-luna-2026-07-20".to_string();

    assert_eq!(
        [
            manager.get_model_info("gpt-6-astra", &config).await,
            manager.get_model_info("gpt-6.1-sol", &config).await,
            manager.get_model_info("gpt-5.6-sol", &config).await,
            manager.get_model_info("gpt-5.6-terra", &config).await,
            manager.get_model_info("gpt-5.6-luna", &config).await,
            manager.get_model_info("gpt-5.6-codex", &config).await,
        ],
        [
            expected_astra.clone(),
            expected_sol_6_1.clone(),
            expected_sol.clone(),
            expected_terra.clone(),
            expected_luna.clone(),
            unrelated.clone(),
        ]
        .map(|model| CatalogModel {
            model: model.into(),
            origin: ModelOrigin::Provider,
        })
    );

    for slug in ["gpt-6-astra-2026-10-11", "openai/gpt-6-astra"] {
        assert_eq!(
            manager.get_model_info(slug, &config).await,
            CatalogModel {
                model: model_info::model_info_from_slug(slug).into(),
                origin: ModelOrigin::Synthetic,
            }
        );
    }

    let mut expected_unrelated = unrelated;
    expected_unrelated.slug = "gpt-5.6-codex-2026-07-20".to_string();

    assert_eq!(
        actual,
        [
            expected_astra,
            expected_astra_versioned,
            expected_astra_namespaced,
            expected_sol_6_1,
            expected_sol_6_1_versioned,
            expected_sol_6_1_namespaced,
            expected_sol,
            expected_sol_versioned,
            expected_sol_namespaced,
            expected_terra,
            expected_terra_versioned,
            expected_terra_namespaced,
            expected_luna,
            expected_luna_versioned,
            expected_luna_namespaced,
            expected_unrelated,
        ]
        .map(|model| CatalogModel {
            model: model.into(),
            origin: ModelOrigin::Provider,
        })
    );
    assert_eq!(
        manager
            .raw_model_catalog(RefreshStrategy::InMemory, DEFAULT_HTTP_CLIENT_FACTORY)
            .await
            .models,
        candidates.to_vec()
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
