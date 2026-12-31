#pragma once

#include "raster.h"

#define BOX_X 0
#define BOX_Y 4
#define BOX_W 8
#define BOX_H 12

#define CAP_X 0
#define CAP_Y 4
#define CAP_INK 8

#define BTN_HOT 0
#define BTN_FOCUS 1
#define BTN_PRESSED 2
#define BTN_LAST 3
#define BTN_OVER 4
#define BTN_EXPANDED 5
#define BTN_SUBAGENTS 6
#define BTN_LENGTH 8
#define BTN_MORE_Y 12

#define POST_OTHER 0
#define POST_USER 1
#define POST_AGENT 2
#define POST_COMMAND 3
#define POST_FILE 4

#define FILE_HEADING 0
#define FILE_ADD 1
#define FILE_DELETE 2
#define FILE_UPDATE 3
#define FILE_OTHER 4

#define OPTION_NORMAL 0
#define OPTION_CHECKED 1
#define OPTION_UNCHECKED 2
#define OPTION_OPEN 3

#define INK_WHITE 0xffd4fbe1
#define INK_BODY 0xffb6e8c8
#define INK_SOFT 0xff85b699
#define INK_MUTED 0xff719780
#define INK_AMBER 0xffffd386

#ifndef __ASSEMBLER__
#include "studio.h"
namespace phosphor {

struct Caption {
    int x, y;
    std::uint32_t ink;
};

struct ButtonState {
    bool hot, focus, pressed, last, over, expanded, subagents;
    int length, moreY;
};

static_assert(offsetof(Rect, x) == BOX_X && offsetof(Rect, y) == BOX_Y);
static_assert(offsetof(Rect, w) == BOX_W && offsetof(Rect, h) == BOX_H);
static_assert(offsetof(Caption, x) == CAP_X && offsetof(Caption, y) == CAP_Y);
static_assert(offsetof(Caption, ink) == CAP_INK);
static_assert(offsetof(ButtonState, hot) == BTN_HOT && offsetof(ButtonState, focus) == BTN_FOCUS);
static_assert(offsetof(ButtonState, pressed) == BTN_PRESSED && offsetof(ButtonState, last) == BTN_LAST);
static_assert(offsetof(ButtonState, over) == BTN_OVER && offsetof(ButtonState, expanded) == BTN_EXPANDED);
static_assert(offsetof(ButtonState, subagents) == BTN_SUBAGENTS && offsetof(ButtonState, length) == BTN_LENGTH);
static_assert(offsetof(ButtonState, moreY) == BTN_MORE_Y);

extern "C" {
void phosphor_paint_clear(const Canvas*) noexcept;
void phosphor_paint_header(const Canvas*, const Rect*, int inset) noexcept;
void phosphor_paint_empty(const Canvas*, int inset, int middle) noexcept;
void phosphor_paint_thumb(const Canvas*, const Rect*) noexcept;
void phosphor_paint_post(const Canvas*, const Rect*, int role, int markerY, int foldRows, std::uint32_t* speakerInk) noexcept;
std::uint32_t phosphor_paint_row(const Canvas*, const Rect*, int role, int kind, std::uint32_t prefix, int first) noexcept;
std::uint32_t phosphor_paint_activity(const Canvas*, const Rect*, int attention) noexcept;
void phosphor_paint_composer(const Canvas*, const Rect*, int composing, int lineCenter) noexcept;
void phosphor_paint_modal(const Canvas*, const Rect*, int library) noexcept;
void phosphor_paint_scroll(const Canvas*, const Rect*, int full, int scroll) noexcept;
void phosphor_paint_field(const Canvas*, const Rect*) noexcept;
void phosphor_paint_choice(const Canvas*, const Rect*, int action, int library, int option, Caption*, int hot, int focused) noexcept;
void phosphor_paint_button(const Canvas*, const Rect*, int action, const ButtonState*, Caption*) noexcept;
void phosphor_paint_focus(const Canvas*, const Rect*, const ButtonState*) noexcept;
}
} // namespace phosphor
#endif
