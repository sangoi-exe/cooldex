#include "desk.h"

#include <algorithm>
#include <filesystem>
#include <utility>

namespace cooldex {
namespace {
Json environment(const std::string& path) {
    return Json::array({{{"environmentId", "local"}, {"cwd", path}, {"runtimeWorkspaceRoots", Json::array({path})}}});
}

struct InvalidProjectData {};

bool project_root(const Json& thread) {
    return thread.at("ephemeral") == false && thread.at("source") == "vscode" &&
           thread.at("originator") == "cooldex" && thread.at("parentThreadId").is_null();
}

ProjectTools private_defaults(const Json& result, const std::string& profile) {
    ProjectTools tools;
    bool found = false;
    for (const auto& layer : result.at("layers").get_ref<const Json::array_t&>()) {
        const auto& name = layer.at("name");
        if (name.at("type") != "user" || !name.at("profile").is_null() ||
            name.at("file") != profile + "/config.toml" ||
            (layer.contains("disabledReason") && !layer.at("disabledReason").is_null())) continue;
        if (found) throw InvalidProjectData{};
        found = true;
        const auto& config = layer.at("config");
        const auto features = config.value("features", Json::object());
        const auto agents = features.value("multi_agent_v2", Json(false));
        tools.subagents = agents.is_object() ? agents.value("enabled", false) : agents.get<bool>();
        tools.web = config.value("web_search", "") == "live";
    }
    return tools;
}

Json history_options() {
    return {{"itemsView", "full"}, {"sortDirection", "asc"}, {"limit", 50}};
}

std::string next_cursor(const Json& page) {
    const auto& cursor = page.at("nextCursor");
    if (cursor.is_null()) return {};
    if (cursor == "") throw InvalidProjectData{};
    return cursor.get<std::string>();
}

void saved_item(Conversation& c, const Json& item) {
    const auto& kind = item.at("type").get_ref<const std::string&>();
    if (kind == "userMessage") {
        for (const auto& part : item.at("content").get_ref<const Json::array_t&>()) {
            if (part.at("type") == "text") c.add({"user", part.at("text").get<std::string>(), ""});
            else c.add({"system", "Saved non-text input isn’t displayed.", ""});
        }
    } else if (kind == "agentMessage") {
        c.add({"agent", item.at("text").get<std::string>(), ""});
    } else if (kind == "fileChange" || kind == "commandExecution") {
        TurnActivity{}.tool_event(c, {{"method", "item/completed"}, {"params", {{"item", item}}}});
    } else if (kind == "webSearch") {
        auto entry = search_entry(item, true, {});
        entry.status = "Saved search";
        c.add(std::move(entry));
    } else if (kind == "subAgentActivity") {
        auto label = item.at("agentPath").get<std::string>();
        if (item.contains("model") && item.at("model").is_string()) label += "  ·  " + item.at("model").get<std::string>();
        c.add({"subagent", std::move(label), "Reported: " + item.at("kind").get<std::string>()});
    } else if (kind == "collabAgentToolCall" && item.at("tool") == "wait" && item.at("status") == "completed") {
        // A successful wait is coordination, not another child outcome.
        return;
    } else {
        c.add({"system", "Saved item isn’t displayed: " + kind, ""});
    }
}
} // namespace

std::string Desk::project_problem(const std::string& path) const {
    namespace fs = std::filesystem;
    std::error_code error;
    if (!fs::path(path).is_absolute()) return "Enter the folder’s absolute Linux path.";
    const auto resolved = fs::canonical(path, error);
    if (error || !fs::is_directory(resolved, error)) return "The project folder is unavailable.";
    if (resolved != path) return "The folder now points elsewhere. Go back and check the new path.";
    const auto base = private_root();
    auto contains = [](const fs::path& parent, const fs::path& child) {
        return std::mismatch(parent.begin(), parent.end(), child.begin(), child.end()).first == parent.end();
    };
    if (contains(base, resolved) || contains(resolved, base))
        return "Choose a folder separate from Cooldex’s private data.";
    return {};
}

Result Desk::open_project(const std::string& path, ProjectTools tools) {
    if (auto problem = project_problem(path); !problem.empty()) return {false, problem};
    Conversation next;
    next.project = path;
    next.title = std::filesystem::path(path).filename().string();
    next.project_tools = tools;
    return open(std::move(next));
}

Json Desk::thread_options(const Conversation& c) const {
    const auto& project = c.project;
    if (project.empty()) {
        return {{"ephemeral", true}, {"cwd", work}, {"environments", Json::array()},
                {"approvalPolicy", "never"}, {"sandbox", "read-only"}};
    }
    // An explicit trust level prevents a writable start from implicitly
    // trusting the repository and loading its host-side project config.
    Json config{
        {"projects", {{project, {{"trust_level", "untrusted"}}}}},
        {"sandbox_workspace_write.network_access", false},
        {"sandbox_workspace_write.exclude_tmpdir_env_var", true},
        {"sandbox_workspace_write.exclude_slash_tmp", true},
        {"features.shell_tool", true},
        {"tools.experimental_request_user_input.enabled", true},
        {"features.default_mode_request_user_input", true},
        {"features.send_message_to_user_async", true},
    };
    // The hosted model reserves collaboration.spawn_agent for a different
    // schema. Use the fork's native namespace for its extended V2 tools.
    if (c.project_tools.subagents)
        config["features.multi_agent_v2"] = {{"enabled", true}, {"tool_namespace", "agents"}};
    if (c.project_tools.web) {
        config["web_search"] = "live";
        config["features.standalone_web_search"] = true;
    }
    return {{"ephemeral", false}, {"cwd", project}, {"runtimeWorkspaceRoots", Json::array({project})},
            {"environments", environment(project)}, {"approvalPolicy", "on-request"},
            {"approvalsReviewer", "user"}, {"sandbox", "workspace-write"}, {"config", std::move(config)}};
}

bool Desk::matches_scope(const Json& result, const std::string& project) const {
    const auto& thread = result.at("thread");
    const auto& sandbox = result.at("sandbox");
    const auto& cwd = project.empty() ? work : project;
    if (thread.at("ephemeral") != project.empty() || thread.at("canAcceptDirectInput") != true ||
        thread.at("cwd") != cwd || result.at("cwd") != cwd || sandbox.at("networkAccess") != false)
        return false;
    if (project.empty()) {
        return thread.at("environments") == Json::array() && result.at("approvalPolicy") == "never" &&
               sandbox.at("type") == "readOnly";
    }
    return result.at("runtimeWorkspaceRoots") == Json::array({project}) &&
           thread.at("environments") == environment(project) &&
           result.at("approvalPolicy") == "on-request" && result.at("approvalsReviewer") == "user" &&
           sandbox.at("type") == "workspaceWrite" && sandbox.at("writableRoots") == Json::array() &&
           sandbox.at("excludeTmpdirEnvVar") == true && sandbox.at("excludeSlashTmp") == true;
}

void Desk::refresh_projects() {
    if (account != "ready" || projects.loading || loading_project) return;
    projects = {{}, {}, {}, true, projects.revision + 1};
    request("config/read", {{"includeLayers", true}});
}

void Desk::request_projects(const std::string& cursor) {
    Json params{{"currentAccountOnly", true}, {"sortKey", "updated_at"}, {"limit", 50},
                {"modelProviders", Json::array()}, {"sourceKinds", Json::array({"vscode"})}};
    if (!cursor.empty()) params["cursor"] = cursor;
    request("thread/list", std::move(params));
}

Result Desk::resume_project(const std::string& id, ProjectTools tools) {
    if (account != "ready") return {false, "Sign in with ChatGPT to get started."};
    if (loading_project) return {false, "A conversation is already opening."};
    if (current_thread().starting || current_thread().running) return {false, "Wait for the response or stop the turn."};
    if (!id.empty()) {
        for (size_t i = 0; i < conversations.size(); ++i) {
            if (conversations[i].thread_id == id && !conversations[i].project.empty()) return act("focus", i + 1);
        }
    }
    if (projects.loading) return {false, "Wait for saved conversations to load."};
    if (conversations.size() == QUEUE_THREADS) return {false, "This window can hold up to eight conversations."};
    auto saved = std::ranges::find(projects.saved, id, &SavedProject::id);
    if (saved == projects.saved.end()) return {false, "Refresh saved conversations and choose one from the list."};
    if (auto problem = project_problem(saved->path); !problem.empty()) return {false, problem};

    auto& c = loading_project.emplace();
    c.thread_id = saved->id;
    c.project = saved->path;
    c.title = saved->title;
    c.project_tools = tools;
    auto params = thread_options(c);
    params.erase("environments");
    params.erase("ephemeral");
    params["threadId"] = c.thread_id;
    params["excludeTurns"] = true;
    params["initialTurnsPage"] = history_options();
    request("thread/resume", std::move(params));
    projects.error.clear();
    ++projects.revision;
    return {};
}

void Desk::read_history_page(const Json& page) {
    auto& c = *loading_project;
    for (const auto& turn : page.at("data").get_ref<const Json::array_t&>()) {
        auto id = turn.at("id").get<std::string>();
        const auto& root = turn.at("rootTurnId");
        const auto& status = turn.at("status");
        if (id.empty() || turn.at("itemsView") != "full" ||
            (status != "completed" && status != "interrupted" && status != "failed") ||
            !c.project_turns.emplace(id, root.is_null() ? id : root.get<std::string>()).second)
            throw InvalidProjectData{};
        for (const auto& item : turn.at("items").get_ref<const Json::array_t&>()) saved_item(c, item);
        if (status == "failed") c.add({"system", "Saved turn failed.", ""});
        if (status == "interrupted") c.add({"system", "Saved turn was interrupted.", ""});
    }
    auto cursor = next_cursor(page);
    if (!cursor.empty()) {
        auto params = history_options();
        params["threadId"] = c.thread_id;
        params["cursor"] = std::move(cursor);
        return request("thread/turns/list", std::move(params));
    }

    if (!project_problem(c.project).empty()) throw InvalidProjectData{};
    auto ready = std::move(c);
    loading_project.reset();
    auto result = open(std::move(ready));
    if (!result.accepted) projects.error = notice = result.notice;
    ++projects.revision;
}

void Desk::project_reply(const Request& pending, const Json& frame) {
    const auto& method = pending.method;
    try {
        if (method == "config/read") {
            projects.defaults = private_defaults(frame.at("result"), profile);
            ++projects.revision;
            return request_projects({});
        }
        if (method == "thread/list") {
            const auto& page = frame.at("result");
            for (const auto& thread : page.at("data").get_ref<const Json::array_t&>()) {
                if (!project_root(thread) || thread.at("canAcceptDirectInput") == false) continue;
                auto id = thread.at("id").get<std::string>();
                if (id.empty() || !thread.at("updatedAt").is_number_integer()) throw InvalidProjectData{};
                auto slot = std::ranges::find(conversations, id, &Conversation::thread_id);
                if (slot == conversations.end() && thread.at("status").at("type") != "notLoaded") continue;
                if (std::ranges::find(projects.saved, id, &SavedProject::id) != projects.saved.end()) continue;
                auto path = thread.at("cwd").get<std::string>();
                std::string title;
                if (!thread.at("name").is_null()) title = thread.at("name").get<std::string>();
                if (title.empty()) title = thread.at("preview").get<std::string>();
                if (title.empty()) title = std::filesystem::path(path).filename().string();
                if (slot != conversations.end()) {
                    if (!slot->project.empty() && slot->project == path) slot->title = std::move(title);
                    continue;
                }
                projects.saved.push_back({std::move(id), std::move(path), std::move(title), thread.at("updatedAt").get<std::int64_t>()});
            }
            auto cursor = next_cursor(page);
            ++projects.revision;
            if (!cursor.empty()) return request_projects(cursor);
            projects.loading = false;
            return;
        }

        if (!loading_project) return;
        const auto& c = *loading_project;
        if (method == "thread/resume") {
            // A loaded thread may ignore new tool choices, even if its history subsequently fails to load.
            std::erase_if(projects.saved, [&](const auto& saved) { return saved.id == c.thread_id; });
            ++projects.revision;
        }
        if (pending.slot != selected || account != "ready") throw InvalidProjectData{};
        const auto& result = frame.at("result");
        if (method == "thread/turns/list") return read_history_page(result);
        const auto& thread = result.at("thread");
        if (thread.at("id") != c.thread_id || !project_root(thread) || thread.at("status").at("type") != "idle" ||
            !matches_scope(result, c.project) || (result.contains("historyWindow") && !result.at("historyWindow").is_null()))
            throw InvalidProjectData{};
        return read_history_page(result.at("initialTurnsPage"));
    } catch (const Json::exception&) {
        // A bad project response must not disconnect unrelated open conversations.
    } catch (const InvalidProjectData&) {
    }

    ++projects.revision;
    if (method == "config/read") {
        projects.error = "Couldn’t read private project defaults. Both options are off.";
        return request_projects({});
    }
    if (method == "thread/list") {
        projects.loading = false;
        projects.saved.clear();
        projects.error = "Couldn’t load saved conversations. Refresh to try again.";
        return;
    }
    loading_project.reset();
    projects.error = notice = "Couldn’t verify the project or load its history. Reopen Cooldex before trying again.";
}
} // namespace cooldex
