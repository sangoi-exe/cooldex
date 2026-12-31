#pragma once

// Shared by GNU .S and C++20. All fields are naturally aligned 64-bit words.
#define QUEUE_THREADS 8
#define QUEUE_ROWS 64

#define Q_FOCUS 1
#define Q_ENTER 2
#define Q_TAB 3
#define Q_STARTED 4
#define Q_RECEIPT 5
#define Q_REJECT 6
#define Q_UNCERTAIN 7
#define Q_ESC 8
#define Q_INTERRUPTED 9
#define Q_COMPLETED 10
#define Q_POLL 11
#define Q_RELEASE 12
#define Q_INTERRUPT_REFUSED 13
#define Q_DISCONNECT 14
#define Q_RECONNECT 15
#define Q_INTERVENE 16
#define Q_OBSERVED 17
#define Q_UNWRITTEN 18
#define Q_RETIRE 19
#define Q_JOINED 20

#define Q_PROMPT 0
#define Q_ANSWER 1

#define Q_NONE 0
#define Q_START 1
#define Q_STEER 2
#define Q_INTERRUPT 3
#define Q_RESTORE 4
#define Q_OK 0
#define Q_INVALID 1
#define Q_FULL 2
#define Q_NOT_WRITABLE 3

#define BOOK_SELECTED 0
#define BOOK_WRITABLE 8
#define BOOK_SEQUENCE 16
#define BOOK_INTERRUPT_SEQUENCE 24
#define BOOK_THREADS 32
#define THREAD_RUNNING 0
#define THREAD_START 8
#define THREAD_COUNT 16
#define THREAD_INTERRUPT 24
#define THREAD_HOLD 32
#define THREAD_OFFLINE 40
#define THREAD_AUTOMATIC 48
#define THREAD_ROWS 56
#define ROW_ID 0
#define ROW_ATTEMPT 8
#define ROW_SOURCE 16
#define ROW_PHASE 24
#define ROW_COHORT 32
#define ROW_UNCERTAIN 40
#define ROW_SIZE 48
#define THREAD_SIZE (THREAD_ROWS + QUEUE_ROWS * ROW_SIZE)

#define EVENT_KIND 0
#define EVENT_THREAD 8
#define EVENT_VALUE 16
#define EVENT_DETAIL 24
#define EFFECT_KIND 0
#define EFFECT_THREAD 8
#define EFFECT_TURN 16
#define EFFECT_ATTEMPT 24
#define EFFECT_SOURCE 32
#define EFFECT_ID 40
#define VIEW_TARGET 0
#define VIEW_RUNNING 8
#define VIEW_STARTING 16
#define VIEW_STOPPING 24
#define VIEW_HOLD 32
#define VIEW_OFFLINE 40

#ifndef __ASSEMBLER__
#include <cstddef>
#include <cstdint>

namespace cooldex {
using Word = std::uint64_t;

struct Row {
    Word id, attempt, source, phase, cohort, uncertain;
};
struct Thread {
    Word running, starting, count, interrupt, hold, offline, automatic;
    Row rows[QUEUE_ROWS];
};
struct Book {
    Word selected, writable, sequence, interrupt_sequence;
    Thread threads[QUEUE_THREADS];
};

// Thread slots are 1-based. Enter/Tab/Intervene carry (occurrence, source), Started carries
// (start attempt, turn), Focus carries writable (0/1), terminals carry turn.
// Observed carries a standalone automatic turn. Joined binds a local start to one.
// Unwritten takes an exact attempt whose text never reached the pipe. Retire
// drains local edits on permanent loss (0 = slot only, 1 = whole service).
// Receipt/Reject/Uncertain carry the message attempt. Release takes the refused
// start attempt returned by Restore. InterruptRefused takes the Interrupt token
// in its own sequence. Reconnect carries the reconciled turn (0 = idle).
// Intervene targets only the running turn. Its rejection returns Restore immediately
// with the rejected attempt, without a Release barrier. Unused fields are zero.
struct Event {
    Word kind, thread, value = 0, detail = 0;
};
struct Effect {
    Word kind, thread, turn, attempt, source, id;
};

// The window copies this projection after each accepted event. Only a turn
// initiated by the operator supplies a nonzero intervention target (running).
struct QueueView {
    Word target = 0, running = 0, starting = 0, stopping = 0, hold = 0;
    bool offline = false;
};

// Initialize the book to zero once. Deliver in order, then poll after the batch.
// One effect carries at most one occurrence. Text stays with the caller.
extern "C" unsigned cooldex_queue_step(Book*, const Event*, Effect*) noexcept;
extern "C" void cooldex_queue_view(const Book*, Word slot, QueueView*) noexcept;

static_assert(offsetof(QueueView, target) == VIEW_TARGET && offsetof(QueueView, running) == VIEW_RUNNING
              && offsetof(QueueView, starting) == VIEW_STARTING && offsetof(QueueView, stopping) == VIEW_STOPPING
              && offsetof(QueueView, hold) == VIEW_HOLD && offsetof(QueueView, offline) == VIEW_OFFLINE);
static_assert(offsetof(Book, threads) == BOOK_THREADS && offsetof(Book, sequence) == BOOK_SEQUENCE
              && offsetof(Book, interrupt_sequence) == BOOK_INTERRUPT_SEQUENCE
              && offsetof(Book, selected) == BOOK_SELECTED && offsetof(Book, writable) == BOOK_WRITABLE);
static_assert(sizeof(Thread) == THREAD_SIZE && offsetof(Thread, rows) == THREAD_ROWS
              && offsetof(Thread, running) == THREAD_RUNNING && offsetof(Thread, starting) == THREAD_START
              && offsetof(Thread, interrupt) == THREAD_INTERRUPT && offsetof(Thread, hold) == THREAD_HOLD
              && offsetof(Thread, offline) == THREAD_OFFLINE
              && offsetof(Thread, automatic) == THREAD_AUTOMATIC && offsetof(Thread, count) == THREAD_COUNT);
static_assert(sizeof(Row) == ROW_SIZE && offsetof(Row, id) == ROW_ID && offsetof(Row, attempt) == ROW_ATTEMPT
              && offsetof(Row, source) == ROW_SOURCE && offsetof(Row, phase) == ROW_PHASE
              && offsetof(Row, cohort) == ROW_COHORT && offsetof(Row, uncertain) == ROW_UNCERTAIN);
static_assert(offsetof(Event, kind) == EVENT_KIND && offsetof(Event, thread) == EVENT_THREAD
              && offsetof(Event, value) == EVENT_VALUE && offsetof(Event, detail) == EVENT_DETAIL);
static_assert(offsetof(Effect, kind) == EFFECT_KIND && offsetof(Effect, thread) == EFFECT_THREAD
              && offsetof(Effect, turn) == EFFECT_TURN && offsetof(Effect, attempt) == EFFECT_ATTEMPT
              && offsetof(Effect, source) == EFFECT_SOURCE && offsetof(Effect, id) == EFFECT_ID);
} // namespace cooldex
#endif
