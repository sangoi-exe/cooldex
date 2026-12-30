#include "studio.h"

#include <stdexcept>
#include <utility>

namespace phosphor {
namespace {
Ride ride(cooldex::Activity state) {
    using enum cooldex::Activity;
    switch (state) {
    case Idle: return Ride::Idle;
    case Waiting: return Ride::Lift;
    case Streaming: return Ride::Streaming;
    case Tool: return Ride::Tool;
    case Decision: return Ride::Decision;
    case Compact: return Ride::Compact;
    case Complete: return Ride::Returning;
    case Stopped: return Ride::Brake;
    }
    throw std::logic_error("Unknown turn activity");
}
} // namespace

HistoryPoint View::end() const {
    if (posts.empty()) return {};
    return {posts.size() - 1, posts.back().body.size()};
}

void View::select(HistoryPoint anchor, HistoryPoint cursor) {
    if (readingAnchor != readingCursor) {
        auto [first, last] = std::minmax(readingAnchor.post, readingCursor.post);
        for (size_t i = first; i <= last; ++i) posts[i].selection = {};
    }
    readingAnchor = anchor;
    readingCursor = cursor;
    if (anchor == cursor) return;

    // Freeze the actual byte ranges at selection time. In particular, a drag
    // starting on a trailing blank row must not pick up later command output.
    auto [start, end] = std::minmax(anchor, cursor);
    for (size_t i = start.post; i <= end.post; ++i) {
        auto& post = posts[i];
        const int size = post.body.size();
        int from = i == start.post ? std::min(start.byte, size) : 0;
        int to = i == end.post ? std::min(end.byte, size) : size;
        post.selection = {from, to};
    }
}

std::string View::selected() const {
    std::string result;
    for (const auto& post : posts) {
        const auto& selection = post.selection;
        if (selection.empty()) continue;
        if (!result.empty()) result += "\n\n";
        result.append(post.body.bytes, selection.start(), selection.end() - selection.start());
    }
    return result;
}

Studio::Studio(cooldex::Desk& desk) : desk(desk) {}

Rect Studio::rideBox() const {
    if (layout.rail < 252 || layout.height < 440 + 43 * static_cast<int>(chats.size())) return {};
    return {0, layout.height - 187, 252, 137};
}

std::vector<Rect> Studio::take_damage() {
    const Rect window{0, 0, layout.width, layout.height};
    std::vector<Rect> result;
    Rect clipped;
    if (SDL_GetRectIntersection(&window, &damage, &clipped)) result.push_back(clipped);
    damage = {};
    if (trainDirty && (result.empty() || clipped.w != window.w || clipped.h != window.h)) {
        auto track = rideBox();
        if (track.w) result.push_back(track);
    }
    trainDirty = false;
    return result;
}

void Studio::invalidate(Rect rect) {
    if (rect.w <= 0 || rect.h <= 0) return;
    if (damage.w == 0) damage = rect;
    else SDL_GetRectUnion(&damage, &rect, &damage);
}

void Studio::refresh() {
    damage = {0, 0, layout.width, layout.height};
}

int Studio::topOf(const Post& post) const {
    return layout.feed.y + post.top - chat().scroll;
}

int Studio::bottomOf(const Post& post) const {
    return topOf(post) + 60 + post.body.count() * type.step;
}

int Studio::maxScroll() const {
    const auto& posts = chat().posts;
    if (posts.empty()) return 0;
    const auto& last = posts.back();
    return std::max(0, last.top + 72 + last.body.count() * type.step - layout.feed.h);
}

Rect Studio::thumb() const {
    int range = maxScroll();
    const auto& feed = layout.feed;
    if (!range) return {};
    int height = std::max(28, feed.h * feed.h / (range + feed.h));
    int offset = static_cast<int>(static_cast<long long>(chat().scroll) * (feed.h - height) / range);
    return {layout.width - 13, feed.y + offset, 6, height};
}

void Studio::scroll(int to) {
    auto& thread = chat();
    const int maximum = maxScroll();
    thread.scroll = std::clamp(to, 0, maximum);
    const bool wasReading = thread.bookmark.has_value();
    if (thread.scroll == maximum) {
        thread.bookmark.reset();
    } else {
        // Only a deliberate scroll picks a new anchor. Repeated zoom steps
        // must not round the position to a different line on every reflow.
        size_t i = 0;
        while (i + 1 < thread.posts.size() && thread.posts[i + 1].top <= thread.scroll) ++i;
        const auto& post = thread.posts[i];
        const int offset = thread.scroll - post.top - Post::textTop;
        int row = std::clamp(offset / type.step, 0, post.body.count() - 1);
        thread.bookmark = View::Bookmark{i, post.body.rows[row].start(), offset - row * type.step};
    }
    if (wasReading != thread.bookmark.has_value()) invalidate({layout.rail, 64, layout.feed.w, 76});
    invalidate(layout.feed);
}

void Studio::positionPosts(size_t first) {
    auto& posts = chat().posts;
    int y = 14;
    if (first) {
        const auto& prev = posts[first - 1];
        y = prev.top + 72 + prev.body.count() * type.step;
    }
    for (size_t i = first; i < posts.size(); ++i) {
        auto& post = posts[i];
        post.top = y;
        y += 72 + post.body.count() * type.step;
    }
}

void Studio::resize(int width, int height) {
    layout.width = width;
    layout.height = height;
    layout.rail = width >= 940 ? 252 : 64;
    layout.inset = width >= 900 ? 32 : 18;
    layout.composer.x = layout.rail + layout.inset;
    layout.composer.w = width - layout.rail - 2 * layout.inset;
    layout.input.x = layout.composer.x + 38;
    layout.input.w = layout.composer.w - 178;
    auto& thread = chat();
    if (thread.wrappedWidth != layout.textWidth() || thread.wrappedZoom != zoom) {
        for (auto& post : thread.posts) post.body.wrap(type, layout.textWidth());
        thread.draft.wrap(type, layout.input.w - type.cell);
        thread.wrappedWidth = layout.textWidth();
        thread.wrappedZoom = zoom;
        positionPosts();
    }
    arrange();
    if (panel.kind != Pane::None) layoutPanel();
}

// Draft height can move the viewport. It never changes transcript line breaks.
void Studio::arrange() {
    auto& thread = chat();
    const int limit = std::clamp((layout.height - 320) / type.step, 1, 5);
    const int visible = std::clamp(thread.draft.count(), std::min(2, limit), limit);
    auto& field = layout.composer;
    field.h = std::max(86, visible * type.step + 32);
    field.y = layout.height - 44 - field.h;
    layout.input.h = visible * type.step;
    layout.input.y = field.y + (field.h - layout.input.h) / 2;
    int cursor = thread.draft.rowAt(thread.editing.cursor);
    thread.draftRow = std::clamp(thread.draftRow, cursor - visible + 1, cursor);
    thread.draftRow = std::min(thread.draftRow, std::max(0, thread.draft.count() - visible));
    layout.feed = {layout.rail, 140, layout.width - layout.rail, field.y - 152};
    const int maximum = maxScroll();
    thread.scroll = maximum;
    if (thread.bookmark) {
        const auto& mark = *thread.bookmark;
        const auto& post = thread.posts[mark.post];
        int row = post.body.rowAt(mark.byte);
        thread.scroll = std::clamp(post.top + Post::textTop + row * type.step + mark.offset, 0, maximum);
        if (thread.scroll == maximum) thread.bookmark.reset();
    }
    refresh();
}

void Studio::changeZoom(int percent) {
    percent = std::clamp(percent, 80, 200);
    if (zoom == percent) return;
    zoom = percent;
    type.zoom(zoom);
    resize(layout.width, layout.height);
}

void Studio::flash(std::string message) {
    toast = std::move(message);
    toastUntil = SDL_GetTicks() + 3800;
    refresh();
}

bool Studio::act(const std::string& action, const std::string& value, Word token, Word slot) {
    auto result = desk.act(action, slot ? slot : desk.current(), value, token);
    if (!result.notice.empty()) flash(result.notice);
    if (result.accepted && panel.kind == Pane::Reply) {
        dismiss();
        chat().replies.erase(token);
    }
    sync();
    return result.accepted;
}

void Studio::sync() {
    while (chats.size() < desk.threads().size()) chats.emplace_back();
    const auto& c = session();
    State state{desk.current(), c.starting, c.running, c.stopping, c.hold,
                c.offline, desk.activity(), desk.auth(), desk.message(), {}};
    for (const auto& pending : c.prompts) state.requests.push_back(pending.key);
    for (size_t i = 0; i < desk.threads().size(); ++i) {
        const auto& slot = desk.threads()[i];
        state.work[i] = {slot.running_agents(), slot.automatic_target() ? slot.automatic->token : 0, slot.lost_work};
    }
    const bool exitChanged = state.work != seen.work || state.running != seen.running ||
                             state.starting != seen.starting || state.requests != seen.requests;
    if (state.work != seen.work) {
        if (state.work[state.slot - 1].automatic != seen.work[state.slot - 1].automatic) focus = {};
        seen.work = state.work;
        refresh();
    }
    if (panel.kind == Pane::Exit && exitChanged) show(Pane::Exit);
    if (state.slot != seen.slot) {
        cancelPointer();
        coaster = {};
        writing = true;
        composition.clear();
        findText.clear();
        resize(layout.width, layout.height);
    }
    if (state.auth != seen.auth) {
        if (state.auth == "ready") workspaceOpen = true;
        loginNote.clear();
        loginError = false;
    }
    if (const auto link = desk.take_login_copy(); !link.empty()) {
        loginError = !SDL_SetClipboardText(link.c_str());
        loginNote = loginError ? "Couldn’t copy the link. Try Copy link again." :
                                "Link copied. Paste it into the browser you use for ChatGPT.";
        refresh();
    }
    if (seen != state) {
        seen = std::move(state);
        focus = {};
        if (panel.kind == Pane::Reply && !prompt(panel.key)) dismiss();
        if (panel.kind == Pane::Inbox) {
            if (c.prompts.empty()) dismiss();
            else show(Pane::Inbox);
        }
        if (seen.offline && panel.kind != Pane::Exit && panel.kind != Pane::None) dismiss();
        auto& view = chat();
        for (auto it = view.replies.begin(); it != view.replies.end();) {
            if (prompt(it->first) && !seen.offline) {
                ++it;
            } else {
                if (!it->second.empty()) view.saved.push_back(std::move(it->second));
                it = view.replies.erase(it);
            }
        }
        refresh();
    }

    auto& view = chat();
    const int oldMax = maxScroll();
    size_t reposition = view.posts.size();
    bool geometry = false;
    for (const auto& [index, replaced] : desk.take_changes()) {
        const auto& entry = c.entries.at(index);
        const bool fresh = index == view.posts.size();
        if (fresh) view.posts.emplace_back();
        auto& post = view.posts.at(index);
        auto& flow = post.body;
        const int previous = flow.count();
        int first = 0;
        const bool changed = fresh || replaced || entry.text.size() != flow.bytes.size();
        if (replaced && !post.selection.empty() &&
            !entry.text.starts_with(std::string_view(flow.bytes).substr(0, post.selection.end()))) {
            view.select({}, {});
            drag = Drag::None;
            invalidate(layout.feed);
        }
        if (fresh || replaced) {
            flow.bytes = entry.text;
            flow.wrap(type, layout.textWidth());
        } else if (changed) {
            first = flow.append(type, layout.textWidth(), std::string_view(entry.text).substr(flow.bytes.size()));
        }
        if (fresh || previous != flow.count() || replaced) {
            geometry = true;
            reposition = std::min(reposition, index);
        } else {
            Rect visible;
            if (changed) {
                int y = topOf(post) + Post::textTop + first * type.step;
                Rect strip{layout.messageX(), y, layout.textWidth(), (flow.count() - first) * type.step};
                if (SDL_GetRectIntersection(&strip, &layout.feed, &visible)) invalidate(visible);
            }
            // The last delta and completion can arrive in the same pump.
            if (!changed || entry.status.empty()) {
                Rect header{layout.composer.x, topOf(post), layout.composer.w, Post::textTop};
                if (SDL_GetRectIntersection(&header, &layout.feed, &visible)) invalidate(visible);
            }
        }
    }
    if (geometry) {
        positionPosts(reposition);
        if (!view.bookmark) view.scroll = maxScroll();
        else if (view.bookmark->post >= reposition || view.scroll > maxScroll()) arrange();
        int top = std::max(layout.feed.y, topOf(view.posts[reposition]));
        if (oldMax != maxScroll() && !view.bookmark) top = layout.feed.y;
        invalidate({layout.feed.x, top, layout.feed.w, layout.feed.y + layout.feed.h - top});
        if (oldMax != maxScroll()) invalidate({layout.width - 13, layout.feed.y, 6, layout.feed.h});
    }
    for (auto& restored : desk.take_restored()) {
        auto& target = chats.at(restored.slot - 1);
        if (restored.source == Q_PROMPT && target.draft.bytes.empty() && restored.slot == desk.current())
            target.reset(type, layout.input.w - type.cell, std::move(restored.text));
        else target.saved.push_back(std::move(restored.text));
        arrange();
    }
}

void Studio::tick(Uint64 now) {
    if (toastUntil && now >= toastUntil) {
        toastUntil = 0;
        toast.clear();
        refresh();
    }
    if (coaster.update(ride(desk.activity()), now) && rideBox().w) trainDirty = true;
}

int Studio::wait(Uint64 now) const {
    const auto& c = session();
    int timeout = (c.main_turn() || c.starting) ? 16 : 96;
    if (coaster.moving() && rideBox().w) timeout = std::min(timeout, 40);
    if (toastUntil) timeout = std::min(timeout, static_cast<int>(toastUntil > now ? toastUntil - now : 0));
    return timeout;
}

} // namespace phosphor
