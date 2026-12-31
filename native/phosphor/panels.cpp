#include "studio.h"

#include <utility>

namespace phosphor {

const cooldex::Prompt* Studio::prompt(Word key) const {
    const auto& prompts = session().prompts;
    auto it = std::ranges::find(prompts, key, &cooldex::Prompt::key);
    return it == prompts.end() ? nullptr : &*it;
}

void Studio::back() {
    if (panel.settings) return settings();
    if (panel.kind == Pane::Exit && desk.resuming()) return show(Pane::Picker);
    dismiss();
}

void Studio::dismiss() {
    if (panel.kind == Pane::Reply && panel.field)
        chat().replies[panel.key] = panel.draft.bytes;
    panel = {};
    composition.clear();
    focus = {};
    cancelPointer();
    refresh();
}

void Studio::show(Pane pane, Word key) {
    if (pane == Pane::Reply && !prompt(key)) return;
    dismiss();
    ++panelSerial;
    panel.kind = pane;
    panel.key = key;
    auto& body = panel.info.bytes;
    auto& choices = panel.actions;
    switch (pane) {
    case Pane::Help:
        panel.title = "Shortcuts";
        body = "Ctrl+N   Just Chatting (no project)\nCtrl+O   Open project in agent mode\n"
               "F2       Find open and saved sessions\nCtrl+,   Project settings in the browser\nCtrl+1–8     Switch open sessions\n"
               "Ctrl+F   Find in chat    F3   Find next\nF7       Recovered drafts\n"
               "F8       Questions and approvals\n\n"
               "Enter    Send or steer a turn you started, even in Just Chatting\n"
               "Tab      Queue during a turn    Shift+Enter   New line\n"
               "Automatic turns: Queue or Stop only\n"
               "Esc      Close panel or stop the main turn\nShift+Tab   Cycle focus    Tab   Next in panel\n"
               "Ctrl+Z / Ctrl+Shift+Z   Undo / redo\nCtrl+C / Ctrl+V   Copy / paste\n"
               "PgUp / PgDn   Scroll    Ctrl+End   Jump to end\nCtrl++ / Ctrl+- / Ctrl+0   Text zoom\n"
               "Ctrl+Q   Quit\n\nProjects keep history. Just Chatting and queued messages stay in this window only. "
               "Release lets you send again. It does not resend your message.";
        break;
    case Pane::Find:
        panel.title = "Find in chat";
        panel.field = true;
        panel.draft.bytes = findText;
        panel.editing = {0, panel.draft.size()};
        body = "Enter text to find. Press F3 for the next match.";
        choices.push_back({"Find", ""});
        break;
    case Pane::Picker:
        panel.title = "Sessions";
        panel.field = true;
        desk.refresh_projects();
        return libraryChanged();
    case Pane::Drafts:
        panel.title = "Recovered drafts";
        body = chat().saved.empty() ? "No recovered drafts in this chat." : "Choose a draft to review.";
        for (const auto& draft : chat().saved) choices.push_back({draft, ""});
        break;
    case Pane::Draft:
        panel.title = "Recovered draft";
        body = chat().saved.at(key);
        choices = {{"Edit this draft and save the current one", ""}, {"Copy", ""}};
        break;
    case Pane::Project: return newProject();
    case Pane::Inbox:
        panel.title = "Review";
        body = session().prompts.empty() ? "No pending requests." : "Choose a request to review.";
        for (const auto& p : session().prompts)
            choices.push_back({p.title, std::to_string(p.key)});
        break;
    case Pane::Reply: {
        const auto& p = *prompt(key);
        bool approval = p.kind == cooldex::PromptKind::Approval;
        panel.title = approval ? "Review an action" : "Agent question";
        body = p.title + "\n\n" + p.detail;
        if (p.kind == cooldex::PromptKind::Async) {
            for (const auto& option : p.choices) body += "\n• " + option.label;
        }
        if (p.free_text) {
            panel.field = true;
            auto it = chat().replies.find(key);
            panel.draft.bytes = it == chat().replies.end() ? p.draft : it->second;
            panel.editing.move(panel.draft.size());
            choices.push_back({"Send written answer", ""});
        }
        choices.insert(choices.end(), p.choices.begin(), p.choices.end());
        if (!approval) choices.push_back({"Skip question", ""});
        break;
    }
    case Pane::Exit: {
        panel.title = "Quit Cooldex?";
        body = "Saved project history and sign-in details stay. You’ll lose temporary chats and unsaved drafts.";
        if (std::ranges::any_of(seen.work, &Observation::queued))
            body += "\nUnsent queued messages exist only in this window and will be discarded.";
        if (session().running || session().starting || std::ranges::any_of(seen.work, &Observation::automatic))
            body += "\n\nA main turn is active. Quitting may not stop it.";
        if (std::ranges::any_of(seen.work, &Observation::agents))
            body += "\n\nSubagents are running. Quitting may not stop them.";
        if (std::ranges::any_of(seen.work, &Observation::lost))
            body += "\n\nConnection lost. Some work may still be running.";
        if (std::ranges::any_of(seen.work, &Observation::pending))
            body += "\nYou have pending questions or approvals.";
        choices = {{"Stay", ""}, {"Quit and discard", ""}};
        panel.focus = 0;
        break;
    }
    case Pane::None: return;
    }
    layoutPanel();
}

void Studio::layoutPanel() {
    const bool library = panel.library();
    const int width = library ? layout.width - 40 : std::min(760, layout.width - 48);
    const int height = library ? layout.height - 40 : std::min(570, layout.height - 48);
    panel.box = {(layout.width - width) / 2, (layout.height - height) / 2, width, height};
    int x = panel.box.x + 24, y = panel.box.y + (library ? 52 : 62);
    int fieldHeight = panel.field ? type.step + 24 : 0;
    panel.info.wrap(type, width - 48);
    int rowLimit = (height - 136 - fieldHeight) / 64;
    int bodyHeight;
    if (library) {
        int room = height - 92 - fieldHeight;
        int info = panel.info.bytes.empty() ? 0 : panel.info.count() * type.step;
        bodyHeight = std::min(info, std::max(type.step, room - 5 * 32)) + 8;
        rowLimit = (room - bodyHeight) / 32;
    }
    panel.rows = std::min(static_cast<int>(panel.actions.size()), std::max(1, rowLimit));
    if (!library) bodyHeight = height - fieldHeight - 118 - 38 * panel.rows;
    panel.content = {x, y, width - 48, bodyHeight};
    panel.input = {x + 10, y + bodyHeight + 12, width - 68, type.step};
    panel.scroll = std::clamp(panel.scroll, 0, std::max(0, panel.info.count() * type.step - bodyHeight));
    if (panel.field) {
        panel.draft.wrap(type, editWidth());
        panel.draftRow = panel.draft.rowAt(panel.editing.cursor);
    }
    reveal(panel.focus);
}

Rect Panel::optionBox(int index) const {
    int top = library() ? input.y + input.h + 12 : box.y + box.h - 42 - 38 * rows;
    if (settings) top = content.y + content.h;
    return {box.x + 24, top + (library() ? 32 : 38) * (index - first), box.w - 48, library() ? 30 : 34};
}

void Studio::reveal(int index) {
    panel.focus = index;
    const auto previous = panel.first;
    if (index >= 0 && panel.rows > 0)
        panel.first = std::clamp(panel.first, index - panel.rows + 1, index);
    panel.first = std::min(panel.first, std::max(0, static_cast<int>(panel.actions.size()) - panel.rows));
    if (panel.library() && panel.first != previous) {
        ++panelSerial;
        cancelPointer();
    }
    refresh();
}

void Studio::find() {
    auto& view = chat();
    if (findText.empty()) return show(Pane::Find);
    auto after = std::max(view.readingAnchor, view.readingCursor);
    for (int pass = 0; pass < 2; ++pass) {
        for (size_t i = pass ? 0 : after.post; i < view.posts.size(); ++i) {
            const auto& post = view.posts[i];
            int offset = !pass && i == after.post ? after.byte : 0;
            if (offset >= post.body.size()) continue;
            auto* start = post.body.bytes.c_str();
            auto* result = SDL_strcasestr(start + offset, findText.c_str());
            if (!result) continue;
            int match = static_cast<int>(result - start);
            int end = match + static_cast<int>(findText.size());
            int row = post.body.rowAt(match);
            if (post.hidden() && row < post.foldAt + post.hidden() && post.body.rowAt(end - 1) >= post.foldAt)
                toggleOutput(i);
            view.select({i, match}, {i, end});
            writing = false;
            scroll(post.top + post.textTop + post.displayRow(row) * type.step - layout.feed.h / 3);
            refresh();
            return;
        }
    }
    flash("No matches in this chat.");
}

void Studio::choose(int index) {
    if (panel.library()) return libraryChoice(index);
    if (index < 0 || index >= static_cast<int>(panel.actions.size())) return;
    const auto value = panel.actions[index].value;
    const Word key = panel.key;
    switch (panel.kind) {
    case Pane::Exit:
        if (index == 0) return back();
        closing = true;
        dismiss();
        return;
    case Pane::Find:
        findText = panel.draft.bytes;
        if (findText.empty()) return;
        dismiss();
        return find();
    case Pane::Inbox:
        return show(Pane::Reply, std::stoull(value));
    case Pane::Reply: {
        auto* pending = prompt(key);
        if (!pending) return dismiss();
        const bool skip = value.empty() && !(panel.field && index == 0);
        const auto answer = value.empty() ? panel.draft.bytes : value;
        act(skip ? "skip" : "respond", answer, key);
        return;
    }
    case Pane::Drafts: return show(Pane::Draft, index);
    case Pane::Draft: {
        auto& view = chat();
        if (index == 1) {
            copy(view.saved.at(key));
            return;
        }
        auto draft = std::move(view.saved.at(key));
        view.saved.erase(view.saved.begin() + key);
        if (!view.draft.bytes.empty()) view.saved.push_back(view.draft.bytes);
        view.reset(type, layout.input.w - type.cell, std::move(draft));
        writing = true;
        dismiss();
        return arrange();
    }
    default: return;
    }
}

} // namespace phosphor
