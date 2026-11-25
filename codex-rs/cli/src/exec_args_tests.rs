//! Snapshot coverage for the public exec command's argument help.

use super::MultitoolCli;
use super::Subcommand;
use clap::CommandFactory;
use clap::Parser;
use pretty_assertions::assert_eq;

#[test]
fn exec_help_documents_cyber_access_program() {
    let help = MultitoolCli::command()
        .term_width(80)
        .try_get_matches_from(["codex", "exec", "--help"])
        .expect_err("help should short-circuit");
    assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
    let program_help = help
        .to_string()
        .lines()
        .skip_while(|line| !line.contains("--cyber-access-program"))
        .take_while(|line| !line.is_empty())
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!(program_help.trim(), @r"
    --cyber-access-program <PROGRAM>
              Request an experimental Cyber access program for this turn (OpenAI
              provider only). Omit for server defaults. Fork requires a prompt

              [possible values: standard, daybreak_blue, daybreak_red]
    ");
}

#[test]
fn retired_manual_review_is_not_a_command() {
    let command = MultitoolCli::command();
    assert!(command.find_subcommand("review").is_none());
    let exec = command.find_subcommand("exec").expect("exec command");
    assert!(exec.find_subcommand("review").is_none());

    for args in [
        vec!["codex", "--help"],
        vec!["codex", "exec", "--help"],
        vec!["codex", "e", "--help"],
    ] {
        let help = MultitoolCli::try_parse_from(&args).expect_err("help should short-circuit");
        assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
        assert!(
            help.to_string()
                .lines()
                .all(|line| line.split_whitespace().next() != Some("review")),
            "{args:?}: {help}"
        );
    }

    let cli = MultitoolCli::try_parse_from(["codex", "review"]).expect("ordinary prompt");
    assert!(cli.subcommand.is_none());
    assert_eq!(cli.interactive.prompt.as_deref(), Some("review"));
    for name in ["exec", "e"] {
        let cli = MultitoolCli::try_parse_from(["codex", name, "review"]).expect("ordinary prompt");
        let Some(Subcommand::Exec(exec)) = cli.subcommand else {
            panic!("expected exec for {name}");
        };
        assert!(exec.command.is_none());
        assert_eq!(exec.prompt.as_deref(), Some("review"));
    }

    for args in [
        vec!["codex", "review", "--uncommitted"],
        vec!["codex", "review", "--base", "main"],
        vec!["codex", "exec", "review", "--uncommitted"],
        vec!["codex", "exec", "review", "--base", "main"],
        vec!["codex", "e", "review", "--uncommitted"],
        vec!["codex", "e", "review", "--base", "main"],
    ] {
        let error = MultitoolCli::try_parse_from(&args).expect_err("retired option should fail");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "{args:?}"
        );
    }
}
