# Native input queue

This standalone Linux x86-64 module runs **without a Codex session**. It does not send messages to a model. The C++20 [trace program](../native/queue/scenarios.cpp) supplies events and prints actual effects. The [assembly reducer](../native/queue/queue.S) decides which occurrence, if any, to dispatch, retry or return to an editor.

## Build and run

From the repository root, use CMake 3.20 or later and GCC or Clang with a compatible assembler:

```sh
cmake -S native/queue -B build/native-queue -DCMAKE_BUILD_TYPE=Release
cmake --build build/native-queue --parallel 1
ctest --test-dir build/native-queue --output-on-failure --no-tests=error
build/native-queue/queue_scenarios election
```

The other scenarios are `dispatch`, `receipt`, `navigation`, `capacity`, `cohort`, `uncertain` and `refusal`. Omit the name to run them all. A mismatch ends the program with a diagnostic and nonzero status, including in Release builds.

## Use the reducer

Zero-initialize a [Book](../native/queue/queue.h) and use a single ordered caller. Pass separate valid book, event and effect objects. The caller owns message text and maps each occurrence to a distinct nonzero ID. Treat the book as private state between calls. Use slots 1–8 for the same conversations throughout its lifetime. The book issues unique nonzero attempt IDs; retire it before its 64-bit sequence wraps. A retry keeps the occurrence and gets a fresh attempt. The host must not parse a recovered literal as a command.

- `Focus` sets the visible conversation and its writable flag. Switching does not detach or rebuild a queue. A parked conversation still receives its own terminal events and receipts.
- `Enter` starts an idle turn, submits a steer on a running turn or queues behind an outstanding start. Bind the returned start attempt to a nonzero, unique turn with `Started`. `Tab` only queues. A full 64-row conversation rejects an additional row without changing the book.
- `Receipt`, `Reject` and `Uncertain` identify an outstanding steer by attempt, never by text. An uncertain transmission blocks automatic release until its exact receipt or refusal, even when the uncertainty arrives after an interruption. It does not block deliberate input. Normal completion does not prove delivery. A later refusal makes that steer eligible as a definite rejection. Further events for a settled attempt have no effect.
- `Esc` elects pending steers whose delivery is not already uncertain. Only the matching `Interrupted` terminal enables retry. A matching `Completed` wins the race instead. Each interruption protects its own queued and rejected edits until its first retry starts. If receipts or refusals eliminate every selected retry before that start, those edits return to their editors instead. A later edit or a retry from another interruption does not change that decision.
- Apply the whole delivery batch before `Poll`. Poll a writable foreground slot to collect at most one effect per call. Restore edits first, then start surviving retries, definite rejections and ordinary queued prompts, in that priority order and FIFO within each class. An answer stays separate and carries its source on both start and restoration. Deliver the returned effect before polling again.

This slice assumes successful handoff of start and interrupt requests. It models explicit events, not a transport, renderer, persisted replay, account or real-time concurrency. The fixed book has no allocator or global mutable state.

## Observe a late receipt

The first sequence in `election` submits equal text with different identities. After Esc, receipts cancel attempts 5 and 3. Only occurrences 2, 4 and 6 start again, with attempts 7, 8 and 9. Occurrence 4 still contains `!literal`.

At the [System V AMD64](https://gitlab.com/x86-psABIs/x86-64-ABI) function entry, RDI points to the book, RSI to the event and RDX to the effect. Inspect the four 64-bit event words in GDB before any instruction changes the registers:

```sh
gdb -q -batch -ex 'break *cooldex_queue_step if (*(unsigned long long*)$rsi == 5 && *(unsigned long long*)($rsi+16) == 5)' -ex 'run election' -ex 'x/4gu $rsi' -ex 'continue' --args build/native-queue/queue_scenarios election
```

The words are `5 1 5 0`: receipt, conversation 1, attempt 5, unused detail. The reducer returns its status in EAX. The event address and symbol address can vary between runs.
