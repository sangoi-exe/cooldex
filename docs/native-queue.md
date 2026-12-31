# Native input queue

This standalone Linux x86-64 module runs **without a Codex session**. It does not send messages to a model. The C++20 [trace program](../native/queue/scenarios.cpp) supplies events and prints actual effects. The [assembly reducer](../native/queue/queue.S) decides which occurrence, if any, to dispatch, retry or return to an editor.

The [Phosphor window](../native/prototype/TRY.md) links this reducer to its private app-server. While idle, **Enter** requests a start. During a user-initiated turn, **Enter** maps to the reducer’s one-shot `Intervene`, not its retryable steer. **Tab** queues a draft locally while a turn starts or runs. An automatic main turn permits Queue and Stop but not Steer. The window does not implement reconnection or a server-side queue.

## Build and run

From the repository root, use CMake 3.20 or later and GCC or Clang with a compatible assembler:

```sh
cmake -S native/queue -B build/native-queue -DCMAKE_BUILD_TYPE=Release
cmake --build build/native-queue --parallel 1
ctest --test-dir build/native-queue --output-on-failure --no-tests=error
build/native-queue/queue_scenarios election
```

Omit the name to run all scenarios. The program checks every effect field, including those that must be zero. A mismatch ends the program with a diagnostic and nonzero status, including in Release builds.

| Run | What to look for |
|---|---|
| `dispatch`, `receipt`, `navigation`, `election`, `cohort` | Order, selection at Esc, late receipts and independent interrupted turns |
| `uncertain`, `refusal` | A steer with unknown delivery versus one the recipient refused |
| `intervention` | A one-shot steer survives interruption as evidence only. A definite refusal returns the original text to its editor. |
| `refused-start`, `late-start`, `retry-start` | Explicit release, recording before or after turn binding, and a first retry that may fail |
| `interrupt`, `disconnect` | Refused and repeated stop requests, read-only evidence and reconnection without replay |
| `capacity`, `full-start` | Full queues, including a start in flight; reuse after recovery |
| `unwritten` | Restore an intact prompt or answer once, even when parked. Keep recorded input and a joined automatic target distinct. Retire a slot without reconnecting. |

## Use the reducer

Zero-initialize a [Book](../native/queue/queue.h) and use a single ordered caller. Pass separate valid book, event and effect objects. The caller owns immutable message text and maps each occurrence to a distinct nonzero ID. Treat the book as private state between calls. Use slots 1–8 for the same conversations throughout its lifetime. Message attempts and interrupt requests have separate nonzero ID sequences. Retire the book before either 64-bit sequence wraps. A retry keeps the occurrence and gets a fresh attempt. The host must not parse a recovered literal as a command.

- `Focus` sets the visible conversation and its writable flag. Switching does not detach or rebuild a queue. A parked conversation still receives its own terminal events and receipts.
- `Observed(turn)` binds a standalone automatic turn without inventing a local submission. `Joined(attempt, turn)` binds an actual submission to a server-initiated turn. Both permit Stop but not `Intervene`. An earlier automatic result does not displace the live target or settle a different turn.
- `Enter` requests a start when idle, steers a running turn or queues behind a pending or refused start. `Tab` only queues. Each live occurrence uses one of 64 rows, even during a start. A full slot rejects new input unchanged. The caller keeps that draft. Dispatch of an existing row needs no extra space.
- `Intervene` targets a running, writable foreground turn that is not stopping. Bind the resulting `Steer` to that server turn with `expectedTurnId`. The attempt is never eligible for automatic retry. A matching `Reject` returns `Restore` immediately, including the occurrence, source and attempt, even if the slot is now parked. There is no release barrier for this refusal. A missing outcome is not a rejection.
- Apply the complete evidence batch before `Poll`. The window handles the captured gesture against the displayed editor and turn. It checks the pipe for unread input and outstanding writes before committing a new idle submission. It does not poll the queue during the exit dialog. A writable foreground poll returns at most one effect. Deliver it before polling again. After any refused start returns to its editor, restore other eligible edits first, then start surviving retries, definitively rejected steers and ordinary queued prompts, in that priority order and FIFO within each class. An answer stays separate and carries its source on both start and restoration.

### Start, record and release

Supply `Started(attempt, turn)` only for a confirmed binding to a unique nonzero turn. Supply `Receipt(attempt)` only for an exact recording. Either can arrive first. A receipt alone cannot identify the running turn. A start that joins an automatic turn needs the binding for delivery and interruption, but the window does not enable intervention in that turn. A missing receipt blocks automatic release even after completion. Supply turn events after the binding. Never infer a receipt from completion or identical text.

`Uncertain(attempt)` marks a lost delivery outcome. An unresolved transmission blocks automatic release, even after interruption. It does not turn a new deliberate input into a retry. Use `Reject(attempt)` only for definite non-admission. A rejected steer from `Enter` follows the ordinary queue rules. A refused **start** instead returns once on the next eligible poll. The `Restore` effect identifies the original message, its editor and the refused attempt. Further input queues. Only an explicit `Release` for that returned attempt on the writable conversation lets queued work start. Release never resubmits the refused input.

For example, in `refused-start` the first answer returns intact, including its newline. A release before the handoff has no effect. Release 1 permits the next prompt, which is also refused. Repeating release 1 cannot release the third prompt. Only release 2 can do that.

### Stop and reconnect

`Esc` selects pending retryable steers whose delivery is not already uncertain. The resulting `Interrupt` identifies the turn and carries a request token in `attempt`. Repeated Esc does not send another request or add later steers. A matching `InterruptRefused(token)` withdraws the selection, not the running turn. A new Esc then gets a new token. If the response is missing, leave the request outstanding. Only the matching `Interrupted` terminal enables retry. A matching `Completed` cancels that authority.

Each interruption protects its own queued and rejected edits until its first retry is admitted, not merely requested. If receipts, refusals or the loss of an unwritten retry eliminate every selected retry before admission, those edits return to their editors instead. A surviving retry keeps them protected. A later edit or a retry from another interruption does not change that decision. An unresolved receipt blocks dispatch but not restoration of edits that were never sent. The window retains the original queued text by occurrence, separately from the reducer, until it starts or returns that occurrence.

`Disconnect` is a temporary loss in the standalone reducer. It blocks input and polling on that conversation and marks outstanding unrecorded transmissions uncertain. Continue to apply exact evidence, including while parked. After reconciling the same conversation and write access, use `Reconnect(turn)` with its known running turn, or zero if idle. A mismatched turn fails without changing the book. Reconnection does not settle attempts, send work or release a refusal.

Phosphor does not reconnect. The writer takes an outgoing frame only after its first positive write. On loss, the window supplies `Unwritten(attempt)` for each intact start or intervention, including a pending prompt whose thread handshake never finished. The reducer returns the original occurrence and source without retry or a release hold. A prior exact receipt wins. Grouped answers are server callbacks, not queue entries. The window keeps the originating slot with the response and recovers the answers separately until the first byte leaves.

Call `Retire(slot, disconnected)` until it emits no more local drafts. With `disconnected = 0` the sender is blocked, but an observed automatic turn can still be stopped. Use `1` on loss of the entire service to end tracking. A retired slot cannot reconnect. The host calls `cooldex_queue_view` on the accepted event’s slot for the active target, the operator’s intervention target, the pending start, stop and release keys, and sending availability. It does not reconstruct these from transcript labels.

These are ordered local facts, not a transport, interprocess writer lock, renderer or persisted history. A caller that cannot establish a binding, receipt or terminal cannot substitute a timeout. The fixed book has no allocator or global mutable state. Rebuild the C++ host and assembly object together.

## Observe a late receipt

The first sequence in `election` submits equal text with different identities. After Esc, receipts cancel attempts 5 and 3. Only occurrences 2, 4 and 6 start again, with attempts 7, 8 and 9. Occurrence 4 still contains `!literal`.

At the [System V AMD64](https://gitlab.com/x86-psABIs/x86-64-ABI) function entry, RDI points to the book, RSI to the event and RDX to the effect. Inspect the four 64-bit event words in GDB before any instruction changes the registers:

```sh
gdb -q -batch -ex 'break *cooldex_queue_step if (*(unsigned long long*)$rsi == 5 && *(unsigned long long*)($rsi+16) == 5)' -ex 'run election' -ex 'x/4gu $rsi' -ex 'continue' --args build/native-queue/queue_scenarios election
```

The words are `5 1 5 0`: receipt, conversation 1, attempt 5, unused detail. The reducer returns its status in EAX. The event address and symbol address can vary between runs.
