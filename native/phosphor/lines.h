#pragma once

#define TAB_CELLS 4
#define MEASURE_END 0
#define MEASURE_ADVANCE 4
#define MEASURE_FIRST 8
#define MEASURE_SIZE 12
#define STOP_BYTE 0
#define STOP_X 4
#define STOP_SIZE 8

#ifndef __ASSEMBLER__
#include "text.h"
#include <cstddef>
#include <type_traits>

namespace phosphor {

struct Measure {
    int end, advance, first;
};

struct Break {
    int used, consumed;
};

struct Marks {
    int left, right, caret;
};

struct Splice {
    int start, length;
};

static_assert(std::is_standard_layout_v<Measure> && sizeof(Measure) == MEASURE_SIZE);
static_assert(offsetof(Measure, end) == MEASURE_END && offsetof(Measure, advance) == MEASURE_ADVANCE && offsetof(Measure, first) == MEASURE_FIRST);
static_assert(std::is_standard_layout_v<Stop> && sizeof(Stop) == STOP_SIZE);
static_assert(offsetof(Stop, byte) == STOP_BYTE && offsetof(Stop, x) == STOP_X);
static_assert(sizeof(Selection) == 8 && offsetof(Selection, anchor) == 0 && offsetof(Selection, cursor) == 4);
static_assert(sizeof(Break) == 8 && offsetof(Break, used) == 0 && offsetof(Break, consumed) == 4);
static_assert(sizeof(Marks) == 12 && offsetof(Marks, left) == 0 && offsetof(Marks, right) == 4 && offsetof(Marks, caret) == 8);
static_assert(sizeof(Splice) == 8 && offsetof(Splice, start) == 0 && offsetof(Splice, length) == 4);

extern "C" {
// Output has room for count stops after the initial stop. A hard break is consumed but not drawn.
Break phosphor_line(const Measure*, int count, int width, Stop* output) noexcept;
// -1 skips a new LF without reopening any rows; otherwise returns rows to reopen.
int phosphor_reflow(int rows, int first, int last, int priorEnd, int tailStart) noexcept;
int phosphor_hit(const Stop*, int count, int x) noexcept;
int phosphor_x(const Stop*, int count, int byte) noexcept;
int phosphor_adjacent(const Stop*, int count, int byte, int direction, const Stop* priorLast, int next) noexcept;
// Negative pixel positions denote absent marks. next is -1 on the final row.
Marks phosphor_marks(const Stop*, int count, Selection, int caret, int next) noexcept;
void phosphor_move(Selection*, int to, int extend) noexcept;
// A negative start denotes no edit. A negative history index denotes no available step.
Splice phosphor_splice(Selection, int inserted) noexcept;
int phosphor_history(int applied, int size, int redo) noexcept;
}

} // namespace phosphor
#endif
