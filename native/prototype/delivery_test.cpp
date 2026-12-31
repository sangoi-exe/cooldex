#include "desk.h"

#include <stdexcept>

namespace {
using namespace cooldex;

void check(bool condition, const char* reason) {
    if (!condition) throw std::runtime_error(reason);
}

struct Chat {
    Desk desk{"/profile", "/empty", [] { return ""; }, [] {}, [] { return true; }};
    Json start;

    Json next(const char* method) {
        auto frames = desk.take_output();
        check(frames.size() == 1 && frames.front().at("method") == method, method);
        return frames.front();
    }

    Chat() {
        desk.receive({{"id", next("initialize").at("id")}, {"result", {{"codexHome", "/profile"}}}});
        auto bootstrap = desk.take_output();
        desk.receive({{"id", bootstrap.at(1).at("id")}, {"result", {{"account", {{"type", "chatgpt"}}}}}});
        check(desk.act("send", 1, "same").accepted, "initial chat");
        desk.receive({{"id", next("thread/start").at("id")}, {"result", {
            {"thread", {{"id", "chat"}, {"ephemeral", true}, {"canAcceptDirectInput", true},
                        {"cwd", "/empty"}, {"environments", Json::array()}}},
            {"cwd", "/empty"}, {"approvalPolicy", "never"},
            {"sandbox", {{"type", "readOnly"}, {"networkAccess", false}}}
        }}});
        start = next("turn/start");
    }

    void admit() {
        desk.receive({{"id", start.at("id")}, {"result", {{"turn", {{"id", "live"}, {"status", "inProgress"}}}}}});
    }

    void receipt(const Json& request, const char* turn = "live") {
        desk.receive({{"method", "item/completed"}, {"params", {{"threadId", "chat"}, {"turnId", turn},
            {"item", {{"type", "userMessage"}, {"clientId", request.at("params").at("clientUserMessageId")}}}}}});
    }

    void finish(const char* status) {
        desk.receive({{"method", "turn/completed"}, {"params", {{"threadId", "chat"},
            {"turn", {{"id", "live"}, {"status", status}}}}}});
    }

    void quiet() {
        desk.dispatch_queued();
        check(desk.take_output().empty(), "unexpected transmission");
    }
};

void exact_delivery() {
    Chat chat;
    auto& desk = chat.desk;
    chat.admit();
    const auto token = desk.threads()[0].running;
    check(!desk.act("queue", 1, "same", token + 1).accepted && !desk.act("queue", 1, " \n", token).accepted,
          "only a current nonblank edit");
    check(desk.act("queue", 1, "same", token).accepted && desk.threads()[0].entries.size() == 1,
          "queued, not sent");
    const auto occurrence = desk.threads()[0].queued.begin()->first;
    chat.quiet();
    check(desk.act("steer", 1, "same", token).accepted, "steer during queue");
    const auto steer = chat.next("turn/steer");
    const auto& params = steer.at("params");
    check(params.at("expectedTurnId") == "live" && params.at("threadId") == "chat" &&
          params.at("input").at(0).at("text") == "same" && params.at("clientUserMessageId") == "cooldex-2",
          "queue must not consume an attempt");
    desk.receive({{"id", steer.at("id")}, {"result", {{"turnId", "live"}}}});
    chat.finish("completed");
    chat.receipt(chat.start);
    chat.receipt(steer, "other");
    chat.quiet();
    check(!desk.act("send", 1, "overtake").accepted && desk.act("new", 1).accepted, "park the queue");
    chat.receipt(steer);
    chat.quiet();
    check(desk.act("focus", 1).accepted && desk.take_output().empty(), "focus is not a poll");
    desk.dispatch_queued();
    auto next = chat.next("turn/start").at("params");
    check(next.at("threadId") == "chat" && next.at("clientUserMessageId") == "cooldex-3" &&
          next.at("input").at(0).at("text") == "same" && desk.threads()[0].queued.empty() &&
          desk.threads()[0].entries.back().occurrence == occurrence, "dispatch that occurrence exactly once");
    chat.quiet();
}

void interrupted() {
    Chat chat;
    auto& desk = chat.desk;
    const auto& c = desk.threads()[0];
    check(desk.act("queue", 1, "first", c.starting).accepted, "queue behind pending admission");
    chat.admit();
    check(desk.act("queue", 1, "second", c.running).accepted && desk.act("steer", 1, "once", c.running).accepted,
          "more input");
    auto steer = chat.next("turn/steer");
    check(desk.act("stop", 1, {}, c.running).accepted && !desk.targets().queue && !desk.targets().steer, "stop freezes input");
    chat.next("turn/interrupt");
    chat.finish("interrupted");
    chat.quiet();
    auto edits = desk.take_restored();
    check(edits.size() == 2 && edits[0].text == "first" && edits[1].text == "second" && c.queued.empty(),
          "recover unsent edits without replaying the steer");
    chat.receipt(steer);
    chat.receipt(chat.start);
    chat.quiet();
    check(desk.take_restored().empty(), "no second restoration");
}

void failed_start() {
    for (int code : {-32602, -32603, 0}) {
        Chat chat;
        auto& desk = chat.desk;
        const auto& c = desk.threads()[0];
        check(desk.act("queue", 1, "next", c.starting).accepted, "pending edit");
        if (code) desk.receive({{"id", chat.start.at("id")}, {"error", {{"code", code}}}});
        else desk.disconnect("EOF");
        chat.quiet();
        auto edits = desk.take_restored();
        if (code == -32602) {
            check(edits.size() == 1 && edits.front().text == "same" && c.hold && c.queued.size() == 1, "return refused start");
            check(desk.act("release", 1, {}, c.hold).accepted, "release refused start");
            desk.dispatch_queued();
            check(chat.next("turn/start").at("params").at("input").at(0).at("text") == "next", "release only unsent text");
        } else {
            check(c.offline && c.entries.front().status == "Unconfirmed" && edits.size() == 1 &&
                  edits.front().text == "next" && c.queued.empty(), "quarantine attempted input, recover only unsent text");
            chat.quiet();
        }
    }
}

void interrupted_write() {
    Chat chat;
    chat.admit();
    const auto& slot = chat.desk.threads().front();
    for (int i = 0; i < 2; ++i)
        check(chat.desk.act("steer", 1, "same", slot.running).accepted, "prepare two distinct interventions");
    int writes = 0;
    check(!chat.desk.flush_output([&](const Json&) { return ++writes == 1; }), "only the first intervention left the outbox");
    chat.finish("completed");
    check(chat.desk.act("new", 1).accepted, "park the old turn before loss");
    chat.desk.disconnect("EOF");
    auto edits = chat.desk.take_restored();
    const auto& old = chat.desk.threads().front();
    check(edits.size() == 1 && edits[0].slot == 1 && edits[0].source == Q_PROMPT && edits[0].text == "same" &&
          old.entries[1].status == "Unconfirmed" && old.entries[2].status == "Returned", "recover only the unwritten occurrence");
    chat.quiet();
}

void early_receipt() {
    for (const auto& [thread, client] : {std::pair{"chat", "cooldex-1"}, std::pair{"other", "cooldex-1"},
                                        std::pair{"chat", "cooldex-2"}}) {
        Chat chat;
        auto& desk = chat.desk;
        const auto& c = desk.threads()[0];
        desk.receive({{"method", "item/started"}, {"params", {{"threadId", thread}, {"turnId", "live"},
                      {"item", {{"type", "userMessage"}, {"clientId", client}}}}}});
        check(!c.main_turn() && c.starting && !desk.targets().steer, "a receipt is not an admission");
        desk.disconnect("EOF");
        const bool recorded = std::string_view(thread) == "chat" && std::string_view(client) == "cooldex-1";
        check(c.entries.front().status == (recorded ? "Recorded" : "Unconfirmed") &&
              desk.take_restored().empty() && desk.take_output().empty(), "only exact early evidence survives EOF");
    }
}
} // namespace

int main() {
    exact_delivery();
    interrupted();
    failed_start();
    interrupted_write();
    early_receipt();
}
