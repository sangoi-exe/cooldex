# Cooldex • Native workstation

**Product requirements · design proposal · 29 December 2026**

A keyboard-first window for working with a coding agent. It should feel like a green phosphor terminal, but the operator should never have to guess which conversation owns the cursor, whether the next line will interrupt work, or whether a previous line got through.

**Decided:** a separate native window, a near-black surface, green type, a block cursor and keyboard control. The window has no goal command, goal view, budget controls for goals or goal-management shortcuts. The comparison still records how the reference products handle goals. This exclusion does not change persistent reasoning effort or the current Rust TUI.

**Working subset:** [Phosphor](../native/prototype/TRY.md) uses a [Linux x86-64 assembly engine](#phosphor-engine-boundary), C++20 system interfaces, SDL3 and a private installed app-server. Sessions lists saved projects alongside the open conversations. New project browses folders. Project settings start from the private profile. Just Chatting stays temporary. The full-width transcript shows command output, inline edits, child activity and reported web sources. The cart sits to the left of the prompt. Use Enter to send or steer a turn you started, Tab to queue locally and Esc to request a stop of the main turn. The window also shows automatic main turns. The broader examples and inventories below remain proposals, not instructions for this client or a release commitment.

**Priority evidence, 30 December 2026:** in a seven-day local sample, 17 of 18 top-level CLI sessions had completed interactions. All 17 included command items. Sixteen included structured answers and 16 included further input in an existing turn. Fifteen included file changes, 15 included subagent activity, 14 included web searches, 13 included compaction and five included image inputs. These are session counts, not successful operations or proof of a particular shortcut. The working subset covers the project, intervention and decision path, subagent monitoring and web activity. Attachments and durable recovery remain candidates for evaluation. This ranking does not enable tools or grant permissions.

**Proposed workstation milestone:** one local project, one visible conversation at a time, several parked conversations, and one place to inspect pending work. Start, resume, read, compose, steer, queue, stop, answer, approve once, decline and recover. Keep search, copy, attachment preview and the effective permission boundary in that path. Defer a full pane manager, external channels, persistent grants, background operation and permanent deletion until the single-conversation path has evidence. The inventories below evaluate those options now; they are not a promise to port them all.

## Read by decision

| Question | Part of this PRD |
|---|---|
| What would I see, and what could go wrong? | [One session](#one-session), [input contract](#input-contract), [recovery](#delivery-and-recovery) |
| Which existing commands merit a place? | [Command inventory](native-workstation-commands.md) — slash names, aliases, startup and command-line operations |
| What would I lose by replacing the TUI? | [Interaction inventory](native-workstation-interactions.md) — keyboard, mouse, selection, history, dialogs and workspaces |
| What must remain configurable or managed elsewhere? | [Settings inventory](native-workstation-settings.md) — preferences, source precedence, permissions, schema and feature stages |
| What should the client ask the runtime to do? | [Runtime inventory](native-workstation-runtime.md) — agents, tools, integrations, services, protocol differences and retirements |
| When can we say a stage is done? | [Decision gates](#decision-gates) — separate this document from future executable results |

### Reference frame

The comparison uses immutable Git objects in the sibling `codex` checkout, not the older Rust tree beside this document. **F** = fork `dev@aa51445772b73f367a05fa2ebfdd91fe231c17a3`. **M** = local `main@f8cc658d4616a071489aa0d2d67a04b57cb20412`. F is a development snapshot, not evidence of approval or installation. M is not a claim about today's upstream tip. **N** = this repository's native starting point, `master-refactor-v2@9135b2d6ea7ac2938d777f8c5ed238dae0b75252`. No hosted-service or commercial desktop audit is implied.

To inspect an evidence anchor, use `git -C ../codex show <object>:<path>` from the project root with the full F or M object above. The objects must already be present there; the `assembly` branch does not ship those Rust revisions. Unless marked otherwise, source anchors in the inventories are relative to `codex-rs/`. A declaration proves membership, not visibility, entitlement, enforcement, successful operation or parity. The tables group items only when they share a product decision. They identify fixed inventories separately from dynamic or source-only capabilities.

| Treatment | Proposed responsibility, not a shipping commitment |
|---|---|
| **Native** | A first-class task or control. Reuse the backend's decision where one exists. |
| **Adapt** | Preserve the outcome with different interaction, naming or scope. Do not imitate a terminal constraint. |
| **Delegate** | Keep the existing runtime, CLI or administrator in charge. Show relevant state, provenance and failure; do not add a second implementation. |
| **Later** | A useful candidate with a dependency or a lower priority than the core session. No inert button in the meantime. |
| **Out** | No client route recommended. This does not remove source, revoke backend policy or reinstate a retired product. |
| **Open** | Decide after the named evidence or user choice. Do not silently choose the most permissive behavior. |

## One session

An operator is repairing the invoice parser in a local checkout. They need to finish a thought while the agent works, inspect a proposed test run and leave another task undisturbed. These are four views of one example, not screenshots. The outlined area has focus. Labels, counts and short IDs are illustrative. A full identity is available in Details.

### 1 · Pick up where I left off

```text
 COOLDEX   /work/ledger                  LOCAL · CONNECTED       1 REQUEST
 ┌ CONVERSATIONS ────────┐  INVOICE PARSER                 T17 · IDLE
 │ Find: invoice█        │  Yesterday 16:42
 │ > Invoice parser  T17 │  You      Why does a blank date pass?
 │   Invoice export  T31 │  Agent    The parser accepts an empty field.
 └───────────────────────┘  History: latest page · Load earlier
                            Draft: Add a failing case. Do not edit the parser.
 Enter Open T17   ↑↓ Choose   F4 Preview   Esc Back       F8 Requests (1)
```

Filter by name, ID or project. Preview is read-only. Show saved and current directories when they differ. A successful attachment moves focus and visit history; until then keep the source draft, list selection and scroll position. If opening T17 fails, explain the failure on the picker and leave the current session intact. A request in T31 never becomes a T17 decision.

### 2 · Separate “now” from “next”

```text
 COOLDEX   /work/ledger                  LOCAL · CONNECTED       T17 · RUNNING
   YOU     Add a failing case. Do not edit the parser.            RECORDED
   AGENT   I found the existing date tests. I will add one case.
   TOOL    tests/date.spec     +6 −0                         F4 Show diff
   NEXT    Q7  Explain the previous behavior.                    QUEUED
 ┌ T17 · FOLLOW UP NOW ─────────────────────────────────────────────────┐
 │ S8  Run only the date tests.█                                        │
 └──────────────────────────────────────────────────────────────────────┘
 Enter Steer T17   Tab Queue after Q7   Esc Request stop   Shift+Enter ↵
```

The operator queued Q7 with Tab, then wrote S8. Enter requests a steer of the known running turn; it does not replace Q7. The strip changes from `Sending` to `Accepted · awaiting record` if acknowledged. If the operator scrolls up, new output increments a count instead of moving the reading position. Return to latest explicitly. The client never stages the example diff itself.

### 3 · Decide on the actual request

```text
 COOLDEX   /work/ledger                   T17 · WAITING        2 REQUESTS
 ┌ REQUEST 2 OF 2 · T17 · /root · COMMAND ──────────────────────────────┐
 │ Run only the date tests                                              │
 │ Working directory    /work/ledger                                    │
 │ Command              ./test date                                     │
 │ Reason               Run the new case in the project test runner.    │
 │ Scope                One execution                                   │
 │ [ Inspect details ]    Allow once    Decline    Cancel turn          │
 └──────────────────────────────────────────────────────────────────────┘
 F4 Full command   ←→ Choose   Enter Inspect details   Esc Back to inbox
```

The sample server offers three decisions. Focus starts on inspection, not approval. Open the request from the inbox; show the exact command, input, environment, file change or destination before making a choice. A change in scope updates its explanation before confirmation. Releasing a held key cannot decide the next request. If T31 resolves elsewhere, only its row disappears. The operator chooses **Allow once** for T17. The agent's result, not the click, establishes whether the command ran.

### 4 · Recover without guessing

```text
 COOLDEX   /work/ledger                   T17 · OFFLINE        READ ONLY
   LAST    Test request answered. Result not yet observed.
   S8      Run only the date tests.                  ACCEPTED · NOT VERIFIED
   Q7      Explain the previous behavior.            HELD · NO AUTOMATIC SEND
 ┌ CONNECTION ──────────────────────────────────────────────────────────┐
 │ [ Reconnect ]    Inspect S8    Copy draft                            │
 └──────────────────────────────────────────────────────────────────────┘
 Enter Reconnect   F4 Evidence   F2 Other conversations   Esc Dismiss
```

The connection broke before a recording event for S8 reached this window. Neither a tool with similar intent nor the prior approval proves delivery. Reconnect to the same backend, identify the thread and running turn, load the missing evidence and reconcile requests. An exact recorded S8 clears its hold. Q7 remains queued until its own release condition. Missing evidence leaves S8 visibly unresolved. Reconnect never replays S8 or the approval. A newly initiated message is a separate action with a separate identity.

## Window and input

### Visual grammar

- Draw text and selection in the window, not as an emulated terminal stream. Start with carbon `#07100B`, body `#9BEFB2`, emphasis `#C8FFD0` and secondary text `#72B98B`. Use a solid green block with dark text at the insertion point. Keep native selection, IME composition and a distinct focus outline visible together. A cursor is not a focus indicator for the whole window.
- Use a scalable monospace face with a clear zero, O, one, I and lowercase l. Preserve accents, combining marks, wide characters, emoji and path separators. Keep a fixed gutter for the speaker and delivery status on wide layouts. Wrap prose; permit horizontal inspection and exact copying of commands and code. Never abbreviate the copy payload to fit its preview.
- Express state in words and shapes: `+` and `−` for diff lines, `>` for the selected row, a border for focus, and explicit labels for waiting, failed, held and recorded. Keep permissions legible without color. No compulsory flicker, noise, scanlines, curvature, artificial typing or bloom. Optional cosmetic effects must leave small text, caret, reduced motion and selection intact.
- Keep the transcript full width and the session list on demand. At a 72-character × 24-row equivalent or large text, use one pane with a persistent conversation label, composer state and contextual key line. Move secondary fields into Details. Keep the primary action and refusal reachable by keyboard. Expose names, roles, focus, changes and action descriptions through desktop accessibility APIs. Announce state changes, not each streaming token.

### Input contract

These are proposed defaults, not claims about the TUI's keymap. Show the action that applies **now**. Route input once: text composition or completion → top dialog → focused control → window shortcuts. Never send text from an inactive conversation. Preserve the previous focus on dismissal. If the destination or action changes between painting a consequential hint and handling the key, show the new action and require fresh intent rather than applying a different effect.

| Focus and state | Key or gesture | Visible result |
|---|---|---|
| Composer, writable, nonempty | Enter | Idle: request a start. Running: steer the named turn. Start pending: queue behind it. A gated or uncertain action shows its reason. |
| Composer, no completion open | Tab / Shift+Enter | Queue nonempty input without steering / insert a newline. Idle queueing can release on the next eligible poll; it is not a scheduled hold. Empty Tab follows focus traversal. |
| Composer, editing | Ctrl+Z / Ctrl+Shift+Z, Ctrl+R, paste | Undo / redo, search prompt history, or insert as one editable operation. Pasting a newline does not submit. Recalled attachments must be revalidated. |
| Active interaction | Esc | Cancel composition, close completion, dismiss the top view or return to its parent first. In the active conversation with no such layer, request an interrupt only for a known running turn. Keep the draft. Never approve, retry, rewind or quit by falling through. |
| Main window | F2 / F3 / F4 / F6 / Shift+F6 / F8 | Conversations / warnings / inspect selected item / next region / previous region / pending decisions and questions. F3 replaces F's F2 warning binding. |
| Main window | Ctrl+Shift+P / Ctrl+N / Ctrl+F / Ctrl+End | Search available actions / prepare a new chat / find in the focused text / return to latest in transcript. Offer command names as search terms, not a second routing system. |
| Navigation | Alt+Shift+Left or Right / Alt+Left or Right | Visit back or forward / previous or next watched agent. These are different histories. Never change a pinned request's recipient. |
| Selection / composer | Ctrl+C / Ctrl+V | Copy selection / paste to editable focus. No selection means no interrupt. Plain text, images and file references require visible, removable previews. |
| Request or list | Arrows, Enter, Esc | Navigate, activate an explicitly focused enabled control, or return without deciding. Unknown or expired requests cannot be answered. |
| Window close | Desktop close action | Summarize active turns, pending decisions, unsent and uncertain work. Offer stay, or an explicitly described supported exit. Closing the view is not proof of stopping work. |

Expose an action palette and an always-recoverable shortcut editor. Show conflicts by context and permit reset. A keyboard-only user must be able to inspect, copy, decline, open a different conversation, and return without losing a draft. Optional Vim behavior must not intercept decision keys. Pointer and keyboard actions must name the same destination and consequence.

### Conversation, attention and trust

1. Show the selected backend, project root, account label where available, policy and connection state before the first prompt. Ask for workspace trust through the authorized owner. Declining or failing setup must not run project instructions or hooks through a client workaround.
2. Preserve independent composer, question drafts, selection, viewport anchor, unread state and delivery history per backend and conversation. Distinguish create, resume, fork, switch agent, open side conversation, archive, restore and delete. A fork never inherits a live approval, unsent answer or queue as its own. A failed switch consumes no visit. External writers stay read-only until an explicit supported ownership change.
3. Show assistant output, tool activity, command output, file changes and final outcome in their original order. Fold details without suppressing errors or changing the copied value. Label loaded pages and gaps. A partial export says what it includes. Do not label it a complete archive.
4. Keep one attention inbox with distinct request kinds. Bind a reply to its connection, RPC request, thread, turn, agent and specific callback where applicable. Do not use position, item alone or displayed text as identity. Present only offered choices and policy-allowed scopes. **Decline** refuses a command and permits continued work; **Cancel turn** also requests interruption. Distinguish one approval, session scope and persistent rules. Show the precise affected prefix, host, path or permission before extending authority. No global “yes”.
5. Keep command, network, stdin, file, additional-permission and MCP requests distinct. Distinguish a message, an editable form, a verification request and a validated sign-in link. Show the destination before opening a link. Decline an unsupported URL request; do not turn it into a generic approval. A synchronous question may block work. An asynchronous answer has a per-conversation draft, separate send and queue, and its own delivery evidence. Survive navigation and turn end in memory. Never recast it as a permission, lose it on an unrelated denial or merge it into the prompt.
6. Opening or receiving a request must not capture a typing key as authorization. Remote resolution retires exactly one request. On rejection or lost connection, do not claim a successful decision. Reconcile pending requests before permitting a retry. Offer a reason when the server cannot supply the operation needed for informed consent.

## Delivery and recovery

Name four different things: **occurrence** (one intentional message), **attempt** (one transmission), **turn** (a run which can accept more than one input) and **request** (one operation or decision). Equal text is not identity. Preserve the input kind, payload and original destination. A recording receipt is not a claim that the model acted, an edit landed or a command succeeded.

| Observation | Expected product response | Evidence required before advancing |
|---|---|---|
| No connection or no write access | Keep edits. Block submission to this conversation. Explain the owner or outage. | A writable attachment to the intended backend and thread. |
| Start requested, then more input | Show starting and enqueue the follow-up. Never invent an active turn. | Correlate the actual admitted target, including a possible steer instead of a new turn. |
| Accepted, not recorded | Keep the attempt inspectable. Do not mark as recorded or infer failure from a clock. | A matching recorded input identity. If unavailable, show the limitation. |
| Definitive refusal | Keep a rejected steer eligible under queue rules. Return a refused start to its editor and hold subsequent work until explicit release. | Proof of non-admission and a release for that specific refusal. Releasing the queue does not resubmit the original. |
| Timeout, lost reply, or disconnect | Mark delivery uncertain, pause automatic release on this conversation, and let the operator inspect, copy and reconcile. | Exact receipt or definite refusal. Silence, partial history, similar text and normal turn completion cannot settle it. |
| Esc during work | Show exactly what would be retried or restored; identify the turn. Display stop requested, not stopped. | Only its actual interruption can activate the election. If completion wins, cancel retry authority. Refused or unknown interruption needs separate reconciliation. |
| Failure after start | Show partial work, tool effects, error and unsent input separately. | A failed terminal is neither successful completion nor proof of interruption. Do not silently rerun a command. |
| Switch, background mail, late receipt | Process the event for its original conversation even when hidden. Keep the active editor unchanged. | On writable return, reconcile the whole received batch before choosing the next effect. Reject stale identities. |
| Capacity or attachment failure | Keep the complete draft and identify the affected entry. Do not silently evict a live slot, split the caption or send only the surviving text. | Free capacity or correct/reselect the attachment; require a new deliberate submission when appropriate. |
| Process exit or crash | Warn before a voluntary exit that can lose in-memory work. On restart, distinguish durable history from any unsaved state. | No promise of crash recovery or exactly-once delivery without selected durable owners and real reconciliation evidence. |

**Discriminating trace.** While A runs, queue Q, steer S, press Esc, switch to B and receive A's interruption. If S's exact receipt arrives before A's first release, return Q to its editor and do not send it. If S remains eligible and delivery is not uncertain, retry S first under a fresh attempt on writable return. If S is uncertain, hold automatic release. Repeat with identical text, another interruption and a separate answer. A later receipt may settle its own still-pending attempt, never a different occurrence or an already emitted start.

### Phosphor engine boundary

| Boundary | Working owners | Responsibility |
|---|---|---|
| Assembly · delivery | [Queue](native-queue.md), [local policy](../native/prototype/policy.S), [activity](../native/prototype/activity.S) | Select and settle occurrences, distinguish the operator’s turn from an automatic turn, derive action targets, route answers and select the displayed activity. One ordered caller; eight slots and 64 rows per slot. No ownership of message bytes. |
| Assembly · window | [Gestures](../native/phosphor/gestures.S), [pointer](../native/phosphor/pointer.S), [controls](../native/phosphor/controls.S), [panels](../native/phosphor/panels.S) | Resolve keys, focus, drag and click ownership. Use the same control rectangles and identities for input and drawing. A send restriction on one conversation does not close the project browser. |
| Assembly · display | [Measured lines](../native/phosphor/lines.S), [caret](../native/phosphor/caret.S), [transcript](../native/phosphor/transcript.S), [viewport](../native/phosphor/viewport.S), [chrome](../native/phosphor/chrome.S), [coaster](../native/phosphor/coaster.S) and [raster](../native/phosphor/raster.S) | Choose line breaks and byte stops, selection ranges, folded rows, scroll anchors, damage and non-text pixels. The cart consumes the same activity as the status line. |
| C++20 | [Window](../native/prototype/main.cpp), [Desk](../native/prototype/desk.cpp), [transport](../native/prototype/transport.cpp), [text](../native/phosphor/text.cpp) and their adapters | Own storage, SDL events, surfaces and clipboard, directory access, ICU segmentation, font measurements, text drawing and JSON. Validate external values, bind opaque IDs to local keys, apply effects and report actual writes. |
| Runtime | F and M: existing session, permission, tool and storage owners. | Keep authentication, execution, approvals policy, authoritative history and turn admission there. The chat client uses a dedicated app-server. A client must not infer delivery from an RPC response or duplicate work in the experimental server queue. |

**Since N:** the [isolated queue](native-queue.md) retains a start until it can reconcile admission and recording or return a refusal. It distinguishes interrupt requests from outcomes and processes disconnection and late evidence without replaying input. Phosphor maps a failed turn to non-interrupted cleanup without reporting success. Steer targets the known user-initiated turn once. The window holds unsent messages per conversation only until they start, return to an editor or the window closes. General failed-turn recovery, attachment to other writers, persistent slot reuse and reconnection remain open.

**Local contract.** Each shared header names the scalar arguments or checks the offsets of caller-owned records used by its assembly routines. They run synchronously and retain no pointers into C++ storage. For example, ICU supplies grapheme boundaries and SDL_ttf measures the advances. The assembly line breaker returns the visible and consumed counts. C++ retains the source and creates the text object for that row. This is a Linux x86-64 System V design, not a portability or performance claim. Rebuild both sides together.

**Why evaluate the local app-server first?** It already exposes session data and decisions without reimplementing the runtime. But `turn/start` can join a running turn, `turn/steer` requires its expected turn, and recorded client identity may be absent. The server's separate `thread/queue/*` starts only if idle. It is not a shadow copy of the local queue. An owned subprocess offers a clearer lifetime but may not share an existing live session; an existing service can retain work but needs attachment, disconnect and ownership semantics. A terminal wrapper avoids some protocol work but cannot turn painted output into trustworthy request identities. A direct runtime rewrite would make authorization and storage new product obligations. The [runtime comparison](native-workstation-runtime.md) remains open for shared projects and persistent sessions.

## Decision gates

Each stage below is a proposed stop/go decision, not an instruction to begin it.

| Stage | Observable exit | Do not proceed if… |
|---|---|---|
| **0 · This PRD** | Two fixed local product inventories, named differences and retirements, non-command actions, four coherent views, clear ownership gaps and a checkable outcome for each family. | A missing item is silently treated as excluded, a proposed choice is called shipped, or a conditional surface is promised. |
| **1 · Interaction study** | On a selected desktop, complete the four views by keyboard with simulated data. Repeat at 72 × 24 equivalent and twice default text size. Verify focus return, Unicode, multiline paste, large diff inspection, no scroll jump, no accidental approval on key repeat and explicit exit loss. | The operator must use a mouse, infer state from green alone or guess the recipient. |
| **2 · Isolated delivery** | Preserve all [existing scenarios](native-queue.md). Demonstrate the discriminating trace, full capacity, stale identities, attach-running, recorded vs accepted, refused/uncertain start, interrupted vs failed, and non-delivery on reconnect through actual reducer effects and visible state. | The host duplicates selection, loses text or advances uncertain work. |
| **3 · Backend decision** | With local fixtures, observe a real candidate's handshake, paged history, start/steer race, exact recording, failed start, stop race, multiple callbacks, stale decision, disconnect, second writer and restart. Select version, transport and ownership only after recording gaps. | A mock supplies the very guarantee under evaluation, or the backend cannot support a mandatory distinction. Revise the product decision first. |
| **4 · Usable session** | On the selected runtime, create and resume; edit, queue, steer, inspect, decline and approve once; reconcile, return and export. Compare actual recorded inputs, decisions and tool outcomes with the visible ledger. No real account is needed for the fixture gate. | Any operation can reach the wrong thread, run twice without intent, disappear silently or use broader permission than displayed. |
| **5 · Selected breadth** | For each subsequently selected inventory row, demonstrate the listed outcome at its owner and its native entry point. Surface unavailable capabilities honestly. Reconcile outstanding decisions, access, resource use, packaging and rollback before a separate release decision. | Counts, a green scenario runner or presence in the reference tree stand in for selected behavior. |

Before expanding beyond temporary conversations, decide the desktop and accessibility target, how to reconcile missing identities, whether drafts must survive a crash, and how long inactive conversations must retain queue state.
