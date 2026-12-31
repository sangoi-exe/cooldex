#pragma once

#include "actions.h"

// Printable keys keep their ASCII values. Consecutive motion and erase
// tokens are the only keys which accept autorepeat.
#define KEY_BACK 128
#define KEY_DELETE 129
#define KEY_LEFT 130
#define KEY_RIGHT 131
#define KEY_UP 132
#define KEY_DOWN 133
#define KEY_HOME 134
#define KEY_END 135
#define KEY_PAGE_UP 136
#define KEY_PAGE_DOWN 137
#define KEY_F1 138
#define KEY_F2 139
#define KEY_F3 140
#define KEY_F7 141
#define KEY_F8 142
#define KEY_ENTER 143
#define KEY_TAB 144
#define KEY_ESCAPE 145

#define G_CTRL          (1 << 0)
#define G_SHIFT         (1 << 1)
#define G_COMPOSING     (1 << 2)
#define G_LOCKED_BROWSER (1 << 3)
#define G_MODAL         (1 << 4)
#define G_LIBRARY       (1 << 5)
#define G_FIELD         (1 << 6)
#define G_OPTION        (1 << 7)
#define G_CHOSEN        (1 << 8)
#define G_ACTIONS       (1 << 9)
#define G_FOCUS         (1 << 10)
#define G_WORKSPACE     (1 << 11)
#define G_WRITING       (1 << 12)
#define G_DRAFT         (1 << 13)
#define G_SELECTION     (1 << 14)
#define G_WAITING       (1 << 15)
#define G_SIGNED_OUT    (1 << 16)
#define G_LINK          (1 << 17)
#define G_TURN          (1 << 18)
#define G_QUEUE         (1 << 19)
#define G_STEER         (1 << 20)
#define G_SEND          (1 << 21)
#define G_SETTINGS      (1 << 22)

// Local key effects. Activation effects reuse the shared action numbers.
#define KEY_QUIT 32
#define KEY_NEXT 33
#define KEY_PREVIOUS 34
#define KEY_UNFOCUS 35
#define KEY_NEW_PROJECT 36
#define KEY_DISMISS_NEW 37
#define KEY_CHOOSE 38
#define KEY_LIBRARY_DEFAULT 39
#define KEY_FIELD_DEFAULT 40
#define KEY_PANEL_UP 41
#define KEY_PANEL_DOWN 42
#define KEY_COPY_INFO 43
#define KEY_ACTIVATE 44
#define KEY_SLOT 45
#define KEY_FIND_NEXT 46
#define KEY_TOP 47
#define KEY_BOTTOM 48
#define KEY_FEED_UP 49
#define KEY_FEED_DOWN 50
#define KEY_LINE_UP 51
#define KEY_LINE_DOWN 52
#define KEY_NEWLINE 53
#define KEY_KEPT 54
#define KEY_ALL_HISTORY 55
#define KEY_COPY_HISTORY 56
#define KEY_ALL_TEXT 57
#define KEY_COPY_TEXT 58
#define KEY_CUT 59
#define KEY_PASTE 60
#define KEY_UNDO 61
#define KEY_ERASE 62
#define KEY_COLLAPSE_LEFT 63
#define KEY_COLLAPSE_RIGHT 64

#define DRAG_NONE 0
#define DRAG_DRAFT 1
#define DRAG_HISTORY 2
#define DRAG_BAR 3

#define POINT_MOTION 0
#define POINT_PRESS 1
#define POINT_RELEASE 2
#define POINT_IDLE 0
#define POINT_REFRESH 1
#define POINT_ACTIVATE 2
#define POINT_FIELD 3
#define POINT_DRAFT 4
#define POINT_EXTEND 5
#define POINT_HISTORY 6
#define POINT_CONTINUE 7
#define POINT_SCROLL 8
#define POINT_SELECT 9

#define WHEEL_LIST 1
#define WHEEL_PANEL 2
#define WHEEL_FEED 4

#define PT_HOT 0
#define PT_PRESSED 16
#define PT_ORIGIN 32
#define PT_DRAG 48
#define PT_GRAB 52
#define PT_FEED_Y 56
#define PT_FEED_H 60
#define PT_BAR_X 64
#define PT_BAR_Y 68
#define PT_BAR_H 72
#define PT_LIMIT 76
#define PT_FEED 80
#define PT_COMPOSER 81
#define PT_FIELD 82
#define PT_EXTEND 83
#define PT_SCROLL 84

#ifndef __ASSEMBLER__
#include "studio.h"
#include <cstddef>
#include <type_traits>

namespace phosphor {
struct CaretPoint { int x, y; };
static_assert(sizeof(CaretPoint) == 8 && offsetof(CaretPoint, y) == 4);

struct PointerGesture {
    Control hot, pressed, origin;
    int drag, grab, feedY, feedHeight, barX, barY, barHeight, limit;
    bool inFeed, inComposer, inField, extend;
    int scroll;
};
static_assert(std::is_standard_layout_v<PointerGesture> && std::is_trivially_copyable_v<PointerGesture>);
static_assert(sizeof(PointerGesture) == 88 && sizeof(Control) == CONTROL_SIZE);
static_assert(offsetof(PointerGesture, hot) == PT_HOT && offsetof(PointerGesture, pressed) == PT_PRESSED);
static_assert(offsetof(PointerGesture, origin) == PT_ORIGIN && offsetof(PointerGesture, drag) == PT_DRAG);
static_assert(offsetof(PointerGesture, grab) == PT_GRAB && offsetof(PointerGesture, limit) == PT_LIMIT);
static_assert(offsetof(PointerGesture, feedY) == PT_FEED_Y && offsetof(PointerGesture, feedHeight) == PT_FEED_H);
static_assert(offsetof(PointerGesture, barX) == PT_BAR_X && offsetof(PointerGesture, barY) == PT_BAR_Y);
static_assert(offsetof(PointerGesture, barHeight) == PT_BAR_H && offsetof(PointerGesture, scroll) == PT_SCROLL);
static_assert(offsetof(PointerGesture, inFeed) == PT_FEED && offsetof(PointerGesture, inComposer) == PT_COMPOSER);
static_assert(offsetof(PointerGesture, inField) == PT_FIELD && offsetof(PointerGesture, extend) == PT_EXTEND);

extern "C" {
int ph_key(int key, int facts, int slots);
int ph_repeat(int key);
int ph_cycle(int current, int count, int reverse);
int ph_text_target(int facts);
int ph_panel_caret(int facts);
CaretPoint ph_caret(int x, int y, int offset, int row, int first, int step);
int ph_vertical(int row, int count, int effect);
int ph_hit(int x, int y, int left, int top, int width, int height);
int ph_pointer(PointerGesture* gesture, int event, int clicks, int x, int y, int facts);
int ph_wheel(int facts, int rows, float y, int top, float amount);
int ph_first_row(int first, int delta, int count, int rows);
int ph_draft_row(int y, int top, int step, int first, int count);
int ph_history_row(int y, int top, int step, int rows);
}
} // namespace phosphor
#endif
