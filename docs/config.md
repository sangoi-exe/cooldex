# Configuration

For basic configuration instructions, see [this documentation](https://developers.openai.com/codex/config-basic).

For advanced configuration instructions, see [this documentation](https://developers.openai.com/codex/config-advanced).

For a full configuration reference, see [this documentation](https://developers.openai.com/codex/config-reference).

<!-- Merge-safety anchor: Cooldex configuration composition, opt-in controls, and the fixed resume view extend the upstream configuration reference. -->
## Cooldex configuration controls

The examples below are independent partial snippets, not a complete configuration file. Replace example names and paths with your own, and merge entries into existing tables when applying more than one snippet.

### Skills, plugins, and synchronization

Skills are disabled by default. An ordered `[[skills.config]]` rule with an explicit `enabled = true` opts in a matching skill by name or path; later matching rules take precedence. A rule selects the logical skill only through sources already allowed to expose it, and cannot enable a denied source.

Individual plugins are also disabled by default. After normal operational initialization creates the appendix described below, you can add rules like these to `$CODEX_HOME/config-extensions.toml`:

```toml
[[skills.config]]
name = "review-notes"
enabled = true

[[skills.config]]
path = "/absolute/path/to/another-skill/SKILL.md"
enabled = true

[plugins."example@marketplace"]
enabled = true
```

An individual plugin entry overrides the plugin default, but cannot enable an installation denied by its source. To deliberately opt in all source-allowed plugins by default, use `[plugins._default]` in the main `$CODEX_HOME/config.toml`; individual entries can still override it:

```toml
[plugins._default]
enabled = true
```

Plugin infrastructure availability and plugin activation are separate: `features.plugins` is enabled by default, but that does not activate installed plugins. Automatic plugin and bundle acquisition and reconciliation, including skills delivered in bundles, are controlled separately by `features.plugin_auto_sync`, which defaults to `false`:

```toml
[features]
plugin_auto_sync = false
```

Set `plugin_auto_sync = true` to opt into those automatic operations. Manual installation remains available when automatic sync is off, but installation or local skill materialization does not by itself activate a plugin or skill.

### Base user configuration files

The fixed `$CODEX_HOME/config-extensions.toml` appendix owns only base-user `skills.config` rules and individual plugin entries. Global skill controls and `[plugins._default]` remain in the main `$CODEX_HOME/config.toml`; do not move them into the appendix.

During normal operational initialization, if the appendix does not exist, Cooldex copies those owned collections from the main file once, retaining their comments, order, and rules without modifying the main copies or overwriting an existing appendix. Once the appendix exists, even if it is empty, it is authoritative for those base-user collections: the new binary does not merge the old main-file copies back or keep the copies synchronized. Older binaries can still use the main-file copies during the transition, and the copies remain until you deliberately remove them. Higher native configuration layers retain their usual precedence.

For base-user edits, the `config/value/write` and `config/batchWrite` RPCs select one physical owner and return the file written. A mixed main/appendix batch or an explicit target that is not the owner fails before a write; there is no multi-file transaction. Version comparison uses the composed logical user configuration.

### Project trust and permissions

`[projects].trust_level` supplies a default when no applicable project has an explicit trust decision. Per-project settings use direct keys under the absolute project path:

```toml
[projects]
trust_level = "untrusted"

[projects."/absolute/project"]
trust_level = "trusted"
sandbox_mode = "workspace-write"
network_access = false
inherit_global_writable_roots = false
```

Disabling inherited global writable roots does not remove the working directory, native roots, or explicit session grants. Explicit CLI overrides retain their existing precedence, and managed constraints still apply. An explicitly selected named permission profile stays unchanged: project sandbox or network settings are accepted only when they are redundant and compatible with that profile; incompatible settings produce an error rather than narrowing the profile. `danger-full-access` with `network_access = false` also produces an error.

When project-layer admission and effective trust differ, the TUI distinguishes them and uses the server's authoritative trust decision. An untrusted decision is not silently upgraded to trusted.

### Resume history and rollout compression

The TUI retains its current resume view by default. Set the following preference to start a resumed transcript at the latest persisted compaction checkpoint:

```toml
[tui]
resume_from_last_compaction = true
```

The default is `false`. A deliberate resume resolves the latest checkpoint once, or fixes the beginning of history when none exists. Associated history pages and automatic reattachments reuse that resolved window; a new deliberate resume can select a newer checkpoint. After a successful explicit prompt edit, a checkpoint-based view resolves the latest compaction remaining in the rewritten history, or the beginning if none remains. A view already fixed at the beginning, or an unwindowed view, keeps its choice. Active content after the checkpoint remains visible. This display choice does not change the stored rollout, model context, or future live notifications. Read-only viewing cannot resolve the latest checkpoint and reports an error when this preference is selected.

A full initial seed for an active thread can exceed the budgets for further history loads. Legacy history still uses its full native replay to preserve IDs, so this preference does not impose a hard resume-latency ceiling.

`features.local_thread_store_compression` is a separate existing setting for physical rollout compression and defaults to `false`. It is not a new context-compaction control.

### Generate or update global settings

For a fresh non-daemon Cooldex installation through the installer, when no main config entry exists, the installer invokes the installed release's `config update` before selection. An existing entry, including a symlink, is left untouched. To create or update the main configuration explicitly, run:

```sh
codex config update
```

The optional `--strict-config` flag rejects unrecognized configuration fields. The command adds missing global settings and organizes sections without replacing existing effective values or comments. It writes only the main file and does not initialize the appendix. It rejects profile, remote, session, and temporary configuration overrides; `codex doctor` remains diagnostic.

Representable unconditional defaults are active when they do not replace existing effective settings. Absence-sensitive, context-dependent, or defaultless settings such as `log_dir` remain comments. The inventory includes unstable and in-development options and effective deprecated options without replacements. It does not generate replaced or no-effect deprecated options, skill selectors, individual plugins, or individual project, server, or profile entries. Existing differently named deprecated entries remain; for a proven same-name move, an old-only value moves to the current section, and the current value wins if both exist.

The source-backed global inventory is in [`codex-rs/core/src/config/global_config.rs`](../codex-rs/core/src/config/global_config.rs). The repository command `just write-config-schema` regenerates the configuration schema from its native types; it does not update user settings.

<!-- Merge-safety anchor: Cooldex client preferences and capacity retry budgets extend the upstream configuration reference. -->
## Safety-buffering preferences

Codex remembers a deliberately selected **Dismiss and keep waiting** action or a confirmed **Retry with a faster model** in the active user configuration file, including a selected profile file. `Learn more` and Esc do not change the remembered choice.

```toml
[tui]
safety_buffering_last_choice = "dismiss-and-keep-waiting"
safety_buffering_auto_apply = false
```

`safety_buffering_last_choice` is optional; its other accepted value is `"retry-with-faster-model"`. With `safety_buffering_auto_apply = false` (the default), the remembered action is only preselected and retry still requires confirmation. With `true`, an available remembered action runs without either menu or retry confirmation: waiting keeps the current request and model; retry stops the attempt, forks a new thread, and resubmits with the server-selected faster model and Low reasoning effort. Already-made file changes remain. If there is no saved choice, or a saved retry is unavailable, the normal menu appears without replacing the preference.

## Model-capacity retries

Capacity failures use the existing stream retry policy: mapped server retry advice takes precedence, otherwise the existing backoff applies. The provider's `stream_max_retries` defaults to 5; this is a stream-stage retry budget, not a global five-request limit. HTTP request retries retain their independent budget, and remote V2 compaction retains its cap of 2 per transport.

## Lifecycle hooks

Admins can set top-level `allow_managed_hooks_only = true` in
`requirements.toml` to ignore user, project, and session hook configs while
still allowing managed hooks from requirements and managed config layers. This
setting is only supported in `requirements.toml`; putting it in `config.toml`
does not enable managed-hooks-only mode.
