#include "studio.h"
#include "raster.h"

#include <array>
#include <utility>

namespace phosphor {
namespace {

constexpr Color black = 0xff07110e, rail = 0xff0b1914, top = 0xff0d1e17, highlight = 0xff173526;
constexpr Color edge = 0xff244335, bright = 0xff91ffb0, white = 0xffd4fbe1, body = 0xffb6e8c8;
constexpr Color soft = 0xff85b699, muted = 0xff719780, amber = 0xffffd386;
constexpr Bevel raised{0xff153524, 0xff3e7152, 0xff244832};
constexpr Bevel glow{0xff88fca9, 0xffc6ffd5, 0xff41b977};

using Glyph = std::array<std::uint8_t, 8>;
constexpr Glyph terminal{0, 0x40, 0x20, 0x10, 0x20, 0x4e};
constexpr Glyph star{0x18, 0x5a, 0x3c, 0xff, 0xff, 0x3c, 0x5a, 0x18};
constexpr Glyph chevron{0, 0x40, 0x20, 0x10, 0x08, 0x10, 0x20, 0x40};
constexpr Glyph copyMark{0xfc, 0x84, 0xbf, 0xa1, 0xa1, 0xe1, 0x21, 0x3f};
constexpr Glyph plus{0, 0x18, 0x18, 0x7e, 0x7e, 0x18, 0x18};
constexpr Glyph minus{0, 0, 0, 0x7e, 0x7e};
constexpr Glyph stop{0, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e};
constexpr Glyph folder{0, 0x70, 0x5e, 0x7f, 0x41, 0x41, 0x7f};
constexpr Glyph search{0x38, 0x44, 0x44, 0x44, 0x38, 0x0c, 0x06, 0x03};
constexpr Glyph send{0x18, 0x3c, 0x7e, 0xdb, 0x18, 0x18, 0x18, 0x18};
constexpr Glyph down{0x18, 0x18, 0x18, 0x18, 0xdb, 0x7e, 0x3c, 0x18};

struct Brush {
    SDL_Surface* target;
    const Typeset& type;
    Rect damage;
    Canvas canvas;

    bool clip(Rect box) {
        Rect visible;
        if (!SDL_GetRectIntersection(&box, &damage, &visible)) return false;
        check(SDL_SetSurfaceClipRect(target, &visible));
        canvas = {static_cast<std::uint32_t*>(target->pixels), target->pitch, visible.x, visible.y,
                  visible.x + visible.w, visible.y + visible.h};
        return true;
    }

    void fill(Rect box, Color color) const {
        phosphor_fill(&canvas, box.x, box.y, box.w, box.h, color);
    }
    void panel(Rect box, Bevel colors) const {
        phosphor_panel(&canvas, box.x, box.y, box.w, box.h, &colors);
    }
    void icon(int x, int y, const Glyph& glyph, Color color, int scale = 2) const {
        phosphor_glyph(&canvas, x, y, scale, glyph.data(), color);
    }
    void foldIcon(int x, int y, bool expanded, Color color) const {
        for (int side : {-1, 1}) {
            const int bar = expanded ? 2 : 9;
            fill({x - 8, y + side * bar - 1, 16, 2}, color);
            for (int i = 0; i < 4; ++i) {
                const int offset = expanded ? 4 + i : 7 - i;
                fill({x - 1 - i, y + side * offset, 2 + 2 * i, 1}, color);
            }
            for (int i = 1; i <= 3; ++i)
                fill({x - 1, y + side * (expanded ? 6 + i : i), 2, 1}, color);
        }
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

void wordmark(const Brush& pen, int left) {
    constexpr Glyph c{0x78, 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0x78};
    constexpr Glyph o{0x70, 0xd8, 0xd8, 0xd8, 0xd8, 0xd8, 0x70};
    constexpr Glyph l{0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0xf8};
    constexpr Glyph d{0xf0, 0xd8, 0xd8, 0xd8, 0xd8, 0xd8, 0xf0};
    constexpr Glyph e{0xf8, 0xc0, 0xc0, 0xf0, 0xc0, 0xc0, 0xf8};
    constexpr Glyph x{0xd8, 0xd8, 0x70, 0x20, 0x70, 0xd8, 0xd8};
    pen.panel({left, 10, 24, 24}, glow);
    pen.icon(left + 1, 10, terminal, black, 3);
    int at = left + 34;
    for (const auto& glyph : {c, o, o, l, d, e, x}) {
        pen.icon(at, 15, glyph, bright, 2);
        at += 12;
    }
}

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

// The server sends raw contents for adds/deletes and signed lines for updates.
// Color the logical line through soft wraps; never edit the text that gets copied.
Color paintChange(const Brush& pen, const cooldex::Entry& entry, size_t byte, Rect row) {
    const auto range = std::lower_bound(entry.files.begin(), entry.files.end(), byte,
        [](const cooldex::FileSpan& part, size_t at) { return part.end <= at; });
    if (range == entry.files.end() || byte < range->start) return 0xff8bd8e7;
    const size_t start = entry.text.rfind('\n', byte - 1) + 1;
    const auto line = std::string_view(entry.text).substr(start);
    bool added = range->kind == "add", removed = range->kind == "delete";
    if (range->kind == "update") {
        if (line.starts_with("@@")) return 0xff8bd8e7;
        if (line.starts_with("+++ ") || line.starts_with("--- ")) return soft;
        added = line.starts_with('+');
        removed = line.starts_with('-');
    }
    if (!added && !removed) return body;
    const Color ink = added ? 0xffafffbe : 0xffffbaad;
    pen.fill(row, added ? 0xff0d3f24 : 0xff462323);
    if (range->kind != "update" && byte == start)
        pen.icon(row.x + 4, row.y + row.h / 2 - 8, added ? plus : minus, ink);
    return ink;
}

int paintEntry(const Brush& pen, const Layout& layout, const Post& post, const cooldex::Entry& entry, int y) {
    const int x = layout.messageX(), step = pen.type.step;
    const bool user = entry.role == "user";
    const bool answer = entry.role == "agent";
    if (user)
        pen.fill({layout.inset, y, layout.historyWidth(), post.textTop + step * post.visibleRows()}, 0xff12251e);
    const int markerY = y + (post.textTop ? post.textTop : step) / 2;
    if (user) pen.icon(layout.inset + 4, markerY - 8, chevron, bright);
    else if (!post.foldRows) pen.fill({layout.inset + 8, markerY - 3, 6, 6}, answer ? bright : soft);
    if (post.textTop) {
        pen.label(x, markerY, speaker(entry.role), pen.type.small.get(), user ? soft : bright);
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
        Color ink = body;
        if (user) ink = white;
        else if (entry.role == "command") ink = byte < entry.output_start ? white : soft;
        else if (entry.role == "file")
            ink = paintChange(pen, entry, byte, {layout.inset, top, layout.historyWidth(), step});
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
    pen.panel(box, {panel.library() ? black : rail, 0xff52966a, edge});
    pen.fill({box.x + 1, box.y + 1, box.w - 2, 51}, top);
    if (panel.library()) pen.icon(box.x + 24, box.y + 19, terminal, bright);
    pen.label(box.x + (panel.library() ? 52 : 24), box.y + 27, panel.settings ? "Project settings" : panel.title, type.title.get(), white);
    if (!panel.info.bytes.empty() && pen.clip(panel.content)) {
        panel.info.paint(surface, type, panel.content.x, panel.content.y - panel.scroll, body);
        const int full = panel.info.count() * type.step;
        if (full > panel.content.h) {
            int h = std::max(8, panel.content.h * panel.content.h / full);
            int y = panel.content.y + panel.scroll * (panel.content.h - h) / (full - panel.content.h);
            pen.fill({panel.content.x + panel.content.w - 3, y, 3, h}, soft);
        }
    }
    if (panel.field) {
        const auto& field = panel.input;
        if (pen.clip({field.x - 10, field.y - 6, field.w + 20, field.h + 12})) {
            pen.panel({field.x - 10, field.y - 6, field.w + 20, field.h + 12}, {black, soft, edge});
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
        if (control.action == Action::Settings) {
            pen.label(rect.x + rect.w / 2, rect.y + 16, "Settings", label, control == hot ? bright : soft, true);
            continue;
        }
        const bool back = control.action == Action::Back;
        bool active = control == hot || (!back && panel.focus == control.index);
        std::string name = back ? "Esc  Back" : panel.actions[control.index].label;
        if (panel.library() && !back) {
            const auto& value = panel.actions[control.index].value;
            Color ink = body;
            if (auto* allowed = panel.projectOption(control.index)) {
                name = (*allowed ? "[x] " : "[ ] ") + name;
                ink = *allowed ? amber : soft;
            } else if (value == "open" || value == "new" || value == "chat") ink = bright;
            if (active) {
                pen.fill(rect, highlight);
                pen.icon(rect.x + 4, rect.y + 7, chevron, bright);
            }
            pen.label(rect.x + 28, rect.y + 15, name, label, active ? white : ink);
            continue;
        }
        pen.panel(rect, active ? raised : Bevel{black, edge, edge});
        pen.label(rect.x + (back ? 3 : 12), rect.y + rect.h / 2,
                  shortText(name, (rect.w - 6) / (back ? 8 : 9)), back ? small : label, active ? bright : body);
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
        if (pen.clip({0, 0, width, height})) pen.fill(dirty, black);
        paintPanel(target, dirty);
        check(SDL_SetSurfaceClipRect(target, nullptr));
        return 0;
    }
    const auto buttons = windowControls();
    if (pen.clip({0, 0, width, layout.feed.y})) {
        pen.fill({0, 0, width, layout.feed.y}, top);
        pen.fill({0, layout.feed.y - 1, width, 1}, edge);
        wordmark(pen, layout.inset);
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
            pen.fill({0, layout.feed.y, width, height - layout.feed.y}, black);
            auto auth = desk.auth();
            std::string status = "Starting chat service...";
            if (auth == "signedOut") status = "We’ll copy the sign-in link. Use your preferred browser.";
            if (auth == "loginStarting") status = "Preparing sign-in link...";
            if (auth == "checking") status = "Checking your account...";
            if (auth == "cancelling") status = "Canceling sign-in...";
            if (auth == "waiting") status = desk.can_copy_login() ? "Copy the link and sign in using your browser." : "Link unavailable. Cancel sign-in and try again.";
            if (auth == "waiting" && !loginNote.empty()) status = loginNote;
            if (auth == "offline") status = "Disconnected. Close and reopen Cooldex.";
            pen.label(width / 2, height / 2 - 62, "ChatGPT", type.title.get(), white, true);
            pen.label(width / 2, height / 2 - 21, status, label, loginError ? amber : soft, true);
            pen.label(width / 2, height - 42, shortText(desk.message(), (width - 60) / 8), small, amber, true);
        }
    } else {
        if (pen.clip(layout.feed)) {
            pen.fill(layout.feed, black);
            for (size_t i = 0; i < thread.posts.size(); ++i) {
                const auto& post = thread.posts[i];
                if (topOf(post) >= pen.canvas.bottom) break;
                if (bottomOf(post) <= pen.canvas.top) continue;
                painted += paintEntry(pen, layout, post, c.entries[i], topOf(post));
            }
            if (thread.posts.empty()) {
                int middle = layout.feed.y + layout.feed.h / 2;
                pen.icon(layout.inset + 2, middle - 8, star, bright);
                pen.label(layout.messageX(), middle, c.project.empty() ? "Just Chatting" : "Project open", type.title.get(), white);
            }
            if (maxScroll()) pen.fill(thumb(), 0xff43785a);
        }
        if (pen.clip(layout.dock)) {
            pen.fill(layout.dock, black);
            const auto track = rideBox();
            if (SDL_HasRectIntersection(&track, &dirty)) coaster.draw(pen.canvas, track.x, track.y, layout.trackScale());
            const int barY = field.y - 20;
            const bool attention = !c.prompts.empty() || c.offline || c.hold;
            std::string status = phase(seen.activity);
            if (selectedWork.automatic) status = "AUTO-RESUMED";
            if (c.stopping) status = "STOPPING";
            if (c.hold) status += "  ·  SEND ON HOLD";
            if (c.offline) {
                if (desk.auth() == "offline") status = "OFFLINE";
                else if (c.main_turn()) status = "SEND BLOCKED  ·  " + status;
                else status = "SEND BLOCKED";
            }
            if (!c.queued.empty())
                status += "  ·  " + std::to_string(c.queued.size()) + " queued: " + shortText(c.queued.begin()->second, width / 8);
            const int barEnd = layout.activityEdge(c.main_turn() && !c.stopping, !c.prompts.empty(), thread.bookmark.has_value());
            pen.fill({field.x + 3, barY - 3, 7, 7}, attention ? amber : bright);
            pen.label(field.x + 20, barY, shortText(status, (barEnd - field.x - 24) / 8), small, attention ? amber : soft);
            const bool composing = panel.kind == Pane::None && writing && focus.action == Action::None;
            pen.fill(field, composing ? 0xff183127 : rail);
            pen.icon(field.x + 9, layout.input.y + type.step / 2 - 8, chevron, bright);
            std::string hint = "Enter  Send     Shift+Enter  New line";
            if (c.stopping) hint = "Waiting for the turn to stop…";
            else if (desk.can_steer()) hint = "Enter  Steer     Tab  Queue     Esc  Stop";
            else if (desk.can_queue() && c.starting) hint = "Starting…     Tab  Queue";
            else if (desk.can_queue()) hint = "Automatic turn     Tab  Queue     Esc  Stop";
            else if (selectedWork.automatic) hint = "Automatic turn     Esc  Stop";
            else if (c.hold) hint = "Release to send again. Nothing is resent automatically.";
            else if (!desk.can_send()) hint = "Draft kept in this window.";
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
        const bool active = hot == control || focus == control;
        const bool downNow = hot == control && pressed == control;
        const int cy = rect.y + rect.h / 2 + downNow;
        auto button = [&](std::string_view caption, Bevel bevel, Color ink, const Glyph* icon = nullptr) {
            if (active) bevel.face = ink == black ? 0xffb3ffc5 : 0xff214632;
            if (downNow) std::swap(bevel.light, bevel.shadow);
            pen.panel(rect, bevel);
            int center = rect.x + rect.w / 2 + downNow;
            if (icon) {
                int left = caption.empty() ? center - 8 : center - 15 - static_cast<int>(caption.size()) * 4;
                pen.icon(left, cy - 8, *icon, ink);
            }
            if (!caption.empty()) pen.label(center + (icon ? 11 : 0), cy, caption, label, ink, true);
        };
        switch (control.action) {
        case Action::Minus: case Action::Plus:
            if (active) pen.fill(rect, highlight);
            pen.icon(rect.x + 8, cy - 8, control.action == Action::Minus ? minus : plus, active ? bright : body);
            break;
        case Action::Scale:
            pen.label(rect.x + rect.w / 2, cy, std::to_string(zoom) + "%", label, active ? bright : white, true);
            break;
        case Action::New: case Action::Project: case Action::Sessions: case Action::Help: {
            std::string_view text = "F1";
            if (control.action == Action::New) text = "+ Chat";
            if (control.action == Action::Project) text = "Project";
            if (control.action == Action::Sessions) text = "F2 Sessions";
            if (active) pen.fill(rect, highlight);
            int center = rect.x + rect.w / 2;
            if (control.action == Action::Project) {
                pen.icon(rect.x + 7, cy - 8, folder, active ? bright : soft);
                center += 11;
            }
            pen.label(center, cy, text, label, active ? bright : soft, true);
            break;
        }
        case Action::Fold:
            if (active) pen.fill(rect, highlight);
            pen.foldIcon(rect.x + 12, rect.y + 10, thread.posts[control.index].expanded, active ? white : bright);
            break;
        case Action::More: {
            const auto& post = thread.posts[control.index];
            const auto text = "… +" + std::to_string(post.foldRows) + " lines";
            if (active) pen.fill(rect, highlight);
            const int center = topOf(post) + post.textTop + post.foldAt * type.step + type.step / 2;
            pen.label(rect.x, center, text, small, active ? bright : muted);
            break;
        }
        case Action::Submit: button("Send", glow, black, &send); break;
        case Action::Stop:
            button(c.project_tools.subagents ? "Stop turn" : "Stop", {0xff2d2819, 0xff77653d, 0xff514127}, amber,
                   c.project_tools.subagents ? nullptr : &stop);
            break;
        case Action::Steer: button("Steer", glow, black); break;
        case Action::Queue: button("Queue", raised, bright); break;
        case Action::Latest: button("Latest", raised, bright, &down); break;
        case Action::Pending: button("F8  Review", {0xff2d2819, 0xff77653d, 0xff514127}, amber); break;
        case Action::Saved: button("F7  Drafts", raised, bright); break;
        case Action::Release: button("Release", raised, amber); break;
        case Action::Login: button("Sign in with ChatGPT", glow, black); break;
        case Action::Link: button("Copy link", glow, black); break;
        case Action::Cancel: button("Cancel sign-in", raised, white); break;
        case Action::Find: case Action::Copy:
            if (control.action == Action::Copy && control.index + 1 != static_cast<int>(thread.posts.size()) &&
                focus != control && !overMessage(control.index, pointerY)) break;
            if (active) pen.fill(rect, highlight);
            pen.icon(rect.x + (rect.w - 16) / 2, cy - 8, control.action == Action::Find ? search : copyMark, active ? bright : soft);
            break;
        case Action::None: case Action::Option: case Action::Back: case Action::Settings: break;
        }
        if (focus == control) {
            pen.fill({rect.x, rect.y, rect.w, 2}, white);
            pen.fill({rect.x, rect.y + rect.h - 2, rect.w, 2}, white);
        }
    }
    if (panel.kind != Pane::None) paintPanel(target, dirty);
    check(SDL_SetSurfaceClipRect(target, nullptr));
    return painted;
}

} // namespace phosphor
