#include "studio.h"
#include "raster.h"

#include <array>
#include <utility>

namespace phosphor {
namespace {

constexpr Color black = 0xff07110e, rail = 0xff0b1914, top = 0xff0d1e17, surface = 0xff10251d;
constexpr Color edge = 0xff244335, bright = 0xff91ffb0, white = 0xffd4fbe1, body = 0xffb6e8c8;
constexpr Color soft = 0xff85b699, muted = 0xff719780, amber = 0xffffd386;
constexpr Bevel raised{0xff153524, 0xff3e7152, 0xff244832};
constexpr Bevel glow{0xff88fca9, 0xffc6ffd5, 0xff41b977};

using Glyph = std::array<std::uint8_t, 8>;
constexpr Glyph terminal{0, 0x40, 0x20, 0x10, 0x20, 0x4e};
constexpr Glyph star{0x18, 0x5a, 0x3c, 0xff, 0xff, 0x3c, 0x5a, 0x18};
constexpr Glyph chevron{0, 0x40, 0x20, 0x10, 0x08, 0x10, 0x20, 0x40};
constexpr Glyph bubble{0, 0xff, 0x81, 0x81, 0x81, 0xff, 0x50, 0x60};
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

void wordmark(const Brush& pen) {
    constexpr Glyph c{0x78, 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0x78};
    constexpr Glyph o{0x70, 0xd8, 0xd8, 0xd8, 0xd8, 0xd8, 0x70};
    constexpr Glyph l{0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0xf8};
    constexpr Glyph d{0xf0, 0xd8, 0xd8, 0xd8, 0xd8, 0xd8, 0xf0};
    constexpr Glyph e{0xf8, 0xc0, 0xc0, 0xf0, 0xc0, 0xc0, 0xf8};
    constexpr Glyph x{0xd8, 0xd8, 0x70, 0x20, 0x70, 0xd8, 0xd8};
    pen.panel({22, 15, 34, 34}, glow);
    pen.icon(23, 18, terminal, black, 4);
    int at = 69;
    for (const auto& glyph : {c, o, o, l, d, e, x}) {
        pen.icon(at, 22, glyph, white, 3);
        at += 18;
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
} // namespace

void Studio::paintPanel(SDL_Surface* surface, Rect dirty) {
    Brush pen{surface, type, dirty, {}};
    auto* small = type.small.get();
    auto* label = type.label.get();
    const auto box = panel.box;
    if (!pen.clip(box)) return;
    pen.panel(box, {rail, 0xff52966a, edge});
    pen.fill({box.x + 1, box.y + 1, box.w - 2, 51}, top);
    pen.label(box.x + 24, box.y + 27, panel.title, type.title.get(), white);
    if (pen.clip(panel.content)) {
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
                panel.draft.paint(surface, type, field.x, field.y - panel.draftRow * type.step, white,
                                  panel.editing, panel.focus < 0 ? panel.editing.cursor : -1);
                if (!composition.empty()) pen.label(caretArea().x, field.y + field.h / 2, composition, type.body.get(), amber);
            }
        }
    }
    if (pen.clip(box)) {
        std::string footer = "Esc  Back   ↑↓  Choose   PgUp/Dn  Scroll";
        if (panel.actions.size() > static_cast<size_t>(panel.rows))
            footer += "   " + std::to_string(panel.first + 1) + "–" + std::to_string(panel.first + panel.rows) +
                      " of " + std::to_string(panel.actions.size());
        if (!toast.empty()) footer = toast;
        pen.label(box.x + 24, box.y + box.h - 22, shortText(footer, (box.w - 48) / 8), small, toast.empty() ? soft : amber);
    }
    for (auto [control, rect] : controls()) {
        if (!pen.clip(rect)) continue;
        const bool back = control.action == Action::Back;
        bool active = control == hot || (!back && panel.focus == control.index);
        std::string name = back ? "Esc  Back" : panel.actions[control.index].label;
        if (auto* allowed = panel.projectOption(control.index))
            name = (*allowed ? "[x] " : "[ ] ") + name;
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
    const bool wide = layout.rail > 64;
    auto* small = type.small.get();
    auto* label = type.label.get();
    int painted = 0;

    if (pen.clip({0, 0, width, 64})) {
        pen.fill({0, 0, width, 64}, top);
        pen.fill({0, 63, width, 1}, edge);
        wordmark(pen);
        if (workspaceOpen) {
            const bool attention = !c.prompts.empty() || c.offline;
            const char* status = phase(seen.activity);
            if (c.hold) status = "SEND ON HOLD";
            if (c.offline) status = desk.auth() == "offline" ? "OFFLINE" : "SEND BLOCKED";
            if (selectedWork.automatic) status = "AUTO-RESUMED";
            if (c.stopping) status = "STOPPING";
            int left = width - 314;
            pen.fill({left, 28, 8, 8}, attention ? amber : bright);
            pen.label(left + 19, 32, status, small, attention ? amber : soft);
            pen.fill({width - 169, 21, 1, 22}, edge);
        } else pen.label(width - 153, 32, "PRIVATE PROFILE", small, soft);
    }
    if (!workspaceOpen) {
        if (pen.clip({0, 64, width, height - 64})) {
            pen.fill({0, 64, width, height - 64}, black);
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
        if (pen.clip({0, 64, layout.rail, height - 64})) {
            pen.fill({0, 64, layout.rail, height - 64}, rail);
            pen.fill({layout.rail - 1, 64, 1, height - 64}, edge);
            if (wide) {
                pen.label(24, 180, "CHATS", small, soft);
                pen.label(213, 180, std::to_string(chats.size()) + "/8", small, muted);
                if (rideBox().w) coaster.draw(pen.canvas, height - 51);
                pen.fill({0, height - 50, layout.rail - 1, 1}, edge);
            }
        }
        if (pen.clip({layout.rail, 64, width - layout.rail, 76})) {
            pen.fill({layout.rail, 64, width - layout.rail, 76}, black);
            int reserved = (thread.bookmark ? 138 : 0) + (c.prompts.empty() ? 60 : 164);
            pen.label(field.x, 92, shortText(c.title, (field.w - reserved) / 12), type.title.get(), white);
            std::string subtitle = "Just Chatting  ·  No project access";
            if (!c.project.empty()) {
                subtitle = c.project_tools.subagents ? "Agent · Subagents on" : "Agent · Subagents off";
                if (selectedWork.lost) subtitle += " · Tracking lost";
                else if (c.project_tools.subagents) subtitle += " · " + std::to_string(selectedWork.agents) + " running";
                subtitle += c.project_tools.web ? " · Web on · " : " · Web off · ";
                subtitle += pathTail(c.project, field.w / 8 - static_cast<int>(SDL_utf8strlen(subtitle.c_str())));
            }
            pen.label(field.x, 122, subtitle, small, c.lost_work ? amber : soft);
            pen.fill({field.x, 139, field.w, 1}, edge);
        }
        if (pen.clip(layout.feed)) {
            pen.fill(layout.feed, black);
            for (size_t i = 0; i < thread.posts.size() && pen.canvas.left < field.x + field.w; ++i) {
                const auto& post = thread.posts[i];
                const auto& entry = c.entries[i];
                int y = topOf(post);
                if (y >= pen.canvas.bottom) break;
                if (bottomOf(post) <= pen.canvas.top) continue;
                int h = bottomOf(post) - y;
                const bool user = entry.role == "user";
                const bool tool = entry.role == "file" || entry.role == "command" || entry.role == "subagent" || entry.role == "web";
                if (user || tool) {
                    pen.fill({field.x, y, field.w, h}, user ? 0xff0f221a : rail);
                    pen.fill({field.x, y, 3, h}, user ? 0xff448d61 : edge);
                }
                int x = layout.messageX();
                pen.icon(x, y + 15, user || tool ? chevron : star, user ? soft : bright);
                pen.label(x + 26, y + 23, speaker(entry.role), small, user ? soft : bright);
                pen.label(x + 120, y + 23, entry.status, small, soft);
                painted += post.body.paint(target, type, x, y + Post::textTop, tool ? soft : body, post.selection);
            }
            if (thread.posts.empty()) {
                int middle = layout.feed.y + layout.feed.h / 2;
                pen.label(field.x, middle - 28, c.project.empty() ? "Just Chatting" : "Project open", type.title.get(), white);
                pen.label(field.x, middle + 10, c.project.empty() ? "What would you like to ask ChatGPT?" :
                          "Run commands and edit files. Shell network off by default.", small, soft);
                pen.label(field.x, middle + 42, "F1  Shortcuts    F2  Chats    Ctrl+F  Find", small, muted);
            }
            if (maxScroll()) pen.fill(thumb(), 0xff43785a);
        }
        if (pen.clip({layout.rail, field.y - 12, width - layout.rail, height - field.y + 12})) {
            pen.fill({layout.rail, field.y - 12, width - layout.rail, height - field.y + 12}, black);
            const bool composing = panel.kind == Pane::None && writing && focus.action == Action::None;
            Color border = composing ? 0xff59af79 : edge;
            pen.panel(field, {rail, border, border});
            pen.icon(field.x + 13, layout.input.y + type.step / 2 - 8, chevron, bright);
            std::string hint = "Enter  Send     Shift+Enter  New line";
            if (c.starting) hint = "Starting...  Draft kept.";
            if (c.running) hint = c.project.empty() ? "Esc  Stop    Draft kept" : "Ctrl+Enter  Intervene     Esc  Stop";
            if (c.running && c.project_tools.subagents) hint += " turn";
            if (selectedWork.automatic) hint = "Resumed automatically. Esc  Stop turn";
            if (!desk.message().empty()) hint = desk.message();
            if (!toast.empty()) hint = toast;
            const int room = field.w - (thread.saved.empty() ? 0 : 160);
            pen.label(field.x, height - 23, shortText(hint, room / 8), small, !desk.message().empty() ? amber : soft);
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

    for (const auto& [control, rect] : windowControls()) {
        if (!pen.clip(rect)) continue;
        const bool active = hot == control || focus == control;
        const bool downNow = hot == control && pressed == control;
        const bool selected = control.action == Action::Switch && control.index + 1 == static_cast<int>(desk.current());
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
            if (active) pen.fill(rect, surface);
            pen.icon(rect.x + 8, cy - 8, control.action == Action::Minus ? minus : plus, active ? bright : body);
            break;
        case Action::Scale:
            pen.label(rect.x + rect.w / 2, cy, std::to_string(zoom) + "%", label, active ? bright : white, true);
            break;
        case Action::New: button(wide ? "Just Chatting" : "", raised, bright, &plus); break;
        case Action::Project: button(wide ? "Open project" : "", {rail, edge, edge}, body, &folder); break;
        case Action::Help:
            pen.label(rect.x + 8, cy, wide ? "F1  Help" : "F1", small, active ? bright : soft);
            if (wide) pen.label(163, cy, "PHOSPHOR", small, muted);
            break;
        case Action::Switch: {
            if (selected || active) pen.fill(rect, selected ? 0xff193f2b : surface);
            if (selected) pen.fill({rect.x, rect.y, 3, rect.h}, bright);
            const auto& slot = desk.threads()[control.index];
            const auto& work = seen.work[control.index];
            if (wide) {
                pen.icon(rect.x + 14, cy - 8, slot.project.empty() ? bubble : folder, selected ? bright : soft);
                std::string badge;
                if (work.lost) badge = "Unknown";
                else {
                    if (work.automatic) badge = "Auto";
                    if (work.agents) badge += "+" + std::to_string(work.agents);
                }
                int available = rect.w - 52 - static_cast<int>(badge.size()) * 8;
                pen.label(rect.x + 42, cy, shortText(slot.title, available / 9), label, selected ? bright : body);
                pen.label(rect.x + 46 + available, cy, badge, small, amber);
            } else {
                pen.label(rect.x + rect.w / 2, cy, std::to_string(control.index + 1), label, selected ? bright : body, true);
                if (work.lost) pen.label(rect.x + 5, cy, "?", small, amber);
                else {
                    if (work.automatic) pen.label(rect.x + 5, cy, "A", small, amber);
                    if (work.agents) pen.fill({rect.x + rect.w - 9, cy - 3, 6, 6}, amber);
                }
            }
            break;
        }
        case Action::Submit: button("Send", glow, black, &send); break;
        case Action::Stop:
            button(c.project_tools.subagents ? "Stop turn" : "Stop", {0xff2d2819, 0xff77653d, 0xff514127}, amber,
                   c.project_tools.subagents ? nullptr : &stop);
            break;
        case Action::Intervene: button("Intervene", raised, bright); break;
        case Action::Latest: button("Jump to end", raised, bright, &down); break;
        case Action::Pending: button("F8  Review", {0xff2d2819, 0xff77653d, 0xff514127}, amber); break;
        case Action::Saved: button("F7  Drafts", raised, bright); break;
        case Action::Release: button("Release", raised, amber); break;
        case Action::Login: button("Sign in with ChatGPT", glow, black); break;
        case Action::Link: button("Copy link", glow, black); break;
        case Action::Cancel: button("Cancel sign-in", raised, white); break;
        case Action::Find: case Action::Copy:
            if (active) pen.fill(rect, surface);
            pen.icon(rect.x + (rect.w - 16) / 2, cy - 8, control.action == Action::Find ? search : copyMark, active ? bright : soft);
            break;
        case Action::None: case Action::Option: case Action::Back: break;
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
