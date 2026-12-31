#pragma once

#include "actions.h"

#define BUTTON_X 16
#define BUTTON_Y 20
#define BUTTON_W 24
#define BUTTON_H 28
#define BUTTON_SIZE 32
#define WINDOW_LIMIT 15
#define POST_LIMIT 3

#define WIN_WIDTH 0
#define WIN_HEIGHT 4
#define WIN_EDGE 8
#define WIN_RIGHT 12
#define WIN_TOP 16
#define WIN_TALL 20
#define WIN_OPEN 24
#define WIN_SIGNED_OUT 28
#define WIN_WAITING 32
#define WIN_LINK 36
#define WIN_BOOKMARK 40
#define WIN_SAVED 44
#define WIN_SEND 48
#define WIN_RELEASE 56
#define WIN_STEER 64
#define WIN_QUEUE 72
#define WIN_STOP 80
#define WIN_PENDING 88
#define WIN_HAS_PENDING 96

#define ITEM_SLOT 0
#define ITEM_INDEX 8
#define ITEM_TOP 12
#define ITEM_BOTTOM 16
#define ITEM_FEED_TOP 20
#define ITEM_FEED_END 24
#define ITEM_INSET 28
#define ITEM_TEXT_X 32
#define ITEM_TEXT_WIDTH 36
#define ITEM_STEP 40
#define ITEM_TEXT_TOP 44
#define ITEM_FOLD_AT 48
#define ITEM_FOLD_ROWS 52
#define ITEM_HIDDEN 56
#define ITEM_COPY 60

#define MENU_BOX 0
#define MENU_CONTENT 16
#define MENU_INPUT 32
#define MENU_ROWS 48
#define MENU_FIRST 52
#define MENU_LIBRARY 56
#define MENU_SETTINGS 60
#define MENU_SCROLL 64

#define CHOICE_IGNORE 0
#define CHOICE_BACK 1
#define CHOICE_CLOSE 2
#define CHOICE_FIND 3
#define CHOICE_REPLY 4
#define CHOICE_DISMISS 5
#define CHOICE_SKIP 6
#define CHOICE_TYPED 7
#define CHOICE_VALUE 8
#define CHOICE_DRAFT 9
#define CHOICE_COPY 10
#define CHOICE_EDIT 11
#define CHOICE_SETTINGS 12
#define CHOICE_PICKER 13
#define CHOICE_LIBRARY 14
#define CHOICE_INBOX 15
#define CHOICE_EXIT 16
#define MATCH_AMBIGUOUS -2

#ifndef __ASSEMBLER__
#include "studio.h"
#include <cstddef>
#include <type_traits>

namespace phosphor {

struct WindowFacts {
    int width, height, edge, right, top, tall;
    int open, signedOut, waiting, link, bookmark, saved;
    Word send, release, steer, queue, stop, pending;
    int hasPending;
};
struct PostFacts {
    Word slot;
    int index, top, bottom, feedTop, feedEnd, inset, textX, textWidth;
    int step, textTop, foldAt, foldRows, hidden;
    Rect copy;
};
struct Menu {
    Rect box, content, input;
    int rows, first, library, settings, scroll;
};
struct Match {
    int index, toggle;
};

#define CHECK_FIELD(type, name, offset) static_assert(std::is_standard_layout_v<type> && offsetof(type, name) == offset)
static_assert(sizeof(Word) == 8 && sizeof(Action) == 4 && sizeof(Control) == CONTROL_SIZE);
CHECK_FIELD(Control, action, CONTROL_ACTION);
CHECK_FIELD(Control, index, CONTROL_INDEX);
CHECK_FIELD(Control, key, CONTROL_KEY);
static_assert(sizeof(Rect) == 16 && sizeof(Button) == BUTTON_SIZE);
CHECK_FIELD(Button, control, 0);
CHECK_FIELD(Button, box, BUTTON_X);
static_assert(BUTTON_Y == BUTTON_X + 4 && BUTTON_W == BUTTON_X + 8 && BUTTON_H == BUTTON_X + 12);
CHECK_FIELD(WindowFacts, width, WIN_WIDTH);
CHECK_FIELD(WindowFacts, height, WIN_HEIGHT);
CHECK_FIELD(WindowFacts, edge, WIN_EDGE);
CHECK_FIELD(WindowFacts, right, WIN_RIGHT);
CHECK_FIELD(WindowFacts, top, WIN_TOP);
CHECK_FIELD(WindowFacts, tall, WIN_TALL);
CHECK_FIELD(WindowFacts, open, WIN_OPEN);
CHECK_FIELD(WindowFacts, signedOut, WIN_SIGNED_OUT);
CHECK_FIELD(WindowFacts, waiting, WIN_WAITING);
CHECK_FIELD(WindowFacts, link, WIN_LINK);
CHECK_FIELD(WindowFacts, bookmark, WIN_BOOKMARK);
CHECK_FIELD(WindowFacts, saved, WIN_SAVED);
CHECK_FIELD(WindowFacts, send, WIN_SEND);
CHECK_FIELD(WindowFacts, release, WIN_RELEASE);
CHECK_FIELD(WindowFacts, steer, WIN_STEER);
CHECK_FIELD(WindowFacts, queue, WIN_QUEUE);
CHECK_FIELD(WindowFacts, stop, WIN_STOP);
CHECK_FIELD(WindowFacts, pending, WIN_PENDING);
CHECK_FIELD(WindowFacts, hasPending, WIN_HAS_PENDING);
CHECK_FIELD(PostFacts, slot, ITEM_SLOT);
CHECK_FIELD(PostFacts, index, ITEM_INDEX);
CHECK_FIELD(PostFacts, top, ITEM_TOP);
CHECK_FIELD(PostFacts, bottom, ITEM_BOTTOM);
CHECK_FIELD(PostFacts, feedTop, ITEM_FEED_TOP);
CHECK_FIELD(PostFacts, feedEnd, ITEM_FEED_END);
CHECK_FIELD(PostFacts, inset, ITEM_INSET);
CHECK_FIELD(PostFacts, textX, ITEM_TEXT_X);
CHECK_FIELD(PostFacts, textWidth, ITEM_TEXT_WIDTH);
CHECK_FIELD(PostFacts, step, ITEM_STEP);
CHECK_FIELD(PostFacts, textTop, ITEM_TEXT_TOP);
CHECK_FIELD(PostFacts, foldAt, ITEM_FOLD_AT);
CHECK_FIELD(PostFacts, foldRows, ITEM_FOLD_ROWS);
CHECK_FIELD(PostFacts, hidden, ITEM_HIDDEN);
CHECK_FIELD(PostFacts, copy, ITEM_COPY);
CHECK_FIELD(Menu, box, MENU_BOX);
CHECK_FIELD(Menu, content, MENU_CONTENT);
CHECK_FIELD(Menu, input, MENU_INPUT);
CHECK_FIELD(Menu, rows, MENU_ROWS);
CHECK_FIELD(Menu, first, MENU_FIRST);
CHECK_FIELD(Menu, library, MENU_LIBRARY);
CHECK_FIELD(Menu, settings, MENU_SETTINGS);
CHECK_FIELD(Menu, scroll, MENU_SCROLL);
static_assert(sizeof(Match) == 8);
CHECK_FIELD(Match, index, 0);
CHECK_FIELD(Match, toggle, 4);
#undef CHECK_FIELD

Menu menuFacts(const Panel&);
extern "C" {
int phosphor_window_buttons(const WindowFacts*, Button*, int capacity) noexcept;
int phosphor_post_buttons(const PostFacts*, Button*, int capacity) noexcept;
int phosphor_menu_buttons(const Menu*, Button*, int capacity, Word serial, int attaching) noexcept;
Rect phosphor_panel_box(int width, int height, int library) noexcept;
void phosphor_menu_layout(Menu*, int step, int field, int lines, int choices, int empty) noexcept;
int phosphor_reveal(int first, int rows, int choices, int index) noexcept;
int phosphor_panel_back(int pane, int settings, int suspended) noexcept;
// A negative count means the list did not change, not that the last request retired.
int phosphor_panel_change(int pane, bool switched, bool lost, bool workChanged, bool available, int newCount) noexcept;
int phosphor_panel_choice(int pane, int index, int count, int field, int empty, int pending) noexcept;
int phosphor_settings(int loading, int settings) noexcept;
Match phosphor_match(int index, int count, int settings, int empty, int attaching, int option) noexcept;
}

} // namespace phosphor
#endif
