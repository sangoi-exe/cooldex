#pragma once

#include "coaster.h"

#define VP_WIDTH 0
#define VP_HEIGHT 4
#define VP_INSET 8
#define VP_FEED 12
#define VP_DOCK 28
#define VP_COMPOSER 44
#define VP_INPUT 60
#define VP_GAP 12

#ifdef __ASSEMBLER__
.macro function name
    .globl phosphor_\name
    .type phosphor_\name, @function
phosphor_\name:
    .cfi_startproc
.endm

.macro finish name
    .cfi_endproc
    .size phosphor_\name, .-phosphor_\name
.endm
#else
#include "studio.h"

namespace phosphor {

struct Measurement {
    int textTop, foldAt, foldRows;
};

struct ReadingRange {
    HistoryPoint first, last;
};

struct Anchor {
    int row, offset;
};

struct Scroll {
    int position, reading, dockChanged;
};

static_assert(sizeof(Rect) == 16 && offsetof(Rect, x) == 0 && offsetof(Rect, y) == 4 &&
              offsetof(Rect, w) == 8 && offsetof(Rect, h) == 12);
static_assert(sizeof(Layout) == 76 && offsetof(Layout, width) == VP_WIDTH && offsetof(Layout, height) == VP_HEIGHT &&
              offsetof(Layout, inset) == VP_INSET && offsetof(Layout, feed) == VP_FEED && offsetof(Layout, dock) == VP_DOCK &&
              offsetof(Layout, composer) == VP_COMPOSER && offsetof(Layout, input) == VP_INPUT);
static_assert(Post::gap == VP_GAP);
static_assert(sizeof(Measurement) == 12 && offsetof(Measurement, textTop) == 0 &&
              offsetof(Measurement, foldAt) == 4 && offsetof(Measurement, foldRows) == 8);
static_assert(sizeof(HistoryPoint) == 16 && offsetof(HistoryPoint, post) == 0 && offsetof(HistoryPoint, byte) == 8);
static_assert(sizeof(ReadingRange) == 32 && offsetof(ReadingRange, first) == 0 && offsetof(ReadingRange, last) == 16);
static_assert(sizeof(Selection) == 8 && offsetof(Selection, anchor) == 0 && offsetof(Selection, cursor) == 4);
static_assert(sizeof(Anchor) == 8 && offsetof(Anchor, row) == 0 && offsetof(Anchor, offset) == 4);
static_assert(sizeof(Scroll) == 12 && offsetof(Scroll, position) == 0 &&
              offsetof(Scroll, reading) == 4 && offsetof(Scroll, dockChanged) == 8);

extern "C" {
int phosphor_resize(Layout*, int width, int height, int cell);
int phosphor_arrange(Layout*, int step, int rows, int cursorRow, int draftRow);
Rect phosphor_ride_box(const Layout*);
Rect phosphor_thumb(const Layout*, int range, int scroll);
void phosphor_invalidate(Rect* damage, const Rect* rect);
int phosphor_damage(const Layout*, const Rect* damage, bool trainDirty, Rect out[2]);
Rect phosphor_window(const Layout*);

void phosphor_measure(Measurement*, bool agent, bool status, int firstOutputRow, int rows, bool trailingBreak);
int phosphor_display_row(int row, int foldAt, int hidden);
int phosphor_source_row(int row, int foldAt, int hidden);
bool phosphor_reading_range(ReadingRange*, const HistoryPoint*, const HistoryPoint*);
void phosphor_freeze(Selection*, const ReadingRange*, size_t index, int size);
int phosphor_post_top(const Layout*, int top, int scroll);
int phosphor_post_bottom(int top, int textTop, int rows, int step);
bool phosphor_over_message(const Layout*, int top, int bottom, int y);
Rect phosphor_copy_box(const Layout*, int top, int bottom, int size);
int phosphor_next_post(int top, int textTop, int rows, int step);
int phosphor_scroll_range(const Layout*, int end);
int phosphor_toggle(bool* expanded, int top, int textTop, int foldAt, int step, int scroll);
void phosphor_scroll(Scroll*, int to, int maximum, bool wasReading);
void phosphor_anchor(Anchor*, int scroll, int top, int textTop, int rows, int step);
int phosphor_restore(int top, int textTop, int row, int step, int offset, int maximum);
}

} // namespace phosphor
#endif
