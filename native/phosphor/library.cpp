#include "controls.h"

#include <ctime>
#include <filesystem>
#include <map>

namespace phosphor {
namespace {
namespace fs = std::filesystem;

bool matches(const std::string& text, const std::string& query) {
    return query.empty() || SDL_strcasestr(text.c_str(), query.c_str());
}

std::string compact(std::string text, size_t cells, bool tail = false) {
    std::ranges::replace_if(text, [](unsigned char c) { return c < ' '; }, ' ');
    auto count = SDL_utf8strlen(text.c_str());
    if (count <= cells) return text;
    auto* at = text.c_str();
    size_t remaining = text.size();
    size_t skip = tail ? count - cells + 1 : cells - 1;
    for (size_t i = 0; i < skip; ++i) SDL_StepUTF8(&at, &remaining);
    if (tail) return "…" + std::string(at);
    return text.substr(0, text.size() - remaining) + "…";
}

std::string updated(std::time_t timestamp) {
    std::tm local{};
    char date[32];
    if (!localtime_r(&timestamp, &local) || !std::strftime(date, sizeof date, "%Y-%m-%d %H:%M", &local))
        return "Unknown time";
    return date;
}

std::string attention(const cooldex::Conversation& c) {
    if (!c.prompts.empty()) return "Review";
    if (c.lost_work) return "Work unknown";
    if (c.offline) return "Offline";
    if (c.automatic_target()) return "Automatic";
    if (c.running || c.starting) return "Running";
    if (c.running_agents()) return "Subagents";
    if (!c.queued.empty()) return "Queued";
    if (c.hold) return "On hold";
    return "Open";
}
} // namespace

bool* Panel::projectOption(int index) {
    if (!settings || index < 0 || index >= static_cast<int>(actions.size())) return nullptr;
    const auto& value = actions[index].value;
    if (value == "subagents") return &tools.subagents;
    if (value == "web") return &tools.web;
    return nullptr;
}

void Studio::settings() {
    const int next = phosphor_settings(desk.library().loading, panel.settings);
    if (next < 0) return flash("Wait for project settings to load.");
    panel.settings = next;
    panel.field = !panel.settings;
    panel.scroll = 0;
    composition.clear();
    libraryChanged();
    if (panel.settings) reveal(0);
}

void Studio::newProject() {
    static_cast<Editor&>(panel) = {};
    panel.settings = false;
    panel.field = true;
    panel.kind = Pane::Project;
    panel.title = "New project";
    browse(".");
}

void Studio::browse(const std::string& path) {
    std::error_code error;
    const auto folder = fs::canonical(path, error);
    const auto base = desk.private_root();
    panel.problem.clear();
    if (error || !fs::is_directory(folder, error)) {
        panel.problem = "Folder unavailable: " + path;
    } else if (std::mismatch(base.begin(), base.end(), folder.begin(), folder.end()).first == base.end()) {
        panel.problem = "Cooldex’s private folders can’t be browsed.";
    } else {
        fs::directory_iterator it(folder, error);
        if (!error) {
            panel.folder = folder.string();
            panel.directories.clear();
            for (; !error && it != fs::directory_iterator{}; it.increment(error)) {
                std::error_code status;
                if (it->path() != base && it->is_directory(status))
                    panel.directories.push_back({it->path().filename().string(), "dir:" + it->path().string()});
            }
            std::ranges::sort(panel.directories, {}, &cooldex::Choice::label);
            static_cast<Editor&>(panel) = {};
            panel.first = 0;
            panel.focus = -1;
        }
        if (error) panel.problem = "Can’t list " + folder.string() + ": " + error.message();
    }
    panel.scroll = 0;
    libraryChanged();
}

void Studio::libraryChanged() {
    if (!panel.library()) return;
    if (!panel.toolsEdited) panel.tools = desk.library().defaults;
    const auto selected = panel.focus < 0 ? "" : panel.actions.at(panel.focus).value;
    const int first = panel.first;
    filter();
    auto it = std::ranges::find(panel.actions, selected, &cooldex::Choice::value);
    if (it != panel.actions.end()) {
        panel.first = first;
        panel.focus = static_cast<int>(it - panel.actions.begin());
    }
    layoutPanel();
}

void Studio::filter() {
    cancelPointer();
    ++panelSerial;
    auto& info = panel.info.bytes;
    if (desk.resuming()) {
        info = "Opening saved project and checking its permissions…";
        panel.scroll = 0;
        return;
    }
    panel.first = 0;
    panel.focus = -1;
    auto& rows = panel.actions;
    rows.clear();
    const auto& query = panel.draft.bytes;
    const auto& library = desk.library();
    const bool picker = panel.kind == Pane::Picker;
    info.clear();
    if (!panel.problem.empty()) info += panel.problem + "\n";
    if (!library.error.empty()) info += library.error + "\n";
    if (library.loading) info += "Loading…\n";
    if (panel.settings) {
        info += "For the next project you open or resume";
        rows = {{"Subagents", "subagents"}, {"Web search", "web"}};
        return;
    }
    if (picker) {
        if (query.empty()) {
            rows.push_back({"Just Chatting", "chat"});
            rows.push_back({"New project", "new"});
        }
    } else if (!panel.folder.empty()) {
        info += panel.folder;
        if (query.empty()) rows.push_back({"Open here", "open"});
    }
    const size_t before = rows.size();
    const int cells = (layout.width - 120) / 9;
    if (picker) {
        const auto sessionRow = [cells](std::string prefix, const std::string& title, const std::string& folder) {
            prefix.resize(std::max<size_t>(18, prefix.size() + 2), ' ');
            if (folder.empty()) return prefix + compact(title, cells - 18);
            const int space = cells - static_cast<int>(prefix.size()) - 2;
            auto name = compact(title, space / 2);
            const int used = static_cast<int>(SDL_utf8strlen(name.c_str()));
            const int column = std::max(used, std::min(30, space / 2));
            return prefix + name + std::string(column - used + 2, ' ') + compact(folder, space - column, true);
        };
        Word slot = 0;
        for (const auto& c : desk.threads()) {
            ++slot;
            if (slot == 1 && desk.current() == 1 && c.thread_id.empty() && c.entries.empty() && !c.offline &&
                chat().draft.bytes.empty() && chat().saved.empty()) continue;
            if (!matches(c.title, query) && !matches(c.project, query)) continue;
            auto label = sessionRow(std::to_string(slot) + "  " + attention(c), c.title, c.project);
            rows.push_back({std::move(label), "slot:" + std::to_string(slot)});
        }
        const auto firstSaved = rows.size();
        std::map<std::string, std::vector<std::pair<size_t, const cooldex::SavedProject*>>> labels;
        for (const auto& saved : library.saved) {
            if (!matches(saved.title, query) && !matches(saved.path, query)) continue;
            rows.push_back({sessionRow(updated(saved.updated), saved.title, saved.path), "saved:" + saved.id});
            labels[rows.back().label].emplace_back(rows.size() - 1, &saved);
        }
        for (const auto& [label, group] : labels) {
            if (group.size() < 2) continue;
            for (auto [index, saved] : group) {
                auto prefix = "#" + std::to_string(index - firstSaved + 1) + " " + updated(saved->updated);
                rows[index].label = sessionRow(std::move(prefix), saved->title, saved->path);
            }
        }
    } else {
        if (query.empty() && panel.folder.empty()) rows.push_back({"/  Filesystem root", "dir:/"});
        else if (query.empty() && panel.folder != "/") rows.push_back({"..  Parent folder", "up"});
        for (const auto& dir : panel.directories) {
            if (matches(dir.label, query)) rows.push_back({compact(dir.label, cells - 1, true) + "/", dir.value});
        }
    }
    if (rows.size() == before && !query.empty() && !library.loading) info += info.empty() ? "No matches" : "\nNo matches";
}

void Studio::libraryChoice(int index) {
    auto* option = panel.projectOption(index);
    auto match = phosphor_match(index, static_cast<int>(panel.actions.size()), panel.settings,
                                panel.draft.bytes.empty(), desk.resuming(), option ? *option : -1);
    index = match.index;
    if (index == MATCH_AMBIGUOUS) return flash("Choose a match with ↑ or ↓.");
    if (index < 0) return;
    if (option) {
        *option = match.toggle;
        panel.toolsEdited = true;
        panel.focus = index;
        return libraryChanged();
    }
    // A row activation ends filter preedit even if the folder or session
    // is refused locally, before the browser can enter its locked state.
    composition.clear();
    const auto value = panel.actions[index].value;
    if (value == "new") return newProject();
    if (value == "up") return browse(fs::path(panel.folder).parent_path().string());
    if (value.starts_with("dir:")) return browse(value.substr(4));

    cooldex::Result result;
    if (value == "chat") {
        if (desk.current() == 1 && session().thread_id.empty() && !session().offline && session().entries.empty() &&
            chat().draft.bytes.empty() && chat().saved.empty())
            return dismiss();
        result = desk.act("new", desk.current());
    } else if (value.starts_with("slot:")) {
        result = desk.act("focus", std::stoull(value.substr(5)));
    } else if (value.starts_with("saved:")) {
        panel.focus = index;
        result = desk.resume_project(value.substr(6), panel.tools);
    } else if (value == "open") {
        if (desk.library().loading) return flash("Wait for project settings to load.");
        result = desk.open_project(panel.folder, panel.tools);
    } else {
        return;
    }
    if (!result.accepted) {
        panel.problem = result.notice;
        panel.scroll = 0;
        return libraryChanged();
    }
    panel.problem.clear();
    if (!desk.resuming()) dismiss();
    sync();
}

} // namespace phosphor
