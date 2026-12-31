#include "studio.h"
#include "chrome.h"

#include <cstring>

namespace phosphor {
namespace {

constexpr Color white = INK_WHITE, body = INK_BODY, soft = INK_SOFT, muted = INK_MUTED, amber = INK_AMBER;

struct Brush {
    SDL_Surface* target;
    const Typeset& type;
    Rect damage;
    Canvas canvas;
    Rect region{};

    bool clip(Rect box) {
        Rect visible;
        if (!SDL_GetRectIntersection(&box, &damage, &visible)) return false;
        check(SDL_SetSurfaceClipRect(target, &visible));
        region = box;
        canvas = {static_cast<std::uint32_t*>(target->pixels), target->pitch, visible.x, visible.y,
                  visible.x + visible.w, visible.y + visible.h};
        return true;
    }

    void label(int x, int center, std::string_view value, TTF_Font* font, Color color, bool centered = false) const {
        int height = TTF_GetFontHeight(font);
        if (center + height / 2 < canvas.top || center - height / 2 >= canvas.bottom) return;
        if (value.empty()) return;
        auto ink = type.make(font, value);
        if (centered) {
            int width;
            check(TTF_GetTextSize(ink.get(), &width, nullptr));
            x -= width / 2;
        }
        drawText(target, ink.get(), x, center - height / 2, color);
    }
};

std::string shortText(std::string_view text, int cells) {
    auto end = text.find_first_of("\r\n");
    if (end != text.npos) text = text.substr(0, end);
    if (static_cast<int>(text.size()) <= cells) return std::string(text);
    const auto* p = text.data();
    auto length = text.size();
    for (int i = 0; i < cells - 1 && length; ++i) SDL_StepUTF8(&p, &length);
    return std::string(text.data(), p) + (length ? "…" : "");
}

std::string pathTail(const std::string& path, int cells) {
    if (cells <= 0) return {};
    if (SDL_utf8strlen(path.c_str()) <= static_cast<size_t>(cells)) return path;
    const char* start = path.c_str() + path.size();
    for (int i = 1; i < cells; ++i) SDL_StepBackUTF8(path.c_str(), &start);
    return std::string("…") + start;
}

const char* phase(cooldex::Activity state) {
    using enum cooldex::Activity;
    switch (state) {
    case Idle: return "READY";
    case Waiting: return "WAITING";
    case Streaming: return "WRITING";
    case Tool: return "RUNNING";
    case Decision: return "YOUR TURN";
    case Compact: return "COMPACTING";
    case Complete: return "COMPLETE";
    case Stopped: return "STOPPED";
    }
    return "";
}

const char* speaker(const std::string& role) {
    if (role == "user") return "YOU";
    if (role == "agent") return "COOLDEX";
    if (role == "file") return "FILES";
    if (role == "command") return "COMMAND";
    if (role == "subagent") return "SUBAGENT";
    if (role == "web") return "WEB SEARCH";
    return "SYSTEM";
}

int postRole(std::string_view role) {
    if (role == "user") return POST_USER;
    if (role == "agent") return POST_AGENT;
    if (role == "command") return POST_COMMAND;
    if (role == "file") return POST_FILE;
    return POST_OTHER;
}

Color rowInk(const Brush& pen, const cooldex::Entry& entry, int role, size_t byte, Rect row) {
    int kind = FILE_HEADING;
    std::uint32_t prefix = 0;
    bool first = false;
    if (role == POST_COMMAND) {
        kind = byte >= entry.output_start;
    } else if (role == POST_FILE) {
        const auto range = std::lower_bound(entry.files.begin(), entry.files.end(), byte,
            [](const cooldex::FileSpan& part, size_t at) { return part.end <= at; });
        if (range != entry.files.end() && byte >= range->start) {
            if (range->kind == "add") kind = FILE_ADD;
            else if (range->kind == "delete") kind = FILE_DELETE;
            else if (range->kind == "update") kind = FILE_UPDATE;
            else kind = FILE_OTHER;
            // Soft wraps inherit the prefix of the same logical line.
            const size_t start = entry.text.rfind('\n', byte - 1) + 1;
            const auto line = std::string_view(entry.text).substr(start);
            first = byte == start;
            std::memcpy(&prefix, line.data(), std::min(line.size(), sizeof prefix));
        }
    }
    return phosphor_paint_row(&pen.canvas, &row, role, kind, prefix, first);
}

int paintEntry(const Brush& pen, const Layout& layout, const Post& post, const cooldex::Entry& entry, int y) {
    const int x = layout.messageX(), step = pen.type.step;
    const int role = postRole(entry.role);
    const Rect box{layout.inset, y, layout.historyWidth(), post.textTop + step * post.visibleRows()};
    const int markerY = y + (post.textTop ? post.textTop : step) / 2;
    Color speakerInk;
    phosphor_paint_post(&pen.canvas, &box, role, markerY, post.foldRows, &speakerInk);
    if (post.textTop) {
        pen.label(x, markerY, speaker(entry.role), pen.type.small.get(), speakerInk);
        pen.label(x + 100, markerY, entry.status, pen.type.small.get(), soft);
    }
    y += post.textTop;
    const int first = std::max(0, (pen.canvas.top - y) / step);
    int painted = 0;
    for (int row = first; row < post.visibleRows() && y + row * step < pen.canvas.bottom; ++row) {
        if (post.hidden() && row == post.foldAt) continue;
        const int source = post.sourceRow(row);
        const size_t byte = post.body.rows[source].start();
        const int top = y + row * step;
        const Color ink = rowInk(pen, entry, role, byte, {layout.inset, top, layout.historyWidth(), step});
        post.body.paintRow(pen.target, pen.type, x, top, source, ink, post.selection);
        ++painted;
    }
    return painted;
}
} // namespace

void Studio::paintPanel(SDL_Surface* surface, Rect dirty) {
    Brush pen{surface, type, dirty, {}};
    auto* small = type.small.get();
    auto* label = type.label.get();
    const auto box = panel.box;
    if (!pen.clip(box)) return;
    phosphor_paint_modal(&pen.canvas, &pen.region, panel.library());
    pen.label(box.x + (panel.library() ? 52 : 24), box.y + 27, panel.settings ? "Project settings" : panel.title, type.title.get(), white);
    if (!panel.info.bytes.empty() && pen.clip(panel.content)) {
        panel.info.paint(surface, type, panel.content.x, panel.content.y - panel.scroll, body);
        phosphor_paint_scroll(&pen.canvas, &pen.region, panel.info.count() * type.step, panel.scroll);
    }
    if (panel.field) {
        const auto& field = panel.input;
        if (pen.clip({field.x - 10, field.y - 6, field.w + 20, field.h + 12})) {
            phosphor_paint_field(&pen.canvas, &pen.region);
            if (pen.clip(field)) {
                if (panel.library() && panel.draft.bytes.empty() && composition.empty())
                    pen.label(field.x + type.cell + 4, field.y + field.h / 2,
                              panel.kind == Pane::Picker ? "Search by title or folder" : "Filter folders", type.body.get(), muted);
                panel.draft.paint(surface, type, field.x, field.y - panel.draftRow * type.step, white,
                                  panel.editing, panel.focus < 0 ? panel.editing.cursor : -1);
                if (!composition.empty()) pen.label(caretArea().x, field.y + field.h / 2, composition, type.body.get(), amber);
            }
        }
    }
    if (pen.clip(box)) {
        std::string footer = "Esc  Back   ↑↓  Choose   PgUp/Dn  Scroll";
        if (panel.library()) footer = panel.settings ? "Space  Toggle     Esc  Back" : "↑↓  Move     Enter  Select";
        if (panel.actions.size() > static_cast<size_t>(panel.rows))
            footer += "   " + std::to_string(panel.first + 1) + "–" + std::to_string(panel.first + panel.rows) +
                      " of " + std::to_string(panel.actions.size());
        if (!toast.empty()) footer = toast;
        pen.label(box.x + 24, box.y + box.h - 22, shortText(footer, (box.w - 48) / 8), small, toast.empty() ? soft : amber);
    }
    for (auto [control, rect] : controls()) {
        if (!pen.clip(rect)) continue;
        const bool back = control.action == Action::Back;
        const bool settings = control.action == Action::Settings;
        int option = OPTION_NORMAL;
        std::string name;
        if (settings) name = "Settings";
        else if (back) name = "Esc  Back";
        else {
            const auto& choice = panel.actions[control.index];
            name = choice.label;
            if (panel.library()) {
                if (auto* allowed = panel.projectOption(control.index)) {
                    name = (*allowed ? "[x] " : "[ ] ") + name;
                    option = *allowed ? OPTION_CHECKED : OPTION_UNCHECKED;
                } else if (choice.value == "open" || choice.value == "new" || choice.value == "chat") {
                    option = OPTION_OPEN;
                }
            }
        }
        if (back || !panel.library()) name = shortText(name, (rect.w - 6) / (back ? 8 : 9));
        Caption caption;
        phosphor_paint_choice(&pen.canvas, &pen.region, static_cast<int>(control.action), panel.library(), option,
                        &caption, control == hot, panel.focus == control.index);
        pen.label(caption.x, caption.y, name, back ? small : label, caption.ink, settings);
    }
}

int Studio::paint(SDL_Surface* target, Rect dirty) {
    Brush pen{target, type, dirty, {}};
    const auto& thread = chat();
    const auto& c = session();
    const auto& selectedWork = seen.work[desk.current() - 1];
    const auto& field = layout.composer;
    const int width = layout.width;
    const int height = layout.height;
    auto* small = type.small.get();
    auto* label = type.label.get();
    int painted = 0;
    if (panel.library()) {
        if (pen.clip({0, 0, width, height})) phosphor_paint_clear(&pen.canvas);
        paintPanel(target, dirty);
        check(SDL_SetSurfaceClipRect(target, nullptr));
        return 0;
    }
    const auto buttons = windowControls();
    if (pen.clip({0, 0, width, layout.feed.y})) {
        phosphor_paint_header(&pen.canvas, &pen.region, layout.inset);
        int titleEnd = layout.toolEdge();
        for (const auto& [control, rect] : buttons)
            if (rect.y < 40) titleEnd = std::min(titleEnd, rect.x);
        const int left = layout.inset + 134;
        if (pen.clip({left, 5, titleEnd - left, 34}))
            pen.label(left, 22, shortText(workspaceOpen ? c.title : "Phosphor", (titleEnd - left) / 9), label, white);
        std::string scope = "Private profile";
        const int room = (layout.toolEdge() - layout.inset) / 8;
        if (workspaceOpen) {
            scope = "Just Chatting  ·  Temporary  ·  No project access";
            if (!c.project.empty()) {
                scope = c.project_tools.subagents ? "Subagents on" : "Subagents off";
                if (selectedWork.lost) scope += " · Tracking lost";
                else if (c.project_tools.subagents) scope += " · " + std::to_string(selectedWork.agents) + " running";
                scope += c.project_tools.web ? " · Web on · " : " · Web off · ";
                scope += pathTail(c.project, room - static_cast<int>(SDL_utf8strlen(scope.c_str())));
            }
        }
        if (pen.clip({layout.inset, 37, layout.historyWidth(), 24}))
            pen.label(layout.inset, 48, scope, small, c.lost_work ? amber : soft);
    }
    if (!workspaceOpen) {
        if (pen.clip({0, layout.feed.y, width, height - layout.feed.y})) {
            phosphor_paint_clear(&pen.canvas);
            auto auth = desk.auth();
            std::string status = "Starting chat service...";
            if (auth == cooldex::Auth::SignedOut) status = "We’ll copy the sign-in link. Use your preferred browser.";
            if (auth == cooldex::Auth::Starting) status = "Preparing sign-in link...";
            if (auth == cooldex::Auth::Checking) status = "Checking your account...";
            if (auth == cooldex::Auth::Cancelling) status = "Canceling sign-in...";
            if (auth == cooldex::Auth::Waiting) status = desk.can_copy_login() ? "Copy the link and sign in using your browser." : "Link unavailable. Cancel sign-in and try again.";
            if (auth == cooldex::Auth::Waiting && !loginNote.empty()) status = loginNote;
            if (auth == cooldex::Auth::Offline) status = "Disconnected. Close and reopen Cooldex.";
            pen.label(width / 2, height / 2 - 62, "ChatGPT", type.title.get(), white, true);
            pen.label(width / 2, height / 2 - 21, status, label, loginError ? amber : soft, true);
            pen.label(width / 2, height - 42, shortText(desk.message(), (width - 60) / 8), small, amber, true);
        }
    } else {
        if (pen.clip(layout.feed)) {
            phosphor_paint_clear(&pen.canvas);
            for (size_t i = 0; i < thread.posts.size(); ++i) {
                const auto& post = thread.posts[i];
                if (topOf(post) >= pen.canvas.bottom) break;
                if (bottomOf(post) <= pen.canvas.top) continue;
                painted += paintEntry(pen, layout, post, c.entries[i], topOf(post));
            }
            if (thread.posts.empty()) {
                int middle = layout.feed.y + layout.feed.h / 2;
                phosphor_paint_empty(&pen.canvas, layout.inset, middle);
                pen.label(layout.messageX(), middle, c.project.empty() ? "Just Chatting" : "Project open", type.title.get(), white);
            }
            if (maxScroll()) {
                const auto scrollbar = thumb();
                phosphor_paint_thumb(&pen.canvas, &scrollbar);
            }
        }
        if (pen.clip(layout.dock)) {
            phosphor_paint_clear(&pen.canvas);
            const auto track = rideBox();
            if (SDL_HasRectIntersection(&track, &dirty)) coaster.draw(pen.canvas, track.x, track.y, layout.trackScale());
            const int barY = field.y - 20;
            const auto keys = desk.targets();
            const bool attention = !c.prompts.empty() || c.offline || c.hold;
            std::string status = phase(seen.activity);
            if (selectedWork.automatic) status = "AUTO-RESUMED";
            if (c.stopping) status = "STOPPING";
            if (c.hold) status += "  ·  SEND ON HOLD";
            if (c.offline) {
                if (desk.auth() == cooldex::Auth::Offline) status = "OFFLINE";
                else if (c.main_turn()) status = "SEND BLOCKED  ·  " + status;
                else status = "SEND BLOCKED";
            }
            if (!c.queued.empty())
                status += "  ·  " + std::to_string(c.queued.size()) + " queued: " + shortText(c.queued.begin()->second, width / 8);
            const int barEnd = layout.activityEdge(keys.stop, !c.prompts.empty(), thread.bookmark.has_value());
            const auto statusInk = phosphor_paint_activity(&pen.canvas, &field, attention);
            pen.label(field.x + 20, barY, shortText(status, (barEnd - field.x - 24) / 8), small, statusInk);
            const bool composing = panel.kind == Pane::None && writing && focus.action == Action::None;
            phosphor_paint_composer(&pen.canvas, &field, composing, layout.input.y + type.step / 2);
            std::string hint = "Enter  Send     Shift+Enter  New line";
            if (c.stopping) hint = "Waiting for the turn to stop…";
            else if (keys.steer) hint = "Enter  Steer     Tab  Queue     Esc  Stop";
            else if (keys.queue && c.starting) hint = "Starting…     Tab  Queue";
            else if (keys.queue) hint = "Automatic turn     Tab  Queue     Esc  Stop";
            else if (selectedWork.automatic) hint = "Automatic turn     Esc  Stop";
            else if (c.hold) hint = "Release to send again. Nothing is resent automatically.";
            else if (!keys.send) hint = "Draft kept in this window.";
            if (!desk.message().empty() && !c.stopping && !selectedWork.automatic) hint = desk.message();
            if (!toast.empty()) hint = toast;
            const int room = field.w - (thread.saved.empty() ? 0 : 130);
            pen.label(field.x, field.y + field.h + 15, shortText(hint, room / 8), small, !desk.message().empty() ? amber : soft);
            if (pen.clip(layout.input)) {
                if (thread.draft.bytes.empty() && composition.empty())
                    pen.label(layout.input.x + type.cell + 4, layout.input.y + type.step / 2,
                              layout.input.w >= type.cell * 25 ? "Write a message..." : "Message...", type.body.get(), muted);
                int cursor = composing && thread.editing.empty() ? thread.editing.cursor : -1;
                thread.draft.paint(target, type, layout.input.x, layout.input.y - thread.draftRow * type.step, white, thread.editing, cursor);
                if (!composition.empty() && panel.kind == Pane::None) {
                    auto at = caretArea();
                    pen.label(at.x, at.y + type.step / 2, composition, type.body.get(), amber);
                }
            }
        }
    }

    for (const auto& [control, rect] : buttons) {
        if (!pen.clip(rect)) continue;
        ButtonState state{};
        state.hot = hot == control;
        state.focus = focus == control;
        state.pressed = pressed == control;
        state.subagents = c.project_tools.subagents;
        std::string dynamic;
        std::string_view text;
        switch (control.action) {
        case Action::New: text = "+ Chat"; break;
        case Action::Project: text = "Project"; break;
        case Action::Sessions: text = "F2 Sessions"; break;
        case Action::Help: text = "F1"; break;
        case Action::Scale:
            dynamic = std::to_string(zoom) + "%";
            text = dynamic;
            break;
        case Action::Fold:
            state.expanded = thread.posts[control.index].expanded;
            break;
        case Action::More: {
            const auto& post = thread.posts[control.index];
            dynamic = "… +" + std::to_string(post.foldRows) + " lines";
            text = dynamic;
            state.moreY = topOf(post) + post.textTop + post.foldAt * type.step + type.step / 2;
            break;
        }
        case Action::Copy:
            state.last = control.index + 1 == static_cast<int>(thread.posts.size());
            state.over = panel.kind == Pane::None && overMessage(control.index, pointerY);
            break;
        case Action::Submit: text = "Send"; break;
        case Action::Stop: text = state.subagents ? "Stop turn" : "Stop"; break;
        case Action::Steer: text = "Steer"; break;
        case Action::Queue: text = "Queue"; break;
        case Action::Latest: text = "Latest"; break;
        case Action::Pending: text = "F8  Review"; break;
        case Action::Saved: text = "F7  Drafts"; break;
        case Action::Release: text = "Release"; break;
        case Action::Login: text = "Sign in with ChatGPT"; break;
        case Action::Link: text = "Copy link"; break;
        case Action::Cancel: text = "Cancel sign-in"; break;
        case Action::Minus: case Action::Plus: case Action::Find:
        case Action::None: case Action::Option: case Action::Back: case Action::Settings: break;
        }
        state.length = static_cast<int>(text.size());
        Caption caption{};
        phosphor_paint_button(&pen.canvas, &pen.region, static_cast<int>(control.action), &state, &caption);
        if (!text.empty()) {
            const bool more = control.action == Action::More;
            pen.label(caption.x, caption.y, text, more ? small : label, caption.ink, !more);
        }
        phosphor_paint_focus(&pen.canvas, &pen.region, &state);
    }
    if (panel.kind != Pane::None) paintPanel(target, dirty);
    check(SDL_SetSurfaceClipRect(target, nullptr));
    return painted;
}

} // namespace phosphor
