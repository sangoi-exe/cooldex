//! Source-backed policies for fixed TUI configuration options.

use anyhow::bail;
use codex_config::types::DEFAULT_TERMINAL_RESIZE_REFLOW_FALLBACK_MAX_ROWS;
use codex_config::types::ResumeCwdMode;
use codex_config::types::SafetyBufferingChoice;
use codex_config::types::Tui;
use serde::Serialize;

use super::FixedOption;
use super::OptionPath;
use super::Policy;

pub(super) fn policies(candidates: &[FixedOption]) -> anyhow::Result<Vec<(OptionPath, Policy)>> {
    // Tui's derived Default is not its deserialized empty-table default.
    let defaults: Tui = toml::Value::Table(Default::default()).try_into()?;
    candidates
        .iter()
        .filter(|candidate| candidate.path.first().is_some_and(|part| part == "tui"))
        .map(|candidate| {
            let path: Vec<_> = candidate.path.iter().map(String::as_str).collect();
            let policy = match path.as_slice() {
                ["tui", "agents_overview_grouping"] => active(defaults.agents_overview_grouping)?,
                ["tui", "alternate_screen"] => active(defaults.alternate_screen)?,
                ["tui", "animations"] => commented(
                    defaults.animations,
                    "An explicit animation preference prevents the screen-reader probe from setting its detected default.",
                )?,
                ["tui", "app_server_mode"] => active(defaults.app_server_mode)?,
                ["tui", "auto_recap"] => active(defaults.auto_recap)?,
                ["tui", "copy_on_select"] => active(defaults.copy_on_select)?,
                ["tui", "copy_on_select_clear_selection"] => {
                    active(defaults.copy_on_select_clear_selection)?
                }
                ["tui", "default_hosts" | "model_availability_nux" | "presets"] => {
                    Policy::Excluded {
                        reason: "Per-project, per-model, and saved-preset state is not a global default.".into(),
                    }
                }
                ["tui", "disable_paste_burst"] => commented(
                    false,
                    "When unset, the legacy top-level setting still takes effect.",
                )?,
                ["tui", "effects", "effort"] => active(defaults.effects.effort)?,
                ["tui", "effects", "progress"] => active(defaults.effects.progress)?,
                ["tui", "effects", "shimmer"] => active(defaults.effects.shimmer)?,
                ["tui", "effects", "starfield"] => active(defaults.effects.starfield)?,
                ["tui", "effects", "title"] => active(defaults.effects.title)?,
                ["tui", "effects", "welcome"] => active(defaults.effects.welcome)?,
                ["tui", "fullscreen_transcript"] => active(defaults.fullscreen_transcript)?,
                ["tui", "keymap", _, _] => {
                    commented(
                        Vec::<String>::new(),
                        "Unset keeps fallback bindings and no custom override; an empty list explicitly unbinds this action.",
                    )?
                }
                // All current consumers use this value when the optional speed is absent.
                ["tui", "mouse_scroll_speed"] => active(1.0_f64)?,
                ["tui", "notification_condition"] => {
                    active(defaults.notification_settings.condition)?
                }
                ["tui", "notification_method"] => active(defaults.notification_settings.method)?,
                ["tui", "notifications"] => active(&defaults.notification_settings.notifications)?,
                ["tui", "pet"] => commented("disabled", "Unset does not preselect a pet.")?,
                ["tui", "pet_anchor"] => active(defaults.pet_anchor)?,
                ["tui", "question_esc_back"] => active(defaults.question_esc_back)?,
                ["tui", "raw_output_mode"] => active(defaults.raw_output_mode)?,
                ["tui", "rendering", "lists"] => active(defaults.rendering.lists)?,
                ["tui", "rendering", "math"] => active(defaults.rendering.math)?,
                ["tui", "rendering", "mermaid"] => active(defaults.rendering.mermaid)?,
                ["tui", "rendering", "tables"] => active(defaults.rendering.tables)?,
                ["tui", "resume_cwd"] => commented(
                    ResumeCwdMode::Current,
                    "Unset may prompt when the current and session directories differ.",
                )?,
                ["tui", "resume_from_last_compaction"] => {
                    active(defaults.resume_from_last_compaction)?
                }
                ["tui", "right_click_paste"] => active(defaults.right_click_paste)?,
                ["tui", "safety_buffering_auto_apply"] => {
                    active(defaults.safety_buffering_auto_apply)?
                }
                ["tui", "safety_buffering_last_choice"] => commented(
                    SafetyBufferingChoice::DismissAndKeepWaiting,
                    "Unset means no safety-buffering action has been remembered.",
                )?,
                ["tui", "screen_reader_detection_done"] => commented(
                    false,
                    "Either explicit boolean skips the one-time screen-reader detection.",
                )?,
                ["tui", "session_picker_view"] => {
                    active(defaults.session_picker_view.unwrap_or_default())?
                }
                ["tui", "show_server_version_notice"] => {
                    active(defaults.show_server_version_notice)?
                }
                ["tui", "show_tooltips"] => active(defaults.show_tooltips)?,
                ["tui", "status_line"] => commented(
                    Vec::<String>::new(),
                    "Unset uses the built-in status line; an explicit list is a custom selection.",
                )?,
                ["tui", "status_line_use_colors"] => active(defaults.status_line_use_colors)?,
                ["tui", "terminal_resize_reflow_max_rows"] => commented(
                    DEFAULT_TERMINAL_RESIZE_REFLOW_FALLBACK_MAX_ROWS,
                    "Unset selects a terminal-specific reflow limit; this example is the fallback limit.",
                )?,
                ["tui", "terminal_title"] => commented(
                    Vec::<String>::new(),
                    "Unset uses the built-in terminal title; an explicit list is a custom selection.",
                )?,
                ["tui", "theme"] => commented(
                    "dracula",
                    "Unset keeps automatic light/dark theme detection.",
                )?,
                ["tui", "vim_mode_default"] => active(defaults.vim_mode_default)?,
                _ => bail!("unclassified TUI config candidate: {}", candidate.path.join(".")),
            };
            Ok((candidate.path.clone(), policy))
        })
        .collect()
}

fn active(value: impl Serialize) -> anyhow::Result<Policy> {
    Ok(Policy::Active(toml::Value::try_from(value)?))
}

fn commented(value: impl Serialize, reason: &str) -> anyhow::Result<Policy> {
    Ok(Policy::Commented {
        example: toml::Value::try_from(value)?,
        reason: reason.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::super::finalize_options;
    use super::super::fixed_options;
    use super::super::render_finalized;
    use super::*;

    fn policy<'a>(policies: &'a [(OptionPath, Policy)], path: &[&str]) -> &'a Policy {
        &policies
            .iter()
            .find(|(candidate, _)| {
                candidate
                    .iter()
                    .map(String::as_str)
                    .eq(path.iter().copied())
            })
            .expect("TUI candidate must be classified")
            .1
    }

    #[test]
    fn current_tui_candidates_use_effective_empty_table_defaults() -> anyhow::Result<()> {
        let candidates = fixed_options()?;
        let policies = policies(&candidates)?;
        let empty: Tui = toml::from_str("")?;
        assert!(!Tui::default().show_tooltips);
        assert!(empty.show_tooltips);
        assert_eq!(
            policy(&policies, &["tui", "show_tooltips"]),
            &Policy::Active(toml::Value::Boolean(empty.show_tooltips)),
        );
        assert_eq!(
            policy(&policies, &["tui", "resume_from_last_compaction"]),
            &Policy::Active(toml::Value::Boolean(false)),
        );
        assert_eq!(
            policy(&policies, &["tui", "copy_on_select"]),
            &active(empty.copy_on_select)?,
        );
        assert_eq!(
            policy(&policies, &["tui", "session_picker_view"]),
            &active(empty.session_picker_view.unwrap_or_default())?,
        );
        assert!(matches!(
            policy(&policies, &["tui", "presets"]),
            Policy::Excluded { .. }
        ));
        assert!(!candidates.iter().any(|candidate| {
            candidate
                .path
                .starts_with(&["tui".into(), "presets".into()])
                && candidate.path.len() > 2
        }));
        Ok(())
    }

    #[test]
    fn presence_sensitive_preferences_remain_commented_in_rendered_toml() -> anyhow::Result<()> {
        let candidates: Vec<_> = fixed_options()?
            .into_iter()
            .filter(|candidate| candidate.path.first().is_some_and(|part| part == "tui"))
            .collect();
        let policies = policies(&candidates)?;
        for path in [
            &["tui", "animations"][..],
            &["tui", "screen_reader_detection_done"],
            &["tui", "disable_paste_burst"],
            &["tui", "status_line"],
            &["tui", "keymap", "vim_normal", "enter_insert"],
            &["tui", "keymap", "global", "toggle_vim_mode"],
        ] {
            assert!(matches!(policy(&policies, path), Policy::Commented { .. }));
        }
        let entries = finalize_options(&candidates, policies)?;
        let rendered = render_finalized(&entries)?;
        let document: toml::Table = toml::from_str(&rendered)?;
        let tui = document["tui"].as_table().expect("active TUI section");
        assert!(!tui.contains_key("animations"));
        assert!(!tui.contains_key("screen_reader_detection_done"));
        assert!(!tui.contains_key("disable_paste_burst"));
        assert!(!tui.contains_key("keymap"));
        assert_eq!(tui["resume_from_last_compaction"].as_bool(), Some(false));
        Ok(())
    }

    #[test]
    fn unknown_tui_paths_fail_instead_of_getting_a_generic_policy() {
        let candidate = FixedOption {
            path: vec!["tui".into(), "future_option".into()],
            schema: serde_json::json!({ "type": "boolean" }),
            feature: None,
        };
        let error = policies(&[candidate]).expect_err("unknown TUI path must fail");
        assert!(
            error
                .to_string()
                .contains("unclassified TUI config candidate")
        );
    }
}
