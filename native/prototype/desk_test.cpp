#include "desk.h"

#include <algorithm>
#include <filesystem>
#include <iostream>
#include <stdexcept>
#include <utility>

namespace {
using namespace cooldex;

void check(bool ok, const char* message) {
    if (!ok) throw std::runtime_error(message);
}

void respond(Desk& desk, const Json& rpc, const Json& result) {
    desk.receive({{"id", rpc.at("id")}, {"result", result}});
}

void reject(Desk& desk, const Json& rpc, int code) {
    desk.receive({{"id", rpc.at("id")}, {"error", {{"code", code}, {"message", "fixture"}}}});
}

Json next(Desk& desk, const char* method) {
    auto frames = desk.take_output();
    check(frames.size() == 1 && frames[0].at("method") == method, method);
    return std::move(frames[0]);
}

Desk connect(bool signed_in = true, std::function<std::string()> blocker = [] { return ""; },
             std::function<void()> stop = [] {}) {
    Desk desk("/private/profile", "/empty", std::move(blocker), std::move(stop), [] { return true; });
    auto init = next(desk, "initialize");
    check(init.at("params").at("capabilities").at("experimentalApi") == true, "environment selection");
    check(!desk.act("send", 1, "early").accepted, "no unauthenticated send");
    respond(desk, init, {{"codexHome", "/private/profile"}});
    auto frames = desk.take_output();
    check(frames.size() == 2 && frames[0].at("method") == "initialized" &&
          frames[1].at("method") == "account/read" && frames[1].at("params").at("refreshToken") == false,
          "initialize before account");
    respond(desk, frames[1], {{"account", signed_in ? Json{{"type", "chatgpt"}} : Json(nullptr)}});
    return desk;
}

Json thread(std::string id) {
    return {
        {"thread", {{"id", std::move(id)}, {"ephemeral", true}, {"canAcceptDirectInput", true},
                    {"cwd", "/empty"}, {"environments", Json::array()}}},
        {"cwd", "/empty"}, {"approvalPolicy", "never"},
        {"sandbox", {{"type", "readOnly"}, {"networkAccess", false}}}
    };
}

Json send_first(Desk& desk, const std::string& text, const std::string& id = "alpha") {
    check(desk.act("send", desk.current(), text).accepted, "first send");
    auto start = next(desk, "thread/start");
    check(start.at("params").at("environments") == Json::array() &&
          start.at("params").at("ephemeral") == true && !start.at("params").contains("config"),
          "isolated chat has no project overrides");
    respond(desk, start, thread(id));
    auto turn = next(desk, "turn/start");
    check(turn.at("params").at("threadId") == id && turn.at("params").at("input").size() == 1 &&
          turn.at("params").at("input").at(0).at("text") == text, "literal input and selected conversation");
    return turn;
}

void admit(Desk& desk, const Json& request, const char* id) {
    respond(desk, request, {{"turn", {{"id", id}, {"rootTurnId", id}, {"status", "inProgress"}}}});
}

void item(Desk& desk, const char* turn, const Json& data, const char* kind = "item/completed") {
    desk.receive({{"method", kind}, {"params", {{"threadId", "alpha"}, {"turnId", turn}, {"item", data}}}});
}

void terminal(Desk& desk, const char* id, const char* status) {
    desk.receive({{"method", "turn/completed"},
                  {"params", {{"threadId", "alpha"}, {"turn", {{"id", id}, {"status", status}}}}}});
}

void login() {
    bool stopped = false;
    Desk wrong("/mine", "/empty", [] { return ""; }, [&] { stopped = true; }, [] { return true; });
    respond(wrong, next(wrong, "initialize"), {{"codexHome", "/another"}});
    check(stopped && wrong.auth() == Auth::Offline && wrong.take_output().empty(), "wrong profile retires transport");
    auto occupied = connect(false, [] { return "port busy"; });
    check(!occupied.act("login", 1).accepted && occupied.take_output().empty(), "occupied callback port");
    auto desk = connect(false);
    check(desk.auth() == Auth::SignedOut && !desk.act("copyLink", 1).accepted && desk.take_output().empty(), "no automatic login");
    check(desk.act("login", 1).accepted && !desk.act("login", 1).accepted, "one explicit login");
    auto start = next(desk, "account/login/start");
    check(start.at("params") == Json{{"type", "chatgpt"}}, "managed ChatGPT");
    const std::string url = "https://auth.openai.com/oauth/authorize?fixture=1&redirect_uri=http%3A%2F%2Flocalhost";
    respond(desk, start, {{"type", "chatgpt"}, {"loginId", "L"}, {"authUrl", url}});
    check(desk.can_copy_login() && desk.take_login_copy() == url && desk.take_login_copy().empty(), "copy exactly once at start");
    check(desk.act("copyLink", 1).accepted && desk.take_login_copy() == url && desk.take_output().empty(), "copy the same link without an RPC");
    Json completed = {{"method", "account/login/completed"}, {"params", {{"loginId", "old"}, {"success", true}}}};
    desk.receive(completed);
    check(desk.auth() == Auth::Waiting && desk.take_login_copy().empty() && desk.take_output().empty(), "ignore stale login");
    desk.act("copyLink", 1);
    completed["params"]["loginId"] = "L";
    desk.receive(completed);
    check(!desk.can_copy_login() && desk.take_login_copy().empty() && !desk.act("copyLink", 1).accepted, "settlement retires pending copy");
    check(!desk.act("send", 1, "early").accepted, "confirmation still needed");
    respond(desk, next(desk, "account/read"), {{"account", {{"type", "chatgpt"}}}});
    check(desk.auth() == Auth::Ready, "read-back confirms account");
}

void cancel() {
    auto desk = connect(false);
    desk.act("login", 1);
    respond(desk, next(desk, "account/login/start"),
            {{"type", "chatgpt"}, {"loginId", "first"}, {"authUrl", "https://auth.openai.com.invalid/oauth/authorize?q"}});
    check(!desk.can_copy_login() && desk.take_login_copy().empty(), "never copy an invalid origin");
    auto cancel = next(desk, "account/login/cancel");
    check(cancel.at("params").at("loginId") == "first", "cancel the correct login");
    reject(desk, cancel, -32603);
    check(!desk.can_copy_login() && !desk.act("copyLink", 1).accepted, "failed cancel cannot expose a rejected link");
    check(desk.act("cancel", 1).accepted, "retry cancellation");
    respond(desk, next(desk, "account/login/cancel"), {{"status", "canceled"}});
    respond(desk, next(desk, "account/read"), {{"account", nullptr}});
    desk.act("login", 1);
    const std::string url = "https://auth.openai.com/oauth/authorize?fixture=2";
    respond(desk, next(desk, "account/login/start"),
            {{"type", "chatgpt"}, {"loginId", "second"}, {"authUrl", url}});
    check(desk.act("cancel", 1).accepted && !desk.can_copy_login() && desk.take_login_copy().empty(), "cancel before copy");
    reject(desk, next(desk, "account/login/cancel"), -32603);
    check(desk.can_copy_login() && desk.take_login_copy().empty(), "failed cancel does not overwrite clipboard");
    check(desk.act("copyLink", 1).accepted && desk.take_login_copy() == url, "manual copy after failed cancel");
    desk.act("cancel", 1);
    cancel = next(desk, "account/login/cancel");
    desk.receive({{"method", "account/login/completed"}, {"params", {{"loginId", "second"}, {"success", false}}}});
    respond(desk, cancel, {{"status", "notFound"}});
    respond(desk, next(desk, "account/read"), {{"account", nullptr}});
    check(desk.auth() == Auth::SignedOut && desk.take_output().empty(), "racing cancellation settles once");
    check(desk.act("login", 1).accepted, "fresh login");
    respond(desk, next(desk, "account/login/start"),
            {{"type", "chatgpt"}, {"loginId", "third"}, {"authUrl", url + "b"}});
    check(desk.take_login_copy() == url + "b", "fresh login supplies a new link");
    desk.act("copyLink", 1);
    desk.disconnect("EOF");
    check(!desk.can_copy_login() && desk.take_login_copy().empty(), "disconnect retires pending link");
}

void isolation() {
    for (auto environments : {Json(nullptr), Json::array({"local"})}) {
        auto desk = connect();
        desk.act("send", 1, "must stay local");
        auto result = thread("alpha");
        result["thread"]["environments"] = environments;
        respond(desk, next(desk, "thread/start"), result);
        check(desk.auth() == Auth::Offline && desk.take_output().empty(), "no prompt before policy read-back");
        auto restored = desk.take_restored();
        check(restored.size() == 1 && restored[0].text == "must stay local" &&
              desk.threads()[0].entries.front().status == "Returned", "scope failure returns the unsent prompt");
    }
    auto blocked = connect();
    check(blocked.act("send", 1, "never written").accepted, "prepare first send");
    respond(blocked, next(blocked, "thread/start"), thread("alpha"));
    check(!blocked.flush_output([](const Json& frame) {
        check(frame.at("method") == "turn/start", "the writer refused the prompt, not the handshake");
        return false;
    }), "failed first write leaves the frame with Desk");
    blocked.disconnect("EOF");
    auto edits = blocked.take_restored();
    check(edits.size() == 1 && edits.front().text == "never written" && blocked.take_output().empty() &&
          blocked.take_restored().empty(), "return a completely unwritten prompt once");

    auto desk = connect();
    auto pending = send_first(desk, "prompt");
    desk.receive({{"id", pending.at("id")}, {"method", "item/commandExecution/requestApproval"}});
    auto decline = desk.take_output();
    check(decline.size() == 1 && decline[0].at("result").at("decision") == "decline", "never approve");
    desk.receive({{"id", "other"}, {"method", "unrecognized/callback"}});
    auto error = desk.take_output();
    check(error.size() == 1 && error[0].at("id") == "other" &&
          error[0].at("error").at("code") == -32601, "refuse unsupported callback");
    admit(desk, pending, "real");
    check(desk.threads()[0].running, "overlapping server IDs do not consume client requests");
    check(desk.act("steer", 1, "stay isolated", desk.threads()[0].running).accepted &&
          next(desk, "turn/steer").at("params").at("expectedTurnId") == "real", "isolated chat steers its own turn");
}

Desk project(bool extra_root = false, ProjectTools tools = {}) {
    auto desk = connect();
    const auto path = std::filesystem::canonical(std::filesystem::current_path()).string();
    check(desk.open_project(path, tools).accepted && desk.current() == 2 &&
          desk.threads()[0].project.empty() && desk.threads()[1].project == path, "project is a new slot");
    check(desk.act("send", 2, "inspect changes").accepted, "project send");
    auto start = next(desk, "thread/start");
    const auto& params = start.at("params");
    const auto& config = params.at("config");
    check(config.contains("features.multi_agent_v2") == tools.subagents &&
          (!tools.subagents || config.at("features.multi_agent_v2") == Json{{"enabled", true}, {"tool_namespace", "agents"}}),
          "project subagent permission and fork tool namespace");
    check(config.contains("web_search") == tools.web && config.contains("features.standalone_web_search") == tools.web &&
          (!tools.web || (config.at("web_search") == "live" && config.at("features.standalone_web_search") == true)),
          "project search permission");
    Json roots = Json::array({path});
    Json local = Json::array({{{"environmentId", "local"}, {"cwd", path}, {"runtimeWorkspaceRoots", roots}}});
    check(params.at("cwd") == path && params.at("runtimeWorkspaceRoots") == roots &&
          params.at("environments") == local && params.at("ephemeral") == false &&
          params.at("sandbox") == "workspace-write" && params.at("approvalPolicy") == "on-request" &&
          params.at("approvalsReviewer") == "user" && config.at("projects").at(path).at("trust_level") == "untrusted" &&
          config.at("sandbox_workspace_write.network_access") == false &&
          config.at("sandbox_workspace_write.exclude_tmpdir_env_var") == true &&
          config.at("sandbox_workspace_write.exclude_slash_tmp") == true &&
          start.dump().find("inspect changes") == std::string::npos, "restricted project before input");
    Json result{
        {"thread", {{"id", "alpha"}, {"ephemeral", false}, {"canAcceptDirectInput", true},
                    {"cwd", path}, {"environments", local}}},
        {"cwd", path}, {"runtimeWorkspaceRoots", roots}, {"approvalPolicy", "on-request"}, {"approvalsReviewer", "user"},
        {"sandbox", {{"type", "workspaceWrite"}, {"networkAccess", false}, {"writableRoots", Json::array()},
                     {"excludeTmpdirEnvVar", true}, {"excludeSlashTmp", true}}}
    };
    if (extra_root) result["sandbox"]["writableRoots"].push_back("/extra");
    respond(desk, start, result);
    if (extra_root) {
        check(desk.auth() == Auth::Offline && desk.take_output().empty(), "extra write root blocks input");
        return desk;
    }
    auto turn = next(desk, "turn/start");
    check(turn.at("params").at("threadId") == "alpha" &&
          turn.at("params").at("input").at(0).at("text") == "inspect changes", "project input after read-back");
    admit(desk, turn, "run");
    return desk;
}

void child_turn(Desk& desk, const char* id, const char* status, const char* root = "run", const char* thread = "child") {
    Json turn{{"id", id}, {"rootTurnId", root}, {"status", status}};
    desk.receive({{"method", turn["status"] == "inProgress" ? "turn/started" : "turn/completed"},
                  {"params", {{"threadId", thread}, {"turn", turn}}}});
}

void project_activity() {
    auto desk = project(false, {.subagents = true, .web = true});
    const auto& c = desk.threads()[1];
    Json spawn{{"type", "subAgentActivity"}, {"kind", "started"}, {"id", "spawn"},
               {"agentThreadId", "child"}, {"agentPath", "/root/leitor"}, {"model", "gpt-5.4"}};
    item(desk, "run", spawn, "item/started");
    item(desk, "run", spawn);
    check(c.entries.size() == 2 && c.running_agents() == 1, "spawn completion is not child completion");
    child_turn(desk, "one", "inProgress");
    check(c.entries.size() == 2 && c.entries[1].text.find("/root/leitor") != std::string::npos &&
          c.entries[1].status == "Running", "one named running child");

    Json search{{"type", "webSearch"}, {"id", "job"}, {"query", ""}, {"action", nullptr}, {"results", nullptr}};
    item(desk, "run", search, "item/started");
    check(desk.activity() == Activity::Tool, "foreground search drives the cart");
    auto child_item = [&](const char* phase, Json payload) {
        desk.receive({{"method", phase}, {"params", {{"threadId", "child"}, {"turnId", "one"}, {"item", payload}}}});
    };
    child_item("item/started", search);
    child_item("item/completed", {{"type", "agentMessage"}, {"id", "answer"}, {"text", "private child output"}});
    check(c.entries.size() == 4, "separate searches and no child answer in parent");
    search["query"] = "ponto ...";
    search["action"] = {{"type", "search"}, {"queries", {"ponto de partida", "última parada"}}};
    search["results"] = Json::array({nullptr, 7, {{"title", 4}}, {{"type", "text_result"}, {"title", "Guia"},
                                       {"url", "https://example.org/rota"}, {"future", true}}});
    item(desk, "run", search);
    check(c.entries[2].text == "ponto de partida\núltima parada\n\nSources:\nGuia\nhttps://example.org/rota" &&
          desk.activity() == Activity::Waiting, "full multi-query and supplied source, not the abbreviated label");
    desk.receive({{"id", 92}, {"method", "item/commandExecution/requestApproval"},
                  {"params", {{"threadId", "child"}, {"turnId", "one"}, {"itemId", "cmd"},
                              {"command", "ls"}, {"cwd", c.project}, {"availableDecisions", {"accept", "cancel"}}}}});
    check(c.prompts.empty() && desk.take_output() == std::vector<Json>{{{"id", 92}, {"result", {{"decision", "cancel"}}}}},
          "child authority is not a parent approval");

    terminal(desk, "run", "interrupted");
    check(c.running_agents() == 1 && desk.activity() == Activity::Stopped, "interrupt targets only the parent");
    desk.take_changes();
    check(desk.act("focus", 1).accepted, "park while child works");
    search["action"] = {{"type", "openPage"}, {"url", "https://example.org/filho"}};
    search["results"] = nullptr;
    child_item("item/completed", search);
    child_turn(desk, "one", "completed");
    spawn.update({{"kind", "completed"}, {"id", "done"}});
    item(desk, "run", spawn);
    check(c.entries[3].text == "/root/leitor\nhttps://example.org/filho\n\nNo sources reported." &&
          c.entries[1].status == "Completed" && !c.running_agents(), "late attributed child result with no fabricated sources");
    check(desk.threads()[0].entries.empty() && desk.take_changes().empty() && desk.take_output().empty(),
          "parked changes stay out of the current chat");
    check(desk.act("focus", 2).accepted && desk.take_changes().at(3), "pending replacement delivered upon return");
}

void child_identity() {
    auto desk = project(false, {.subagents = true});
    const auto& c = desk.threads()[1];
    child_turn(desk, "foreign", "inProgress", "another-project");
    check(c.entries.size() == 1 && c.running_agents() == 0, "ignore unrelated root");
    child_turn(desk, "first", "inProgress");
    Json activity{{"type", "subAgentActivity"}, {"kind", "started"}, {"id", "spawn"},
                  {"agentThreadId", "child"}, {"agentPath", "/root/leitor"}};
    item(desk, "run", activity);
    child_turn(desk, "first", "failed");
    check(c.entries.at(1).text == "/root/leitor" && c.entries[1].status == "Failed" && !c.running_agents(),
          "late path metadata and actual child failure");
    activity.update({{"kind", "interacted"}, {"id", "note"}});
    item(desk, "run", activity);
    check(!c.running_agents(), "sending a message does not prove a follow-up started");
    child_turn(desk, "second", "inProgress");
    child_turn(desk, "first", "failed");
    activity.update({{"kind", "interrupted"}, {"id", "stop"}});
    item(desk, "run", activity);
    check(c.running_agents() == 1 && c.entries.at(2).status == "Running", "each child run owns its terminal state");
    desk.disconnect("EOF");
    check(c.lost_work && !c.running_agents() && c.entries[1].status == "Failed" && c.entries[2].status == "Unconfirmed",
          "only unresolved work loses confirmation");
}

void rejected_child() {
    for (bool named : {false, true}) {
        auto desk = project(false, {.subagents = true});
        const auto& c = desk.threads()[1];
        Json spawn{{"type", "subAgentActivity"}, {"kind", "started"}, {"id", "spawn"},
                   {"agentThreadId", "child"}, {"agentPath", "/root/reader"}};
        Json error{{"method", "error"}, {"params", {{"threadId", "child"}, {"turnId", "first"},
                   {"willRetry", true}, {"error", {{"message", "fixture"}}}}}};
        if (named) item(desk, "run", spawn, "item/started");
        desk.receive(error);
        check(c.running_agents() == (named ? 1u : 0u), "a retry is not a terminal or a new launch");
        error["params"]["willRetry"] = false;
        error["params"]["threadId"] = "other";
        desk.receive(error);
        check(c.running_agents() == (named ? 1u : 0u), "another thread cannot end this launch");
        error["params"]["threadId"] = "child";
        desk.receive(error);
        item(desk, "run", spawn);
        check(c.entries.size() == 2 && c.entries[1].status == "Failed" && !c.running_agents(),
              "an admission error without a start ends the exact child launch");
        child_turn(desk, "next", "inProgress");
        desk.receive(error);
        error["params"]["turnId"] = "next";
        desk.receive(error);
        check(c.running_agents() == 1 && c.entries[2].status == "Running", "started follow-up needs its own terminal");
        child_turn(desk, "next", "completed");
        check(!c.running_agents() && c.entries[1].status == "Failed" && c.entries[2].status == "Completed",
              "actual outcomes remain distinct");
    }
}

void child_link_before_name() {
    auto desk = project(false, {.subagents = true});
    const auto& c = desk.threads()[1];
    Json error{{"method", "error"}, {"params", {{"threadId", "child"}, {"turnId", "first"}, {"willRetry", false}}}};
    desk.receive(error);
    child_turn(desk, "next", "inProgress");
    check(c.entries.size() == 3 && c.entries[1].status == "Failed" && c.entries[2].status == "Running",
          "a child start links earlier rejections before the name arrives");
    child_turn(desk, "next", "completed");
    error["params"]["turnId"] = "last";
    desk.receive(error);
    item(desk, "run", {{"type", "subAgentActivity"}, {"kind", "started"}, {"id", "spawn"},
                       {"agentThreadId", "child"}, {"agentPath", "/root/reader"}});
    check(c.entries.size() == 4 && c.entries[1].text == "/root/reader" && c.entries[2].status == "Completed" &&
          c.entries[3].status == "Failed", "a late name updates labels without merging or replaying child outcomes");
}

void rejected_followups() {
    for (bool named : {false, true}) {
        auto desk = project(false, {.subagents = true});
        const auto& c = desk.threads()[1];
        Json spawn{{"type", "subAgentActivity"}, {"kind", "started"}, {"id", "spawn"},
                   {"agentThreadId", "child"}, {"agentPath", "/root/reader"}};
        Json error{{"method", "error"}, {"params", {{"threadId", "child"}, {"turnId", "z"}, {"willRetry", false}}}};
        if (named) {
            item(desk, "run", spawn);
            child_turn(desk, "first", "inProgress");
            child_turn(desk, "first", "completed");
            desk.receive({{"method", "error"}, {"params", {{"threadId", "child"}, {"turnId", "first"}, {"willRetry", false}}}});
        }
        desk.receive(error);
        desk.receive(error);
        error["params"]["turnId"] = "a";
        desk.receive(error);
        if (!named) item(desk, "run", spawn);
        const size_t first = named ? 2 : 1;
        check(c.entries.size() == first + 2 && !c.running_agents() &&
              c.entries[first].status == "Failed" && c.entries[first + 1].status == "Failed",
              named ? "rejected follow-ups after success require distinct rows" : "retain every distinct rejection before the child name");
        const auto& runs = c.agents.at("child").turns;
        check(runs.at("z").entry == first && runs.at("a").entry == first + 1 && runs.at("a").root.empty(),
              "rejections keep listener order without borrowing a root for a follow-up");
        if (named) check(c.entries[1].status == "Completed", "a follow-up cannot replace an earlier success");
    }
}

void buffered_child_start(bool known) {
    auto desk = project(false, {.subagents = true});
    if (known) child_turn(desk, "previous", "completed");
    terminal(desk, "run", "completed");
    check(desk.act("send", 2, "start").accepted, "new project turn");
    auto pending = next(desk, "turn/start");
    item(desk, "new", {{"type", "subAgentActivity"}, {"kind", "started"}, {"agentThreadId", "child"},
                       {"agentPath", "/root/reader"}, {"id", "spawn"}});
    child_turn(desk, "first", "inProgress", "new");
    desk.receive({{"method", "error"}, {"params", {{"threadId", "child"}, {"turnId", "first"}, {"willRetry", false}}}});
    desk.receive({{"method", "error"}, {"params", {{"threadId", "child"}, {"turnId", "later"}, {"willRetry", false}}}});
    admit(desk, pending, "new");
    const auto& c = desk.threads()[1];
    const auto& turns = c.agents.at("child").turns;
    const auto first = turns.at("first").entry;
    const auto later = turns.at("later").entry;
    check(c.running_agents() == 1 && c.entries[first].status == "Running", "a buffered start still requires a terminal");
    check(first < later && c.entries[later].status == "Failed", "a later rejection overtook a buffered start");
    child_turn(desk, "first", "failed", "new");
    check(!c.running_agents() && c.entries[first].status == "Failed", "failed run after a buffered start");
}

void parked_child_rejection() {
    auto desk = project(false, {.subagents = true});
    terminal(desk, "run", "completed");
    desk.receive({{"method", "turn/started"}, {"params", {{"threadId", "alpha"},
                  {"turn", {{"id", "wake"}, {"rootTurnId", "run"}, {"status", "inProgress"}}}}}});
    check(desk.open_project(desk.threads()[1].project, {.subagents = true}).accepted &&
          desk.act("send", 3, "unrelated").accepted, "start another project");
    auto pending = next(desk, "thread/start");
    const auto& parked = desk.threads()[1];
    desk.receive({{"method", "error"}, {"params", {{"threadId", "child"}, {"turnId", "bad"}, {"willRetry", false}}}});
    item(desk, "wake", {{"type", "subAgentActivity"}, {"kind", "started"}, {"agentThreadId", "child"},
                        {"agentPath", "/root/reader"}, {"id", "spawn"}});
    const auto failure = parked.entries.size() - 1;
    check(parked.entries[failure].status == "Failed" && !parked.running_agents(), "rejection must not wait for a different project");
    child_turn(desk, "next", "inProgress");
    child_turn(desk, "next", "completed");
    reject(desk, pending, -32602);
    check(parked.entries[failure].status == "Failed" && parked.entries.at(failure + 1).status == "Completed" &&
          !parked.running_agents(), "another project's reply cannot merge child outcomes");
}

void child_search(Desk& desk, const Json& search, const char* turn = "read", const char* thread = "child") {
    desk.receive({{"method", "item/completed"}, {"params", {{"threadId", thread}, {"turnId", turn}, {"item", search}}}});
}

void unnamed_searches() {
    auto desk = project(false, {.subagents = true, .web = true});
    for (auto thread : {"east", "west"}) {
        child_turn(desk, "read", "inProgress", "run", thread);
        child_search(desk, {{"type", "webSearch"}, {"id", "query"}, {"action", nullptr}, {"query", thread}}, "read", thread);
    }
    child_turn(desk, "read", "completed", "run", "east");
    desk.take_changes();
    for (auto thread : {"west", "east"})
        item(desk, "run", {{"type", "subAgentActivity"}, {"kind", "started"}, {"agentThreadId", thread},
                           {"agentPath", std::string("/root/") + thread}, {"id", thread}});
    const auto& rows = desk.threads()[1].entries;
    const auto changed = desk.take_changes();
    check(rows[2].text.starts_with("/root/east\neast\n") && rows[4].text.starts_with("/root/west\nwest\n") &&
          changed.at(2) && changed.at(4), "late names update only their own live or completed search rows");
}

void delayed_child_search() {
    Json search{{"type", "webSearch"}, {"id", "search"}, {"query", "horários"}, {"action", nullptr},
                {"results", Json::array({{{"title", "Estação"}, {"url", "https://example.org/ride"}}})}};
    for (bool delayed_listener : {false, true}) {
        auto desk = project(false, {.subagents = true, .web = true});
        const auto& c = desk.threads()[1];
        Json launch{{"type", "subAgentActivity"}, {"kind", "started"}, {"id", "spawn"},
                    {"agentThreadId", "child"}, {"agentPath", "/root/reader"}};
        item(desk, "run", launch);
        if (!delayed_listener) child_turn(desk, "read", "inProgress");
        terminal(desk, "run", "completed");
        if (delayed_listener) {
            launch.update({{"kind", "completed"}, {"id", "done"}});
            item(desk, "run", launch);
            child_turn(desk, "read", "inProgress");
            check(!c.running_agents() && c.entries[1].status == "Completed", "delayed stream cannot restart a completed child");
        } else {
            check(desk.act("send", 2, "next").accepted, "new turn while child runs");
            reject(desk, next(desk, "turn/start"), -32603);
            check(c.running_agents() == 1 && !desk.act("send", 2, "retry").accepted, "only delivery is quarantined");
        }
        check(desk.act("focus", 1).accepted, "park project");
        child_search(desk, search);
        child_turn(desk, "read", "completed");
        check(desk.act("focus", 2).accepted && c.entries[1].status == "Completed" &&
              c.entries.back().text == "/root/reader\nhorários\n\nSources:\nEstação\nhttps://example.org/ride" &&
              c.offline == !delayed_listener && desk.take_output().empty(), "late source and outcome belong to the prior turn");
        desk.disconnect("EOF");
        check(!c.lost_work && c.entries[1].status == "Completed", "a known outcome survives loss");
    }
}

void delayed_child_outcomes() {
    auto desk = project(false, {.subagents = true, .web = true});
    Json launch{{"type", "subAgentActivity"}, {"kind", "started"}, {"id", "spawn"},
                {"agentThreadId", "child"}, {"agentPath", "/root/reader"}};
    item(desk, "run", launch);
    launch.update({{"kind", "completed"}, {"id", "done"}});
    item(desk, "run", launch);
    for (const auto& [id, status] : {std::pair{"first", "failed"}, std::pair{"second", "completed"}}) {
        child_turn(desk, id, "inProgress");
        child_search(desk, {{"type", "webSearch"}, {"id", "web"}, {"query", id}, {"action", nullptr},
                            {"results", Json::array({{{"url", std::string("https://example.org/") + id}}})}}, id);
        child_turn(desk, id, status);
    }
    const auto& rows = desk.threads()[1].entries;
    check(rows.size() == 5 && rows[1].status == "Failed" && rows[2].text.ends_with("https://example.org/first") &&
          rows[3].status == "Completed" && rows[4].text.ends_with("https://example.org/second"),
          "a parent success must not overwrite a different run's failure or merge searches");
}

void invalid_first_search() {
    for (bool child : {false, true}) {
        auto desk = project(false, {.subagents = child, .web = true});
        Json malformed{{"type", "webSearch"}, {"id", "invalid"}, {"query", "missing action"}};
        if (child) {
            child_turn(desk, "read", "inProgress");
            child_search(desk, malformed);
        } else item(desk, "run", malformed);
        check(desk.auth() == Auth::Offline && desk.take_output().empty() &&
              desk.threads()[1].entries.back().role == "system", "incompatible search must disconnect cleanly");
    }
}

void wake(Desk& desk, const char* root = "run") {
    desk.receive({{"method", "turn/started"}, {"params", {{"threadId", "alpha"},
                  {"turn", {{"id", "wake"}, {"rootTurnId", root}, {"status", "inProgress"}}}}}});
}

void automatic_work() {
    auto desk = project(false, {.subagents = true, .web = true});
    const auto& c = desk.threads()[1];
    item(desk, "run", {{"type", "agentMessage"}, {"id", "ask"}, {"text", "Question"},
                       {"questions", Json::array({{{"title", "Which route?"}}})}});
    terminal(desk, "run", "completed");
    wake(desk, "foreign");
    check(!c.main_turn(), "unrelated root cannot start work");
    wake(desk);
    wake(desk);
    check(c.entries.size() == 3 && !c.running && c.main_turn() && !desk.act("send", 2, "draft").accepted &&
          !desk.act("respond", 2, "north", c.prompts.at(0).key).accepted && desk.take_output().empty(),
          "one automatic turn, no local delivery or implicit steer");
    check(desk.act("stop", 2, {}, c.main_turn()).accepted, "target automatic work");
    auto stop = next(desk, "turn/interrupt");
    check(stop.at("params") == Json{{"threadId", "alpha"}, {"turnId", "wake"}}, "stop only the resumed parent");
    check(desk.act("focus", 1).accepted, "switch away from resumed project");
    auto start = send_first(desk, "keep my draft", "beta");
    admit(desk, start, "other");
    reject(desk, stop, -32600);
    item(desk, "wake", {{"type", "webSearch"}, {"id", "same"}, {"query", "timetable"}, {"action", nullptr}});
    item(desk, "wake", {{"type", "agentMessage"}, {"id", "answer"}, {"text", "On time"}});
    terminal(desk, "wake", "completed");
    wake(desk);
    check(c.entries[2].status == "Completed" && !c.main_turn() && !c.stopping && c.prompts.size() == 1 &&
          c.entries.back().text == "On time" && c.entries[c.entries.size() - 2].text.starts_with("timetable"),
          "parked wake receives its own results and cannot reopen");
    check(desk.current() == 1 && desk.threads()[0].running && desk.threads()[0].entries.size() == 1 &&
          desk.message().empty() && desk.activity() == Activity::Waiting && desk.take_output().empty(),
          "automatic result and stop refusal cannot affect another foreground turn");
}

Json answer_fragment(const Json& params) {
    const auto& text = params.at("input").at(0).at("text").get_ref<const std::string&>();
    const std::string open = "<send_user_message_question_reply>\n", close = "\n</send_user_message_question_reply>";
    check(params.at("threadId") == "alpha" && params.at("inputSource") == "asyncQuestionAnswer" &&
          text.starts_with(open) && text.ends_with(close), "async answer envelope");
    return Json::parse(text.substr(open.size(), text.size() - open.size() - close.size()));
}

void automatic_question() {
    auto desk = project(false, {.subagents = true});
    terminal(desk, "run", "completed");
    check(desk.act("focus", 1).accepted, "park the project");
    wake(desk);
    item(desk, "wake", {{"type", "agentMessage"}, {"id", "from-wake"}, {"text", "Which platform?"},
                        {"questions", Json::array({{{"title", "Which platform?"}}})}});
    const auto& project = desk.threads()[1];
    check(desk.threads()[0].prompts.empty() && project.prompts.size() == 1, "the wake owns its question");
    const auto key = project.prompts.front().key;
    check(desk.act("focus", 2).accepted && !desk.act("respond", 2, "north", key).accepted &&
          desk.take_output().empty(), "a live automatic turn cannot be steered by answering");
    terminal(desk, "wake", "completed");
    check(desk.act("respond", 2, "north", key).accepted, "answer after the wake ended");
    const auto reply = answer_fragment(next(desk, "turn/start").at("params"));
    check(reply == Json::array({{{"question", "Which platform?"}, {"answer", "north"},
                                {"questionItemId", R"(["request_user_input_async","from-wake",0])"}}}),
          "answer lost the automatic message or question index");
}

void wake_during_submission() {
    enum class Reply { Joined, Separate, Rejected, Unknown };
    for (auto reply : {Reply::Joined, Reply::Separate, Reply::Rejected, Reply::Unknown}) {
        auto desk = project(false, {.subagents = true});
        const auto& c = desk.threads()[1];
        item(desk, "run", {{"type", "userMessage"}, {"clientId", "cooldex-1"}});
        item(desk, "run", {{"type", "agentMessage"}, {"id", "q"}, {"text", "Question"},
                           {"questions", Json::array({{{"title", "Which route?"}}})}});
        terminal(desk, "run", "completed");
        check(desk.act("send", 2, "new input").accepted, "ordinary start");
        auto start = next(desk, "turn/start");
        wake(desk);
        item(desk, "wake", {{"type", "agentMessage"}, {"id", "msg"}, {"text", "Resumed"}});
        if (reply == Reply::Joined) {
            item(desk, "wake", {{"type", "userMessage"}, {"clientId", start.at("params").at("clientUserMessageId")}});
            respond(desk, start, {{"turn", {{"id", "wake"}, {"rootTurnId", "run"}, {"status", "inProgress"}}}});
            check(c.automatic_target() && c.entries.at(2).status == "Recorded" && c.entries.size() == 5 &&
                  !desk.act("steer", 2, "draft", c.main_turn()).accepted &&
                  !desk.act("respond", 2, "answer", c.prompts.at(0).key).accepted && desk.targets().queue,
                  "a joined start shares one stream and receipt without granting intervention");
        } else if (reply == Reply::Separate) {
            terminal(desk, "wake", "completed");
            admit(desk, start, "new");
            check(desk.targets().steer && !c.automatic && c.entries.back().text == "Resumed", "a separate start is user-owned");
        } else {
            reject(desk, start, reply == Reply::Rejected ? -32602 : -32603);
            check(c.automatic && !c.running && c.offline == (reply == Reply::Unknown) &&
                  (c.hold != 0) == (reply == Reply::Rejected), "start failure must not discard observed work");
            check(c.prompts.empty() == c.offline, "retire questions only on a permanent delivery block");
        }
        check(c.entries.back().text == "Resumed" && desk.take_output().empty(), "reconcile without retry");
        if (reply == Reply::Unknown) {
            item(desk, "wake", {{"type", "agentMessage"}, {"id", "late"}, {"text", "Question"},
                                {"questions", Json::array({{{"title", "Which route?"}}})}});
            check(c.entries.back().text == "Question" && c.prompts.empty(), "a retired sender advertised a new question");
        }
        if (reply == Reply::Rejected) {
            check(!desk.act("release", 2, {}, c.hold).accepted && desk.act("queue", 2, "later", c.main_turn()).accepted,
                  "queue during a held wake without releasing the refusal");
            terminal(desk, "wake", "completed");
            desk.dispatch_queued();
            auto drafts = desk.take_restored();
            check(drafts.size() == 1 && drafts.front().text == "new input" && desk.take_output().empty() &&
                  desk.act("release", 2, {}, c.hold).accepted, "only explicit release clears this hold");
            desk.dispatch_queued();
            check(next(desk, "turn/start").at("params").at("input").at(0).at("text") == "later", "no refused input replay");
        }
    }
}

void joined_after_earlier_wake() {
    enum class Timing { BeforeBoth, BetweenWakes, AfterBoth };
    for (auto timing : {Timing::BeforeBoth, Timing::BetweenWakes, Timing::AfterBoth}) {
        auto desk = project(false, {.subagents = true});
        const auto& c = desk.threads()[1];
        terminal(desk, "run", "completed");
        check(desk.act("send", 2, "join").accepted, "start before wake evidence");
        auto rpc = next(desk, "turn/start");
        Json joined{{"id", "joined"}, {"rootTurnId", "run"}, {"status", "inProgress"}};
        auto reply = [&] { respond(desk, rpc, {{"turn", joined}}); };
        if (timing == Timing::BeforeBoth) reply();
        wake(desk);
        item(desk, "wake", {{"type", "agentMessage"}, {"id", "message"}, {"text", "Earlier"}});
        terminal(desk, "wake", "completed");
        if (timing == Timing::BetweenWakes) reply();
        desk.receive({{"method", "turn/started"}, {"params", {{"threadId", "alpha"}, {"turn", joined}}}});
        if (timing == Timing::AfterBoth) reply();
        item(desk, "joined", {{"type", "userMessage"}, {"clientId", rpc.at("params").at("clientUserMessageId")}});
        item(desk, "joined", {{"type", "agentMessage"}, {"id", "message"}, {"text", "Later"}});
        check(c.automatic_target() && !desk.targets().steer && desk.targets().queue &&
              c.entries.back().text == "Later" && std::ranges::any_of(c.entries, [](const auto& e) { return e.text == "Earlier"; }),
              "late result and joined turn keep separate streams");
        check(desk.act("stop", 2, {}, c.main_turn()).accepted &&
              next(desk, "turn/interrupt").at("params").at("turnId") == "joined", "stop the admitted wake only");
        terminal(desk, "joined", "interrupted");
        check(!c.main_turn() && desk.act("send", 2, "fresh").accepted &&
              next(desk, "turn/start").at("params").at("input").at(0).at("text") == "fresh", "next input starts once");
    }
}

void queued_wake() {
    auto desk = project(false, {.subagents = true});
    const auto& c = desk.threads()[1];
    item(desk, "run", {{"type", "userMessage"}, {"clientId", "cooldex-1"}});
    terminal(desk, "run", "completed");
    wake(desk);
    check(desk.targets().queue && !desk.targets().steer && desk.act("queue", 2, "later", c.main_turn()).accepted,
          "automatic turn queues only");
    check(desk.act("stop", 2, {}, c.main_turn()).accepted, "stop automatic turn");
    reject(desk, next(desk, "turn/interrupt"), -32600);
    check(desk.act("stop", 2, {}, c.main_turn()).accepted, "stop again after refusal");
    next(desk, "turn/interrupt");
    terminal(desk, "wake", "interrupted");
    desk.dispatch_queued();
    auto edits = desk.take_restored();
    check(edits.size() == 1 && edits.front().text == "later" && edits.front().slot == 2 &&
          desk.take_output().empty() && c.queued.empty(), "interrupted wake returns the edit");
}

void draining_wake() {
    auto desk = project(false, {.subagents = true});
    const auto& c = desk.threads()[1];
    item(desk, "run", {{"type", "userMessage"}, {"clientId", "cooldex-1"}});
    terminal(desk, "run", "completed");
    check(desk.act("send", 2, "foreground").accepted, "submit before wake evidence");
    auto start = next(desk, "turn/start");
    wake(desk);
    admit(desk, start, "new");
    item(desk, "new", {{"type", "userMessage"}, {"clientId", start.at("params").at("clientUserMessageId")}});
    check(c.draining && desk.targets().steer && desk.act("queue", 2, "after", c.running).accepted,
          "earlier wake does not own current input");
    terminal(desk, "wake", "interrupted");
    desk.dispatch_queued();
    check(c.running && desk.take_output().empty() && desk.take_restored().empty(), "wake cannot release foreground queue");
    terminal(desk, "new", "completed");
    check(desk.take_output().empty(), "terminal is not a dispatch boundary");
    desk.dispatch_queued();
    check(next(desk, "turn/start").at("params").at("input").at(0).at("text") == "after", "foreground completion releases queue");
}

void wake_before_disconnect() {
    for (bool finished : {false, true}) {
        auto desk = project(false, {.subagents = true, .web = true});
        terminal(desk, "run", "completed");
        check(desk.act("send", 2, "new input").accepted, "start before disconnect");
        next(desk, "turn/start");
        wake(desk);
        item(desk, "wake", {{"type", "webSearch"}, {"id", "web"}, {"query", "source"}, {"action", nullptr},
                            {"results", Json::array({{{"url", "https://example.org/wake"}}})}});
        item(desk, "wake", {{"type", "agentMessage"}, {"id", "msg"}, {"text", "Resumed"}});
        if (finished) terminal(desk, "wake", "completed");
        desk.disconnect("EOF");
        const auto& c = desk.threads()[1];
        check(c.offline && c.lost_work == !finished && c.entries.size() == 6 &&
              c.entries[2].status == "Unconfirmed" && c.entries[3].status == (finished ? "Completed" : "Unconfirmed") &&
              c.entries[4].text.ends_with("https://example.org/wake") && c.entries[5].text == "Resumed" &&
              desk.take_output().empty(), "loss keeps known wake evidence separate from the unanswered start");
    }
}

void search_actions() {
    auto desk = project(false, {.web = true});
    const auto& c = desk.threads()[1];
    Json search{{"type", "webSearch"}, {"id", "find"}, {"query", "short display"},
                {"action", {{"type", "findInPage"}, {"pattern", "estação"}, {"url", "https://example.org/mapa"}}}};
    item(desk, "run", search);
    item(desk, "run", search);
    check(c.entries.size() == 2 && c.entries[1].text == "estação\nhttps://example.org/mapa\n\nNo sources reported.",
          "one result for a completed find, even without a start");
    search.update({{"id", "next"}, {"action", nullptr}, {"query", ""}});
    item(desk, "run", search, "item/started");
    terminal(desk, "run", "failed");
    check(c.entries.at(2).status == "Unconfirmed" && c.entries[2].text == "Query not yet reported." &&
          c.entries[1].status == "Search ended",
          "a failed turn does not invent a search outcome");
}

void steering() {
    auto desk = project();
    const auto& c = desk.threads()[1];
    check(!desk.act("steer", 2, "same", c.running + 1).accepted && desk.take_output().empty(), "expired turn token");
    auto steer = [&] {
        check(desk.act("steer", 2, "same", c.running).accepted, "manual intervention");
        auto rpc = next(desk, "turn/steer");
        const auto& params = rpc.at("params");
        check(params.at("threadId") == "alpha" && params.at("expectedTurnId") == "run" &&
              params.at("input").at(0).at("text") == "same", "steer bound to the live turn");
        return rpc;
    };
    auto first = steer();
    auto second = steer();
    Json a = {{"type", "userMessage"}, {"clientId", first.at("params").at("clientUserMessageId")}};
    Json b = {{"type", "userMessage"}, {"clientId", second.at("params").at("clientUserMessageId")}};
    check(a != b, "same text, different interventions");
    respond(desk, first, {{"turnId", "run"}});
    respond(desk, second, {{"turnId", "run"}});
    item(desk, "old", a);
    check(c.entries.at(1).status == "Sent" && c.entries.at(2).status == "Sent", "ACK is not recording");
    item(desk, "run", b);
    check(c.entries[1].status == "Sent" && c.entries[2].status == "Recorded", "exact steer receipt");
    reject(desk, steer(), -32602);
    auto edits = desk.take_restored();
    check(edits.size() == 1 && edits[0].slot == 2 && edits[0].text == "same" &&
          desk.take_restored().empty() && desk.take_output().empty(), "refused steer returned once");
    auto late = steer();
    auto pending = c.entries.size() - 1;
    terminal(desk, "run", "completed");
    respond(desk, late, {{"turnId", "run"}});
    check(c.entries[pending].status == "Unconfirmed", "a late acknowledgment is not a recording receipt");
    check(desk.act("focus", 1).accepted && c.entries[1].status == "Unconfirmed", "park project");
    item(desk, "run", a);
    check(c.entries[1].status == "Recorded" && desk.current() == 1 && desk.take_output().empty(), "late steer receipt, no retry");
}

void tools_and_approvals() {
    auto desk = project();
    const auto& c = desk.threads()[1];
    Json command = {{"type", "commandExecution"}, {"id", "cmd"}, {"command", "ls -a"}, {"cwd", c.project}, {"status", "inProgress"}};
    item(desk, "run", command, "item/started");
    desk.receive({{"method", "item/commandExecution/outputDelta"},
                  {"params", {{"threadId", "alpha"}, {"turnId", "run"}, {"itemId", "cmd"}, {"delta", "README"}}}});
    check(desk.activity() == Activity::Tool && c.entries.at(1).text == c.project + "\n$ ls -a\nREADME", "live command output");
    Json approval = {{"id", 51}, {"method", "item/commandExecution/requestApproval"},
                     {"params", {{"threadId", "alpha"}, {"turnId", "run"}, {"itemId", "cmd"}, {"command", "ls -a"},
                                 {"cwd", c.project}, {"availableDecisions", {"accept", "acceptForSession", "decline"}}}}};
    desk.receive(approval);
    auto key = c.prompts.at(0).key;
    check(desk.activity() == Activity::Decision && c.prompts[0].detail.find("ls -a") != std::string::npos &&
          c.prompts[0].detail.find(c.project) != std::string::npos && !desk.act("respond", 2, "cancel", key).accepted &&
          !desk.act("respond", 2, "acceptForSession", key).accepted && desk.take_output().empty(), "offered one-shot decisions only");
    check(desk.act("respond", 2, "accept", key).accepted && !desk.act("respond", 2, "accept", key).accepted &&
          desk.take_output() == std::vector<Json>{{{"id", 51}, {"result", {{"decision", "accept"}}}}}, "explicit approval once");
    approval["id"] = 52;
    desk.receive(approval);
    key = c.prompts.at(0).key;
    desk.receive({{"method", "serverRequest/resolved"}, {"params", {{"threadId", "alpha"}, {"requestId", 52}}}});
    check(c.prompts.empty() && !desk.act("respond", 2, "accept", key).accepted && desk.take_output().empty(), "resolved key retired");

    Json file = {{"id", "edit"}, {"method", "item/fileChange/requestApproval"},
                 {"params", {{"threadId", "alpha"}, {"turnId", "run"}, {"itemId", "patch"}}}};
    desk.receive(file);
    check(desk.take_output() == std::vector<Json>{{{"id", "edit"}, {"result", {{"decision", "decline"}}}}}, "no unattributed patch");
    Json patch = {{"type", "fileChange"}, {"id", "patch"}, {"status", "inProgress"},
                  {"changes", Json::array({{{"path", "README"}, {"kind", {{"type", "add"}}}, {"diff", "+hello"}}})}};
    item(desk, "run", patch, "item/started");
    file["id"] = "visible";
    desk.receive(file);
    const auto& prompt = c.prompts.at(0);
    check(prompt.detail.find("README") != std::string::npos && prompt.detail.find("+hello") != std::string::npos &&
          desk.act("respond", 2, "decline", prompt.key).accepted &&
          desk.take_output() == std::vector<Json>{{{"id", "visible"}, {"result", {{"decision", "decline"}}}}}, "review exact file change");
    Json compact = {{"type", "contextCompaction"}, {"id", "shrink"}};
    item(desk, "run", compact, "item/started");
    item(desk, "old", compact);
    check(desk.activity() == Activity::Compact, "stale completion cannot end compaction");
    command.update({{"status", "completed"}, {"exitCode", 0}, {"aggregatedOutput", "README\n"}});
    item(desk, "run", command);
    check(desk.activity() == Activity::Compact && c.entries[1].status == "Completed · exit code 0" &&
          c.entries[1].text == c.project + "\n$ ls -a\nREADME\n", "command snapshot during compaction");
    item(desk, "run", compact);
    check(desk.activity() == Activity::Tool, "patch still active");
    patch["status"] = "declined";
    item(desk, "run", patch);
    check(c.entries.at(2).status == "Declined" && desk.activity() == Activity::Waiting, "last tool completed");
    item(desk, "run", {{"type", "commandExecution"}, {"id", "later"}, {"command", "sleep 1"},
                       {"cwd", c.project}, {"status", "inProgress"}}, "item/started");
    desk.disconnect("EOF");
    check(c.entries.at(3).status == "Unconfirmed" && c.entries.at(2).status == "Declined" &&
          desk.activity() == Activity::Stopped, "loss only retires unfinished tools");
}

void questions() {
    auto desk = project();
    const auto& c = desk.threads()[1];
    Json question = {{"id", "color"}, {"header", "Theme"}, {"question", "Which color?"}, {"options", nullptr}};
    desk.receive({{"method", "item/tool/requestUserInput"}, {"id", "live"},
                  {"params", {{"threadId", "alpha"}, {"turnId", "run"}, {"itemId", "ask"},
                              {"isBlocking", true}, {"questions", Json::array({question})}}}});
    check(desk.act("respond", 2, "green", c.prompts.at(0).key).accepted &&
          desk.take_output() == std::vector<Json>{Json::parse(R"({"id":"live","result":{"answers":{"color":{"answers":["green"]}}}})")},
          "synchronous answer uses the server RPC");
    item(desk, "run", {{"type", "agentMessage"}, {"id", "msg-7"}, {"text", "Choose"},
                       {"questions", Json::array({{{"title", "First?"}}, {{"title", "Next?"}, {"options", {"A", "B"}}}})}});
    terminal(desk, "run", "completed");
    auto key = c.prompts.at(1).key;
    check(!c.running && desk.act("respond", 2, "B", key).accepted, "async question survives completion");
    auto reply = next(desk, "turn/start");
    check(answer_fragment(reply.at("params")) ==
              Json::array({{{"question", "Next?"}, {"answer", "B"}, {"questionItemId", R"(["request_user_input_async","msg-7",1])"}}}),
          "async answer identifies original message and index");
    reject(desk, reply, -32602);
    check(c.prompts.size() == 2 && c.prompts[1].title == "Next?" && c.prompts[1].draft == "B" &&
          c.prompts[1].key != key && desk.take_restored().empty() && desk.take_output().empty(), "refusal restores question draft only");
    desk.edit_reply(c.prompts[1].key, "new edit");
    desk.disconnect("EOF");
    auto returned = desk.take_restored();
    check(c.prompts.empty() && returned.size() == 1 && returned[0].text == "new edit" && returned[0].source == Q_ANSWER &&
          returned[0].slot == 2 && desk.take_output().empty(), "only the latest answer draft survives retirement");
}

void late_answer_refusal() {
    auto desk = project();
    const auto& c = desk.threads()[1];
    item(desk, "run", {{"type", "agentMessage"}, {"id", "q"}, {"text", "Question"},
                       {"questions", Json::array({{{"title", "Where?"}}})}});
    check(desk.act("respond", 2, "north", c.prompts.at(0).key).accepted, "steer the answer");
    auto answer = next(desk, "turn/steer");
    terminal(desk, "run", "completed");
    check(desk.act("send", 2, "next").accepted, "new submission");
    reject(desk, next(desk, "turn/start"), -32603);
    reject(desk, answer, -32602);
    auto drafts = desk.take_restored();
    check(c.offline && c.prompts.empty() && drafts.size() == 1 && drafts[0].slot == 2 &&
          drafts[0].source == Q_ANSWER && drafts[0].text == "north" && desk.take_output().empty(),
          "a late refusal must not revive a retired question");
}

void grouped_answers() {
    enum class End { Disconnect, Resolution, Terminal, Unwritten, Submitted };
    const std::string written = "  Rota cênica\nvia mirante";
    const Json questions = Json::array({{{"id", "route"}, {"header", "Route"}, {"question", "Which route?"}, {"isOther", true},
                                         {"options", Json::array({{{"label", "Tunnel"}, {"description", "Take the tunnel"}}})}},
                                        {{"id", "stop"}, {"header", "Stop"}, {"question", "Where to stop?"}}});
    for (auto end : {End::Disconnect, End::Resolution, End::Terminal, End::Unwritten, End::Submitted}) {
        auto desk = project();
        const auto& pending = desk.threads()[1].prompts;
        desk.receive({{"method", "item/tool/requestUserInput"}, {"id", 72},
                      {"params", {{"threadId", "alpha"}, {"turnId", "run"}, {"itemId", "ask"},
                                  {"isBlocking", true}, {"questions", questions}}}});
        check(desk.act("respond", 2, written, pending.at(0).key).accepted && desk.take_output().empty() &&
              pending.at(0).question_id == "stop", "first answer stays local");
        if (end == End::Unwritten || end == End::Submitted) {
            check(desk.act("respond", 2, "Estação", pending[0].key).accepted, "submit both answers");
        }
        if (end == End::Unwritten) {
            check(!desk.flush_output([](const Json&) { return false; }), "no part of the group was written");
            terminal(desk, "run", "completed");
            check(desk.act("focus", 1).accepted, "leave the original question slot");
            desk.disconnect("EOF");
        }
        if (end == End::Submitted) {
            auto frames = desk.take_output();
            check(frames.size() == 1 && frames[0]["id"] == 72 &&
                  frames[0]["result"]["answers"] == Json{{"route", {{"answers", {written}}}}, {"stop", {{"answers", {"Estação"}}}}},
                  "one complete grouped reply");
        }
        if (end == End::Resolution)
            desk.receive({{"method", "serverRequest/resolved"}, {"params", {{"threadId", "alpha"}, {"requestId", 72}}}});
        if (end == End::Terminal) terminal(desk, "run", "interrupted");
        if (end == End::Disconnect) desk.disconnect("EOF");
        auto drafts = desk.take_restored();
        check(pending.empty() && desk.take_output().empty(), "group retired without replay");
        if (end == End::Submitted) check(drafts.empty(), "submitted answer must not return");
        else {
            check(drafts.size() == (end == End::Unwritten ? 2u : 1u) && drafts[0].slot == 2 && drafts[0].source == Q_ANSWER &&
                  drafts[0].text == written, "lost a staged group answer");
            if (end == End::Unwritten)
                check(drafts[1].slot == 2 && drafts[1].source == Q_ANSWER && drafts[1].text == "Estação", "lost the final answer");
        }
        desk.disconnect("EOF");
        check(desk.take_restored().empty(), "staged answer recovered twice");
    }
}

void question_activity() {
    for (bool blocking : {false, true}) {
        auto desk = project();
        Json questions = Json::array({{{"id", "route"}, {"header", "Route"}, {"question", "Which route?"}}});
        desk.receive({{"method", "item/tool/requestUserInput"}, {"id", 72},
                      {"params", {{"threadId", "alpha"}, {"turnId", "run"}, {"itemId", "ask"},
                                  {"isBlocking", blocking}, {"questions", questions}}}});
        check(desk.activity() == Activity::Decision && desk.take_output().empty(), "waiting for a question");
        Json cmd{{"type", "commandExecution"}, {"id", "cmd"}, {"command", "ls"}, {"cwd", "/tmp"}, {"status", "inProgress"}};
        item(desk, "run", cmd, "item/started");
        desk.receive({{"method", "item/commandExecution/outputDelta"},
                      {"params", {{"threadId", "alpha"}, {"turnId", "run"}, {"itemId", "cmd"}, {"delta", "README"}}}});
        check(desk.activity() == (blocking ? Activity::Decision : Activity::Tool) && desk.threads()[1].prompts.size() == 1,
              "nonblocking question hid active command output");
        cmd["status"] = "completed";
        item(desk, "run", cmd);
        check(desk.activity() == Activity::Decision && desk.take_output().empty(), "question still needs a decision");
    }
}

void streaming() {
    auto desk = connect();
    const std::string text = "!literal [exit] $name { }\nOlá 🟢  ";
    auto rpc = send_first(desk, text);
    const auto& c = desk.threads()[0];
    check(c.starting && !desk.act("new", 1).accepted && !desk.act("send", 1, "later").accepted, "single start");
    Json receipt = {{"type", "userMessage"}, {"clientId", rpc.at("params").at("clientUserMessageId")}};
    item(desk, "a", receipt, "item/started");
    Json delta = {{"method", "item/agentMessage/delta"},
                  {"params", {{"threadId", "alpha"}, {"turnId", "a"}, {"itemId", "m"}, {"delta", "Olá"}}}};
    desk.receive(delta);
    check(c.starting && c.entries.size() == 1, "wait for real binding");
    admit(desk, rpc, "a");
    check(c.running && c.entries[0].status == "Recorded" && c.entries.at(1).text == "Olá", "early stream");
    item(desk, "a", receipt);
    delta["params"]["delta"] = ", ";
    desk.receive(delta);
    check(c.entries.at(1).text == "Olá, ", "incremental change before completion");
    item(desk, "a", {{"type", "agentMessage"}, {"id", "m"}, {"text", "Olá!"}});
    item(desk, "a", {{"type", "agentMessage"}, {"id", "final"}, {"text", "Outra parte."}});
    check(!desk.act("send", 1, text).accepted && desk.take_output().empty(), "no steer");
    check(desk.act("stop", 1).accepted && !desk.act("stop", 1).accepted, "one interrupt");
    auto stop = next(desk, "turn/interrupt");
    check(stop.at("params") == Json{{"threadId", "alpha"}, {"turnId", "a"}}, "interrupt identity");
    respond(desk, stop, Json::object());
    check(c.stopping && c.running, "ACK is not a terminal");
    terminal(desk, "a", "completed");
    check(!c.running && !c.stopping && c.entries.size() == 3 &&
          c.entries[1].text == "Olá!" && c.entries[2].text == "Outra parte.", "completion wins, no duplicates");

    desk.act("send", 1, text);
    auto another = next(desk, "turn/start");
    check(another.at("params").at("threadId") == "alpha" &&
          another.at("params").at("clientUserMessageId") != receipt.at("clientId"), "same context, new identity");
    admit(desk, another, "b");
    item(desk, "b", receipt);
    terminal(desk, "a", "interrupted");
    desk.receive(delta);
    check(c.running && c.entries.size() == 4 && c.entries.back().status == "Sent", "stale evidence ignored");
    desk.act("stop", 1);
    reject(desk, next(desk, "turn/interrupt"), -32600);
    check(c.running && !c.stopping && desk.act("stop", 1).accepted, "stop refused, try again deliberately");
    auto late_stop = next(desk, "turn/interrupt");
    terminal(desk, "b", "interrupted");
    check(!c.running && c.entries[3].status == "Unconfirmed" && c.entries[4].role == "system", "missing receipt");
    check(desk.act("new", 1).accepted && desk.current() == 2, "new slot");
    send_first(desk, "novo", "beta");
    reject(desk, late_stop, -32600);
    receipt["clientId"] = another.at("params").at("clientUserMessageId");
    item(desk, "b", receipt);
    check(desk.threads()[0].entries[3].status == "Recorded" && desk.threads()[1].starting, "late parked receipt");
}

void stream_fragments() {
    auto desk = connect();
    auto rpc = send_first(desk, "início");
    const auto& entries = desk.threads()[0].entries;
    Json first = {{"type", "agentMessage"}, {"id", "a"}, {"text", "Não "}};
    Json delta = {{"method", "item/agentMessage/delta"},
                  {"params", {{"threadId", "alpha"}, {"turnId", "one"}, {"itemId", "a"}, {"delta", "continue"}}}};
    item(desk, "one", first, "item/started");
    desk.receive(delta);
    admit(desk, rpc, "one");
    check(entries.at(1).text == "Não continue", "initial text plus early delta");
    terminal(desk, "one", "interrupted");
    check(entries[1].text == "Não continue" && entries[1].status == "Partial", "interrupted prefix remains visible");

    for (bool warned : {false, true}) {
        auto retry = connect();
        auto start = send_first(retry, "repetir");
        admit(retry, start, "one");
        retry.receive(delta);
        if (warned) {
            retry.receive({{"method", "error"}, {"params", {{"threadId", "alpha"}, {"turnId", "one"}, {"willRetry", true}}}});
            check(!retry.message().empty() && retry.activity() == Activity::Waiting, "failed stream is not active during retry");
        }
        Json answer = {{"type", "agentMessage"}, {"id", "b"}, {"text", "Outra "}};
        item(retry, "one", answer, "item/started");
        item(retry, "one", answer, "item/started");
        const auto& messages = retry.threads()[0].entries;
        check(retry.message().empty() && messages.at(2).text == "Outra ", "resume with one seed and no retry notice");
        check(retry.activity() == Activity::Streaming, "replacement is streaming");
        answer["text"] = "Outra resposta.";
        item(retry, "one", answer);
        if (warned) check(retry.activity() == Activity::Waiting, "replacement completed without reviving old activity");
        terminal(retry, "one", "completed");
        check(messages.size() == 3 && messages[1].text == "continue" && messages[1].status == "Partial" &&
              messages[2].text == "Outra resposta." && messages[2].status.empty(), "keep incomplete and completed items distinct");
    }

    auto incomplete = connect();
    auto start = send_first(incomplete, "fragmento");
    admit(incomplete, start, "one");
    incomplete.receive(delta);
    terminal(incomplete, "one", "completed");
    check(incomplete.threads()[0].entries.back().role == "system", "a fragment alone is not a completed answer");
}

void recovery() {
    int stops = 0;
    auto desk = connect(true, [] { return ""; }, [&] { ++stops; });
    const std::string text = "!literal\n  texto  ";
    reject(desk, send_first(desk, text), -32602);
    const auto& c = desk.threads()[0];
    auto edits = desk.take_restored();
    check(edits.size() == 1 && edits[0].slot == 1 && edits[0].text == text &&
          desk.take_restored().empty() && c.hold, "return text once");
    check(!desk.act("send", 1, text).accepted && !desk.act("release", 1, {}, c.hold + 1).accepted, "hold");
    check(desk.act("release", 1, {}, c.hold).accepted && desk.take_output().empty(), "release is not a retry");
    desk.act("send", 1, text);
    admit(desk, next(desk, "turn/start"), "a");
    terminal(desk, "a", "failed");
    check(!c.running && c.entries.back().role == "system" && desk.take_output().empty(), "failure, no replay");
    desk.act("send", 1, text);
    reject(desk, next(desk, "turn/start"), -32603);
    check(stops == 0 && c.offline && desk.take_restored().empty() && !desk.act("send", 1, text).accepted, "slot-only failure");
    desk.act("new", 1);
    auto rpc = send_first(desk, text, "beta");
    desk.disconnect("EOF");
    check(stops == 1, "global disconnect retires the transport");
    admit(desk, rpc, "late");
    check(desk.auth() == Auth::Offline && desk.threads()[1].entries[0].text == text &&
          desk.threads()[1].entries[0].status == "Unconfirmed" && desk.act("focus", 1).accepted &&
          !desk.act("send", 1, text).accepted && desk.take_output().empty(), "inspect after loss, never replay");
}
} // namespace

int main() {
    login();
    cancel();
    isolation();
    project(true);
    project_activity();
    child_identity();
    rejected_child();
    child_link_before_name();
    rejected_followups();
    buffered_child_start(false);
    buffered_child_start(true);
    parked_child_rejection();
    unnamed_searches();
    delayed_child_search();
    delayed_child_outcomes();
    invalid_first_search();
    automatic_work();
    automatic_question();
    wake_during_submission();
    joined_after_earlier_wake();
    queued_wake();
    draining_wake();
    wake_before_disconnect();
    search_actions();
    steering();
    tools_and_approvals();
    questions();
    late_answer_refusal();
    grouped_answers();
    question_activity();
    streaming();
    stream_fragments();
    recovery();
    std::cout << "desk: login, cancel, isolation, project, steering, tools, approvals, questions, streaming and recovery passed\n";
}
