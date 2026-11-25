use super::*;
use clap::CommandFactory;
use pretty_assertions::assert_eq;

#[test]
fn top_cli_parses_resume_prompt_after_config_flag() {
    const PROMPT: &str = "echo resume-with-global-flags-after-subcommand";
    let cli = TopCli::parse_from([
        "codex-exec",
        "resume",
        "--strict-config",
        "--last",
        "--json",
        "--model",
        "gpt-5.2-codex",
        "--config",
        "reasoning_level=xhigh",
        "--dangerously-bypass-approvals-and-sandbox",
        "--skip-git-repo-check",
        PROMPT,
    ]);
    let mut inner = cli.inner;
    inner
        .config_overrides
        .prepend_root_overrides(cli.config_overrides);

    let Some(codex_exec::Command::Resume(args)) = inner.command.as_ref() else {
        panic!("expected resume command");
    };
    let effective_prompt = args.prompt.clone().or_else(|| {
        if args.last {
            args.session_id.clone()
        } else {
            None
        }
    });
    assert_eq!(effective_prompt.as_deref(), Some(PROMPT));
    assert_eq!(inner.config_overrides.raw_overrides.len(), 1);
    assert_eq!(
        inner.config_overrides.raw_overrides[0],
        "reasoning_level=xhigh"
    );
    assert!(inner.strict_config);
}

#[test]
fn top_cli_retired_manual_review_is_not_a_command() {
    let command = TopCli::command();
    assert!(command.find_subcommand("resume").is_some());
    assert!(command.find_subcommand("review").is_none());

    let help =
        TopCli::try_parse_from(["codex-exec", "--help"]).expect_err("help should short-circuit");
    assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
    assert!(
        help.to_string()
            .lines()
            .all(|line| line.split_whitespace().next() != Some("review")),
        "{help}"
    );

    let cli = TopCli::try_parse_from(["codex-exec", "review"]).expect("ordinary prompt");
    assert!(cli.inner.command.is_none());
    assert_eq!(cli.inner.prompt.as_deref(), Some("review"));

    for args in [
        vec!["codex-exec", "review", "--uncommitted"],
        vec!["codex-exec", "review", "--base", "main"],
    ] {
        let error = TopCli::try_parse_from(&args).expect_err("retired option should fail");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "{args:?}"
        );
    }
}
