#include "studio.h"

#include <cmath>
#include <utility>

namespace phosphor {

Rect Studio::caretArea() const {
    const bool inside = panel.kind != Pane::None && panel.field;
    const auto& field = inside ? panel.input : layout.input;
    const Editor& editor = inside ? static_cast<const Editor&>(panel) : static_cast<const Editor&>(chat());
    const int cursor = editor.editing.cursor;
    int row = editor.draft.rowAt(cursor);
    return {field.x + editor.draft.rows[row].xAt(cursor), field.y + (row - editor.draftRow) * type.step, type.cell, type.step};
}

Editor& Studio::editor() {
    if (panel.kind != Pane::None) return panel;
    return chat();
}

int Studio::editWidth() const {
    return (panel.kind != Pane::None ? panel.input.w : layout.input.w) - type.cell;
}

void Studio::editChanged() {
    focus = {};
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
    editChanged();
}

bool Studio::copy(std::string_view value) {
    if (value.empty()) return false;
    bool copied = SDL_SetClipboardText(std::string(value).c_str());
    flash(copied ? "Text copied" : "Couldn’t copy text");
    return copied;
}

void Studio::cycle(bool reverse) {
    if (panel.kind != Pane::None) {
        int n = static_cast<int>(panel.actions.size());
        if (n) reveal((panel.focus + (reverse ? n - 1 : 1) + (reverse && panel.focus < 0)) % n);
        return;
    }
    auto buttons = controls();
    if (buttons.empty()) return;
    auto it = std::ranges::find_if(buttons, [&](const auto& row) { return row.first == focus; });
    if (reverse) {
        if (it == buttons.begin()) it = buttons.end();
        --it;
    } else if (it == buttons.end() || ++it == buttons.end()) it = buttons.begin();
    focus = it->first;
    refresh();
}

void Studio::key(SDL_Keycode key, SDL_Keymod mod) {
    const bool shift = mod & SDL_KMOD_SHIFT;
    const bool ctrl = mod & SDL_KMOD_CTRL;
    const bool enter = key == SDLK_RETURN || key == SDLK_KP_ENTER;
    const bool modal = panel.kind != Pane::None;
    const auto& c = session();
    if (ctrl && key == SDLK_Q) return show(Pane::Exit);
    if (!composition.empty()) return;
    if (desk.resuming() && panel.library()) return;
    if (key == SDLK_TAB) {
        if (!modal && !shift && !ctrl && writing && focus.action == Action::None && desk.can_queue() &&
            !chat().draft.bytes.empty())
            return activate({Action::Queue, 0, c.starting ? c.starting : c.main_turn()});
        return cycle(shift);
    }
    if (key == SDLK_ESCAPE) {
        if (panel.settings) return settings();
        if (modal) return dismiss();
        if (desk.auth() == "waiting") return activate({Action::Cancel});
        if (c.main_turn()) return activate({Action::Stop, 0, c.main_turn()});
        focus = {};
        return refresh();
    }
    if (modal) {
        if (panel.library() && ctrl && key == SDLK_COMMA) return settings();
        if (panel.library() && ctrl && key == SDLK_O) return newProject();
        if (panel.library() && ctrl && key == SDLK_N) {
            dismiss();
            return activate({Action::New});
        }
        if (panel.library() && key == SDLK_F2) return show(Pane::Picker);
        if (key == SDLK_SPACE && panel.projectOption(panel.focus)) return choose(panel.focus);
        if (enter) {
            if (panel.focus >= 0) choose(panel.focus);
            else if (panel.library()) libraryChoice(-1);
            else if (panel.field) choose(0);
            return;
        }
        if (key == SDLK_UP || key == SDLK_DOWN) {
            if (!panel.actions.empty()) return cycle(key == SDLK_UP);
        }
        if (key == SDLK_PAGEUP || key == SDLK_PAGEDOWN || key == SDLK_UP || key == SDLK_DOWN) {
            const int step = std::max(type.step, panel.content.h - type.step);
            panel.scroll += key == SDLK_PAGEUP || key == SDLK_UP ? -step : step;
            return layoutPanel();
        }
        if (!panel.field) {
            if (ctrl && key == SDLK_C) copy(panel.info.bytes);
            return;
        }
    } else {
        if (key == SDLK_F1) return show(Pane::Help);
        if (ctrl && enter) return;
        if (enter && focus.action != Action::None) return activate(focus);
        if (!workspaceOpen) {
            if (enter && desk.auth() == "signedOut") return activate({Action::Login});
            if (enter && desk.can_copy_login()) return activate({Action::Link});
            return;
        }
        if (ctrl && key >= SDLK_1 && key <= SDLK_8 && key - SDLK_1 < chats.size()) {
            act("focus", {}, 0, key - SDLK_1 + 1);
            return;
        }
        if (ctrl) {
            switch (key) {
            case SDLK_N: return activate({Action::New});
            case SDLK_O: return activate({Action::Project});
            case SDLK_F: return show(Pane::Find);
            case SDLK_0: return changeZoom(100);
            case SDLK_PLUS: case SDLK_EQUALS: case SDLK_KP_PLUS: return changeZoom(zoom + 10);
            case SDLK_MINUS: case SDLK_KP_MINUS: return changeZoom(zoom - 10);
            case SDLK_HOME: return scroll(0);
            case SDLK_END: return scroll(maxScroll());
            default: break;
            }
        }
        switch (key) {
        case SDLK_F2: return show(Pane::Picker);
        case SDLK_F3: return find();
        case SDLK_F7: return show(Pane::Drafts);
        case SDLK_F8: return activate({Action::Pending});
        case SDLK_PAGEUP: return scroll(chat().scroll - layout.feed.h + type.step);
        case SDLK_PAGEDOWN: return scroll(chat().scroll + layout.feed.h - type.step);
        default: break;
        }
        if (enter) {
            if (shift) return insert("\n");
            if (desk.can_steer()) return activate({Action::Steer, 0, c.running});
            if (desk.can_send()) return activate({Action::Submit, 0, desk.current()});
            return flash("Draft kept. This turn can’t accept a message now.");
        }
        if (!writing) {
            if (ctrl && key == SDLK_A) {
                chat().select({}, chat().end());
                return refresh();
            }
            if (ctrl && key == SDLK_C) {
                copy(chat().selected());
                return;
            }
            if (key == SDLK_UP || key == SDLK_DOWN)
                return scroll(chat().scroll + (key == SDLK_UP ? -type.step : type.step));
            if (!(ctrl && key == SDLK_V)) return;
        }
    }
    auto& field = editor();
    auto& edit = field.editing;
    auto& draft = field.draft;
    if (ctrl) {
        if (key == SDLK_A) {
            edit = {0, draft.size()};
            refresh();
        } else if (key == SDLK_C || key == SDLK_X) {
            if (!edit.empty() && copy(std::string_view(draft.bytes).substr(edit.start(), edit.end() - edit.start())) && key == SDLK_X)
                insert("");
        } else if (key == SDLK_V) {
            std::unique_ptr<char, decltype(&SDL_free)> contents(SDL_GetClipboardText(), SDL_free);
            if (contents && *contents) insert(contents.get());
        } else if (key == SDLK_Z && field.undo(type, editWidth(), shift)) {
            editChanged();
        }
        return;
    }

    const int row = draft.rowAt(edit.cursor);
    const auto& line = draft.rows[row];
    switch (key) {
    case SDLK_BACKSPACE: case SDLK_DELETE:
        if (edit.empty()) edit.anchor = draft.adjacent(edit.cursor, key == SDLK_BACKSPACE ? -1 : 1);
        if (!edit.empty()) insert("");
        return;
    case SDLK_LEFT: edit.move(!shift && !edit.empty() ? edit.start() : draft.adjacent(edit.cursor, -1), shift); break;
    case SDLK_RIGHT: edit.move(!shift && !edit.empty() ? edit.end() : draft.adjacent(edit.cursor, 1), shift); break;
    case SDLK_HOME: edit.move(line.start(), shift); break;
    case SDLK_END: edit.move(line.end(), shift); break;
    case SDLK_UP: case SDLK_DOWN: {
        int next = std::clamp(row + (key == SDLK_UP ? -1 : 1), 0, draft.count() - 1);
        edit.move(draft.rows[next].at(line.xAt(edit.cursor)), shift);
        break;
    }
    default: return;
    }
    editChanged();
}

int Studio::draftByteAt(int x, int y) const {
    const auto& thread = chat();
    int row = (y - layout.input.y) / type.step + thread.draftRow;
    return thread.draft.rows[std::clamp(row, 0, thread.draft.count() - 1)].at(x - layout.input.x);
}

HistoryPoint Studio::historyAt(int x, int y) const {
    const auto& thread = chat();
    for (size_t i = 0; i < thread.posts.size(); ++i) {
        const auto& post = thread.posts[i];
        int top = topOf(post) + post.textTop;
        if (y < top) return {i, 0};
        int row = (y - top) / type.step;
        if (row < post.visibleRows()) return {i, post.body.rows[post.sourceRow(row)].at(x - layout.messageX())};
    }
    return thread.end();
}

void Studio::cancelPointer() {
    hot = pressed = clickOrigin = {};
    pointerY = -1;
    drag = Drag::None;
}

void Studio::pointer(int x, int y, SDL_EventType event, bool extend, int clicks) {
    const SDL_Point point{x, y};
    Control over;
    for (const auto& [control, box] : controls()) {
        if (SDL_PointInRect(&point, &box)) over = control;
        if (control.action == Action::Copy && overMessage(control.index, pointerY) != overMessage(control.index, y))
            invalidate(box);
    }
    pointerY = y;
    if (hot != over) {
        hot = over;
        refresh();
    }
    if (event == SDL_EVENT_MOUSE_BUTTON_UP) {
        drag = Drag::None;
        auto previous = std::exchange(pressed, Control{});
        if (previous == hot && previous.action != Action::None) activate(hot);
        if (previous.action != Action::None) refresh();
        return;
    }
    auto& thread = chat();
    const Rect bar = thumb();
    if (event == SDL_EVENT_MOUSE_BUTTON_DOWN) {
        focus = {};
        // A second click may land on a new panel's approval button before
        // that panel has even been painted. Keep the whole gesture on its target.
        if (clicks <= 1) clickOrigin = hot;
        pressed = clickOrigin == hot ? hot : Control{};
        if (hot.action != Action::None) return refresh();
        if (panel.kind != Pane::None) {
            if (panel.field && SDL_PointInRect(&point, &panel.input)) {
                panel.editing.move(panel.draft.rows[panel.draftRow].at(x - panel.input.x), extend);
                panel.focus = -1;
                refresh();
            }
            return;
        }
        if (!workspaceOpen) return;
        if (bar.h && x >= bar.x - 6 && SDL_PointInRect(&point, &layout.feed)) {
            drag = Drag::Scrollbar;
            thumbGrab = y >= bar.y && y < bar.y + bar.h ? y - bar.y : bar.h / 2;
        } else if (SDL_PointInRect(&point, &layout.composer)) {
            drag = Drag::Draft;
            writing = true;
            thread.editing.move(draftByteAt(x, y), extend);
            return editChanged();
        } else if (SDL_PointInRect(&point, &layout.feed)) {
            drag = Drag::History;
            writing = false;
            thread.editing.move(thread.editing.cursor);
            const auto point = historyAt(x, y);
            thread.select(extend ? thread.readingAnchor : point, point);
            return refresh();
        }
    }
    if (drag == Drag::Scrollbar) {
        int travel = layout.feed.h - bar.h;
        if (travel > 0)
            scroll(static_cast<int>(std::clamp(y - thumbGrab - layout.feed.y, 0, travel) * static_cast<long long>(maxScroll()) / travel));
    } else if (drag == Drag::Draft) {
        thread.editing.move(draftByteAt(x, y), true);
        editChanged();
    } else if (drag == Drag::History) {
        if (y < layout.feed.y) scroll(thread.scroll - type.step);
        if (y >= layout.feed.y + layout.feed.h) scroll(thread.scroll + type.step);
        thread.select(thread.readingAnchor, historyAt(x, y));
        invalidate(layout.feed);
    }
}

void Studio::event(const SDL_Event& event) {
    const bool editing = panel.kind == Pane::None ? workspaceOpen : panel.field;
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
        if (event.key.repeat && event.key.key != SDLK_BACKSPACE && event.key.key != SDLK_DELETE &&
            event.key.key != SDLK_LEFT && event.key.key != SDLK_RIGHT &&
            event.key.key != SDLK_UP && event.key.key != SDLK_DOWN) break;
        key(event.key.key, event.key.mod);
        break;
    case SDL_EVENT_MOUSE_WHEEL: {
        float amount = event.wheel.y * (event.wheel.direction == SDL_MOUSEWHEEL_FLIPPED ? -1.0f : 1.0f);
        if (panel.library() && !panel.settings && panel.rows && event.wheel.mouse_y >= panel.input.y + panel.input.h) {
            int step = static_cast<int>(std::round(amount * 3));
            int first = std::clamp(panel.first - step, 0, static_cast<int>(panel.actions.size()) - panel.rows);
            if (first != panel.first) {
                panel.first = first;
                panel.focus = -1;
                cancelPointer();
                ++panelSerial;
                refresh();
            }
        } else if (panel.kind != Pane::None) {
            panel.scroll -= static_cast<int>(std::round(amount * 3 * type.step));
            layoutPanel();
        } else if (SDL_GetModState() & SDL_KMOD_CTRL) changeZoom(zoom + (amount > 0 ? 10 : -10));
        else if (workspaceOpen) scroll(chat().scroll - static_cast<int>(std::round(3 * type.step * amount)));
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
        composition.clear();
        refresh();
        break;
    case SDL_EVENT_WINDOW_EXPOSED: refresh(); break;
    default: break;
    }
}

} // namespace phosphor
