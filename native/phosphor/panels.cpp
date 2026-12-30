#include "studio.h"

#include <filesystem>
#include <utility>

namespace phosphor {
namespace {
bool includes(const std::string& text, const std::string& query) {
    return SDL_strcasestr(text.c_str(), query.c_str()) != nullptr;
}
} // namespace

const cooldex::Prompt* Studio::prompt(Word key) const {
    const auto& prompts = session().prompts;
    auto it = std::ranges::find(prompts, key, &cooldex::Prompt::key);
    return it == prompts.end() ? nullptr : &*it;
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
               "F2       Choose a chat by name or number\nCtrl+1–8     Switch chats\n"
               "Ctrl+F   Find in chat    F3   Find next\nF7       Recovered drafts\n"
               "F8       Questions and approvals\n\n"
               "Enter    Send       Shift+Enter   New line\nCtrl+Enter   Intervene in a project turn you started\n"
               "Esc      Close panel or stop the main turn\nTab / Shift+Tab   Move focus\n"
               "Ctrl+Z / Ctrl+Shift+Z   Undo / redo\nCtrl+C / Ctrl+V   Copy / paste\n"
               "PgUp / PgDn   Scroll    Ctrl+End   Jump to end\nCtrl++ / Ctrl+- / Ctrl+0   Text zoom\n"
               "Ctrl+Q   Quit\n\nChats are temporary. Release lets you send again. It does not resend your message.";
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
        panel.title = "Chats";
        panel.field = true;
        body = "Filter by name or number. Use ↑ and ↓ to choose.";
        filter();
        break;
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
    case Pane::Project:
        panel.title = "Open project";
        panel.field = true;
        body = "Paste the absolute path to a Linux folder.\n\n"
               "The agent can run commands, edit the project and read files outside the folder. "
               "Commands start without network access. You decide on each exception.";
        choices.push_back({"Review folder", ""});
        break;
    case Pane::ConfirmProject:
        panel.title = "Agent project";
        break;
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
        body = "You’ll lose temporary chats and drafts. Quitting won’t clear saved sign-in details.";
        if (session().running || session().starting || std::ranges::any_of(seen.work, &Observation::automatic))
            body += "\n\nA main turn is active. Quitting may not stop it.";
        if (std::ranges::any_of(seen.work, &Observation::agents))
            body += "\n\nSubagents are running. Quitting may not stop them.";
        if (std::ranges::any_of(seen.work, &Observation::lost))
            body += "\n\nConnection lost. Some work may still be running.";
        if (!session().prompts.empty()) body += "\nYou have pending questions or approvals.";
        choices = {{"Stay", ""}, {"Quit and discard", ""}};
        panel.focus = 0;
        break;
    }
    case Pane::None: return;
    }
    layoutPanel();
}

void Studio::layoutPanel() {
    const int width = std::min(760, layout.width - 48);
    const int height = std::min(570, layout.height - 48);
    panel.box = {(layout.width - width) / 2, (layout.height - height) / 2, width, height};
    int x = panel.box.x + 24, y = panel.box.y + 62;
    int rowLimit = (height - 136 - (panel.field ? type.step + 24 : 0)) / 64;
    panel.rows = std::min(static_cast<int>(panel.actions.size()), std::max(1, rowLimit));
    int fieldHeight = panel.field ? type.step + 24 : 0;
    int bodyHeight = height - 118 - 38 * panel.rows - fieldHeight;
    panel.content = {x, y, width - 48, bodyHeight};
    panel.input = {x + 10, y + bodyHeight + 12, width - 68, type.step};
    panel.info.wrap(type, panel.content.w);
    panel.scroll = std::clamp(panel.scroll, 0, std::max(0, panel.info.count() * type.step - bodyHeight));
    if (panel.field) {
        panel.draft.wrap(type, editWidth());
        panel.draftRow = panel.draft.rowAt(panel.editing.cursor);
    }
    reveal(panel.focus);
}

void Studio::filter() {
    panel.actions.clear();
    int n = 0;
    for (const auto& c : desk.threads()) {
        std::string label = "T0" + std::to_string(++n) + "   " + c.title;
        if (includes(label, panel.draft.bytes))
            panel.actions.push_back({label, std::to_string(n)});
    }
    panel.first = 0;
    panel.focus = -1;
}

void Studio::reveal(int index) {
    panel.focus = index;
    if (index >= 0 && panel.rows > 0)
        panel.first = std::clamp(panel.first, index - panel.rows + 1, index);
    panel.first = std::min(panel.first, std::max(0, static_cast<int>(panel.actions.size()) - panel.rows));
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
            view.select({i, match}, {i, match + static_cast<int>(findText.size())});
            writing = false;
            scroll(post.top + Post::textTop + post.body.rowAt(match) * type.step - layout.feed.h / 3);
            refresh();
            return;
        }
    }
    flash("No matches in this chat.");
}

bool* Panel::projectOption(int index) {
    if (kind != Pane::ConfirmProject) return nullptr;
    if (index == 1) return &tools.subagents;
    if (index == 2) return &tools.web;
    return nullptr;
}

void Studio::choose(int index) {
    if (index < 0 || index >= static_cast<int>(panel.actions.size())) return;
    const auto value = panel.actions[index].value;
    const Word key = panel.key;
    switch (panel.kind) {
    case Pane::Exit:
        if (index == 1) closing = true;
        dismiss();
        return;
    case Pane::Project: {
        namespace fs = std::filesystem;
        std::error_code error;
        const fs::path path(panel.draft.bytes);
        if (!path.is_absolute() || !fs::is_directory(path, error))
            return flash("Enter the absolute path to an existing folder.");
        auto canonical = fs::canonical(path, error);
        if (error) return flash("Couldn’t resolve the folder path.");
        show(Pane::ConfirmProject);
        panel.info.bytes = canonical.string() + "\nThe agent can edit here and read outside this folder.\n"
            "Shell network off by default. F8 reviews exceptions.\n"
            "No exceptions for subagents.\n"
            "Stopping the turn may not stop subagents.";
        panel.actions = {{"Change folder", ""},
                         {"Subagents · Use quota and may edit project files", ""},
                         {"Web search · May send recent chat text to the service", ""},
                         {"Open as agent", canonical.string()}};
        panel.focus = 0;
        layoutPanel();
        return;
    }
    case Pane::ConfirmProject: {
        if (!index) return show(Pane::Project);
        if (auto* allowed = panel.projectOption(index)) {
            *allowed = !*allowed;
            return reveal(index);
        }
        const auto result = desk.open_project(value, panel.tools);
        if (!result.accepted) return flash(result.notice);
        dismiss();
        sync();
        return;
    }
    case Pane::Find:
        findText = panel.draft.bytes;
        if (findText.empty()) return;
        dismiss();
        return find();
    case Pane::Picker:
        if (act("focus", {}, 0, std::stoull(value))) dismiss();
        return;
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
