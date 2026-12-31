#include "controls.h"

#include <utility>

namespace phosphor {

const cooldex::Prompt* Studio::prompt(Word key) const {
    const auto& prompts = session().prompts;
    auto it = std::ranges::find(prompts, key, &cooldex::Prompt::key);
    return it == prompts.end() ? nullptr : &*it;
}

void Studio::back() {
    switch (phosphor_panel_back(static_cast<int>(panel.kind), panel.settings, suspendedPicker.has_value())) {
    case CHOICE_SETTINGS: return settings();
    case CHOICE_PICKER:
        dismiss();
        panel = std::move(*suspendedPicker);
        suspendedPicker.reset();
        return libraryChanged();
    default:
        dismiss();
        return enterWorkspace();
    }
}

void Studio::dismiss() {
    panel = {};
    composition.clear();
    focus = {};
    cancelPointer();
    refresh();
}

void Studio::enterWorkspace() {
    // Stay must finish the initial handoff if account/read completed under Exit.
    if (workspaceOpen || desk.auth() != cooldex::Auth::Ready || panel.kind == Pane::Exit) return;
    workspaceOpen = true;
    show(Pane::Picker);
}

void Studio::show(Pane pane, Word key) {
    if (pane == Pane::Reply && !prompt(key)) return;
    // Exit may cover a pending attachment. A new list request on Back
    // would clear a refusal received while the confirmation was visible.
    if (pane == Pane::Exit && panel.kind == Pane::Picker && desk.resuming())
        suspendedPicker.emplace(std::move(panel));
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
            panel.draft.bytes = p.draft;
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

Menu menuFacts(const Panel& panel) {
    return {panel.box, panel.content, panel.input, panel.rows, panel.first,
            panel.library(), panel.settings, panel.scroll};
}

void Studio::layoutPanel() {
    auto menu = menuFacts(panel);
    menu.box = phosphor_panel_box(layout.width, layout.height, menu.library);
    panel.info.wrap(type, menu.box.w - 48);
    phosphor_menu_layout(&menu, type.step, panel.field, panel.info.count(),
                         static_cast<int>(panel.actions.size()), panel.info.bytes.empty());
    panel.box = menu.box;
    panel.content = menu.content;
    panel.input = menu.input;
    panel.scroll = menu.scroll;
    panel.rows = menu.rows;
    if (panel.field) {
        panel.draft.wrap(type, editWidth());
        panel.draftRow = panel.draft.rowAt(panel.editing.cursor);
    }
    reveal(panel.focus);
}

void Studio::reveal(int index) {
    panel.focus = index;
    const auto previous = panel.first;
    panel.first = phosphor_reveal(previous, panel.rows, static_cast<int>(panel.actions.size()), index);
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
    const Word key = panel.key;
    const int count = static_cast<int>(panel.actions.size());
    const bool empty = index >= 0 && index < count && panel.actions[index].value.empty();
    const bool pending = panel.kind == Pane::Reply && prompt(key);
    switch (phosphor_panel_choice(static_cast<int>(panel.kind), index, count, panel.field, empty, pending)) {
    case CHOICE_LIBRARY: return libraryChoice(index);
    case CHOICE_BACK: return back();
    case CHOICE_CLOSE:
        closing = true;
        return dismiss();
    case CHOICE_FIND:
        findText = panel.draft.bytes;
        if (findText.empty()) return;
        dismiss();
        return find();
    case CHOICE_REPLY: return show(Pane::Reply, std::stoull(panel.actions[index].value));
    case CHOICE_DISMISS: return dismiss();
    case CHOICE_SKIP: act("skip", panel.draft.bytes, key); return;
    case CHOICE_TYPED: act("respond", panel.draft.bytes, key); return;
    case CHOICE_VALUE: act("respond", panel.actions[index].value, key); return;
    case CHOICE_DRAFT: return show(Pane::Draft, index);
    case CHOICE_COPY: copy(chat().saved.at(key)); return;
    case CHOICE_EDIT: {
        auto& view = chat();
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
