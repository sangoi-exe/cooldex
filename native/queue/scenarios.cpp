#include "queue.h"

#include <cstdlib>
#include <cstring>
#include <iostream>
#include <source_location>
#include <string>
#include <string_view>
#include <vector>

namespace {
using namespace cooldex;

struct Expected {
    Word kind = Q_NONE, turn = 0, attempt = 0, id = 0, source = Q_PROMPT;
};

constexpr std::string_view effects[] = {"None", "Start", "Steer", "Interrupt", "Restore"};

struct Trace {
    const std::vector<std::string> text; // Occurrence IDs start at one.
    Book book{};

    void step(Event event, Expected want = {}, unsigned status = Q_OK,
              std::source_location at = std::source_location::current()) {
        Book before{};
        if (status != Q_OK) {
            before = book;
        }
        Effect out{};
        const auto result = cooldex_queue_step(&book, &event, &out);
        const Word thread = want.kind == Q_NONE ? 0 : event.thread;
        if (result != status || out.kind != want.kind || out.thread != thread
            || out.turn != want.turn || out.attempt != want.attempt
            || out.id != want.id || out.source != want.source
            || (status != Q_OK && std::memcmp(&book, &before, sizeof book) != 0)) {
            std::cerr << "scenarios.cpp:" << at.line() << " event=" << event.kind << " thread=" << event.thread
                      << " expected status/effect/turn/attempt/id/source " << status << '/' << effects[want.kind]
                      << '/' << want.turn << '/' << want.attempt << '/' << want.id << '/' << want.source
                      << "; got " << result << '/' << out.kind << '/' << out.turn << '/' << out.attempt
                      << '/' << out.id << '/' << out.source << " thread=" << out.thread << '\n';
            std::exit(EXIT_FAILURE);
        }
        if (out.kind != Q_NONE) {
            std::cout << effects[out.kind] << " thread=" << out.thread << " turn=" << out.turn;
            if (out.id) {
                std::cout << " attempt=" << out.attempt << " occurrence=" << out.id
                          << (out.source == Q_ANSWER ? " answer: " : " prompt: ") << text.at(out.id - 1);
            }
            std::cout << '\n';
        }
    }

    void recorded_start(Word attempt, Word turn) {
        step({Q_STARTED, 1, attempt, turn});
        step({Q_RECEIPT, 1, attempt});
    }

    void begin() {
        step({Q_FOCUS, 1, 1});
        step({Q_ENTER, 1, 1}, {Q_START, 0, 1, 1});
        recorded_start(1, 10);
    }
};

void dispatch() {
    Trace t{{"open", "behind start", "queued", "rejected"}};
    t.step({Q_FOCUS, 1, 1});
    t.step({Q_ENTER, 1, 1}, {Q_START, 0, 1, 1});
    t.step({Q_STARTED, 1, 99, 90});
    t.step({Q_ENTER, 1, 2});
    t.step({Q_POLL, 1});
    t.recorded_start(1, 10);
    t.step({Q_TAB, 1, 3});
    t.step({Q_ENTER, 1, 4}, {Q_STEER, 10, 2, 4});
    t.step({Q_REJECT, 1, 2});
    t.step({Q_COMPLETED, 1, 90});
    t.step({Q_POLL, 1});
    t.step({Q_COMPLETED, 1, 10});
    t.step({Q_POLL, 1}, {Q_START, 0, 3, 4});
    t.recorded_start(3, 11);
    t.step({Q_COMPLETED, 1, 11});
    t.step({Q_POLL, 1}, {Q_START, 0, 4, 2});
    t.recorded_start(4, 12);
    t.step({Q_COMPLETED, 1, 12});
    t.step({Q_POLL, 1}, {Q_START, 0, 5, 3});
}

void receipt() {
    for (bool parked : {false, true}) {
        for (bool late : {false, true}) {
            Trace t{{"open", "Q", "rejected edit", "S"}};
            t.begin();
            t.step({Q_TAB, 1, 2});
            t.step({Q_ENTER, 1, 3}, {Q_STEER, 10, 2, 3});
            t.step({Q_REJECT, 1, 2});
            t.step({Q_ENTER, 1, 4}, {Q_STEER, 10, 3, 4});
            t.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
            t.step({Q_FOCUS, parked ? 2u : 1u, 0});
            if (!late) {
                t.step({Q_RECEIPT, 1, 3});
            }
            t.step({Q_INTERRUPTED, 1, 10});
            t.step({Q_POLL, 1});
            if (late) {
                t.step({Q_RECEIPT, 1, 3});
            }
            t.step({Q_RECEIPT, 1, 3});
            t.step({Q_POLL, 1});
            t.step({Q_FOCUS, 1, 1});
            t.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 2});
            t.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 3});
            t.step({Q_POLL, 1});
            t.step({Q_POLL, 1});
        }
    }
}

void navigation() {
    for (bool away : {false, true}) {
        for (bool confirmed : {false, true}) {
            Trace t{{"open", "X", "S"}};
            t.begin();
            t.step({Q_ENTER, 1, 2}, {Q_STEER, 10, 2, 2});
            t.step({Q_UNCERTAIN, 1, 2});
            t.step({Q_ENTER, 1, 3}, {Q_STEER, 10, 3, 3});
            t.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
            t.step({Q_FOCUS, 2, 1});
            t.step({Q_RECEIPT, 2, 3});
            if (!away) {
                t.step({Q_FOCUS, 1, 1});
            }
            t.step({Q_INTERRUPTED, 1, 10});
            t.step({Q_POLL, 2});
            t.step({Q_POLL, 1});
            if (away) {
                t.step({Q_FOCUS, 1, 1});
            }
            t.step({Q_RECEIPT, 1, 99});
            t.step({Q_POLL, 1});
            if (confirmed) {
                t.step({Q_RECEIPT, 1, 3});
            }
            t.step({Q_RECEIPT, 1, 2});
            if (!confirmed) {
                t.step({Q_POLL, 1}, {Q_START, 0, 4, 3});
                t.recorded_start(4, 11);
                t.step({Q_COMPLETED, 1, 11});
            }
            t.step({Q_POLL, 1});
        }
    }
}

void election() {
    Trace t{{"open", "same", "same", "!literal", "same", "same"}};
    t.begin();
    t.step({Q_ENTER, 1, 2, Q_ANSWER}, {Q_STEER, 10, 2, 2, Q_ANSWER});
    t.step({Q_ENTER, 1, 3, Q_ANSWER}, {Q_STEER, 10, 3, 3, Q_ANSWER});
    t.step({Q_ENTER, 1, 4}, {Q_STEER, 10, 4, 4});
    t.step({Q_ENTER, 1, 5, Q_ANSWER}, {Q_STEER, 10, 5, 5, Q_ANSWER});
    t.step({Q_ENTER, 1, 6, Q_ANSWER}, {Q_STEER, 10, 6, 6, Q_ANSWER});
    t.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
    t.step({Q_RECEIPT, 1, 5});
    t.step({Q_INTERRUPTED, 1, 10});
    t.step({Q_RECEIPT, 1, 3});
    t.step({Q_POLL, 1}, {Q_START, 0, 7, 2, Q_ANSWER});
    t.step({Q_RECEIPT, 1, 2});
    t.step({Q_POLL, 1});
    t.recorded_start(7, 11);
    t.step({Q_COMPLETED, 1, 11});
    t.step({Q_POLL, 1}, {Q_START, 0, 8, 4});
    t.recorded_start(8, 12);
    t.step({Q_COMPLETED, 1, 12});
    t.step({Q_POLL, 1}, {Q_START, 0, 9, 6, Q_ANSWER});

    Trace normal{{"open", "steer", "ordinary"}};
    normal.begin();
    normal.step({Q_ENTER, 1, 2}, {Q_STEER, 10, 2, 2});
    normal.step({Q_TAB, 1, 3});
    normal.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
    normal.step({Q_COMPLETED, 1, 10});
    normal.step({Q_INTERRUPTED, 1, 10});
    normal.step({Q_POLL, 1});
    normal.step({Q_RECEIPT, 1, 2});
    normal.step({Q_POLL, 1}, {Q_START, 0, 3, 3});

    // The interruption protects the edits it found, not later work. A new
    // steer after Esc was never elected, even if it has the same text.
    Trace later{{"open", "old edit", "same", "same", "new edit"}};
    later.begin();
    later.step({Q_TAB, 1, 2});
    later.step({Q_ENTER, 1, 3}, {Q_STEER, 10, 2, 3});
    later.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
    later.step({Q_ENTER, 1, 4, Q_ANSWER}, {Q_STEER, 10, 3, 4, Q_ANSWER});
    later.step({Q_INTERRUPTED, 1, 10});
    later.step({Q_TAB, 1, 5});
    later.step({Q_RECEIPT, 1, 2});
    later.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 2});
    later.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 4, Q_ANSWER});
    later.step({Q_POLL, 1}, {Q_START, 0, 4, 5});
}

void capacity() {
    Trace t{std::vector<std::string>(QUEUE_ROWS + 1, "queued")};
    t.step({Q_FOCUS, 0, 1}, {}, Q_INVALID);
    t.step({Q_FOCUS, QUEUE_THREADS + 1, 1}, {}, Q_INVALID);
    t.step({Q_FOCUS, 1, 0});
    t.step({Q_ENTER, 1, 1}, {}, Q_NOT_WRITABLE);
    t.step({Q_FOCUS, 1, 1});
    t.step({Q_TAB, 2, 1}, {}, Q_NOT_WRITABLE);
    for (Word id = 1; id <= QUEUE_ROWS; ++id) {
        t.step({Q_TAB, 1, id});
    }
    t.step({Q_TAB, 1, QUEUE_ROWS + 1}, {}, Q_FULL);
    for (Word id = 1; id <= QUEUE_ROWS; ++id) {
        t.step({Q_POLL, 1}, {Q_START, 0, id, id});
        t.recorded_start(id, 100 + id);
        t.step({Q_COMPLETED, 1, 100 + id});
    }
    t.step({Q_POLL, 1});
}

void cohort() {
    // B belongs to the earlier interruption. Its survival cannot authorize Q.
    for (bool late : {true, false}) {
        Trace t{{"open", "A", "B", "Q", "S"}};
        t.begin();
        t.step({Q_ENTER, 1, 2}, {Q_STEER, 10, 2, 2});
        t.step({Q_ENTER, 1, 3}, {Q_STEER, 10, 3, 3});
        t.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
        t.step({Q_INTERRUPTED, 1, 10});
        t.step({Q_POLL, 1}, {Q_START, 0, 4, 2});
        t.recorded_start(4, 11);
        t.step({Q_TAB, 1, 4});
        t.step({Q_ENTER, 1, 5}, {Q_STEER, 11, 5, 5});
        t.step({Q_ESC, 1}, {Q_INTERRUPT, 11, 2});
        if (!late) {
            t.step({Q_RECEIPT, 1, 5});
        }
        t.step({Q_INTERRUPTED, 1, 11});
        if (late) {
            t.step({Q_RECEIPT, 1, 5});
        }
        t.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 4});
        t.step({Q_POLL, 1}, {Q_START, 0, 6, 3});
        t.recorded_start(6, 12);
        t.step({Q_COMPLETED, 1, 12});
        t.step({Q_POLL, 1});
    }

    // A deliberate start leaves both groups waiting for their first retry.
    Trace t{{"open", "Q1", "A", "explicit", "Q2", "S"}};
    t.begin();
    t.step({Q_TAB, 1, 2});
    t.step({Q_ENTER, 1, 3}, {Q_STEER, 10, 2, 3});
    t.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
    t.step({Q_INTERRUPTED, 1, 10});
    t.step({Q_ENTER, 1, 4}, {Q_START, 0, 3, 4});
    t.recorded_start(3, 11);
    t.step({Q_TAB, 1, 5});
    t.step({Q_ENTER, 1, 6}, {Q_STEER, 11, 4, 6});
    t.step({Q_ESC, 1}, {Q_INTERRUPT, 11, 2});
    t.step({Q_INTERRUPTED, 1, 11});
    t.step({Q_POLL, 1}, {Q_START, 0, 5, 3});
    t.recorded_start(5, 12);
    t.step({Q_RECEIPT, 1, 4});
    t.step({Q_COMPLETED, 1, 12});
    t.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 5});
    t.step({Q_POLL, 1}, {Q_START, 0, 6, 2});
}

void uncertain() {
    for (bool late : {true, false}) {
        for (bool rejected : {false, true}) {
            Trace t{{"open", "Q", "S", "later"}};
            t.begin();
            t.step({Q_TAB, 1, 2});
            t.step({Q_ENTER, 1, 3}, {Q_STEER, 10, 2, 3});
            t.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
            if (!late) {
                t.step({Q_UNCERTAIN, 1, 2});
            }
            t.step({Q_INTERRUPTED, 1, 10});
            if (late) {
                t.step({Q_UNCERTAIN, 1, 2});
            }
            t.step({Q_POLL, 1});
            t.step({Q_RECEIPT, 1, 99});
            t.step({Q_POLL, 1});
            const Word settlement = rejected ? Q_REJECT : Q_RECEIPT;
            t.step({settlement, 1, 2});
            t.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 2});
            if (rejected) {
                t.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 3});
            }
            t.step({Q_POLL, 1});
            t.step({Q_TAB, 1, 4});
            t.step({Q_POLL, 1}, {Q_START, 0, 3, 4});
        }
    }
}

void refusal() {
    for (bool late : {true, false}) {
        Trace t{{"open", "Q", "S"}};
        t.begin();
        t.step({Q_TAB, 1, 2});
        t.step({Q_ENTER, 1, 3}, {Q_STEER, 10, 2, 3});
        if (!late) {
            t.step({Q_REJECT, 1, 2});
        }
        t.step({Q_COMPLETED, 1, 10});
        if (late) {
            t.step({Q_REJECT, 1, 2});
        }
        t.step({Q_UNCERTAIN, 1, 2});
        t.step({Q_POLL, 1}, {Q_START, 0, 3, 3});
        t.recorded_start(3, 11);
        t.step({Q_RECEIPT, 1, 2});
        t.step({Q_COMPLETED, 1, 11});
        t.step({Q_POLL, 1}, {Q_START, 0, 4, 2});
    }
}

void refused_start() {
    Trace t{{"!literal\nsegunda linha", "next", "while held"}};
    t.step({Q_FOCUS, 1, 1});
    t.step({Q_ENTER, 1, 1, Q_ANSWER}, {Q_START, 0, 1, 1, Q_ANSWER});
    t.step({Q_ENTER, 1, 2});
    t.step({Q_FOCUS, 2, 1});
    t.step({Q_UNCERTAIN, 1, 1});
    t.step({Q_REJECT, 1, 1});
    t.step({Q_STARTED, 1, 1, 10});
    t.step({Q_POLL, 1});
    t.step({Q_FOCUS, 1, 1});
    t.step({Q_RELEASE, 1, 1}); // No editor handoff yet.
    t.step({Q_POLL, 1}, {Q_RESTORE, 0, 1, 1, Q_ANSWER});
    t.step({Q_RECEIPT, 1, 1});
    t.step({Q_DISCONNECT, 1});
    t.step({Q_RELEASE, 1, 1}, {}, Q_NOT_WRITABLE);
    t.step({Q_RECONNECT, 1});
    t.step({Q_ENTER, 1, 3});
    t.step({Q_POLL, 1});
    t.step({Q_RELEASE, 1, 1});
    t.step({Q_POLL, 1}, {Q_START, 0, 2, 2});
    t.step({Q_REJECT, 1, 2});
    t.step({Q_POLL, 1}, {Q_RESTORE, 0, 2, 2});
    t.step({Q_RELEASE, 1, 1}); // Not a release of the second refusal.
    t.step({Q_POLL, 1});
    t.step({Q_RELEASE, 1, 2});
    t.step({Q_POLL, 1}, {Q_START, 0, 3, 3});
    t.recorded_start(3, 11);
    t.step({Q_COMPLETED, 1, 11});
    t.step({Q_POLL, 1});
}

void late_start() {
    // Even on a healthy connection, completing a turn is not a recording receipt.
    Trace admitted{{"accepted", "next"}};
    admitted.step({Q_FOCUS, 1, 1});
    admitted.step({Q_ENTER, 1, 1}, {Q_START, 0, 1, 1});
    admitted.step({Q_STARTED, 1, 1, 10});
    admitted.step({Q_TAB, 1, 2});
    admitted.step({Q_COMPLETED, 1, 10});
    admitted.step({Q_POLL, 1});
    admitted.step({Q_RECEIPT, 1, 1});
    admitted.step({Q_POLL, 1}, {Q_START, 0, 2, 2});

    for (bool receipt_first : {true, false}) {
        Trace t{{"same", "same"}};
        t.step({Q_FOCUS, 1, 1});
        t.step({Q_ENTER, 1, 1}, {Q_START, 0, 1, 1});
        t.step({Q_DISCONNECT, 1});
        t.step({Q_ENTER, 1, 2}, {}, Q_NOT_WRITABLE);
        t.step({Q_RECONNECT, 1});
        t.step({Q_ENTER, 1, 2, Q_ANSWER});
        t.step({Q_RECEIPT, 2, 1});
        t.step({Q_POLL, 1});
        if (receipt_first) {
            t.step({Q_RECEIPT, 1, 1});
            t.step({Q_REJECT, 1, 1});
            t.step({Q_POLL, 1});
        }
        t.step({Q_STARTED, 1, 1, 10});
        t.step({Q_STARTED, 1, 1, 11});
        t.step({Q_COMPLETED, 1, 10});
        if (!receipt_first) {
            t.step({Q_REJECT, 1, 1});
            t.step({Q_POLL, 1});
            t.step({Q_RECEIPT, 1, 1});
        }
        t.step({Q_POLL, 1}, {Q_START, 0, 2, 2, Q_ANSWER});
        t.step({Q_RECEIPT, 1, 1});
        t.step({Q_POLL, 1});
    }
}

void retry_start() {
    // Losing A before the first byte leaves Q protected only if B can still retry.
    for (bool sibling : {false, true}) {
        Trace t{{"open", "Q", "A", "B", "later"}};
        t.begin();
        t.step({Q_TAB, 1, 2});
        t.step({Q_ENTER, 1, 3, Q_ANSWER}, {Q_STEER, 10, 2, 3, Q_ANSWER});
        t.step({Q_ENTER, 1, 4}, {Q_STEER, 10, 3, 4});
        t.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
        t.step({Q_INTERRUPTED, 1, 10});
        t.step({Q_POLL, 1}, {Q_START, 0, 4, 3, Q_ANSWER});
        if (!sibling) {
            t.step({Q_RECEIPT, 1, 3});
        }
        t.step({Q_TAB, 1, 5});
        t.step({Q_UNWRITTEN, 1, 4}, {Q_RESTORE, 0, 4, 3, Q_ANSWER});
        if (sibling) {
            t.step({Q_POLL, 1}, {Q_START, 0, 5, 4});
            t.recorded_start(5, 11);
            t.step({Q_COMPLETED, 1, 11});
            t.step({Q_POLL, 1}, {Q_START, 0, 6, 2});
        } else {
            t.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 2});
            t.step({Q_POLL, 1}, {Q_START, 0, 5, 5});
        }
    }

    // B's receipt must not decide whether A's pending retry released Q.
    for (bool admitted : {false, true}) {
        Trace t{{"open", "Q", "A", "B", "later"}};
        t.begin();
        t.step({Q_TAB, 1, 2});
        t.step({Q_ENTER, 1, 3}, {Q_STEER, 10, 2, 3});
        t.step({Q_ENTER, 1, 4}, {Q_STEER, 10, 3, 4});
        t.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
        t.step({Q_INTERRUPTED, 1, 10});
        t.step({Q_POLL, 1}, {Q_START, 0, 4, 3});
        t.step({Q_RECEIPT, 1, 2});
        t.step({Q_RECEIPT, 1, 3});
        t.step({Q_TAB, 1, 5});
        if (admitted) {
            t.recorded_start(4, 11);
            t.step({Q_COMPLETED, 1, 11});
            t.step({Q_POLL, 1}, {Q_START, 0, 5, 2});
        } else {
            t.step({Q_REJECT, 1, 4});
            t.step({Q_POLL, 1}, {Q_RESTORE, 0, 4, 3});
            t.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 2});
            t.step({Q_POLL, 1});
            t.step({Q_RELEASE, 1, 4});
            t.step({Q_POLL, 1}, {Q_START, 0, 5, 5});
        }
    }
}

void interrupt() {
    Trace wake{{"unsent"}};
    wake.step({Q_OBSERVED, 1, 0}, {}, Q_INVALID);
    wake.step({Q_OBSERVED, 1, 11});
    wake.step({Q_FOCUS, 1, 1});
    wake.step({Q_TAB, 1, 1});
    wake.step({Q_COMPLETED, 1, 10});
    wake.step({Q_POLL, 1});
    wake.step({Q_ESC, 1}, {Q_INTERRUPT, 11, 1});
    wake.step({Q_INTERRUPT_REFUSED, 1, 1});
    wake.step({Q_ESC, 1}, {Q_INTERRUPT, 11, 2});
    wake.step({Q_INTERRUPTED, 1, 11});
    wake.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 1});
    wake.step({Q_POLL, 1});

    Trace t{{"open", "before", "after"}};
    t.begin();
    t.step({Q_ENTER, 1, 2}, {Q_STEER, 10, 2, 2});
    t.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
    t.step({Q_INTERRUPT_REFUSED, 1, 1});
    t.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 2});
    t.step({Q_INTERRUPT_REFUSED, 1, 1});
    t.step({Q_ENTER, 1, 3}, {Q_STEER, 10, 3, 3});
    t.step({Q_ESC, 1});
    t.step({Q_INTERRUPTED, 1, 10});
    t.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 3});
    t.step({Q_POLL, 1}, {Q_START, 0, 4, 2});

    Trace refused{{"open", "not elected"}};
    refused.begin();
    refused.step({Q_ENTER, 1, 2}, {Q_STEER, 10, 2, 2});
    refused.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
    refused.step({Q_INTERRUPT_REFUSED, 1, 1});
    refused.step({Q_INTERRUPTED, 1, 10});
    refused.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 2});
    refused.step({Q_POLL, 1});
}

void disconnect() {
    Trace t{{"open", "queued", "unconfirmed", "other thread"}};
    t.begin();
    t.step({Q_TAB, 1, 2});
    t.step({Q_ENTER, 1, 3}, {Q_STEER, 10, 2, 3});
    t.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
    t.step({Q_DISCONNECT, 1});
    t.step({Q_FOCUS, 2, 1});
    t.step({Q_ENTER, 2, 4}, {Q_START, 0, 3, 4});
    t.step({Q_FOCUS, 1, 1});
    t.step({Q_RECONNECT, 1, 11}, {}, Q_INVALID);
    t.step({Q_ESC, 1}, {}, Q_NOT_WRITABLE);
    t.step({Q_RECONNECT, 1, 10});
    t.step({Q_ESC, 1});
    t.step({Q_INTERRUPTED, 1, 10});
    t.step({Q_POLL, 1});
    t.step({Q_FOCUS, 1, 0});
    t.step({Q_RECEIPT, 1, 2});
    t.step({Q_POLL, 1});
    t.step({Q_FOCUS, 1, 1});
    t.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 2});
    t.step({Q_POLL, 1});
}

void intervention() {
    Trace interrupted{{"opening", "queued", "steer", "later"}};
    interrupted.step({Q_FOCUS, 1, 1});
    interrupted.step({Q_ENTER, 1, 1}, {Q_START, 0, 1, 1});
    interrupted.step({Q_STARTED, 1, 1, 10});
    interrupted.step({Q_TAB, 1, 2});
    interrupted.step({Q_INTERVENE, 1, 3}, {Q_STEER, 10, 2, 3});
    interrupted.step({Q_INTERRUPTED, 1, 10});
    interrupted.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 2});
    interrupted.step({Q_TAB, 1, 4});
    interrupted.step({Q_POLL, 1});
    interrupted.step({Q_RECEIPT, 1, 1});
    interrupted.step({Q_POLL, 1});
    interrupted.step({Q_RECEIPT, 1, 2});
    interrupted.step({Q_POLL, 1}, {Q_START, 0, 3, 4});

    for (Word terminal : {Q_INTERRUPTED, Q_COMPLETED}) {
        Trace t{{"open", "prompt", "answer", "ordinary steer", "during stop"}};
        t.begin();
        t.step({Q_INTERVENE, 1, 3, Q_ANSWER}, {Q_STEER, 10, 2, 3, Q_ANSWER});
        t.step({Q_INTERVENE, 1, 2}, {Q_STEER, 10, 3, 2});
        t.step({Q_UNCERTAIN, 1, 3});
        t.step({Q_ENTER, 1, 4}, {Q_STEER, 10, 4, 4});
        t.step({Q_ESC, 1}, {Q_INTERRUPT, 10, 1});
        t.step({Q_INTERVENE, 1, 5}, {}, Q_NOT_WRITABLE);
        t.step({terminal, 1, 10});
        t.step({Q_POLL, 1});
        t.step({Q_RECEIPT, 1, 3});
        t.step({Q_REJECT, 1, 3});
        t.step({Q_POLL, 1});
        t.step({Q_FOCUS, 2, 1});
        t.step({Q_REJECT, 2, 2});
        t.step({Q_REJECT, 1, 2}, {Q_RESTORE, 0, 2, 3, Q_ANSWER});
        t.step({Q_REJECT, 1, 2});
        t.step({Q_FOCUS, 1, 1});
        if (terminal == Q_INTERRUPTED) {
            t.step({Q_POLL, 1}, {Q_START, 0, 5, 4});
        } else {
            t.step({Q_RECEIPT, 1, 4});
            t.step({Q_POLL, 1});
        }
    }

    Trace t{std::vector<std::string>(2 * QUEUE_ROWS + 3, "edit")};
    t.step({Q_FOCUS, 1, 1});
    t.step({Q_INTERVENE, 1, 1}, {}, Q_NOT_WRITABLE);
    t.step({Q_ENTER, 1, 1}, {Q_START, 0, 1, 1});
    t.step({Q_INTERVENE, 1, 2}, {}, Q_NOT_WRITABLE);
    t.recorded_start(1, 10);
    t.step({Q_FOCUS, 2, 1});
    t.step({Q_INTERVENE, 1, 2}, {}, Q_NOT_WRITABLE);
    t.step({Q_FOCUS, 1, 0});
    t.step({Q_INTERVENE, 1, 2}, {}, Q_NOT_WRITABLE);
    t.step({Q_FOCUS, 1, 1});
    t.step({Q_INTERVENE, 1, 0}, {}, Q_INVALID);
    t.step({Q_INTERVENE, 1, 2, 2}, {}, Q_INVALID);
    for (Word id = 2; id <= QUEUE_ROWS + 2; ++id) {
        t.step({Q_INTERVENE, 1, id}, {Q_STEER, 10, id, id});
        t.step({Q_REJECT, 1, id}, {Q_RESTORE, 0, id, id});
    }
    for (Word id = QUEUE_ROWS + 3; id <= 2 * QUEUE_ROWS + 2; ++id) {
        t.step({Q_INTERVENE, 1, id}, {Q_STEER, 10, id, id});
    }
    t.step({Q_INTERVENE, 1, 2 * QUEUE_ROWS + 3}, {}, Q_FULL);
    t.step({Q_RECEIPT, 1, QUEUE_ROWS + 3});
    t.step({Q_INTERVENE, 1, 2 * QUEUE_ROWS + 3}, {Q_STEER, 10, 2 * QUEUE_ROWS + 3, 2 * QUEUE_ROWS + 3});
}

void unwritten() {
    Trace t{{"first", "answer", "once", "later"}};
    t.step({Q_FOCUS, 1, 1});
    t.step({Q_ENTER, 1, 1}, {Q_START, 0, 1, 1});
    t.step({Q_UNWRITTEN, 1, 1}, {Q_RESTORE, 0, 1, 1});
    t.step({Q_UNWRITTEN, 1, 1});
    t.step({Q_ENTER, 1, 2, Q_ANSWER}, {Q_START, 0, 2, 2, Q_ANSWER});
    t.step({Q_RECEIPT, 1, 2});
    t.step({Q_UNWRITTEN, 1, 2});
    t.step({Q_JOINED, 1, 2, 10});
    t.step({Q_INTERVENE, 1, 3}, {}, Q_NOT_WRITABLE);
    t.step({Q_COMPLETED, 1, 10});
    t.step({Q_ENTER, 1, 1}, {Q_START, 0, 3, 1});
    t.recorded_start(3, 11);
    t.step({Q_INTERVENE, 1, 3, Q_ANSWER}, {Q_STEER, 11, 4, 3, Q_ANSWER});
    t.step({Q_TAB, 1, 4});
    t.step({Q_COMPLETED, 1, 11});
    t.step({Q_FOCUS, 2, 1});
    t.step({Q_UNWRITTEN, 1, 4}, {Q_RESTORE, 0, 4, 3, Q_ANSWER});
    t.step({Q_RETIRE, 1}, {Q_RESTORE, 0, 0, 4});
    t.step({Q_RETIRE, 1});
    t.step({Q_OBSERVED, 1, 12});
    t.step({Q_FOCUS, 1, 0});
    t.step({Q_ESC, 1}, {Q_INTERRUPT, 12, 1});
    t.step({Q_RETIRE, 1, 1});
    t.step({Q_RECONNECT, 1, 0}, {}, Q_INVALID);
}

void full_start() {
    Trace t{std::vector<std::string>(QUEUE_ROWS + 1, "same")};
    t.step({Q_FOCUS, 1, 1});
    t.step({Q_ENTER, 1, 1}, {Q_START, 0, 1, 1});
    for (Word id = 2; id <= QUEUE_ROWS; ++id) {
        t.step({Q_TAB, 1, id});
    }
    t.step({Q_ENTER, 1, QUEUE_ROWS + 1}, {}, Q_FULL);
    t.step({Q_REJECT, 1, 1});
    t.step({Q_POLL, 1}, {Q_RESTORE, 0, 1, 1});
    t.step({Q_TAB, 1, QUEUE_ROWS + 1});
    t.step({Q_POLL, 1});
    t.step({Q_RELEASE, 1, 1});
    for (Word id = 2; id <= QUEUE_ROWS + 1; ++id) {
        t.step({Q_POLL, 1}, {Q_START, 0, id, id});
        t.recorded_start(id, 100 + id);
        t.step({Q_COMPLETED, 1, 100 + id});
    }
    t.step({Q_POLL, 1});
}
} // namespace

int main(int argc, char** argv) {
    constexpr struct {
        std::string_view name;
        void (*run)();
    } scenarios[] = {{"dispatch", dispatch}, {"receipt", receipt}, {"navigation", navigation},
                     {"election", election}, {"capacity", capacity}, {"cohort", cohort},
                     {"uncertain", uncertain}, {"refusal", refusal},
                     {"refused-start", refused_start}, {"late-start", late_start},
                     {"retry-start", retry_start}, {"interrupt", interrupt},
                     {"disconnect", disconnect}, {"full-start", full_start},
                     {"intervention", intervention}, {"unwritten", unwritten}};
    for (const auto& scenario : scenarios) {
        if (argc == 1 || (argc == 2 && scenario.name == argv[1])) {
            std::cout << "== " << scenario.name << " ==\n";
            scenario.run();
            if (argc == 2) {
                return EXIT_SUCCESS;
            }
        }
    }
    if (argc != 1) {
        std::cerr << "Expected one of:";
        for (const auto& scenario : scenarios) {
            std::cerr << ' ' << scenario.name;
        }
        std::cerr << '\n';
        return EXIT_FAILURE;
    }
}
