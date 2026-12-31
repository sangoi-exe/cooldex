#pragma once

#define CHILD_RUNNING 0
#define CHILD_REPORTED 1
#define CHILD_CLOSED 2

#define CHILD_LAUNCH 0
#define CHILD_PARENT_COMPLETE 1
#define CHILD_START 2
#define CHILD_LOST 3
#define CHILD_SUCCESS 4
#define CHILD_FAILURE 5
#define CHILD_INTERRUPT 6
#define CHILD_UNKNOWN 7

#define CHILD_IGNORE 0
#define CHILD_STARTING 1
#define CHILD_COMPLETED 2
#define CHILD_STARTED 3
#define CHILD_INTERRUPTED 4
#define CHILD_FAILED 5
#define CHILD_UNCONFIRMED 6
#define CHILD_KEEP_RESULT 7

#define STREAM_START 0
#define STREAM_END 1
#define STREAM_DELTA 2

#define STREAM_IGNORE 0
#define STREAM_CREATE 1
#define STREAM_UPDATE 2

#ifndef __ASSEMBLER__
#include "desk.h"

namespace cooldex {
// Launch writes a fresh phase; other events propose an update to the existing phase.
// Only an accepted close settles searches. A loss is not a terminal status.
extern "C" unsigned cooldex_child_step(AgentTurn::Phase* phase, unsigned event, bool has_runs = false) noexcept;
extern "C" unsigned cooldex_stream_step(bool known, bool active, unsigned event) noexcept;
} // namespace cooldex
#endif
