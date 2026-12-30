#include "studio.h"

namespace phosphor {

std::vector<std::pair<Control, Rect>> Studio::controls() const {
    if (panel.kind == Pane::None) return windowControls();
    std::vector<std::pair<Control, Rect>> result;
    const auto& box = panel.box;
    result.push_back({{Action::Back, 0, panelSerial}, {box.x + box.w - 114, box.y + 12, 94, 32}});
    int top = box.y + box.h - 42 - 38 * panel.rows;
    for (int i = 0; i < panel.rows; ++i)
        result.push_back({{Action::Option, panel.first + i, panelSerial}, {box.x + 24, top + 38 * i, box.w - 48, 34}});
    return result;
}

std::vector<std::pair<Control, Rect>> Studio::windowControls() const {
    std::vector<std::pair<Control, Rect>> result;
    const auto& area = layout.composer;
    int right = area.x + area.w;
    const int mid = layout.width / 2;
    if (!workspaceOpen) {
        int y = layout.height / 2 + 19;
        if (desk.auth() == "signedOut") result.push_back({{Action::Login}, {mid - 124, y, 248, 46}});
        if (desk.auth() == "waiting") {
            if (desk.can_copy_login()) result.push_back({{Action::Link}, {mid - 103, y, 206, 42}});
            result.push_back({{Action::Cancel}, {mid - 103, y + 52, 206, 38}});
        }
        return result;
    }
    const auto& c = session();
    const bool busy = c.starting || c.main_turn();
    if (!busy && !c.offline && desk.auth() == "ready") {
        if (!c.hold) result.push_back({{Action::Submit}, {right - 124, area.y + area.h - 54, 108, 38}});
        else result.push_back({{Action::Release, 0, c.hold}, {right - 130, area.y + area.h - 54, 118, 38}});
    } else if (c.main_turn() && !c.stopping) {
        const int stopWidth = c.project_tools.subagents ? 118 : 108;
        result.push_back({{Action::Stop, 0, c.main_turn()}, {right - 16 - stopWidth, area.y + area.h - 42, stopWidth, 32}});
        if (c.running && !c.project.empty())
            result.push_back({{Action::Intervene, 0, c.running}, {right - 124, area.y + 8, 108, 32}});
    }
    if (!c.prompts.empty())
        result.push_back({{Action::Pending, 0, c.prompts.front().key}, {right - 154, 77, 154, 33}});
    {
        if (chats.size() < QUEUE_THREADS && desk.auth() == "ready") {
            result.push_back({{Action::New}, {14, 78, layout.rail - 28, 38}});
            result.push_back({{Action::Project}, {14, 124, layout.rail - 28, 38}});
        }
        int room = (rideBox().w ? rideBox().y : layout.height - 50) - 202;
        const int spacing = std::min(43, room / static_cast<int>(chats.size()));
        for (int i = 0; i < static_cast<int>(chats.size()); ++i)
            result.push_back({{Action::Switch, i}, {12, 198 + spacing * i, layout.rail - 24, spacing - 4}});
    }
    result.push_back({{Action::Minus}, {layout.width - 147, 16, 32, 32}});
    result.push_back({{Action::Scale}, {layout.width - 114, 16, 61, 32}});
    result.push_back({{Action::Plus}, {layout.width - 52, 16, 32, 32}});
    result.push_back({{Action::Help}, {14, layout.height - 42, layout.rail - 28, 32}});
    if (chat().bookmark)
        result.push_back({{Action::Latest}, {right - (c.prompts.empty() ? 182 : 296), 77, 124, 33}});
    if (c.prompts.empty()) result.push_back({{Action::Find}, {right - 42, 77, 42, 33}});
    if (!chat().saved.empty()) result.push_back({{Action::Saved}, {right - 150, layout.height - 38, 150, 30}});
    const auto& posts = chat().posts;
    for (int i = 0; i < static_cast<int>(posts.size()); ++i) {
        int y = topOf(posts[i]) + 8;
        if (y > layout.feed.y + layout.feed.h) break;
        if (y >= layout.feed.y && y + 30 <= layout.feed.y + layout.feed.h && posts[i].body.size())
            result.push_back({{Action::Copy, i, desk.current()}, {right - 45, y, 30, 30}});
    }
    return result;
}

void Studio::activate(Control control) {
    auto& view = chat();
    const auto& c = session();
    focus = {};
    switch (control.action) {
    case Action::Minus: return changeZoom(zoom - 10);
    case Action::Plus: return changeZoom(zoom + 10);
    case Action::Scale: return changeZoom(100);
    case Action::Latest: return scroll(maxScroll());
    case Action::Copy:
        if (control.key == desk.current()) copy(view.posts.at(control.index).body.bytes);
        return;
    case Action::New: act("new"); break;
    case Action::Switch: act("focus", {}, 0, control.index + 1); break;
    case Action::Help: return show(Pane::Help);
    case Action::Saved: return show(Pane::Drafts);
    case Action::Project:
        if (c.running || c.starting || desk.auth() != "ready") return flash("Finish the turn before opening another project.");
        return show(Pane::Project);
    case Action::Find: return show(Pane::Find);
    case Action::Pending:
        if (c.prompts.size() == 1) return show(Pane::Reply, c.prompts.front().key);
        return show(Pane::Inbox);
    case Action::Login: act("login"); break;
    case Action::Link: act("copyLink"); break;
    case Action::Cancel: act("cancel"); break;
    case Action::Submit: case Action::Intervene:
        if (act(control.action == Action::Submit ? "send" : "steer", view.draft.bytes, control.key)) {
            view.reset(type, layout.input.w - type.cell);
            writing = true;
            scroll(maxScroll());
            arrange();
        }
        break;
    case Action::Stop: act("stop", {}, control.key); break;
    case Action::Release: act("release", {}, control.key); break;
    case Action::Option:
        if (control.key == panelSerial) choose(control.index);
        return;
    case Action::Back: return dismiss();
    case Action::None: return;
    }
    hot = {};
    refresh();
}

} // namespace phosphor
