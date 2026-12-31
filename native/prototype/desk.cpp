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
    Json frame{{"id", request_id}, {"method", method}, {"params", std::move(params)}};
    if (method == "turn/start" || method == "turn/steer")
        output.push_back({std::move(frame), selected, token});
    else output.push_back({std::move(frame)});
}

bool Desk::flush_output(const std::function<bool(const Json&)>& send) {
    // An untouched request must still be here if the writer reports loss.
    auto next = output.begin();
    while (next != output.end() && send(next->frame)) ++next;
    output.erase(output.begin(), next);
    return output.empty();
}

std::vector<Json> Desk::take_output() {
    std::vector<Json> frames;
    flush_output([&](const Json& frame) {
        frames.push_back(frame);
        return true;
    });
    return frames;
}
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
    const auto& activity = c.automatic ? c.automatic->activity : foreground;
    Signals signals{};
    for (const auto& request : c.prompts) {
        if (request.kind == PromptKind::Approval || request.blocking) signals.blocking = true;
        if (request.kind == PromptKind::Question) signals.question = true;
    }
    signals.compact = !activity.compacting.empty();
    signals.command = !activity.active_tools.empty();
    signals.search = std::ranges::any_of(activity.searches, [](const auto& pair) { return !pair.second.finished; });
    signals.stream = !activity.streaming.empty();
    return cooldex_activity(&c, c.terminal, &signals);
}

bool Desk::can_copy_login() const {
    return account == Auth::Waiting && !pending_login.url.empty();
}

std::string Desk::take_login_copy() {
    // A redraw or failed cancellation must not overwrite a newer clipboard.
    if (!std::exchange(pending_login.copy_requested, false)) return {};
    return pending_login.url;
}

void Desk::login_event(unsigned event) {
    switch (cooldex_login(&account, event)) {
    case LOGIN_READ:
        pending_login = {};
        return request("account/read", {{"refreshToken", false}});
    case LOGIN_REQUEST:
        return request("account/login/start", {{"type", "chatgpt"}});
    case LOGIN_COPY:
        pending_login.copy_requested = true;
        break;
    case LOGIN_WITHDRAW:
        pending_login.copy_requested = false;
        return request("account/login/cancel", {{"loginId", pending_login.id}});
    case LOGIN_RETRY_CANCEL:
        notice = "The server didn’t confirm cancellation. Try canceling again.";
        break;
    case LOGIN_ENABLE:
        notice.clear();
        fact({Q_FOCUS, selected, 1});
        break;
    }
}

void Desk::retire_delivery(Word slot, bool disconnected) {
    auto& c = conversations.at(slot - 1);
    for (;;) {
        const auto effect = fact({Q_RETIRE, slot, disconnected});
        if (effect.kind == Q_NONE) break;
        auto edit = c.queued.extract(effect.id);
        if (edit.empty()) throw std::logic_error("Missing retired edit");
        restored.push_back({slot, effect.source, std::move(edit.mapped())});
    }
}

void Desk::disconnect(std::string reason) {
    if (account == Auth::Offline) return;
    auto& current = current_thread();
    const Word starting = current.starting;
    // thread/start carries only options. All other wholly unwritten text is
    // still in this ordered outbox, even behind a partial write on another slot.
    if (starting && current.thread_id.empty()) recover_input(selected, starting);
    for (const auto& item : std::exchange(output, {})) {
        if (!item.slot) continue;
        if (item.attempt) recover_input(item.slot, item.attempt);
        else recover_answers(item.slot, item.frame.at("result").at("answers"));
    }
    if (starting) {
        retire_delivery(selected, false);
        // Without a reply we can still recognize older roots. Never dispatch
        // a buffered server request after losing the connection.
        std::erase_if(early, [](const Json& frame) { return frame.contains("id"); });
        replay_early();
        if (account == Auth::Offline) return; // Incompatible buffered notification.
    }
    stop_transport();
    foreground.settle_unfinished_tools(current);
    abandon_requests();
    for (Word slot = 1; slot <= conversations.size(); ++slot) {
        auto& c = conversations[slot - 1];
        if (c.running) c.add({"system", "Connection lost before the response finished.", ""});
        retire_delivery(slot, true);
        stop_observing(c);
        for (const auto& [id, delivery] : c.awaiting_receipt) {
            c.entries[delivery.entry].status = "Unconfirmed";
            c.touch(delivery.entry);
        }
        c.prompts.clear();
    }
    loading_project.reset();
    projects.loading = false;
    login_event(LOGIN_LOST);
    notice = std::move(reason);
    pending_login = {};
    output.clear();
    requests.clear();
}

Result Desk::open(Conversation next) {
    if (account != Auth::Ready) return denied("Sign in with ChatGPT to get started.");
    if (resuming()) return denied("Wait for the saved project to open.");
    if (!targets().navigate) return denied("Wait for the response or stop the turn.");
    if (conversations.size() == QUEUE_THREADS) return denied("This window can hold up to eight conversations.");
    conversations.push_back(std::move(next));
    return act("focus", conversations.size());
}

Targets Desk::targets() const {
    const auto& c = conversations[selected - 1];
    Targets keys;
    cooldex_targets(&c, selected, account == Auth::Ready, resuming(), !c.queued.empty(), &keys);
    return keys;
}

Result Desk::act(const std::string& action, Word slot, const std::string& value, Word token) {
    if (!slot || slot > conversations.size()) return denied("Conversation not found.");
    if (action == "login" && account == Auth::SignedOut) {
        notice = login_blocker();
        if (!notice.empty()) return denied(notice);
        login_event(LOGIN_BEGIN);
        return {};
    }
    if (action == "copyLink") {
        if (!can_copy_login()) return denied("The sign-in link is no longer available.");
        pending_login.copy_requested = true;
        return {};
    }
    if (action == "cancel" && account == Auth::Waiting) {
        notice = "Sign-in canceled.";
        login_event(LOGIN_CANCEL);
        return {};
    }

    if (action == "new") return open({});
    auto& c = current_thread();
    const auto keys = targets();
    if (action == "focus") {
        if (resuming()) return denied("Wait for the saved project to open.");
        if (!keys.navigate) return denied("Wait for the response or stop the turn.");
        selected = slot;
        fact({Q_FOCUS, selected, account == Auth::Ready && !current_thread().offline});
        if (account == Auth::Ready) notice.clear();
        return {};
    }
    if (slot != selected) return denied("Open the conversation first.");
    if (action == "stop" && keys.stop && (!token || token == keys.stop)) {
        auto effect = fact({Q_ESC, slot});
        if (effect.kind != Q_INTERRUPT) return denied("There’s no active turn to stop.");
        request("turn/interrupt", {{"threadId", c.thread_id}, {"turnId", c.running ? turn_id : c.automatic->id}}, effect.turn);
        return {};
    }
    if (account != Auth::Ready || c.offline) return denied("You can’t send messages in this conversation.");
    if (action == "respond" || action == "skip") return respond(token, value, action == "skip");
    if (action == "steer") {
        if (!token || keys.steer != token)
            return denied("You can’t intervene in this turn. Your draft is still here.");
        return submit(value, true);
    }
    if (action == "queue") {
        if (!token || keys.queue != token)
            return denied("You can’t queue for this turn. Your draft is still here.");
        if (value.find_first_not_of(" \t\r\n") == std::string::npos) return denied("Enter a message first.");
        Event input{Q_TAB, slot, ++sequence, Q_PROMPT};
        Effect effect{};
        auto result = apply(input, effect);
        if (result == Q_FULL) return denied("The queue is full. Your draft is still here.");
        if (result != Q_OK || effect.kind != Q_NONE) throw std::logic_error("Expected local queue admission");
        c.queued.emplace(input.value, value);
        notice.clear();
        return {};
    }
    if (action == "send") {
        if (c.hold) return denied("Select Release before sending.");
        if (!keys.send) return denied("Wait for the response or queued messages. Your draft is still here.");
        return submit(value, false);
    }
    if (action == "release" && token && token == keys.release) {
        fact({Q_RELEASE, slot, token});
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
        output.push_back({Json{{"method", "initialized"}}});
        login_event(LOGIN_INITIALIZED);
    } else if (method == "account/read") {
        if (failed) return disconnect("Couldn’t verify your account. Reopen Cooldex.");
        const auto& user = frame.at("result").at("account");
        if (user.is_null()) {
            login_event(LOGIN_NO_ACCOUNT);
        } else if (user.at("type") == "chatgpt") {
            login_event(LOGIN_VERIFIED);
        } else {
            disconnect("This Cooldex profile requires a ChatGPT account.");
        }
    } else if (method == "account/login/start") {
        if (failed) {
            login_event(LOGIN_NO_ACCOUNT);
            notice = "Couldn’t start sign-in. Check for another sign-in in progress.";
            return;
        }
        const auto& login = frame.at("result");
        pending_login.id = login.at("loginId").get<std::string>();
        if (pending_login.id.empty() || login.at("type") != "chatgpt")
            return disconnect("The server didn’t start ChatGPT sign-in.");
        auto url = login.at("authUrl").get<std::string>();
        if (!authorization_url(url)) {
            notice = "The sign-in link doesn’t point to auth.openai.com.";
            return login_event(LOGIN_CANCEL);
        }
        pending_login.url = std::move(url);
        login_event(LOGIN_LINK);
    } else if (method == "account/login/cancel") {
        if (failed) return login_event(LOGIN_CANCEL_FAILED);
        if (account != Auth::Cancelling) return;
        const auto& status = frame.at("result").at("status");
        if (status != "canceled" && status != "notFound")
            return disconnect("Invalid cancellation response.");
        login_event(LOGIN_CANCEL_DONE);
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
        if (!params.at("success").get<bool>() && account != Auth::Cancelling)
            notice = "Sign-in didn’t finish. Try signing in again.";
        login_event(LOGIN_COMPLETED);
    } else if (method == "account/updated") {
        login_event(LOGIN_UPDATED);
        if (account == Auth::Ready && frame.at("params").at("authMode") != "chatgpt")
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
    if (account == Auth::Offline) return;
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
