#include "desk.h"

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
    Desk desk("/private", "/empty", std::move(blocker), std::move(stop));
    auto init = next(desk, "initialize");
    check(init.at("params").at("capabilities").at("experimentalApi") == true, "environment selection");
    check(!desk.act("send", 1, "early").accepted, "no unauthenticated send");
    respond(desk, init, {{"codexHome", "/private"}});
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
          start.at("params").at("ephemeral") == true, "no environment");
    respond(desk, start, thread(id));
    auto turn = next(desk, "turn/start");
    check(turn.at("params").at("threadId") == id && turn.at("params").at("input").size() == 1 &&
          turn.at("params").at("input").at(0).at("text") == text, "literal input and selected conversation");
    return turn;
}

void admit(Desk& desk, const Json& request, const char* id) {
    respond(desk, request, {{"turn", {{"id", id}, {"status", "inProgress"}}}});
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
    Desk wrong("/mine", "/empty", [] { return ""; }, [&] { stopped = true; });
    respond(wrong, next(wrong, "initialize"), {{"codexHome", "/another"}});
    check(stopped && wrong.auth() == "offline" && wrong.take_output().empty(), "wrong profile retires transport");
    auto occupied = connect(false, [] { return "port busy"; });
    check(!occupied.act("login", 1).accepted && occupied.take_output().empty(), "occupied callback port");
    auto desk = connect(false);
    check(desk.auth() == "signedOut" && !desk.act("copyLink", 1).accepted && desk.take_output().empty(), "no automatic login");
    check(desk.act("login", 1).accepted && !desk.act("login", 1).accepted, "one explicit login");
    auto start = next(desk, "account/login/start");
    check(start.at("params") == Json{{"type", "chatgpt"}}, "managed ChatGPT");
    const std::string url = "https://auth.openai.com/oauth/authorize?fixture=1&redirect_uri=http%3A%2F%2Flocalhost";
    respond(desk, start, {{"type", "chatgpt"}, {"loginId", "L"}, {"authUrl", url}});
    check(desk.can_copy_login() && desk.take_login_copy() == url && desk.take_login_copy().empty(), "copy exactly once at start");
    check(desk.act("copyLink", 1).accepted && desk.take_login_copy() == url && desk.take_output().empty(), "copy the same link without an RPC");
    Json completed = {{"method", "account/login/completed"}, {"params", {{"loginId", "old"}, {"success", true}}}};
    desk.receive(completed);
    check(desk.auth() == "waiting" && desk.take_login_copy().empty() && desk.take_output().empty(), "ignore stale login");
    desk.act("copyLink", 1);
    completed["params"]["loginId"] = "L";
    desk.receive(completed);
    check(!desk.can_copy_login() && desk.take_login_copy().empty() && !desk.act("copyLink", 1).accepted, "settlement retires pending copy");
    check(!desk.act("send", 1, "early").accepted, "confirmation still needed");
    respond(desk, next(desk, "account/read"), {{"account", {{"type", "chatgpt"}}}});
    check(desk.auth() == "ready", "read-back confirms account");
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
    check(desk.auth() == "signedOut" && desk.take_output().empty(), "racing cancellation settles once");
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
        check(desk.auth() == "offline" && desk.take_output().empty(), "no prompt before policy read-back");
    }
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
    check(c.running && c.entries[0].status == "Registrada" && c.entries.at(1).text == "Olá", "early stream");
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
    check(c.running && c.entries.size() == 4 && c.entries.back().status == "Enviada", "stale evidence ignored");
    desk.act("stop", 1);
    reject(desk, next(desk, "turn/interrupt"), -32600);
    check(c.running && !c.stopping && desk.act("stop", 1).accepted, "stop refused, try again deliberately");
    auto late_stop = next(desk, "turn/interrupt");
    terminal(desk, "b", "interrupted");
    check(!c.running && c.entries[3].status == "Sem confirmação" && c.entries[4].role == "system", "missing receipt");
    check(desk.act("new", 1).accepted && desk.current() == 2, "new slot");
    send_first(desk, "novo", "beta");
    reject(desk, late_stop, -32600);
    receipt["clientId"] = another.at("params").at("clientUserMessageId");
    item(desk, "b", receipt);
    check(desk.threads()[0].entries[3].status == "Registrada" && desk.threads()[1].starting, "late parked receipt");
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
    check(entries[1].text == "Não continue" && entries[1].status == "Parcial", "interrupted prefix remains visible");

    for (bool warned : {false, true}) {
        auto retry = connect();
        auto start = send_first(retry, "repetir");
        admit(retry, start, "one");
        retry.receive(delta);
        if (warned) {
            retry.receive({{"method", "error"}, {"params", {{"threadId", "alpha"}, {"turnId", "one"}, {"willRetry", true}}}});
            check(!retry.message().empty(), "retry notice");
        }
        Json answer = {{"type", "agentMessage"}, {"id", "b"}, {"text", "Outra "}};
        item(retry, "one", answer, "item/started");
        item(retry, "one", answer, "item/started");
        const auto& messages = retry.threads()[0].entries;
        check(retry.message().empty() && messages.at(2).text == "Outra ", "resume with one seed and no retry notice");
        answer["text"] = "Outra resposta.";
        item(retry, "one", answer);
        terminal(retry, "one", "completed");
        check(messages.size() == 3 && messages[1].text == "continue" && messages[1].status == "Parcial" &&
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
    check(desk.auth() == "offline" && desk.threads()[1].entries[0].text == text &&
          desk.threads()[1].entries[0].status == "Sem confirmação" && desk.act("focus", 1).accepted &&
          !desk.act("send", 1, text).accepted && desk.take_output().empty(), "inspect after loss, never replay");
}
} // namespace

int main() {
    login();
    cancel();
    isolation();
    streaming();
    stream_fragments();
    recovery();
    std::cout << "desk: login, cancel, isolation, streaming and recovery passed\n";
}
