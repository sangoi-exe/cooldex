#include "controls.h"

#include <stdexcept>

namespace phosphor {
namespace {

void append(std::vector<Button>& result, const Button* buttons, int count) {
    if (count < 0) throw std::logic_error("Control span exceeded");
    result.insert(result.end(), buttons, buttons + count);
}

} // namespace

std::vector<Button> Studio::controls() const {
    if (panel.kind == Pane::None) return windowControls();
    auto menu = menuFacts(panel);
    std::vector<Button> buttons(static_cast<size_t>(menu.rows) + 2);
    int count = phosphor_menu_buttons(&menu, buttons.data(), static_cast<int>(buttons.size()), panelSerial, desk.resuming());
    if (count < 0) throw std::logic_error("Menu span exceeded");
    buttons.resize(count);
    return buttons;
}

std::vector<Button> Studio::windowControls() const {
    std::vector<Button> result;
    const auto& area = layout.composer;
    const auto& c = session();
    const auto keys = desk.targets();
    const WindowFacts facts{
        .width = layout.width, .height = layout.height, .edge = layout.toolEdge(),
        .right = area.x + area.w, .top = area.y, .tall = area.h,
        .open = workspaceOpen, .signedOut = desk.auth() == cooldex::Auth::SignedOut,
        .waiting = desk.auth() == cooldex::Auth::Waiting, .link = desk.can_copy_login(),
        .bookmark = chat().bookmark.has_value(), .saved = !chat().saved.empty(),
        .send = keys.send, .release = keys.release, .steer = keys.steer, .queue = keys.queue,
        .stop = keys.stop, .pending = c.prompts.empty() ? 0 : c.prompts.front().key, .hasPending = !c.prompts.empty()
    };
    Button buttons[WINDOW_LIMIT];
    append(result, buttons, phosphor_window_buttons(&facts, buttons, WINDOW_LIMIT));
    if (!workspaceOpen) return result;
    const auto& posts = chat().posts;
    const int bottom = layout.feed.y + layout.feed.h;
    for (int i = 0; i < static_cast<int>(posts.size()); ++i) {
        const auto& post = posts[i];
        const int y = topOf(post);
        if (y >= bottom) break;
        const PostFacts item{desk.current(), i, y, bottomOf(post), layout.feed.y, bottom, layout.inset,
                             layout.messageX(), layout.textWidth(), type.step, post.textTop, post.foldAt,
                             post.foldRows, post.hidden(), copyBox(post)};
        append(result, buttons, phosphor_post_buttons(&item, buttons, POST_LIMIT));
    }
    return result;
}

void Studio::activate(Control control) {
    auto& view = chat();
    const auto& c = session();
    clearFocus();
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
        if (!desk.targets().navigate || desk.auth() != cooldex::Auth::Ready) return flash("Finish the turn before opening another project.");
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
    case Action::Back: return back();
    case Action::None: return;
    }
    hot = {};
    refresh();
}

} // namespace phosphor
