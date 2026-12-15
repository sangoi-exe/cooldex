//! Regression coverage for root arguments across CLI command boundaries.

use super::try_parse_from;
use crate::DebugCommand;
use crate::DebugSubcommand;
use crate::Subcommand;
use crate::mcp_cmd::McpSubcommand;
use pretty_assertions::assert_eq;

// Merge-safety anchor: the former command and alias cannot dispatch a child, but remain valid prompt text.
#[test]
fn retired_exec_prefix_cannot_dispatch_a_subcommand() {
    for name in ["exec", "e"] {
        let error = try_parse_from(["codex", name, "resume", "--last"])
            .expect_err("must not start interactive resume");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        let error = try_parse_from(["codex", name, "apply", "task-123"])
            .expect_err("must not apply a task");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }
}

#[test]
fn retired_exec_names_remain_valid_prompts() {
    for name in ["exec", "e"] {
        let cli = try_parse_from(["codex", name]).expect("ordinary prompt");
        assert!(cli.subcommand.is_none());
        assert_eq!(cli.interactive.prompt.as_deref(), Some(name));

        let cli = try_parse_from(["codex", "debug", "prompt-input", name]).expect("debug prompt");
        let Some(Subcommand::Debug(DebugCommand {
            subcommand: DebugSubcommand::PromptInput(input),
        })) = cli.subcommand
        else {
            panic!("expected debug prompt-input");
        };
        assert_eq!(input.prompt.as_deref(), Some(name));
    }
}

#[test]
fn resume_accepts_other_root_prompts_and_child_prompts() {
    for args in [
        vec!["codex", "resume", "--last"],
        vec!["codex", "execute", "resume", "--last"],
    ] {
        let cli = try_parse_from(args).expect("interactive resume");
        assert!(matches!(cli.subcommand, Some(Subcommand::Resume(cmd)) if cmd.last));
    }
    let cli = try_parse_from(["codex", "resume", "session", "exec"]).expect("child prompt");
    let Some(Subcommand::Resume(cmd)) = cli.subcommand else {
        panic!("expected resume");
    };
    assert_eq!(cmd.config_overrides.0.prompt.as_deref(), Some("exec"));
}

#[test]
fn preserves_scoped_overrides_and_forwarded_arguments() {
    let cli = try_parse_from([
        "codex",
        "--config=a=1",
        "mcp",
        "-cb=2",
        "add",
        "example",
        "-c",
        "a=3",
        "--",
        "program",
        "-c",
        "payload",
    ])
    .expect("parse");
    assert_eq!(cli.config_overrides.raw_overrides, ["a=1", "b=2", "a=3"]);
    let Some(Subcommand::Mcp(mcp)) = cli.subcommand else {
        panic!("expected mcp");
    };
    assert_eq!(mcp.config_overrides.raw_overrides, ["a=3"]);
    let McpSubcommand::Add(add) = mcp.subcommand else {
        panic!("expected add");
    };
    assert_eq!(
        add.transport_args.stdio.expect("stdio transport").command,
        ["program", "-c", "payload"],
    );
}
