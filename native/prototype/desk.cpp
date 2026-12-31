#include "desk.h"

#include <algorithm>
#include <stdexcept>
#include <utility>

namespace cooldex {
namespace {
Result denied(std::string reason) {
    return {false, std::move(reason)};
}

bool authorization_url(std::string_view url) {
    constexpr std::string_view endpoint = "https://auth.openai.com/oauth/authorize?";
    return url.starts_with(endpoint) && url.size() > endpoint.size()
        && std::all_of(url.begin(), url.end(), [](unsigned char c) { return c > 32 && c < 127; });
}
} // namespace

Desk::Desk(std::string profile, std::string work, std::function<std::string()> login_blocker,
           std::function<void()> stop_transport, std::function<bool()> transport_ready)
    : profile(std::move(profile)), work(std::move(work)),
      login_blocker(std::move(login_blocker)), stop_transport(std::move(stop_transport)),
      transport_ready(std::move(transport_ready)) {
    request("initialize", {
        {"clientInfo", {{"name", "cooldex"}, {"title", "Cooldex"}, {"version", "0.1.0"}}},
        {"capabilities", {{"experimentalApi", true}}}
    });
}

void Desk::request(const std::string& method, Json params, Word token) {
    requests.emplace(++request_id, Request{method, token, selected});
    output.push_back({{"id", request_id}, {"method", method}, {"params", std::move(params)}});
}

bool Desk::flush_output(const std::function<bool(const Json&)>& send) {
    // An untouched request must still be here if the writer reports loss.
    auto next = output.begin();
    while (next != output.end() && send(*next)) ++next;
    output.erase(output.begin(), next);
    return output.empty();
}

std::vector<Json> Desk::take_output() { return std::exchange(output, {}); }
std::vector<Restored> Desk::take_restored() { return std::exchange(restored, {}); }
Changes Desk::take_changes() { return std::exchange(current_thread().changes, {}); }

void Conversation::touch(size_t index, bool replaced) {
    auto& dirty = changes[index];
    dirty = dirty || replaced;
}

size_t Conversation::add(Entry entry) {
    const size_t index = entries.size();
    entries.push_back(std::move(entry));
    touch(index);
    return index;
}

Activity Desk::activity() const {
    const auto& c = conversations[selected - 1];
    if (c.starting) return Activity::Waiting;
    if (!c.main_turn()) return c.offline ? Activity::Stopped : c.terminal;
    const auto& activity = c.running ? foreground : c.automatic->activity;
    bool awaiting_answer = false;
    for (const auto& request : c.prompts) {
        if (request.kind == PromptKind::Approval || request.blocking) return Activity::Decision;
        if (request.kind == PromptKind::Question) awaiting_answer = true;
    }
    if (!activity.compacting.empty()) return Activity::Compact;
    if (!activity.active_tools.empty() || std::ranges::any_of(activity.searches, [](const auto& pair) { return !pair.second.finished; }))
        return Activity::Tool;
    if (!activity.streaming.empty()) return Activity::Streaming;
    return awaiting_answer ? Activity::Decision : Activity::Waiting;
}

bool Desk::can_copy_login() const {
    return account == "waiting" && !pending_login.url.empty();
}

std::string Desk::take_login_copy() {
    // A redraw or failed cancellation must not overwrite a newer clipboard.
    if (!std::exchange(pending_login.copy_requested, false)) return {};
    return pending_login.url;
}

void Desk::read_account() {
    pending_login = {};
    account = "checking";
    request("account/read", {{"refreshToken", false}});
}

void Desk::cancel_login(std::string reason) {
    account = "cancelling";
    pending_login.copy_requested = false;
    notice = std::move(reason);
    request("account/login/cancel", {{"loginId", pending_login.id}});
}

void Desk::retire_delivery(Word slot) {
    auto& c = conversations.at(slot - 1);
    fact({Q_DISCONNECT, slot});
    // This window never reconnects a retired slot. Recover only text that
    // never left the local queue; attempted transmissions stay in history.
    for (auto& [id, text] : c.queued)
        restored.push_back({slot, Q_PROMPT, std::move(text)});
    c.queued.clear();
    c.offline = true;
}

void Desk::disconnect(std::string reason) {
    if (account == "offline") return;
    auto& current = current_thread();
    if (current.starting) {
        // thread/start carries only session options, never the user's text.
        // A turn/start still in our own outbox has not left the window either.
        if (current.thread_id.empty() || std::ranges::any_of(output, [](const Json& rpc) {
                return rpc.value("method", "") == "turn/start";
            })) {
            auto& entry = current.entries.at(prompt);
            restored.push_back({selected, Q_PROMPT, entry.text});
            entry.status = "Returned";
            current.touch(prompt);
            std::erase_if(current.awaiting_receipt, [&](const auto& row) { return row.second.entry == prompt; });
        }
        current.starting = 0;
        // Without a reply we can still recognize older roots. Never dispatch
        // a buffered server request after losing the connection.
        std::erase_if(early, [](const Json& frame) { return frame.contains("id"); });
        replay_early();
        if (account == "offline") return; // Incompatible buffered notification.
    }
    stop_transport();
    foreground.settle_unfinished_tools(current);
    abandon_requests();
    for (Word slot = 1; slot <= conversations.size(); ++slot) {
        auto& c = conversations[slot - 1];
        retire_delivery(slot);
        stop_observing(c);
        for (const auto& [id, delivery] : c.awaiting_receipt) {
            c.entries[delivery.entry].status = "Unconfirmed";
            c.touch(delivery.entry);
        }
        if (c.running) c.add({"system", "Connection lost before the response finished.", ""});
        c.prompts.clear();
        c.running = c.stopping = 0;
    }
    loading_project.reset();
    projects.loading = false;
    account = "offline";
    notice = std::move(reason);
    pending_login = {};
    output.clear();
    requests.clear();
}

Result Desk::open(Conversation next) {
    if (account != "ready") return denied("Sign in with ChatGPT to get started.");
    if (resuming()) return denied("Wait for the saved project to open.");
    if (current_thread().starting || current_thread().running) return denied("Wait for the response or stop the turn.");
    if (conversations.size() == QUEUE_THREADS) return denied("This window can hold up to eight conversations.");
    conversations.push_back(std::move(next));
    return act("focus", conversations.size());
}

bool Desk::can_send() const {
    const auto& c = conversations[selected - 1];
    return account == "ready" && !resuming() && !c.offline && !c.hold && !c.starting && !c.main_turn() && c.queued.empty();
}

bool Desk::can_queue() const {
    const auto& c = conversations[selected - 1];
    return account == "ready" && !resuming() && !c.offline && !c.stopping && (c.starting || c.main_turn());
}

bool Desk::can_steer() const {
    return can_queue() && conversations[selected - 1].running;
}

Result Desk::act(const std::string& action, Word slot, const std::string& value, Word token) {
    if (!slot || slot > conversations.size()) return denied("Conversation not found.");
    if (action == "login" && account == "signedOut") {
        notice = login_blocker();
        if (!notice.empty()) return denied(notice);
        account = "loginStarting";
        request("account/login/start", {{"type", "chatgpt"}});
        return {};
    }
    if (action == "copyLink") {
        if (!can_copy_login()) return denied("The sign-in link is no longer available.");
        pending_login.copy_requested = true;
        return {};
    }
    if (action == "cancel" && account == "waiting") {
        cancel_login("Sign-in canceled.");
        return {};
    }

    if (action == "new") return open({});
    auto& c = current_thread();
    if (action == "focus") {
        if (resuming()) return denied("Wait for the saved project to open.");
        if (c.starting || c.running) return denied("Wait for the response or stop the turn.");
        selected = slot;
        fact({Q_FOCUS, selected, account == "ready" && !current_thread().offline});
        if (account == "ready") notice.clear();
        return {};
    }
    if (slot != selected) return denied("Open the conversation first.");
    if (action == "stop" && c.main_turn() && (!token || token == c.main_turn()) && !c.stopping) {
        if (!c.offline) {
            auto effect = fact({Q_ESC, slot});
            if (effect.kind != Q_INTERRUPT) return denied("There’s no active turn to stop.");
            c.stopping = effect.attempt;
        } else {
            // A quarantined start has no reducer binding for its observed wake.
            c.stopping = c.automatic->token;
        }
        request("turn/interrupt", {{"threadId", c.thread_id}, {"turnId", c.running ? turn_id : c.automatic->id}}, c.main_turn());
        return {};
    }
    if (account != "ready" || c.offline) return denied("You can’t send messages in this conversation.");
    if (action == "respond" || action == "skip") return respond(token, value, action == "skip");
    if (action == "steer") {
        if (!can_steer() || c.running != token)
            return denied("You can’t intervene in this turn. Your draft is still here.");
        return submit(value, true);
    }
    if (action == "queue") {
        if (!can_queue() || token != (c.starting ? c.starting : c.main_turn()))
            return denied("You can’t queue for this turn. Your draft is still here.");
        if (value.find_first_not_of(" \t\r\n") == std::string::npos) return denied("Enter a message first.");
        Event input{Q_TAB, slot, ++sequence, Q_PROMPT};
        Effect effect{};
        auto result = cooldex_queue_step(&book, &input, &effect);
        if (result == Q_FULL) return denied("The queue is full. Your draft is still here.");
        if (result != Q_OK || effect.kind != Q_NONE) throw std::logic_error("Expected local queue admission");
        c.queued.emplace(input.value, value);
        notice.clear();
        return {};
    }
    if (action == "send") {
        if (c.hold) return denied("Select Release before sending.");
        if (!can_send()) return denied("Wait for the response or queued messages. Your draft is still here.");
        return submit(value, false);
    }
    if (action == "release" && token && token == c.hold && !c.main_turn()) {
        fact({Q_RELEASE, slot, token});
        c.hold = 0;
        notice.clear();
        return {};
    }
    return denied("Action unavailable.");
}

void Desk::reply(const Request& pending, const Json& frame) {
    const auto& method = pending.method;
    bool failed = frame.contains("error");
    if (method == "initialize") {
        if (failed || frame.at("result").at("codexHome") != profile)
            return disconnect("Couldn’t verify the private Cooldex profile.");
        output.push_back({{"method", "initialized"}});
        read_account();
    } else if (method == "account/read") {
        if (failed) return disconnect("Couldn’t verify your account. Reopen Cooldex.");
        const auto& user = frame.at("result").at("account");
        if (user.is_null()) {
            account = "signedOut";
        } else if (user.at("type") == "chatgpt") {
            account = "ready";
            notice.clear();
            fact({Q_FOCUS, selected, 1});
        } else {
            disconnect("This Cooldex profile requires a ChatGPT account.");
        }
    } else if (method == "account/login/start") {
        if (failed) {
            account = "signedOut";
            notice = "Couldn’t start sign-in. Check for another sign-in in progress.";
            return;
        }
        const auto& login = frame.at("result");
        pending_login.id = login.at("loginId").get<std::string>();
        if (pending_login.id.empty() || login.at("type") != "chatgpt")
            return disconnect("The server didn’t start ChatGPT sign-in.");
        auto url = login.at("authUrl").get<std::string>();
        if (!authorization_url(url))
            return cancel_login("The sign-in link doesn’t point to auth.openai.com.");
        pending_login.url = std::move(url);
        pending_login.copy_requested = true;
        account = "waiting";
    } else if (method == "account/login/cancel") {
        // The completion notification can precede this reply.
        if (account != "cancelling") return;
        if (failed) {
            account = "waiting";
            notice = "The server didn’t confirm cancellation. Try canceling again.";
            return;
        }
        const auto& status = frame.at("result").at("status");
        if (status != "canceled" && status != "notFound")
            return disconnect("Invalid cancellation response.");
        read_account();
    } else if (method == "config/read" || method == "thread/list" || method == "thread/resume" || method == "thread/turns/list") {
        project_reply(pending, frame);
    } else {
        turn_reply(pending, frame);
    }
}

void Desk::notify(const Json& frame) {
    const auto& method = frame.at("method");
    if (method == "account/login/completed") {
        const auto& params = frame.at("params");
        if (pending_login.id.empty() || params.at("loginId") != pending_login.id) return;
        if (!params.at("success").get<bool>() && account != "cancelling")
            notice = "Sign-in didn’t finish. Try signing in again.";
        read_account();
    } else if (method == "account/updated") {
        if (account == "signedOut") read_account();
        if (account == "ready" && frame.at("params").at("authMode") != "chatgpt")
            disconnect("Your ChatGPT session changed. Reopen Cooldex to sign in.");
    } else if (method == "serverRequest/resolved") {
        const auto& params = frame.at("params");
        const auto& thread = params.at("threadId").get_ref<const std::string&>();
        if (current_thread().thread_id != thread) return;
        if (current_thread().starting) early.push_back(frame);
        else abandon_requests(&params.at("requestId"));
    } else if (method == "turn/started" || method == "item/started" || method == "item/completed" ||
               method == "item/commandExecution/outputDelta" || method == "item/fileChange/patchUpdated" ||
               method == "item/agentMessage/delta" || method == "turn/completed" || method == "error") {
        turn_event(frame);
    }
}

void Desk::receive(const Json& frame) {
    if (account == "offline") return;
    try {
        if (frame.contains("method")) {
            if (!frame.contains("id")) return notify(frame);
            // Server callbacks have a separate ID space from client requests.
            if (current_thread().starting && !current_thread().thread_id.empty() &&
                frame.contains("params") && frame.at("params").value("threadId", "") == current_thread().thread_id) {
                early.push_back(frame);
                return;
            }
            return server_request(frame);
        }
        const auto& id = frame.at("id");
        if (!id.is_number_integer() || frame.contains("result") == frame.contains("error"))
            return disconnect("Invalid server response. Reopen Cooldex.");
        auto pending = requests.extract(id.get<Word>());
        if (!pending.empty()) reply(pending.mapped(), frame);
    } catch (const Json::exception&) {
        disconnect("This window doesn’t support the server’s protocol.");
    }
}
} // namespace cooldex
