#pragma once

#include "queue.h"

#define TARGET_SEND 0
#define TARGET_STEER 8
#define TARGET_QUEUE 16
#define TARGET_STOP 24
#define TARGET_RELEASE 32
#define TARGET_POLL 40
#define TARGET_NAVIGATE 41

#define PHASE_IDLE 0
#define PHASE_WAITING 1
#define PHASE_STREAMING 2
#define PHASE_TOOL 3
#define PHASE_DECISION 4
#define PHASE_COMPACT 5
#define PHASE_COMPLETE 6
#define PHASE_STOPPED 7

#define SIGNAL_BLOCKING 0
#define SIGNAL_QUESTION 1
#define SIGNAL_COMPACT 2
#define SIGNAL_COMMAND 3
#define SIGNAL_SEARCH 4
#define SIGNAL_STREAM 5

#define AUTH_CONNECTING 0
#define AUTH_CHECKING 1
#define AUTH_SIGNED_OUT 2
#define AUTH_STARTING 3
#define AUTH_WAITING 4
#define AUTH_CANCELLING 5
#define AUTH_READY 6
#define AUTH_OFFLINE 7

#define LOGIN_INITIALIZED 0
#define LOGIN_NO_ACCOUNT 1
#define LOGIN_VERIFIED 2
#define LOGIN_BEGIN 3
#define LOGIN_LINK 4
#define LOGIN_CANCEL 5
#define LOGIN_CANCEL_FAILED 6
#define LOGIN_CANCEL_DONE 7
#define LOGIN_COMPLETED 8
#define LOGIN_UPDATED 9
#define LOGIN_LOST 10

#define LOGIN_NONE 0
#define LOGIN_READ 1
#define LOGIN_REQUEST 2
#define LOGIN_COPY 3
#define LOGIN_WITHDRAW 4
#define LOGIN_RETRY_CANCEL 5
#define LOGIN_ENABLE 6

#define PROMPT_APPROVAL 0
#define PROMPT_GROUP 1
#define PROMPT_ASYNC 2
#define ANSWER_WAIT 0
#define ANSWER_START 1
#define ANSWER_STEER 2
#define ANSWER_SKIP 3
#define ANSWER_EXPIRED 4
#define ANSWER_DECISION 5
#define ANSWER_MORE 6
#define ANSWER_GROUP 7
#define OFFER_DECLINE 1
#define OFFER_CANCEL 2
#define OFFER_ONCE 4
#define OFFER_SHOW 8

#ifndef __ASSEMBLER__
namespace cooldex {

enum class Auth : unsigned {
    Connecting = AUTH_CONNECTING, Checking = AUTH_CHECKING, SignedOut = AUTH_SIGNED_OUT,
    Starting = AUTH_STARTING, Waiting = AUTH_WAITING, Cancelling = AUTH_CANCELLING,
    Ready = AUTH_READY, Offline = AUTH_OFFLINE
};
enum class PromptKind : unsigned { Approval = PROMPT_APPROVAL, Question = PROMPT_GROUP, Async = PROMPT_ASYNC };

enum class Activity : unsigned {
    Idle = PHASE_IDLE, Waiting = PHASE_WAITING, Streaming = PHASE_STREAMING, Tool = PHASE_TOOL,
    Decision = PHASE_DECISION, Compact = PHASE_COMPACT, Complete = PHASE_COMPLETE, Stopped = PHASE_STOPPED
};

// A zero key disables the control. Otherwise send identifies the visible slot,
// queue a pending start or active turn, and release the exact refused attempt.
struct Targets {
    Word send, steer, queue, stop, release;
    bool poll, navigate;
    bool operator==(const Targets&) const = default;
};
struct Signals {
    bool blocking, question, compact, command, search, stream;
};
static_assert(offsetof(Targets, send) == TARGET_SEND && offsetof(Targets, steer) == TARGET_STEER
              && offsetof(Targets, queue) == TARGET_QUEUE && offsetof(Targets, stop) == TARGET_STOP
              && offsetof(Targets, release) == TARGET_RELEASE && offsetof(Targets, poll) == TARGET_POLL
              && offsetof(Targets, navigate) == TARGET_NAVIGATE);
static_assert(offsetof(Signals, blocking) == SIGNAL_BLOCKING && offsetof(Signals, question) == SIGNAL_QUESTION
              && offsetof(Signals, compact) == SIGNAL_COMPACT && offsetof(Signals, command) == SIGNAL_COMMAND
              && offsetof(Signals, search) == SIGNAL_SEARCH && offsetof(Signals, stream) == SIGNAL_STREAM);

extern "C" void cooldex_targets(const QueueView*, Word slot, bool ready, bool attaching, bool queued, Targets*) noexcept;
extern "C" Activity cooldex_activity(const QueueView*, Activity terminal, const Signals*) noexcept;
extern "C" bool cooldex_use_composer(Word source, Word slot, Word selected, bool empty) noexcept;
extern "C" unsigned cooldex_login(Auth*, unsigned event) noexcept;
extern "C" unsigned cooldex_offer(bool eligible, bool decline, bool cancel, bool once) noexcept;
extern "C" unsigned cooldex_answer(PromptKind, const Targets*, bool skip, bool project, bool more) noexcept;

} // namespace cooldex
#endif
