#include "studio.h"

namespace phosphor {

std::vector<std::pair<Control, Rect>> Studio::controls() const {
    if (panel.kind == Pane::None) return windowControls();
    std::vector<std::pair<Control, Rect>> result;
    const auto& box = panel.box;
    if (panel.library() && desk.resuming()) return result;
    result.push_back({{Action::Back, 0, panelSerial}, {box.x + box.w - 114, box.y + 12, 94, 32}});
    if (panel.library() && !panel.settings)
        result.push_back({{Action::Settings, 0, panelSerial}, {box.x + box.w - 246, box.y + 12, 124, 32}});
    for (int i = panel.first; i < panel.first + panel.rows; ++i)
        result.push_back({{Action::Option, i, panelSerial}, panel.optionBox(i)});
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
    const int buttonY = area.y + (area.h - 32) / 2;
    if (desk.can_send())
        result.push_back({{Action::Submit, 0, desk.current()}, {right - 98, buttonY, 90, 32}});
    else if (c.hold && !c.main_turn() && !c.offline)
        result.push_back({{Action::Release, 0, c.hold}, {right - 108, buttonY, 100, 32}});
    if (desk.can_steer())
        result.push_back({{Action::Steer, 0, c.running}, {right - 176, buttonY, 80, 32}});
    if (desk.can_queue())
        result.push_back({{Action::Queue, 0, c.starting ? c.starting : c.main_turn()}, {right - 88, buttonY, 80, 32}});

    int edge = right;
    const int bar = area.y - 35;
    if (c.main_turn() && !c.stopping) {
        edge -= 94;
        result.push_back({{Action::Stop, 0, c.main_turn()}, {edge, bar, 94, 30}});
    }
    if (!c.prompts.empty()) {
        edge -= 120;
        result.push_back({{Action::Pending, 0, c.prompts.front().key}, {edge, bar, 116, 30}});
    }
    if (chat().bookmark)
        result.push_back({{Action::Latest}, {edge - 100, bar, 96, 30}});
    if (!chat().saved.empty())
        result.push_back({{Action::Saved}, {right - 120, area.y + area.h + 2, 120, 26}});

    int x = layout.toolEdge();
    auto tool = [&](Action action, int width) {
        x -= width;
        result.push_back({{action}, {x, 7, width - 4, 30}});
    };
    tool(Action::Help, 44);
    tool(Action::Project, 102);
    tool(Action::Sessions, 116);
    if (layout.width >= 860) {
        tool(Action::Find, 36);
        tool(Action::Plus, 32);
        tool(Action::Scale, 60);
        tool(Action::Minus, 32);
    }
    if (layout.width >= 1040) tool(Action::New, 90);
    const auto& posts = chat().posts;
    for (int i = 0; i < static_cast<int>(posts.size()); ++i) {
        const auto& post = posts[i];
        int y = topOf(post);
        const int bottom = layout.feed.y + layout.feed.h;
        if (y >= bottom) break;
        if (auto box = copyBox(post); box.w)
            result.push_back({{Action::Copy, i, desk.current()}, box});
        if (!post.foldRows) continue;
        const int top = std::max(y, layout.feed.y);
        if (top + 20 <= std::min(bottomOf(post), bottom))
            result.push_back({{Action::Fold, i, desk.current()}, {layout.inset, top, 24, 20}});
        if (post.hidden()) {
            const Rect more{layout.messageX(), y + post.textTop + post.foldAt * type.step, layout.textWidth(), type.step};
            Rect clipped;
            if (SDL_GetRectIntersection(&layout.feed, &more, &clipped))
                result.push_back({{Action::More, i, desk.current()}, clipped});
        }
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
    case Action::Sessions: return show(Pane::Picker);
    case Action::Fold: case Action::More:
        if (control.key == desk.current()) toggleOutput(control.index);
        return;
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
    case Action::Submit: case Action::Steer: case Action::Queue: {
        const char* action = "send";
        if (control.action == Action::Steer) action = "steer";
        if (control.action == Action::Queue) action = "queue";
        if (act(action, view.draft.bytes, control.key)) {
            view.reset(type, layout.input.w - type.cell);
            writing = true;
            scroll(maxScroll());
            arrange();
        }
        break;
    }
    case Action::Stop: act("stop", {}, control.key); break;
    case Action::Release: act("release", {}, control.key); break;
    case Action::Option:
        if (control.key == panelSerial) choose(control.index);
        return;
    case Action::Settings: return settings();
    case Action::Back:
        if (panel.settings) return settings();
        return dismiss();
    case Action::None: return;
    }
    hot = {};
    refresh();
}

} // namespace phosphor
