#include "desk.h"

#include <filesystem>
#include <stdexcept>
#include <utility>

namespace {
using namespace cooldex;
const auto folder = std::filesystem::canonical(std::filesystem::current_path()).string();

void check(bool condition, const char* message) {
    if (!condition) throw std::runtime_error(message);
}

Json next(Desk& desk, const char* method) {
    auto frames = desk.take_output();
    check(frames.size() == 1 && frames.front().at("method") == method, method);
    return std::move(frames.front());
}

void reply(Desk& desk, const Json& rpc, const Json& result) {
    desk.receive({{"id", rpc.at("id")}, {"result", result}});
}

Desk connected() {
    Desk desk("/private/profile", "/empty", [] { return ""; }, [] {}, [] { return true; });
    reply(desk, next(desk, "initialize"), {{"codexHome", "/private/profile"}});
    reply(desk, desk.take_output().at(1), {{"account", {{"type", "chatgpt"}}}});
    return desk;
}

Json record(const std::string& id) {
    return {{"id", id}, {"name", nullptr}, {"preview", "Shared title"}, {"cwd", folder}, {"updatedAt", 123},
            {"source", "vscode"}, {"originator", "cooldex"}, {"parentThreadId", nullptr},
            {"status", {{"type", "notLoaded"}}}, {"canAcceptDirectInput", nullptr}, {"ephemeral", false}};
}

Json layer(Json agents, const std::string& web) {
    return {{"name", {{"type", "user"}, {"profile", nullptr}, {"file", "/private/profile/config.toml"}}},
            {"config", {{"features", {{"multi_agent_v2", std::move(agents)}, {"standalone_web_search", true}}}, {"web_search", web}}}};
}

Json list(Desk& desk, const Json& layers) {
    desk.refresh_projects();
    auto config = next(desk, "config/read");
    check(config.at("params") == Json{{"includeLayers", true}}, "no workspace config");
    reply(desk, config, {{"layers", layers}, {"config", layer(true, "live").at("config")}});
    return next(desk, "thread/list");
}

void defaults() {
    auto desk = connected();
    auto cli = layer(true, "live");
    cli["name"]["file"] = "/cli/config.toml";
    auto named = layer(true, "live");
    named["name"]["profile"] = "named";
    auto disabled = layer(true, "live");
    disabled["disabledReason"] = "disabled";
    auto flags = layer(true, "live");
    flags["name"] = {{"type", "sessionFlags"}};
    const Json empty{{"data", Json::array()}, {"nextCursor", nullptr}};
    reply(desk, list(desk, Json::array({cli, named, disabled, flags, layer(false, "cached")})), empty);
    const auto& library = desk.library();
    check(!library.defaults.web && !library.defaults.subagents && library.error.empty(), "only enabled base settings count");
    reply(desk, list(desk, Json::array({layer(true, "disabled")})), empty);
    check(!library.defaults.web && library.defaults.subagents, "explicit boolean");
    reply(desk, list(desk, Json::array({layer({{"enabled", "true"}}, "live")})), empty);
    check(!library.defaults.web && !library.defaults.subagents && !library.error.empty(), "malformed config fails closed");
    desk.refresh_projects();
    desk.receive({{"id", next(desk, "config/read").at("id")}, {"error", {{"code", -32603}}}});
    reply(desk, next(desk, "thread/list"), {{"data", Json::array({record("a")})}, {"nextCursor", nullptr}});
    check(!library.error.empty() && library.saved.size() == 1 && !library.loading, "config failure does not hide saved work");
}

Json page(const char* id, Json items, Json cursor = nullptr) {
    Json turn{{"id", id}, {"rootTurnId", id}, {"status", "completed"}, {"itemsView", "full"}, {"items", std::move(items)}};
    return {{"data", Json::array({turn})}, {"nextCursor", std::move(cursor)}};
}

Json resumed(Json history) {
    auto thread = record("b");
    const auto roots = Json::array({folder});
    thread["status"]["type"] = "idle";
    thread["canAcceptDirectInput"] = true;
    thread["environments"] = Json::array({{{"environmentId", "local"}, {"cwd", folder}, {"runtimeWorkspaceRoots", roots}}});
    return {{"thread", thread}, {"cwd", folder}, {"runtimeWorkspaceRoots", roots},
            {"approvalPolicy", "on-request"}, {"approvalsReviewer", "user"},
            {"sandbox", {{"type", "workspaceWrite"}, {"networkAccess", false}, {"writableRoots", Json::array()},
                         {"excludeSlashTmp", true}, {"excludeTmpdirEnvVar", true}}}, {"initialTurnsPage", std::move(history)}};
}

void browse_and_resume() {
    auto desk = connected();
    auto first = list(desk, Json::array({layer({{"enabled", true}}, "live")}));
    const auto& filters = first.at("params");
    check(filters.at("currentAccountOnly") == true && filters.at("sourceKinds") == Json::array({"vscode"}) &&
          filters.at("modelProviders") == Json::array() && filters.at("sortKey") == "updated_at", "private recent roots");
    auto rows = Json::array({record("a")});
    for (const auto& [key, value] : Json::object_t{{"source", "cli"}, {"originator", "other"}, {"ephemeral", true},
             {"status", {{"type", "idle"}}}, {"canAcceptDirectInput", false}, {"parentThreadId", "a"}}) {
        auto excluded = record(key);
        excluded[key] = value;
        rows.push_back(excluded);
    }
    reply(desk, first, {{"data", rows}, {"nextCursor", "opaque:list"}});
    auto second = next(desk, "thread/list");
    check(second.at("params").at("cursor") == "opaque:list" && desk.library().loading, "library pagination");
    reply(desk, second, {{"data", Json::array({record("a"), record("b")})}, {"nextCursor", nullptr}});
    const auto& library = desk.library();
    check(library.defaults.web && library.defaults.subagents && !library.loading && library.saved.size() == 2 &&
          library.saved[1].id == "b" && library.saved[1].updated == 123, "same folder and title are distinct by ID");
    check(!desk.resume_project("unknown", {}).accepted && desk.resume_project("b", {}).accepted, "listed IDs only");
    auto request = next(desk, "thread/resume");
    const auto& params = request.at("params");
    check(params.at("threadId") == "b" && params.at("excludeTurns") == true && !params.contains("history") &&
          !params.contains("path") && !params.contains("ephemeral") && !params.contains("environments") &&
          params.at("initialTurnsPage").at("sortDirection") == "asc" && params.at("initialTurnsPage").at("itemsView") == "full" &&
          !params.at("config").contains("web_search") && !params.at("config").contains("features.multi_agent_v2"), "exact cold resume and opt-out");
    Json user{{"type", "userMessage"}, {"clientId", "cooldex-1"}, {"content", Json::array({{{"type", "text"}, {"text", "  hello\n"}}})}};
    Json command{{"type", "commandExecution"}, {"id", "cmd"}, {"cwd", folder}, {"command", "example"},
                 {"aggregatedOutput", "result\n"}, {"status", "completed"}, {"exitCode", 0}};
    Json patch{{"type", "fileChange"}, {"id", "patch"}, {"status", "failed"},
               {"changes", Json::array({{{"path", "f"}, {"kind", {{"type", "update"}}}, {"diff", "-a\n+b"}}})}};
    reply(desk, request, resumed(page("start", Json::array({user, command, patch}), "opaque:history")));
    check(desk.current() == 1 && desk.resuming() && !desk.act("send", 1, "not yet").accepted, "no partial attachment");
    auto more = next(desk, "thread/turns/list");
    auto expected = params.at("initialTurnsPage");
    expected["threadId"] = "b";
    expected["cursor"] = "opaque:history";
    check(more.at("params") == expected, "chronological continuation");
    Json web{{"type", "webSearch"}, {"query", "past query"}, {"action", nullptr},
             {"results", Json::array({{{"url", "https://example.org/"}}})}};
    Json report{{"type", "subAgentActivity"}, {"kind", "started"}, {"agentPath", "/root/helper"}};
    Json wait{{"type", "collabAgentToolCall"}, {"tool", "wait"}, {"status", "completed"}};
    Json answer{{"type", "agentMessage"}, {"text", "réponse"}, {"questions", Json::array({{{"id", "old"}}})}};
    reply(desk, more, page("end", Json::array({web, report, wait, answer, Json{{"type", "unsupported"}}})));
    check(desk.current() == 2 && !desk.resuming() && desk.take_output().empty(), "history alone cannot dispatch");
    const auto& c = desk.threads().at(1);
    const auto& entries = c.entries;
    check(entries.size() == 7 && entries[0].text == "  hello\n" && entries[1].text.substr(entries[1].output_start) == "result\n" &&
          entries[2].status == "Failed" && entries[2].files.size() == 1 && entries[3].text.find("https://example.org/") != std::string::npos &&
          entries[4].text == "/root/helper" && entries[5].text == "réponse" && entries[6].role == "system", "stored content and ordering");
    check(!c.running_agents() && c.prompts.empty() && c.awaiting_receipt.empty() && c.queued.empty() &&
          !c.project_tools.web && c.project_turns.contains("end") && desk.targets().send, "historical items never become live actions");
    check(desk.act("focus", 1).accepted && desk.resume_project("b", {true, true}).accepted &&
          desk.current() == 2 && !c.project_tools.web && desk.take_output().empty(), "refocus keeps original choices");
    check(desk.act("send", 2, "continue").accepted && next(desk, "turn/start").at("params").at("threadId") == "b", "continue exact thread");
}

void resumed_child_rejection() {
    for (bool errorFirst : {false, true}) {
        auto desk = connected();
        reply(desk, list(desk, Json::array()), {{"data", Json::array({record("b")})}, {"nextCursor", nullptr}});
        check(desk.resume_project("b", {.subagents = true}).accepted, "resume with subagents");
        Json child{{"type", "subAgentActivity"}, {"kind", "started"}, {"id", "old"},
                   {"agentThreadId", "child"}, {"agentPath", "/root/reader"}};
        reply(desk, next(desk, "thread/resume"), resumed(page("old", Json::array({child}))));
        const auto& c = desk.threads().at(1);
        check(c.agents.empty() && c.entries.size() == 1, "history must not create a live child");
        check(desk.act("send", 2, "follow up").accepted, "contact the restored child");
        reply(desk, next(desk, "turn/start"), {{"turn", {{"id", "new"}, {"rootTurnId", "new"}, {"status", "inProgress"}}}});
        child.update({{"kind", "interacted"}, {"id", "note"}});
        Json failure{{"method", "error"}, {"params", {{"threadId", "child"}, {"turnId", "rejected"}, {"willRetry", false}}}};
        if (errorFirst) desk.receive(failure);
        desk.receive({{"method", "item/completed"}, {"params", {{"threadId", "b"}, {"turnId", "new"}, {"item", child}}}});
        if (!errorFirst) {
            check(c.entries.size() == 2 && !c.running_agents(), "a message alone cannot start a child");
            desk.receive(failure);
        }
        check(c.entries.size() == 3 && c.entries[0].status == "Reported: started" &&
              c.entries[2].text == "/root/reader" && c.entries[2].status == "Failed" && !c.running_agents(),
              "first rejected follow-up was lost after cold resume");
    }
}

void refreshed_titles() {
    auto desk = connected();
    reply(desk, list(desk, Json::array()), {{"data", Json::array({record("b")})}, {"nextCursor", nullptr}});
    check(desk.resume_project("b", {true, false}).accepted, "open the saved project");
    reply(desk, next(desk, "thread/resume"), resumed(page("first", Json::array())));
    auto cold = record("a");
    cold["name"] = "Named project";
    auto warm = record("b");
    warm["status"]["type"] = "idle";
    warm["canAcceptDirectInput"] = true;
    warm["preview"] = "First prompt";
    reply(desk, list(desk, Json::array()), {{"data", Json::array({cold, warm})}, {"nextCursor", nullptr}});
    const auto& open = desk.threads().at(1);
    const auto& saved = desk.library().saved;
    check(open.title == "First prompt" && saved.size() == 1 && saved.front().id == "a" &&
          saved.front().title == "Named project", "same-folder projects use their own service titles");
    warm["name"] = "Renamed project";
    auto wrong = warm;
    wrong["cwd"] = "/other";
    wrong["name"] = "Unrelated";
    reply(desk, list(desk, Json::array()), {{"data", Json::array({warm, wrong})}, {"nextCursor", nullptr}});
    check(open.title == "Renamed project" && open.project_tools.subagents && desk.current() == 2 &&
          desk.threads().size() == 2 && saved.empty() && desk.take_output().empty(), "only refresh the matching open title");
}

void failure_isolation() {
    for (auto problem : {"scope", "identity", "busy", "history"}) {
        auto desk = connected();
        reply(desk, list(desk, Json::array()), {{"data", Json::array({record("b")})}, {"nextCursor", nullptr}});
        check(desk.resume_project("b", {}).accepted, "request resume");
        auto result = resumed(page("first", Json::array(), "next"));
        std::string failure = problem;
        if (failure == "scope") result["sandbox"]["networkAccess"] = true;
        if (failure == "identity") result["thread"]["id"] = "other";
        if (failure == "busy") result["thread"]["status"]["type"] = "active";
        auto revision = desk.library().revision;
        reply(desk, next(desk, "thread/resume"), result);
        if (failure == "history") desk.receive({{"id", next(desk, "thread/turns/list").at("id")}, {"error", {{"code", -32603}}}});
        check(!desk.resuming() && desk.current() == 1 && desk.threads().size() == 1 && desk.targets().send &&
              desk.library().revision > revision && !desk.library().error.empty() && !desk.message().empty() &&
              !desk.resume_project("b", {}).accepted && desk.take_output().empty(), "fail closed without reconfiguring a warm thread");
    }
}
} // namespace

int main() {
    defaults();
    browse_and_resume();
    resumed_child_rejection();
    refreshed_titles();
    failure_isolation();
}
