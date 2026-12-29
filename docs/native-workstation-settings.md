# Workstation PRD · Settings, policy and feature availability

[Product decisions and exact references](native-workstation-prd.md#reference-frame) · [Commands](native-workstation-commands.md) · [Interactions](native-workstation-interactions.md) · [Runtime](native-workstation-runtime.md)

**Recommendation:** let the window explain what applies, where it came from and when a change takes effect. A flat editor for every schema key would combine unrelated owners, display private state and offer controls that cannot work. The settings view should separate **this window**, **this conversation**, **new conversations** and **managed or external settings**. Make read-only state useful: show the effective value, a safe source label, any overriding requirement and the next supported action.

## User-facing preferences

Both panels declare five sections. F has 17 rows. M has 21 unconditional rows and up to two conditional rows. This is the settings panel, not the full configuration model.

| Section | Present in both | Additional M surfaces | Native recommendation and test |
|---|---|---|---|
| Appearance | Theme, Effects, Tips, Status line colors, Status line display, Terminal title display | No additional row | **Adapt.** Let the operator scale type and preview status and title content. Effects cannot obscure focus or errors. Cancel restores the prior appearance. |
| Notifications | Notifications, Notify when, Test notification | No additional row | **Adapt.** Distinguish completion and approval, always vs unfocused, and a delayed test. Event-specific filters take precedence over a blanket toggle. Explain disabled controls. |
| Input | Keyboard shortcuts, Start in Vim mode, Paste detection | Mouse scroll speed | **Adapt.** Show conflicts, inactive bindings and restore defaults. Both schemas have mouse speed, even though only M's panel exposes it. Native paste does not need to guess a terminal burst. Defer Vim. |
| Sessions | Automatic recaps, Session picker layout, Resume directory | Model providers and Reasoning summary for new chats; Collapse turn details only with owned transcript; Auto-close Command Center only with workspace | **Native.** Separate comfortable/dense views and ask/current/saved directory, subject to availability. A change to new-chat provider or summary (auto, concise, detailed, none) must not rewrite an open conversation. **Later** for workspace-only controls. |
| Text selection | Copy on select, Deselect after copy | Right-click paste | **Adapt.** Distinguish automatic, enabled and disabled. Clear only after successful automatic copy. Explain unavailable clipboard operations, including platform-dependent right-click behavior. |

Sources: `tui/src/config_panel/{mod,toggle}.rs` and `tui/src/app/config_panel.rs`. Availability can differ with the connected server, local settings, platform and current mode.

## Authority before editing

- **Configuration.** Both loaders document package defaults → managed preferences → system → enterprise cloud fragments → user file → selected `<name>.config.toml` → current, ancestor and repository layers → runtime/UI overrides. Project layers depend on trust. File existence does not establish admission. Resolve per target; a server and a window need not use the same home.
- **Requirements.** System, cloud, legacy managed and administrator requirements compose separately. Hooks, rules, deny-read permissions and remote sandbox fields have special handling. A later preference cannot turn a forbidden choice into an allowed one. Do not invent a client-side merge algorithm.
- **F instruction sources.** Root developer override, valid nonempty developer file, then inline text are distinct. Global project-instruction opt-out does not disable repository documents. A missing explicitly selected profile fails; configuration and permission profiles differ. A project can opt out of globally inherited writable roots without revoking unrelated grants. Show explicit trust separately from a default.
- **F extension settings.** `config-extensions.toml` owns per-skill and individual plugin settings. Ordered skill rules, plugin defaults, specific overrides, allowed sources, installation and optional automatic sync are separate facts. F starts discovered skills disabled and requires opt-in for source-enabled plugins. M starts with an empty set of disabled skill paths and preserves source plugin enablement when configuration is absent. Both bundled-skill switches default to true; that does not settle individual activation. See `config/src/{skills_config,types}.rs` and `core-plugins/src/loader.rs`.
- **Change flow.** Read the owner's effective configuration and constraints. Display the affected target and lifetime. Apply only an authorized edit via that owner. Re-read the value; on refusal, retain the previous effective state and the unsaved intent. Distinguish applied, saved for later, restart required, rejected and changed elsewhere. Never copy a secret, hidden prompt or unredacted auth configuration into the inspector.

A useful proof is a managed denial over a different user preference and an untrusted project override. The inspector must explain both, show the effective decision, and leave the source files unchanged when the operator cancels. Repeat after changing backend. A grey switch with no explanation fails this requirement.

Sources: `config/src/loader/mod.rs`, `config/src/config_requirements.rs`, `config/src/config_toml.rs`, `core/src/config/edit.rs`, `app-server/src/config_manager_service.rs` and F repository-root `docs/cooldex-runtime.md`, “Root instructions, effective configuration and profiles”.

## Configuration coverage

`ConfigToml` has 106 F / 109 M public fields. The generated `core/config.schema.json` exposes 103 F / 106 M top-level keys, of which 99 are common. Both skip `js_repl_node_path`, `js_repl_node_module_dirs` and `experimental_thread_store_endpoint` in the schema. **Delegate** these internal inputs; do not infer that a JavaScript REPL is active. The following groups account for the keys, not every nested value or valid combination.

| Common function | Top-level keys | Treatment | Acceptance or boundary |
|---|---|---|---|
| Model and cost | `model`, `model_provider`, `model_providers`, `model_catalog_json`, `model_reasoning_effort`, `model_reasoning_summary`, `model_verbosity`, `personality`, `service_tier`, `daybreak` | Native | Show provider, model, effort, summary and tier offered for this target. A blocked tier must not silently select another. Show the verified effective setting after a change. |
| Context and output | `model_context_window`, `model_auto_compact_token_limit`, `model_auto_compact_token_limit_scope`, `model_post_turn_compact_threshold_percent`, `compact_prompt`, `experimental_compact_prompt_file`, `tool_output_token_limit` | Delegate | The runtime owns budget, automatic and explicit compaction, and truncation. Distinguish a summarized context from a shortened display. |
| Instruction assembly | `instructions`, `developer_instructions`, `model_instructions_file`, `include_apps_instructions`, `include_collaboration_mode_instructions`, `include_environment_context`, `include_environment_context_time`, `include_permissions_instructions` | Delegate | Show admitted sources in precedence order, not a client-constructed system prompt. A permission description is not a grant. |
| Project discovery | `projects`, `project_root_markers`, `project_doc_fallback_filenames`, `project_doc_max_bytes` | Delegate | Show detected root, document limits and trust outcome. Re-evaluate when the working directory changes. |
| Profiles and switches | `profile`, `profiles`, `features`, `suppress_unstable_features_warning` | Adapt | Expose selected profile and effective gates, including managed constraints. An absent explicit profile must not become a default one in F. |
| Permissions | `approval_policy`, `approvals_reviewer`, `default_permissions`, `permissions`, `sandbox_mode`, `sandbox_workspace_write`, `windows` | Native | Inspect effective approvals, named permissions, sandbox and write roots. Display unsupported or managed values without offering a less restrictive path. |
| Execution and tools | `allow_login_shell`, `shell_environment_policy`, `background_terminal_max_timeout`, `experimental_use_unified_exec_tool`, `tools`, `tool_suggest`, `web_search`, `file_opener` | Delegate | Show working directory, execution owner, available tools and search policy. Distinguish local reveal from a remote path. Keep shell environment values private. |
| Agents and knowledge | `agents`, `orchestrator`, `goals`, `memories`, `hide_agent_reasoning`, `show_raw_agent_reasoning` | Adapt | Expose the runtime's authorized task tree, memory status and available summaries. The `goals` key is reference only; do not provide a native goal setting. A display switch cannot manufacture unavailable reasoning or bypass privacy. |
| Tools and distribution | `hooks`, `skills`, `apps`, `apps_mcp_product_sku`, `marketplaces`, `plugins` | Delegate | Report configured, installed, enabled, trusted and available separately. A disabled extension cannot appear as usable merely because it is installed. |
| MCP | `mcp_servers`, `mcp_enterprise_managed_auth`, `mcp_oauth_callback_port`, `mcp_oauth_callback_url`, `mcp_oauth_credentials_store`, `mcp_optional_startup_grace_ms` | Delegate | Explain startup, pending or failed auth, and connection state. Never surface secret values or treat a callback endpoint as a tool. |
| Host and interaction | `tui`, `desktop`, `disable_paste_burst`, `notify`, `notice` | Adapt | Classify terminal-only settings, native preferences and one-time notices separately. An external notification command is not an OS notification toggle. |
| Desktop automation | `browser_use`, `computer_use` | Later | Separate application access from observation or control of a private desktop. Require explicit target and capability before presenting controls. |
| Account and endpoints | `forced_chatgpt_workspace_id`, `forced_login_method`, `cli_auth_credentials_store`, `chatgpt_base_url`, `openai_base_url`, `cloud`, `responses_api_metadata` | Delegate | Identify the active workspace, sign-in route, endpoint class and constraints. A shared cloud setting is not a Cloud Tasks product or permission to transmit metadata. |
| Storage and lifetime | `allow_symlinked_codex_home`, `history`, `experimental_thread_store`, `sqlite_home`, `log_dir`, `ghost_snapshot`, `thread_unload_delay_secs` | Delegate | Explain local vs service history, retention, unloading and eligible recovery. No raw database writes, log replay or silent migration. |
| Operations and telemetry | `analytics`, `feedback`, `otel`, `check_for_update_on_startup` | Delegate | Show reporting and update policy. Require an explicit operator action for any optional report. A version check is not an installation. |
| Audio and realtime | `audio`, `realtime`, `experimental_realtime_start_instructions`, `experimental_realtime_webrtc_call_base_url`, `experimental_realtime_ws_backend_prompt`, `experimental_realtime_ws_base_url`, `experimental_realtime_ws_model`, `experimental_realtime_ws_startup_context` | Out | Retain the distinction between source, server support and the unsupported Cooldex voice product. No audio dependency follows from inventory. |

| Tree-specific top-level keys | Tree | Treatment and consequence |
|---|---|---|
| `developer_instructions_file`, `include_global_agents_md` | F | **Delegate.** Show admitted source and scope. Do not treat an absent global document as permission to ignore a project document. |
| `responses_format` | F | **Delegate.** Report the owner's format. Do not map this by spelling to M's structured `responses`. |
| `whatsapp` | F | **Later.** Separate private service status and routing from ordinary chat settings. |
| `auto_review`, `plan_mode_reasoning_effort`, `review_model` | M | **Out** as new client modes. Respect actual backend restrictions and distinguish ordinary review or checklist use. |
| `oss_provider` | M | **Out** for retired local-provider bootstrap. Generic configured providers are a separate supported concept. |
| `code_mode`, `responses`, `rollout_trace` | M | **Delegate.** Do not project M's configuration layout onto F's host, transport or history. Absence of a top-level key is not absence of a runtime capability. |

### TUI namespace

The `Tui` definition has 36 F / 41 M keys, 32 common. Terminal behavior and persisted client state are inputs to evaluate, not a settings migration plan.

| Common function | Keys under `tui` | Treatment | Acceptance or boundary |
|---|---|---|---|
| Presentation | `animations`, `effects`, `theme`, `show_tooltips`, `status_line`, `status_line_use_colors`, `terminal_title` | Adapt | Map information hierarchy to native typography, a quiet status strip and optional effects. Avoid terminal width assumptions. |
| Editor and picker | `keymap`, `presets`, `question_esc_back`, `default_hosts`, `agents_overview_grouping`, `auto_recap`, `session_picker_view`, `resume_cwd` | Adapt | Preserve purpose and effective scope. Confirm the correct target and return focus after a picker, question or shortcut change. |
| Text input and alerts | `copy_on_select`, `copy_on_select_clear_selection`, `disable_paste_burst`, `mouse_scroll_speed`, `notifications`, `notification_condition`, `notification_method` | Adapt | Use actual OS capabilities. Do not clear selection after a failed copy. A notification preference cannot give an external program new rights. |
| Modal editor | `vim_mode_default` | Later | Enable only after the full mode can be shown and exited reliably. |
| Terminal rendering | `alternate_screen`, `raw_output_mode`, `rendering`, `terminal_resize_reflow_max_rows` | Out | Do not emulate terminal buffer controls. The native plain-text view and reflow meet the reading need without changing the TUI. |
| Decoration and remembered state | `pet`, `pet_anchor`, `model_availability_nux`, `screen_reader_detection_done`, `show_server_version_notice` | Out | Treat these as unrelated cosmetics or client-specific state. Do not import dismissed notices or infer accessibility needs from another client. |

- **F only:** `app_server_mode`, `resume_from_last_compaction`, `safety_buffering_auto_apply`, `safety_buffering_last_choice`. **Delegate** connection, fixed-history selection and remembered safety choices. A new window must not silently reset, reinterpret or share those choices with another service.
- **M only:** `close_command_center_on_chat_switch`, `collapse_turn_details`, `default_cloud_environments`, `fullscreen_transcript`, `max_conversation_width`, `recap_2026_seen`, `right_click_paste`, `sidebar_width_percent`, `status_line_provider`. **Adapt** layout, reading and clipboard needs. **Later** for advanced workspaces. **Out** for inherited campaign state or cloud defaults. Do not write terminal preferences to customize the native window.

### Managed requirements

Both `ConfigRequirementsToml` structures include 46 shared public fields. M has five more: `gateway`, `allowed_model_providers`, `allow_local`, `workspace_announcements` and `workload_grants`. **Delegate all enforcement.** Show where a restriction affects a proposed action. A requirement name is not evidence that a given build evaluates it or that an apparently related product is active.

<details>
<summary>Shared requirements: exact source names</summary>

`config_server`, `allowed_login_methods`, `allowed_chatgpt_workspaces`, `cli_auth_credentials_store`, `chatgpt_base_url`, `sqlite_home`, `unsafe_enforce_sqlite_journal_mode`, `log_dir`, `model_catalog_json`, `model_provider`, `model_providers`, `check_for_update_on_startup`, `allow_login_shell`, `feedback`, `allowed_approval_policies`, `allowed_approvals_reviewers`, `allowed_sandbox_modes`, `allowed_permission_profiles`, `default_permissions`, `remote_sandbox_config`, `allowed_web_search_modes`, `allow_managed_hooks_only`, `allow_browser_and_computer_use`, `allow_appshots`, `allow_remote_control`, `computer_use`, `browser_use`, `in_app_browser`, `windows`, `feature_requirements`, `hooks`, `mcp_servers`, `plugins`, `marketplaces`, `otel`, `apps`, `rules`, `enforce_residency`, `network`, `application`, `permissions`, `auto_review`, `models`, `additional_developer_instructions`, `guardian_policy_config`, `guardian_extra_policy`.

</details>

## Feature declarations are not the menu

The compiled source registry `FEATURES` in `features/src/lib.rs` declares 192 F / 266 M unique keys, 190 common and 268 in union. A stage is not an effective value. Stable can be off. Removed can mean obsolete or always on. Development does not establish availability. M marks all 266 entries General in this snapshot; backend, policy and product gates still matter.

| Stage on Linux, macOS and Windows | F | M | Treatment |
|---|---:|---:|---|
| Stable | 64 | 88 | **Delegate.** Only surface an enabled, applicable capability with a product job. |
| Experimental | 5 | 4 | **Open.** Identify the experiment, actual scope and effect before offering any opt-in. |
| Under development | 76 | 117 | **Later.** Require working behavior at the selected owner. Do not advertise a declaration. |
| Deprecated | 3 | 4 | **Out** as new preferences. Inspect whether the capability still exists independently. |
| Removed | 44 | 53 | **Out** as switches. Do not recreate a compatibility control. |

The four common experiments are `login_shell_package_path`, `network_proxy`, `respect_system_proxy` and `prevent_idle_sleep`. Other platforms classify the last one as under development. F's extra experiment `analytics_plan_history` is removed in M; M describes history as always available. This does not add a fixed slash command.

### Differences that matter

- Only F declares `hosted_search_policy` and `plugin_auto_sync`. Both default off but have different stages. Hosted search policy is not the standalone web tool. Auto-sync is not explicit plugin activation.
- M moves nine shared development entries to stable, including multiple backends, status extensions, catalog context, shared MCP connections and image budgeting. Use the **selected runtime**, not the more favorable stage. Check the behavior after changing host, model or permissions.
- M classifies `multi_agent` as deprecated and `daemon_auto_start` as stable, while F marks them stable and removed, respectively. Neither predicts whether a particular client is using V2 or owns a service. M removes `plugin_discovery_prefetch` and `skill_search` as switches. Do not infer that discovery was removed.
- M's 76 exclusive keys include workspace, rooms, pets, gateway, executor, context, tool delivery, Guardian, migration and media surfaces. Inspect the associated [runtime decisions](native-workstation-runtime.md) before selecting one. In particular, M's removed `code_mode_host_grpc` is not a request to restore a transport selector in F.

<details>
<summary>All canonical feature keys by F/M stage pair (— means absent)</summary>

“Development” means under development. This cross-check accounts for each canonical entry once. The product treatment above governs the switch; the other inventories govern its underlying function.

| F | M | Count | Keys |
|---|---|---:|---|
| Stable | Stable | 60 | `api_key_cyber_access_programs`, `api_key_model_discovery`, `apps`, `auth_elicitation`, `bedrock_setup_wizard`, `browser_annotation_api`, `browser_use`, `browser_use_external`, `browser_use_full_cdp_access`, `cli_daybreak`, `code_mode_host`, `code_mode_interrupt`, `compaction_image_budget`, `computer_use`, `content_item_kinds`, `deferred_tool_world_state`, `enable_request_compression`, `fast_mode`, `gcp_setup_wizard`, `goals`, `guardian_approval`, `guardian_reuse_parent_compaction`, `hooks`, `image_generation`, `in_app_browser`, `in_app_chat`, `in_app_dictation`, `in_app_local_automation`, `in_app_updates`, `in_app_voice`, `incremental_exec_tools`, `incremental_tools`, `mcp_lazy_stdio_startup`, `mcp_oauth_refresh_coordination`, `memories`, `mentions_v2`, `multi_agent_v2`, `plugin_sharing`, `plugins`, `prediction_preserve_parent_tools`, `reasoning_effort_override`, `recommended_plugins`, `remote_plugin`, `retain_client_tool_outputs`, `secret_auth_storage`, `shell_snapshot`, `shell_tool`, `skill_mcp_dependency_install`, `sleep_tool`, `suppress_model_change_announcements`, `system_proxy_fallback`, `tool_call_mcp_elicitation`, `tool_suggest`, `ultrafast_mode`, `unbounded_connection_retries`, `unified_exec`, `unified_exec_tty`, `view_image`, `workspace_dependencies`, `write_stdin_approval` |
| Stable | Deprecated | 1 | `multi_agent` |
| Stable | Removed | 2 | `plugin_discovery_prefetch`, `skill_search` |
| Stable | — | 1 | `plugin_auto_sync` |
| Experimental | Experimental | 4 | `login_shell_package_path`, `network_proxy`, `prevent_idle_sleep`, `respect_system_proxy` |
| Experimental | Removed | 1 | `analytics_plan_history` |
| Development | Stable | 9 | `code_mode_host_output_truncation`, `concurrent_reasoning_summaries`, `mcp_connection_sharing`, `model_catalog_in_context`, `omit_skill_descriptions`, `tui_extensions_statusline`, `tui_multi_backend`, `unified_image_budget`, `untrusted_as_tool_output` |
| Development | Development | 66 | `agent_message_board`, `agent_message_board_mcp`, `app_server_websocket_compression`, `apply_patch_streaming_events`, `apps_early_resource_discovery`, `artifact`, `async_compaction`, `chronicle`, `cli_resume_account_check`, `code_mode`, `code_mode_only`, `code_mode_only_strict_3p_tools`, `code_mode_prewarm`, `code_mode_tool_search`, `codex_apps_mcp_2026_07_28`, `context_management`, `credential_masking`, `critical_path_timing`, `current_time_reminder`, `cwd_relative_turn_diffs`, `default_mode_request_user_input`, `defer_mailbox_preemption`, `deferred_executor`, `enable_mcp_apps`, `exec_permission_approvals`, `executed_tool_call_metadata`, `executor_capability_discovery`, `executor_capability_discovery_v2`, `guardian_root_handoff_context`, `guardianv3`, `image_generation_animation`, `image_resize_notice`, `instant_interrupt`, `interrupt_on_cancel`, `local_thread_store_compression`, `mcp_2026_07_28`, `mcp_tool_list_changed`, `multi_agent_v2_dynamic_tools`, `multi_env_copy_file`, `non_prefixed_mcp_tool_names`, `nonfatal_clock_read_errors`, `omit_app_server_notification_media`, `output_token_replay`, `powershell_shell_version`, `prefer_mxc`, `psp`, `request_permissions_tool`, `retain_client_developer_messages`, `rollout_budget`, `runtime_agent_instances`, `runtime_metrics`, `send_message_to_user_async`, `shell_snapshot_v2`, `simplified_selection_hints`, `skill_catalog_deltas`, `skip_host_skill_discovery`, `standalone_web_search`, `step_model_switching`, `subagent_default_context_limits`, `subagent_thread_environments`, `terminal_visualization_instructions`, `token_budget`, `use_agent_identity`, `use_xaa`, `wake_on_agent_messages`, `windows_sandbox_service` |
| Development | — | 1 | `hosted_search_policy` |
| Deprecated | Deprecated | 3 | `use_legacy_landlock`, `web_search_cached`, `web_search_request` |
| Removed | Stable | 1 | `daemon_auto_start` |
| Removed | Removed | 43 | `apply_patch_freeform`, `apply_patch_preserve_line_endings`, `apps_mcp_path_override`, `code_mode_buffered_exec`, `code_mode_tool_description_first`, `codex_git_commit`, `collaboration_modes`, `elevated_windows_sandbox`, `enable_fanout`, `experimental_windows_sandbox`, `image_detail_original`, `item_ids`, `js_repl`, `js_repl_tools_only`, `local_thread_store_shared_compression`, `personality`, `plugin_hooks`, `realtime_conversation`, `remote_compaction_v2`, `remote_control`, `remote_models`, `request_rule`, `resize_all_images`, `responses_websockets`, `responses_websockets_v2`, `search_tool`, `send_async_message`, `shell_zsh_fork`, `skill_env_var_dependency_prompt`, `sqlite`, `stable_environment_tools`, `steer`, `terminal_resize_reflow`, `tool_search`, `tool_search_always_defer_mcp_tools`, `transcript_v2`, `tui_app_server`, `unavailable_dummy_tools`, `undo`, `unified_exec_zsh_fork`, `use_linux_sandbox_bwrap`, `workspace_owner_usage_nudge`, `worktrees` |
| — | Stable | 18 | `command_sessions_world_state`, `daemon_updates`, `defer_async_user_messaging`, `defer_goal_tools`, `external_agent_memory_import`, `gateway_setup_wizard`, `guardian_include_additional_context`, `hide_model_catalog_in_context`, `incremental_tools_legacy`, `mcp_shared_repl_cwd`, `model_catalog_lookup`, `pets`, `pets_creation`, `proactive_audio_history_trimming`, `statsig_gates`, `truncate_mcp_arguments`, `tui_workspace`, `web_search_indexed_default` |
| — | Development | 51 | `additional_context_getter`, `apps_resource_links`, `async_compaction_root_only`, `backend_first_thread_delete`, `background_paginated_rollout_migration`, `catalog_apps_instructions`, `chatgpt_account_switching`, `code_mode_all_tools_schema`, `code_mode_mcp_result_dedup`, `code_mode_schema_composition`, `compact_filesystem_context`, `compress_skill_paths`, `config_tools`, `connector_tool_result_passthrough`, `daybreak_program_propagation`, `defer_current_time_tool`, `defer_image_generation`, `direct_tool_namespace_updates`, `executor_plugin_reconciliation`, `file_backed_tool_audio`, `file_image_token_accounting`, `guardian_audio_transcription`, `guardian_conversation_history_tools`, `guardian_denial_reconsideration`, `guardian_enhanced_node_repl_transcripts`, `guardian_native_multi_agent_history`, `guardian_nested_approval_context`, `guardian_node_repl_transcript_images`, `guardian_recorded_items`, `guardian_trust_orchestrator_connectors`, `guardianv2`, `guardianv2_decisions_comparison`, `guardianv3.shadow_enabled`, `host_skills_read`, `image_generation_minimal_rewrite`, `image_generation_prompt_guidance`, `mcp_direct_call_mixed_output`, `mcp_refresh_reason_telemetry`, `multi_environment_mcp`, `omit_tool_namespace_descriptions`, `pathless_host_skills`, `per_environment_context`, `prefer_search_mcp`, `realtime_frames_local`, `restored_history_prewarm`, `reuse_executor_config_for_mcp`, `rollout_image_blobs`, `safe_image_decoder`, `truthful_environment_status`, `tui_dots`, `utc_environment_date` |
| — | Removed | 7 | `code_mode_host_grpc`, `defer_environment_context`, `external_migration`, `guardian_ext`, `guardian_native_action_framing`, `guardianv2.thread_context`, `multi_agent_mode` |

</details>

The generated `features` object has 202 F / 274 M property names. Both include the same eleven additional top-level spellings relative to canonical registration: `codex_hooks`, `collab`, `connectors`, `enable_experimental_windows_sandbox`, `experimental_use_unified_exec_tool`, `imagegenext`, `memory_tool`, `request_permissions`, `telepathy`, `tool_registry`, `web_search`. Conversely `artifact` is not a top-level feature property in either schema; M's dotted `guardianv2.thread_context` and `guardianv3.shadow_enabled` are not literal top-level feature property names either. This is a name-level comparison, not evidence that a nested setting is invalid. **Out** for new aliases or a schema-derived menu. See `config/src/schema.rs` and `features/src/{lib,legacy,feature_configs}.rs`. No personal configuration, private rollout, service, entitlement or live account was used for this inventory.
