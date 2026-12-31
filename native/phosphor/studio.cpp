#include "studio.h"
#include "controls.h"
#include "viewport.h"

#include <iterator>
#include <utility>

namespace phosphor {

void Post::measure(const cooldex::Entry& entry) {
    const bool output = entry.output_start && entry.output_start < entry.text.size();
    const int first = output ? body.rowAt(static_cast<int>(entry.output_start)) : -1;
    Measurement measured{textTop, foldAt, foldRows};
    phosphor_measure(&measured, entry.role == "agent", !entry.status.empty(), first, body.count(),
                     output && entry.text.back() == '\n');
    textTop = measured.textTop;
    foldAt = measured.foldAt;
    foldRows = measured.foldRows;
}

int Post::displayRow(int row) const {
    return phosphor_display_row(row, foldAt, hidden());
}

int Post::sourceRow(int row) const {
    return phosphor_source_row(row, foldAt, hidden());
}

HistoryPoint View::end() const {
    if (posts.empty()) return {};
    return {posts.size() - 1, posts.back().body.size()};
}

void View::select(HistoryPoint anchor, HistoryPoint cursor) {
    ReadingRange range;
    if (phosphor_reading_range(&range, &readingAnchor, &readingCursor)) {
        for (size_t i = range.first.post; i <= range.last.post; ++i) posts[i].selection = {};
    }
    readingAnchor = anchor;
    readingCursor = cursor;
    if (!phosphor_reading_range(&range, &anchor, &cursor)) return;
    for (size_t i = range.first.post; i <= range.last.post; ++i) {
        auto& post = posts[i];
        phosphor_freeze(&post.selection, &range, i, post.body.size());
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
    return phosphor_ride_box(&layout);
}

std::vector<Rect> Studio::take_damage() {
    Rect rects[2];
    const int count = phosphor_damage(&layout, &damage, trainDirty, rects);
    damage = {};
    trainDirty = false;
    return {rects, rects + count};
}

void Studio::invalidate(Rect rect) {
    phosphor_invalidate(&damage, &rect);
}

void Studio::refresh() {
    damage = phosphor_window(&layout);
}

int Studio::topOf(const Post& post) const {
    return phosphor_post_top(&layout, post.top, chat().scroll);
}

int Studio::bottomOf(const Post& post) const {
    return phosphor_post_bottom(topOf(post), post.textTop, post.visibleRows(), type.step);
}

bool Studio::overMessage(int index, int y) const {
    const auto& post = chat().posts[index];
    return phosphor_over_message(&layout, topOf(post), bottomOf(post), y);
}

Rect Studio::copyBox(const Post& post) const {
    return phosphor_copy_box(&layout, topOf(post), bottomOf(post), post.body.size());
}

namespace {
int nextPost(const Post& post, int step) {
    return phosphor_next_post(post.top, post.textTop, post.visibleRows(), step);
}
} // namespace

int Studio::maxScroll() const {
    const auto& posts = chat().posts;
    return posts.empty() ? 0 : phosphor_scroll_range(&layout, nextPost(posts.back(), type.step));
}

Rect Studio::thumb() const {
    return phosphor_thumb(&layout, maxScroll(), chat().scroll);
}

void Studio::scroll(int to) {
    auto& thread = chat();
    Scroll move;
    phosphor_scroll(&move, to, maxScroll(), thread.bookmark.has_value());
    thread.scroll = move.position;
    if (move.reading) {
        // Only deliberate scrolling replaces the byte anchor. Locate its owner
        // in the ordered posts without building a second index of their tops.
        const auto& posts = thread.posts;
        auto next = std::upper_bound(posts.begin() + 1, posts.end(), move.position,
                                     [](int y, const Post& post) { return y < post.top; });
        const auto& post = *std::prev(next);
        Anchor anchor;
        phosphor_anchor(&anchor, move.position, post.top, post.textTop, post.visibleRows(), type.step);
        const int byte = post.body.rows[post.sourceRow(anchor.row)].start();
        thread.bookmark = View::Bookmark{static_cast<size_t>(next - posts.begin() - 1), byte, anchor.offset};
    } else {
        thread.bookmark.reset();
    }
    if (move.dockChanged) invalidate(layout.dock);
    invalidate(layout.feed);
    checkFocus();
}

void Studio::positionPosts(size_t first) {
    auto& posts = chat().posts;
    int y = first ? nextPost(posts[first - 1], type.step) : Post::gap;
    for (size_t i = first; i < posts.size(); ++i) {
        posts[i].top = y;
        y = nextPost(posts[i], type.step);
    }
}

void Studio::toggleOutput(size_t index) {
    auto& post = chat().posts.at(index);
    if (!post.foldRows) return;
    int to = phosphor_toggle(&post.expanded, post.top, post.textTop, post.foldAt, type.step, chat().scroll);
    positionPosts(index);
    scroll(to);
    cancelPointer();
}

void Studio::resize(int width, int height) {
    const int draftWidth = phosphor_resize(&layout, width, height, type.cell);
    auto& thread = chat();
    const int textWidth = layout.textWidth();
    // Equal transcript widths can straddle an inset change in the composer.
    if (thread.wrappedWidth != width || thread.wrappedZoom != zoom) {
        for (size_t i = 0; i < thread.posts.size(); ++i) {
            auto& post = thread.posts[i];
            post.body.wrap(type, textWidth);
            post.measure(session().entries.at(i));
        }
        thread.draft.wrap(type, draftWidth);
        thread.wrappedWidth = width;
        thread.wrappedZoom = zoom;
        positionPosts();
    }
    arrange();
    if (panel.library()) libraryChanged();
    else if (panel.kind != Pane::None) layoutPanel();
}

void Studio::arrange() {
    auto& thread = chat();
    const int cursor = thread.draft.rowAt(thread.editing.cursor);
    thread.draftRow = phosphor_arrange(&layout, type.step, thread.draft.count(), cursor, thread.draftRow);
    const int maximum = maxScroll();
    thread.scroll = maximum;
    if (thread.bookmark) {
        const auto& mark = *thread.bookmark;
        const auto& post = thread.posts[mark.post];
        const int row = post.displayRow(post.body.rowAt(mark.byte));
        thread.scroll = phosphor_restore(post.top, post.textTop, row, type.step, mark.offset, maximum);
        if (thread.scroll == maximum) thread.bookmark.reset();
    }
    checkFocus();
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
    if (result.accepted && panel.kind == Pane::Reply) dismiss();
    sync();
    return result.accepted;
}

void Studio::sync() {
    while (chats.size() < desk.threads().size()) chats.emplace_back();
    const auto& c = session();
    auto& view = chat();
    State state{desk.current(), c.starting, c.running, c.stopping, c.hold,
                c.offline, desk.activity(), desk.auth(), desk.message(), {}};
    for (const auto& pending : c.prompts) state.requests.push_back(pending.key);
    for (size_t i = 0; i < desk.threads().size(); ++i) {
        const auto& slot = desk.threads()[i];
        state.work[i] = {slot.running_agents(), slot.automatic_target() ? slot.automatic->token : 0,
                         slot.lost_work, slot.queued.size(), !slot.prompts.empty()};
    }
    const bool requestsChanged = state.requests != seen.requests;
    const bool workChanged = state.work != seen.work || state.running != seen.running ||
                             state.starting != seen.starting || requestsChanged;
    const bool libraryChangedSinceSync = libraryRevision != desk.library().revision;
    const bool libraryUpdate = workChanged || state.hold != seen.hold || state.offline != seen.offline ||
                               libraryChangedSinceSync || attaching != desk.resuming();
    if (libraryChangedSinceSync && !panel.library()) invalidate({0, 0, layout.width, layout.feed.y});
    libraryRevision = desk.library().revision;
    attaching = desk.resuming();
    if (state.work != seen.work) {
        if (state.work[state.slot - 1].automatic != seen.work[state.slot - 1].automatic) {
            cancelPointer();
            focus = {};
        }
        seen.work = state.work;
        refresh();
    }
    bool composerChanged = false;
    for (auto& restored : desk.take_restored()) {
        auto& target = chats.at(restored.slot - 1);
        if (cooldex::cooldex_use_composer(restored.source, restored.slot, state.slot, target.draft.bytes.empty())) {
            // A press on the empty editor cannot submit the returned text.
            cancelPointer();
            target.reset(type, layout.input.w - type.cell, std::move(restored.text));
            composerChanged = true;
        } else {
            target.saved.push_back(std::move(restored.text));
            if (restored.slot == state.slot) refresh();
        }
    }
    const bool switched = state.slot != seen.slot;
    const bool lost = state.auth == cooldex::Auth::Offline && seen.auth != state.auth;
    if (switched || lost) suspendedPicker.reset();
    const bool available = panel.kind == Pane::Reply && prompt(panel.key);
    int newCount = requestsChanged ? static_cast<int>(state.requests.size()) : -1;
    if (panel.kind == Pane::Drafts)
        newCount = panel.actions.size() == view.saved.size() ? -1 : static_cast<int>(view.saved.size());
    switch (phosphor_panel_change(static_cast<int>(panel.kind), switched, lost, workChanged, available, newCount)) {
    case CHOICE_DISMISS: dismiss(); break;
    case CHOICE_INBOX: show(Pane::Inbox); break;
    case CHOICE_DRAFTS: {
        // Recovery only appends. Existing option indexes retain their identity.
        const int selected = panel.focus;
        show(Pane::Drafts);
        if (selected >= 0) reveal(selected);
        break;
    }
    case CHOICE_EXIT: show(Pane::Exit); break;
    }
    if (switched) {
        cancelPointer();
        coaster = {};
        writing = true;
        composition.clear();
        findText.clear();
        resize(layout.width, layout.height);
    } else if (composerChanged) {
        arrange();
    }
    if (state.auth != seen.auth) {
        enterWorkspace();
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
        if (seen.running != state.running || seen.starting != state.starting || seen.stopping != state.stopping)
            cancelPointer();
        seen = std::move(state);
        focus = {};
        refresh();
    }
    if (libraryUpdate && panel.library()) libraryChanged();

    const int oldMax = maxScroll();
    const size_t oldCount = view.posts.size();
    size_t reposition = view.posts.size();
    bool geometry = false;
    for (const auto& [index, replaced] : desk.take_changes()) {
        const auto& entry = c.entries.at(index);
        const bool fresh = index == view.posts.size();
        if (fresh) view.posts.emplace_back();
        auto& post = view.posts.at(index);
        auto& flow = post.body;
        const int previous = flow.count();
        const int oldHeader = post.textTop;
        const int oldFoldRows = post.foldRows;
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
        post.measure(entry);
        if (fresh || previous != flow.count() || oldHeader != post.textTop || replaced || oldFoldRows != post.foldRows || post.hidden()) {
            geometry = true;
            reposition = std::min(reposition, index);
        } else {
            Rect visible;
            if (changed) {
                int y = topOf(post) + post.textTop + first * type.step;
                Rect strip{layout.messageX(), y, layout.textWidth(), (flow.count() - first) * type.step};
                if (SDL_GetRectIntersection(&strip, &layout.feed, &visible)) invalidate(visible);
            }
            // The same batch can append output and settle a still-visible status.
            Rect header{layout.inset, topOf(post), layout.historyWidth(), post.textTop};
            if (SDL_GetRectIntersection(&header, &layout.feed, &visible)) invalidate(visible);
        }
    }
    if (geometry) {
        if (oldCount && oldCount < view.posts.size()) invalidate(copyBox(view.posts[oldCount - 1]));
        positionPosts(reposition);
        if (!view.bookmark) view.scroll = maxScroll();
        else if (view.bookmark->post >= reposition || view.scroll >= maxScroll()) arrange();
        int top = std::max(layout.feed.y, topOf(view.posts[reposition]));
        if (oldMax != maxScroll() && !view.bookmark) top = layout.feed.y;
        invalidate({layout.feed.x, top, layout.feed.w, layout.feed.y + layout.feed.h - top});
        if (oldMax != maxScroll()) invalidate({layout.width - 13, layout.feed.y, 6, layout.feed.h});
        checkFocus();
    }
}

void Studio::tick(Uint64 now) {
    if (toastUntil && now >= toastUntil) {
        toastUntil = 0;
        toast.clear();
        refresh();
    }
    if (coaster.update(seen.activity, now) && workspaceOpen && !panel.library()) trainDirty = true;
}

int Studio::wait(Uint64 now) const {
    const auto& c = session();
    int timeout = (c.main_turn() || c.starting) ? 16 : 96;
    if (coaster.moving() && rideBox().w) timeout = std::min(timeout, 40);
    if (toastUntil) timeout = std::min(timeout, static_cast<int>(toastUntil > now ? toastUntil - now : 0));
    return timeout;
}

} // namespace phosphor
