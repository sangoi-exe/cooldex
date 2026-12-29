#include "queue.h"

#include <cstdlib>
#include <cstring>
#include <iostream>
#include <source_location>
#include <string_view>
#include <vector>

namespace {
using namespace cooldex;

struct Expected {
    Word kind = Q_NONE, turn = 0, attempt = 0, id = 0, source = Q_PROMPT;
};

constexpr std::string_view effects[] = {"None", "Start", "Steer", "Interrupt", "Restore"};

struct Trace {
    const std::vector<std::string_view> text; // Occurrence IDs start at one.
    Book book{};

    void step(Event event, Expected want = {}, unsigned status = Q_OK,
              std::source_location at = std::source_location::current()) {
        Book before{};
        if (status != Q_OK) {
            before = book;
        }
        Effect out{};
        const auto result = cooldex_queue_step(&book, &event, &out);
        const bool message = want.id != 0;
        if (result != status || out.kind != want.kind || out.id != want.id
            || (want.kind != Q_NONE && (out.thread != event.thread || out.turn != want.turn))
            || (message && (out.attempt != want.attempt || out.source != want.source))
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

    void begin() {
        step({Q_FOCUS, 1, 1});
        step({Q_ENTER, 1, 1}, {Q_START, 0, 1, 1});
        step({Q_STARTED, 1, 1, 10});
    }
};

void dispatch() {
    Trace t{{"open", "behind start", "queued", "rejected"}};
    t.step({Q_FOCUS, 1, 1});
    t.step({Q_ENTER, 1, 1}, {Q_START, 0, 1, 1});
    t.step({Q_STARTED, 1, 99, 90});
    t.step({Q_ENTER, 1, 2});
    t.step({Q_POLL, 1});
    t.step({Q_STARTED, 1, 1, 10});
    t.step({Q_TAB, 1, 3});
    t.step({Q_ENTER, 1, 4}, {Q_STEER, 10, 2, 4});
    t.step({Q_REJECT, 1, 2});
    t.step({Q_COMPLETED, 1, 90});
    t.step({Q_POLL, 1});
    t.step({Q_COMPLETED, 1, 10});
    t.step({Q_POLL, 1}, {Q_START, 0, 3, 4});
    t.step({Q_STARTED, 1, 3, 11});
    t.step({Q_COMPLETED, 1, 11});
    t.step({Q_POLL, 1}, {Q_START, 0, 4, 2});
    t.step({Q_STARTED, 1, 4, 12});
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
            t.step({Q_ESC, 1}, {Q_INTERRUPT, 10});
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
            t.step({Q_ESC, 1}, {Q_INTERRUPT, 10});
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
                t.step({Q_STARTED, 1, 4, 11});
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
    t.step({Q_ESC, 1}, {Q_INTERRUPT, 10});
    t.step({Q_RECEIPT, 1, 5});
    t.step({Q_INTERRUPTED, 1, 10});
    t.step({Q_RECEIPT, 1, 3});
    t.step({Q_POLL, 1}, {Q_START, 0, 7, 2, Q_ANSWER});
    t.step({Q_RECEIPT, 1, 2});
    t.step({Q_POLL, 1});
    t.step({Q_STARTED, 1, 7, 11});
    t.step({Q_COMPLETED, 1, 11});
    t.step({Q_POLL, 1}, {Q_START, 0, 8, 4});
    t.step({Q_STARTED, 1, 8, 12});
    t.step({Q_COMPLETED, 1, 12});
    t.step({Q_POLL, 1}, {Q_START, 0, 9, 6, Q_ANSWER});

    Trace normal{{"open", "steer", "ordinary"}};
    normal.begin();
    normal.step({Q_ENTER, 1, 2}, {Q_STEER, 10, 2, 2});
    normal.step({Q_TAB, 1, 3});
    normal.step({Q_ESC, 1}, {Q_INTERRUPT, 10});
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
    later.step({Q_ESC, 1}, {Q_INTERRUPT, 10});
    later.step({Q_ENTER, 1, 4, Q_ANSWER}, {Q_STEER, 10, 3, 4, Q_ANSWER});
    later.step({Q_INTERRUPTED, 1, 10});
    later.step({Q_TAB, 1, 5});
    later.step({Q_RECEIPT, 1, 2});
    later.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 2});
    later.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 4, Q_ANSWER});
    later.step({Q_POLL, 1}, {Q_START, 0, 4, 5});
}

void capacity() {
    Trace t{std::vector<std::string_view>(QUEUE_ROWS + 1, "queued")};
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
        t.step({Q_STARTED, 1, id, 100 + id});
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
        t.step({Q_ESC, 1}, {Q_INTERRUPT, 10});
        t.step({Q_INTERRUPTED, 1, 10});
        t.step({Q_POLL, 1}, {Q_START, 0, 4, 2});
        t.step({Q_STARTED, 1, 4, 11});
        t.step({Q_TAB, 1, 4});
        t.step({Q_ENTER, 1, 5}, {Q_STEER, 11, 5, 5});
        t.step({Q_ESC, 1}, {Q_INTERRUPT, 11});
        if (!late) {
            t.step({Q_RECEIPT, 1, 5});
        }
        t.step({Q_INTERRUPTED, 1, 11});
        if (late) {
            t.step({Q_RECEIPT, 1, 5});
        }
        t.step({Q_POLL, 1}, {Q_RESTORE, 0, 0, 4});
        t.step({Q_POLL, 1}, {Q_START, 0, 6, 3});
        t.step({Q_STARTED, 1, 6, 12});
        t.step({Q_COMPLETED, 1, 12});
        t.step({Q_POLL, 1});
    }

    // A deliberate start leaves both groups waiting for their first retry.
    Trace t{{"open", "Q1", "A", "explicit", "Q2", "S"}};
    t.begin();
    t.step({Q_TAB, 1, 2});
    t.step({Q_ENTER, 1, 3}, {Q_STEER, 10, 2, 3});
    t.step({Q_ESC, 1}, {Q_INTERRUPT, 10});
    t.step({Q_INTERRUPTED, 1, 10});
    t.step({Q_ENTER, 1, 4}, {Q_START, 0, 3, 4});
    t.step({Q_STARTED, 1, 3, 11});
    t.step({Q_TAB, 1, 5});
    t.step({Q_ENTER, 1, 6}, {Q_STEER, 11, 4, 6});
    t.step({Q_ESC, 1}, {Q_INTERRUPT, 11});
    t.step({Q_INTERRUPTED, 1, 11});
    t.step({Q_POLL, 1}, {Q_START, 0, 5, 3});
    t.step({Q_STARTED, 1, 5, 12});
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
            t.step({Q_ESC, 1}, {Q_INTERRUPT, 10});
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
        t.step({Q_STARTED, 1, 3, 11});
        t.step({Q_RECEIPT, 1, 2});
        t.step({Q_COMPLETED, 1, 11});
        t.step({Q_POLL, 1}, {Q_START, 0, 4, 2});
    }
}
} // namespace

int main(int argc, char** argv) {
    constexpr struct {
        std::string_view name;
        void (*run)();
    } scenarios[] = {{"dispatch", dispatch}, {"receipt", receipt}, {"navigation", navigation},
                     {"election", election}, {"capacity", capacity}, {"cohort", cohort},
                     {"uncertain", uncertain}, {"refusal", refusal}};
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
        std::cerr << "Expected one of: dispatch receipt navigation election capacity cohort uncertain refusal\n";
        return EXIT_FAILURE;
    }
}
