#include "gestures.h"

#include <cmath>

namespace phosphor {
namespace {
int logicalKey(SDL_Keycode code) {
    switch (code) {
    case SDLK_BACKSPACE: return KEY_BACK;
    case SDLK_DELETE: return KEY_DELETE;
    case SDLK_LEFT: return KEY_LEFT;
    case SDLK_RIGHT: return KEY_RIGHT;
    case SDLK_UP: return KEY_UP;
    case SDLK_DOWN: return KEY_DOWN;
    case SDLK_HOME: return KEY_HOME;
    case SDLK_END: return KEY_END;
    case SDLK_PAGEUP: return KEY_PAGE_UP;
    case SDLK_PAGEDOWN: return KEY_PAGE_DOWN;
    case SDLK_F1: return KEY_F1;
    case SDLK_F2: return KEY_F2;
    case SDLK_F3: return KEY_F3;
    case SDLK_F7: return KEY_F7;
    case SDLK_F8: return KEY_F8;
    case SDLK_RETURN: case SDLK_KP_ENTER: return KEY_ENTER;
    case SDLK_TAB: return KEY_TAB;
    case SDLK_ESCAPE: return KEY_ESCAPE;
    case SDLK_EQUALS: case SDLK_KP_PLUS: return '+';
    case SDLK_KP_MINUS: return '-';
    default: return code < 128 ? static_cast<int>(code) : 0;
    }
}

int flag(bool present, int bit) { return present ? bit : 0; }
} // namespace

int Studio::inputContext() const {
    return flag(panel.kind != Pane::None, G_MODAL) | flag(panel.library(), G_LIBRARY) |
        flag(panel.field, G_FIELD) | flag(panel.settings, G_SETTINGS) | flag(workspaceOpen, G_WORKSPACE) |
        flag(panel.library() && desk.resuming(), G_LOCKED_BROWSER);
}

Rect Studio::caretArea() const {
    const bool inside = ph_panel_caret(inputContext());
    const auto& field = inside ? panel.input : layout.input;
    const Editor& editor = inside ? static_cast<const Editor&>(panel) : static_cast<const Editor&>(chat());
    const int cursor = editor.editing.cursor;
    int row = editor.draft.rowAt(cursor);
    auto at = ph_caret(field.x, field.y, editor.draft.rows[row].xAt(cursor), row, editor.draftRow, type.step);
    return {at.x, at.y, type.cell, type.step};
}

Editor& Studio::editor() {
    if (panel.kind != Pane::None) return panel;
    return chat();
}

int Studio::editWidth() const {
    return (panel.kind != Pane::None ? panel.input.w : layout.input.w) - type.cell;
}

void Studio::editChanged(bool textChanged) {
    focus = {};
    if (textChanged) {
        pressed = clickOrigin = {};
        if (panel.kind == Pane::Reply) desk.edit_reply(panel.key, panel.draft.bytes);
    }
    if (panel.kind == Pane::None) {
        chat().select({}, {});
        writing = true;
        arrange();
    } else {
        panel.focus = -1;
        if (panel.library()) {
            filter();
            layoutPanel();
        }
        panel.draftRow = panel.draft.rowAt(panel.editing.cursor);
        refresh();
    }
}

void Studio::insert(std::string_view value) {
    std::string clean;
    for (size_t i = 0; i < value.size(); ++i) {
        if (value[i] == '\r') {
            if (i + 1 < value.size() && value[i + 1] == '\n') ++i;
            clean += '\n';
        } else clean += value[i];
    }
    if (panel.library() && clean.find('\n') != clean.npos)
        return flash("Use one line to filter the list.");
    editor().replace(type, editWidth(), clean);
    editChanged(true);
}

bool Studio::copy(std::string_view value) {
    if (value.empty()) return false;
    bool copied = SDL_SetClipboardText(std::string(value).c_str());
    flash(copied ? "Text copied" : "Couldn’t copy text");
    return copied;
}

void Studio::cycle(bool reverse) {
    if (panel.kind != Pane::None) {
        int next = ph_cycle(panel.focus, static_cast<int>(panel.actions.size()), reverse);
        if (next >= 0) reveal(next);
        return;
    }
    auto buttons = controls();
    auto it = std::ranges::find(buttons, focus, &Button::control);
    int next = ph_cycle(static_cast<int>(it - buttons.begin()), static_cast<int>(buttons.size()), reverse);
    if (next >= 0) {
        focus = buttons[next].control;
        refresh();
    }
}

void Studio::key(SDL_Keycode code, SDL_Keymod mod) {
    const int key = logicalKey(code);
    const bool shift = mod & SDL_KMOD_SHIFT;
    const auto keys = desk.targets();
    auto& field = editor();
    auto& edit = field.editing;
    auto& draft = field.draft;
    const int facts = inputContext() |
        flag(mod & SDL_KMOD_CTRL, G_CTRL) | flag(shift, G_SHIFT) |
        flag(!composition.empty(), G_COMPOSING) |
        flag(panel.projectOption(panel.focus), G_OPTION) | flag(panel.focus >= 0, G_CHOSEN) |
        flag(!panel.actions.empty(), G_ACTIONS) | flag(focus.action != Action::None, G_FOCUS) |
        flag(writing, G_WRITING) | flag(!chat().draft.bytes.empty(), G_DRAFT) | flag(!edit.empty(), G_SELECTION) |
        flag(desk.auth() == cooldex::Auth::Waiting, G_WAITING) | flag(desk.auth() == cooldex::Auth::SignedOut, G_SIGNED_OUT) |
        flag(desk.can_copy_login(), G_LINK) | flag(keys.stop, G_TURN) |
        flag(keys.queue, G_QUEUE) | flag(keys.steer, G_STEER) | flag(keys.send, G_SEND);

    const int effect = ph_key(key, facts, static_cast<int>(chats.size()));
    switch (effect) {
    case KEY_QUIT: return show(Pane::Exit);
    case KEY_NEXT: case KEY_PREVIOUS: return cycle(effect == KEY_PREVIOUS);
    case ACT_QUEUE: return activate({Action::Queue, 0, keys.queue});
    case ACT_BACK: return back();
    case ACT_CANCEL: return activate({Action::Cancel});
    case ACT_STOP: return activate({Action::Stop, 0, keys.stop});
    case KEY_UNFOCUS: return clearFocus();
    case ACT_SETTINGS: return settings();
    case KEY_NEW_PROJECT: return newProject();
    case KEY_DISMISS_NEW:
        dismiss();
        return activate({Action::New});
    case ACT_SESSIONS: return show(Pane::Picker);
    case KEY_CHOOSE: return choose(panel.focus);
    case KEY_LIBRARY_DEFAULT: return libraryChoice(-1);
    case KEY_FIELD_DEFAULT: return choose(0);
    case KEY_PANEL_UP: case KEY_PANEL_DOWN: {
        const int step = std::max(type.step, panel.content.h - type.step);
        panel.scroll += effect == KEY_PANEL_UP ? -step : step;
        return layoutPanel();
    }
    case KEY_COPY_INFO:
        copy(panel.info.bytes);
        return;
    case ACT_HELP: return show(Pane::Help);
    case KEY_ACTIVATE: return activate(focus);
    case ACT_LOGIN: return activate({Action::Login});
    case ACT_LINK: return activate({Action::Link});
    case KEY_SLOT:
        act("focus", {}, 0, key - '0');
        return;
    case ACT_NEW: return activate({Action::New});
    case ACT_PROJECT: return activate({Action::Project});
    case ACT_FIND: return show(Pane::Find);
    case ACT_SCALE: return changeZoom(100);
    case ACT_PLUS: return changeZoom(zoom + 10);
    case ACT_MINUS: return changeZoom(zoom - 10);
    case KEY_TOP: return scroll(0);
    case KEY_BOTTOM: return scroll(maxScroll());
    case KEY_FIND_NEXT: return find();
    case ACT_SAVED: return show(Pane::Drafts);
    case ACT_PENDING: return activate({Action::Pending});
    case KEY_FEED_UP: return scroll(chat().scroll - layout.feed.h + type.step);
    case KEY_FEED_DOWN: return scroll(chat().scroll + layout.feed.h - type.step);
    case KEY_NEWLINE: return insert("\n");
    case ACT_STEER: return activate({Action::Steer, 0, keys.steer});
    case ACT_SUBMIT: return activate({Action::Submit, 0, keys.send});
    case KEY_KEPT: return flash("Draft kept. This turn can’t accept a message now.");
    case KEY_ALL_HISTORY:
        chat().select({}, chat().end());
        return refresh();
    case KEY_COPY_HISTORY:
        copy(chat().selected());
        return;
    case KEY_LINE_UP: return scroll(chat().scroll - type.step);
    case KEY_LINE_DOWN: return scroll(chat().scroll + type.step);
    case KEY_ALL_TEXT:
        edit = {0, draft.size()};
        return refresh();
    case KEY_COPY_TEXT: case KEY_CUT:
        if (copy(std::string_view(draft.bytes).substr(edit.start(), edit.end() - edit.start())) && effect == KEY_CUT)
            insert("");
        return;
    case KEY_PASTE: {
        std::unique_ptr<char, decltype(&SDL_free)> contents(SDL_GetClipboardText(), SDL_free);
        if (contents && *contents) insert(contents.get());
        return;
    }
    case KEY_UNDO:
        if (field.undo(type, editWidth(), shift)) editChanged(true);
        return;
    case KEY_ERASE: return insert("");
    case KEY_BACK: case KEY_DELETE:
        edit.anchor = draft.adjacent(edit.cursor, effect == KEY_BACK ? -1 : 1);
        if (!edit.empty()) insert("");
        return;
    case KEY_COLLAPSE_LEFT: edit.move(edit.start()); break;
    case KEY_COLLAPSE_RIGHT: edit.move(edit.end()); break;
    case KEY_LEFT: case KEY_RIGHT:
        edit.move(draft.adjacent(edit.cursor, effect == KEY_LEFT ? -1 : 1), shift);
        break;
    case KEY_HOME: case KEY_END: {
        const auto& line = draft.rows[draft.rowAt(edit.cursor)];
        edit.move(effect == KEY_HOME ? line.start() : line.end(), shift);
        break;
    }
    case KEY_UP: case KEY_DOWN: {
        int row = draft.rowAt(edit.cursor);
        int next = ph_vertical(row, draft.count(), effect);
        edit.move(draft.rows[next].at(draft.rows[row].xAt(edit.cursor)), shift);
        break;
    }
    default: return;
    }
    editChanged();
}

int Studio::draftByteAt(int x, int y) const {
    const auto& thread = chat();
    int row = ph_draft_row(y, layout.input.y, type.step, thread.draftRow, thread.draft.count());
    return thread.draft.rows[row].at(x - layout.input.x);
}

HistoryPoint Studio::historyAt(int x, int y) const {
    const auto& thread = chat();
    for (size_t i = 0; i < thread.posts.size(); ++i) {
        const auto& post = thread.posts[i];
        int row = ph_history_row(y, topOf(post) + post.textTop, type.step, post.visibleRows());
        if (row == -1) return {i, 0};
        if (row >= 0) return {i, post.body.rows[post.sourceRow(row)].at(x - layout.messageX())};
    }
    return thread.end();
}

void Studio::clearFocus() {
    if (focus.action == Action::None) return;
    focus = {};
    refresh();
}

void Studio::checkFocus() {
    if (focus.action == Action::None) return;
    const auto buttons = windowControls();
    if (std::ranges::find(buttons, focus, &Button::control) == buttons.end()) clearFocus();
}

void Studio::cancelPointer() {
    hot = pressed = clickOrigin = {};
    drag = Drag::None;
}

void Studio::pointer(int x, int y, SDL_EventType event, bool extend, int clicks) {
    static_assert(static_cast<int>(Drag::None) == DRAG_NONE && static_cast<int>(Drag::Draft) == DRAG_DRAFT);
    static_assert(static_cast<int>(Drag::History) == DRAG_HISTORY && static_cast<int>(Drag::Scrollbar) == DRAG_BAR);
    auto hit = [&](Rect box) { return ph_hit(x, y, box.x, box.y, box.w, box.h) != 0; };
    Control over;
    for (const auto& [control, box] : controls()) {
        if (hit(box)) over = control;
        if (control.action == Action::Copy && overMessage(control.index, pointerY) != overMessage(control.index, y))
            invalidate(box);
    }
    pointerY = y;
    if (hot != over) {
        hot = over;
        refresh();
    }

    int kind = POINT_MOTION;
    if (event == SDL_EVENT_MOUSE_BUTTON_DOWN) kind = POINT_PRESS;
    if (event == SDL_EVENT_MOUSE_BUTTON_UP) kind = POINT_RELEASE;
    const Rect bar = thumb();
    PointerGesture gesture{hot, pressed, clickOrigin, static_cast<int>(drag), thumbGrab,
        layout.feed.y, layout.feed.h, bar.x, bar.y, bar.h, maxScroll(),
        hit(layout.feed), hit(layout.composer), hit(panel.input), extend, 0};
    const int effect = ph_pointer(&gesture, kind, clicks, x, y, inputContext());
    if (kind == POINT_PRESS) clearFocus();
    pressed = gesture.pressed;
    clickOrigin = gesture.origin;
    drag = static_cast<Drag>(gesture.drag);
    thumbGrab = gesture.grab;

    auto& thread = chat();
    switch (effect) {
    case POINT_ACTIVATE:
        activate(hot);
        return refresh();
    case POINT_REFRESH: return refresh();
    case POINT_FIELD:
        panel.editing.move(panel.draft.rows[panel.draftRow].at(x - panel.input.x), extend);
        panel.focus = -1;
        return refresh();
    case POINT_DRAFT:
        writing = true;
        thread.editing.move(draftByteAt(x, y), extend);
        return editChanged();
    case POINT_HISTORY: case POINT_CONTINUE: {
        writing = false;
        thread.editing.move(thread.editing.cursor);
        const auto point = historyAt(x, y);
        thread.select(effect == POINT_CONTINUE ? thread.readingAnchor : point, point);
        return refresh();
    }
    case POINT_SCROLL: return scroll(gesture.scroll);
    case POINT_EXTEND:
        thread.editing.move(draftByteAt(x, y), true);
        return editChanged();
    case POINT_SELECT:
        if (gesture.scroll) scroll(thread.scroll + gesture.scroll * type.step);
        thread.select(thread.readingAnchor, historyAt(x, y));
        return invalidate(layout.feed);
    }
}

void Studio::event(const SDL_Event& event) {
    const bool editing = ph_text_target(inputContext());
    switch (event.type) {
    case SDL_EVENT_QUIT: case SDL_EVENT_WINDOW_CLOSE_REQUESTED:
        if (panel.kind != Pane::Exit) show(Pane::Exit);
        break;
    case SDL_EVENT_TEXT_INPUT:
        composition.clear();
        if (editing) insert(event.text.text);
        break;
    case SDL_EVENT_TEXT_EDITING:
        if (editing) composition = event.edit.text;
        refresh();
        break;
    case SDL_EVENT_KEY_DOWN:
        if (!event.key.repeat || ph_repeat(logicalKey(event.key.key))) key(event.key.key, event.key.mod);
        break;
    case SDL_EVENT_MOUSE_WHEEL: {
        float amount = event.wheel.y * (event.wheel.direction == SDL_MOUSEWHEEL_FLIPPED ? -1.0f : 1.0f);
        const int facts = inputContext() | flag(SDL_GetModState() & SDL_KMOD_CTRL, G_CTRL);
        switch (ph_wheel(facts, panel.rows, event.wheel.mouse_y, panel.input.y + panel.input.h, amount)) {
        case WHEEL_LIST: {
            int step = static_cast<int>(std::round(amount * 3));
            int first = ph_first_row(panel.first, step, static_cast<int>(panel.actions.size()), panel.rows);
            if (first >= 0) {
                panel.first = first;
                panel.focus = -1;
                cancelPointer();
                ++panelSerial;
                refresh();
            }
            break;
        }
        case WHEEL_PANEL:
            panel.scroll -= static_cast<int>(std::round(amount * 3 * type.step));
            return layoutPanel();
        case ACT_PLUS: return changeZoom(zoom + 10);
        case ACT_MINUS: return changeZoom(zoom - 10);
        case WHEEL_FEED: return scroll(chat().scroll - static_cast<int>(std::round(3 * type.step * amount)));
        }
        break;
    }
    case SDL_EVENT_MOUSE_BUTTON_DOWN: case SDL_EVENT_MOUSE_BUTTON_UP:
        if (event.button.button == SDL_BUTTON_LEFT)
            pointer(event.button.x, event.button.y, event.button.type, SDL_GetModState() & SDL_KMOD_SHIFT, event.button.clicks);
        break;
    case SDL_EVENT_MOUSE_MOTION:
        pointer(event.motion.x, event.motion.y, event.motion.type, false);
        break;
    case SDL_EVENT_WINDOW_MOUSE_LEAVE:
        pointerY = -1;
        hot = {};
        refresh();
        break;
    case SDL_EVENT_WINDOW_FOCUS_LOST:
        cancelPointer();
        pointerY = -1;
        composition.clear();
        refresh();
        break;
    case SDL_EVENT_WINDOW_EXPOSED: refresh(); break;
    default: break;
    }
}

} // namespace phosphor
