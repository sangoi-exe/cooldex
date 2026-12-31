#include "desk.h"

#include <algorithm>
#include <stdexcept>
#include <utility>

namespace cooldex {
namespace {
constexpr auto retry_notice = "The server is trying to resume the response.";
constexpr auto intervention_pending = "Sending intervention";

std::string client_id(Word attempt) {
    return "cooldex-" + std::to_string(attempt);
}

std::string failure_reason(const Json& turn) {
    if (turn.contains("error") && turn.at("error").contains("codexErrorInfo")) {
        const auto& code = turn.at("error").at("codexErrorInfo");
        if (code == "unauthorized") return "Your account didn’t authorize the response. Check your Codex access.";
        if (code == "usageLimitExceeded" || code == "rateLimitExceeded")
            return "Usage limit reached. Try again later.";
        if (code == "contextWindowExceeded") return "Context limit reached. Start a new conversation.";
    }
    return "The response didn’t finish. Cooldex won’t resend the message automatically.";
}

bool definite_refusal(const Json& frame) {
    const auto& code = frame.at("error").at("code");
    return code == -32600 || code == -32602 || code == -32001;
}

Json turn_input(const Conversation& thread, const Entry& entry, const Prompt* question) {
    Json params{{"threadId", thread.thread_id}, {"clientUserMessageId", client_id(entry.attempt)}};
    std::string text = entry.text;
    if (question) {
        // The fork's AnsweredQuestion fragment limits the *title* to 512
        // bytes, but the original message ID and index identify the question.
        auto title = question->title;
        if (title.size() > 512) {
            size_t length = 512;
            while ((static_cast<unsigned char>(title[length]) & 0xc0) == 0x80) --length;
            title.resize(length);
        }
        std::replace(title.begin(), title.end(), '\n', ' ');
        std::replace(title.begin(), title.end(), '\r', ' ');
        if (question->question_id.size() > 512) {
            text = "> " + title + "\n\n" + entry.text;
        } else {
            auto replies = Json::array({{{"answer", text}, {"question", title}, {"questionItemId", question->question_id}}});
            text = "<send_user_message_question_reply>\n" + replies.dump() + "\n</send_user_message_question_reply>";
        }
        params["inputSource"] = "asyncQuestionAnswer";
    }
    params["input"] = Json::array({{{"type", "text"}, {"text", std::move(text)}}});
    return params;
}
} // namespace

unsigned Desk::apply(Event event, Effect& effect) {
    const auto result = cooldex_queue_step(&book, &event, &effect);
    if (result == Q_OK) cooldex_queue_view(&book, event.thread, &conversations.at(event.thread - 1));
    return result;
}

Effect Desk::fact(Event event) {
    Effect effect{};
    if (apply(event, effect) != Q_OK)
        throw std::logic_error("Unexpected native queue event");
    return effect;
}

Result Desk::submit(const std::string& text, bool intervene, const Prompt* answer) {
    if (!intervene && !ready_to_submit()) return {false, "Still receiving updates. Your draft is here."};
    if (text.find_first_not_of(" \t\r\n") == std::string::npos) return {false, "Enter a message first."};
    Event input{Word(intervene ? Q_INTERVENE : Q_ENTER), selected, ++sequence, Word(answer ? Q_ANSWER : Q_PROMPT)};
    Effect effect{};
    auto result = apply(input, effect);
    if (result == Q_FULL) return {false, "Too many unconfirmed messages. Start a new conversation."};
    if (result != Q_OK || effect.kind != static_cast<Word>(intervene ? Q_STEER : Q_START))
        throw std::logic_error("The selected slot must match the delivery requested");

    auto& c = current_thread();
    notice.clear();
    if (intervene) {
        const auto index = c.add({"user", text, intervention_pending, effect.id, effect.attempt});
        if (answer) pending_answers.emplace(effect.attempt, *answer);
        auto params = turn_input(c, c.entries[index], answer);
        params["expectedTurnId"] = turn_id;
        c.awaiting_receipt.emplace(client_id(effect.attempt), Delivery{turn_id, index});
        request("turn/steer", std::move(params), effect.attempt);
        return {};
    }

    begin_start(effect, text, answer);
    return {};
}

void Desk::dispatch_queued() {
    auto& c = current_thread();
    if (!targets().poll || !ready_to_submit()) return;
    while (!c.queued.empty()) {
        const auto effect = fact({Q_POLL, selected});
        if (effect.kind == Q_NONE) return;
        auto edit = c.queued.extract(effect.id);
        if (edit.empty() || effect.source != Q_PROMPT) throw std::logic_error("Missing queued prompt");
        if (effect.kind == Q_START) return begin_start(effect, std::move(edit.mapped()));
        if (effect.kind != Q_RESTORE || effect.attempt) throw std::logic_error("Expected an unsent edit");
        restored.push_back({selected, effect.source, std::move(edit.mapped())});
    }
}

void Desk::begin_start(Effect effect, std::string text, const Prompt* answer) {
    auto& c = current_thread();
    if (c.entries.empty() && c.project.empty()) {
        const auto first = text.find_first_not_of(" \t\r\n");
        c.title = text.substr(first, text.find_first_of("\r\n", first) - first);
    }
    prompt = c.add({"user", std::move(text), "Starting", effect.id, effect.attempt});
    if (answer) pending_answers.emplace(effect.attempt, *answer);
    if (c.thread_id.empty()) request("thread/start", thread_options(c));
    else start_turn();
}

void Desk::start_turn() {
    auto& c = current_thread();
    auto it = pending_answers.find(c.starting);
    c.awaiting_receipt.emplace(client_id(c.starting), Delivery{{}, prompt});
    request("turn/start", turn_input(c, c.entries.at(prompt), it == pending_answers.end() ? nullptr : &it->second), c.starting);
}

void Desk::recover_input(Word slot, Word attempt) {
    const auto effect = fact({Q_UNWRITTEN, slot, attempt});
    if (effect.kind == Q_NONE) return;
    auto& c = conversations.at(slot - 1);
    const auto delivery = c.awaiting_receipt.extract(client_id(attempt));
    // A handshake has no turn request and therefore no receipt entry yet.
    const size_t index = delivery.empty() ? prompt : delivery.mapped().entry;
    auto& entry = c.entries.at(index);
    if (effect.id != entry.occurrence || effect.attempt != entry.attempt)
        throw std::logic_error("Unwritten input lost its occurrence");
    pending_answers.erase(attempt);
    restored.push_back({slot, effect.source, entry.text});
    entry.status = "Returned";
    c.touch(index);
}

void Desk::restore(Word slot, size_t index, Effect effect) {
    auto& c = conversations.at(slot - 1);
    auto& entry = c.entries.at(index);
    if (effect.kind != Q_RESTORE || effect.thread != slot || effect.attempt != entry.attempt || effect.id != entry.occurrence)
        throw std::logic_error("Refused input did not return to its source");
    if (effect.source == Q_ANSWER) {
        auto answer = pending_answers.extract(entry.attempt);
        if (answer.empty()) throw std::logic_error("Missing rejected answer");
        answer.mapped().draft = entry.text;
        answer.mapped().key = ++sequence;
        c.prompts.push_back(std::move(answer.mapped()));
    } else {
        restored.push_back({slot, effect.source, entry.text});
    }
    entry.status = "Returned";
    c.touch(index);
}

void Desk::replay_early() {
    // The reply can join a server-initiated turn, start a different one, or
    // fail. Only after that decision can we associate buffered work correctly.
    for (const auto& event : std::exchange(early, {})) receive(event);
}

void Desk::refuse_start() {
    auto& c = current_thread();
    c.awaiting_receipt.erase(client_id(c.starting));
    fact({Q_REJECT, selected, c.starting});
    restore(selected, prompt, fact({Q_POLL, selected}));
    c.terminal = Activity::Stopped;
    notice = "Message rejected. Your text was returned.";
    replay_early();
}

void Desk::steer_reply(const Request& pending, const Json& frame) {
    auto& c = conversations.at(pending.slot - 1);
    auto it = c.awaiting_receipt.find(client_id(pending.token));
    if (it == c.awaiting_receipt.end()) return; // Already recorded, even if the RPC reply arrived later.
    auto index = it->second.entry;
    auto& entry = c.entries.at(index);
    if (frame.contains("error") && definite_refusal(frame)) {
        restore(pending.slot, index, fact({Q_REJECT, pending.slot, pending.token}));
        c.awaiting_receipt.erase(it);
        if (selected == pending.slot) notice = "Intervention rejected. Your text was returned.";
        return;
    }
    if (frame.contains("error") || frame.at("result").at("turnId") != it->second.turn) {
        fact({Q_UNCERTAIN, pending.slot, pending.token});
        entry.status = "Unconfirmed";
    } else if (entry.status == intervention_pending) {
        entry.status = "Sent";
    }
    c.touch(index);
}

void Desk::turn_reply(const Request& pending, const Json& frame) {
    if (pending.method == "turn/steer") return steer_reply(pending, frame);
    auto& c = conversations.at(pending.slot - 1);
    if (pending.method == "turn/interrupt") {
        if (pending.token == c.main_turn() && c.stopping && frame.contains("error")) {
            fact({Q_INTERRUPT_REFUSED, pending.slot, c.stopping});
            if (c.running) {
                notice = "The server declined the stop request. The turn is still running.";
            } else {
                c.add({"system", "The server declined the stop request.", ""});
            }
        }
        return; // An acknowledgement doesn't establish the terminal outcome.
    }
    if (pending.method == "thread/start") {
        if (frame.contains("error")) return refuse_start();
        const auto& result = frame.at("result");
        auto id = result.at("thread").at("id").get<std::string>();
        if (id.empty() || std::any_of(conversations.begin(), conversations.end(),
                                      [&](const auto& other) { return other.thread_id == id; }) ||
            !matches_scope(result, c.project))
            return disconnect("The server didn’t confirm permissions. No text was sent.");
        c.thread_id = std::move(id);
        return start_turn();
    }
    auto receipt = c.awaiting_receipt.find(client_id(c.starting));
    if (frame.contains("error")) {
        if (receipt != c.awaiting_receipt.end() && definite_refusal(frame)) return refuse_start();
        retire_delivery(selected, false);
        if (receipt != c.awaiting_receipt.end()) {
            c.entries.at(prompt).status = "Unconfirmed";
            c.touch(prompt);
            c.add({"system", "Delivery is uncertain. Copy your text and start another conversation.", ""});
        } else {
            c.add({"system", "Message recorded. The server didn’t confirm the active turn.", ""});
        }
        replay_early();
        return;
    }

    const auto& turn = frame.at("result").at("turn");
    const auto& id = turn.at("id").get_ref<const std::string&>();
    if (id.empty() || turn.at("status") != "inProgress")
        return disconnect("The server didn’t confirm the start of the turn.");
    // This client never supplies a root. If the service returns an older
    // root, it steered our input into an automatic turn, not a new one.
    bool joined = false;
    if (c.project_tools.subagents) {
        const auto& root = turn.at("rootTurnId").get_ref<const std::string&>();
        joined = root != id;
        c.project_turns.emplace(id, root);
    }
    const Word token = ++sequence;
    fact({Word(joined ? Q_JOINED : Q_STARTED), selected, c.starting, token});
    if (joined) observe_wake(c, id, token);
    else turn_id = id;
    if (receipt != c.awaiting_receipt.end()) {
        receipt->second.turn = id;
        c.entries[prompt].status = "Sent";
        c.touch(prompt);
    }
    replay_early();
}

void Desk::observe_wake(Conversation& c, const std::string& id, Word token) {
    const bool earlier = c.main_turn() != token;
    auto row = c.add({"system", "The agent resumed this project automatically.", earlier ? "Awaiting result" : "Running"});
    auto& stream = earlier ? c.draining : c.automatic;
    stream = AutomaticTurn{id, token, row, {}};
}

void Desk::turn_event(const Json& frame) {
    const auto& params = frame.at("params");
    const auto& method = frame.at("method");
    auto thread_id = params.at("threadId").get<std::string>();
    auto it = std::find_if(conversations.begin(), conversations.end(),
                           [&](const auto& c) { return !c.thread_id.empty() && c.thread_id == thread_id; });
    if (it == conversations.end()) return child_event(frame);
    auto& c = *it;
    if (method == "turn/started") {
        if (!c.project_tools.subagents) return;
        if (c.starting) {
            early.push_back(frame);
            return;
        }
        const auto& turn = params.at("turn");
        const auto& id = turn.at("id").get_ref<const std::string&>();
        const auto* root = turn.at("rootTurnId").get_ptr<const std::string*>();
        if (turn.at("status") != "inProgress" || id.empty() || !root || id == *root || !c.project_turns.contains(*root)) return;
        if (!c.project_turns.emplace(id, *root).second) return;
        const Word token = ++sequence;
        fact({Q_OBSERVED, static_cast<Word>(it - conversations.begin()) + 1, token});
        observe_wake(c, id, token);
        return;
    }
    const auto& id = method == "turn/completed" ? params.at("turn").at("id") : params.at("turnId");
    auto external_turn = id.get<std::string>();

    if (method == "item/started" || method == "item/completed") {
        const auto& item = params.at("item");
        if (item.at("type") == "subAgentActivity") return child_event(frame);
        if (item.at("type") == "userMessage" && item.contains("clientId") && item.at("clientId").is_string()) {
            auto waiting = c.awaiting_receipt.find(item.at("clientId").get_ref<const std::string&>());
            if (waiting != c.awaiting_receipt.end() && !external_turn.empty() &&
                (waiting->second.turn.empty() || waiting->second.turn == external_turn)) {
                auto slot = static_cast<Word>(it - conversations.begin()) + 1;
                auto& entry = c.entries[waiting->second.entry];
                fact({Q_RECEIPT, slot, entry.attempt});
                entry.status = "Recorded";
                c.touch(waiting->second.entry);
                pending_answers.erase(entry.attempt);
                c.awaiting_receipt.erase(waiting);
                return;
            }
        }
    }
    if (c.starting) {
        // Only the RPC result identifies our turn. Replay early evidence in wire order.
        early.push_back(frame);
        return;
    }
    AutomaticTurn* wake = nullptr;
    if (c.automatic && c.automatic->id == external_turn) wake = &*c.automatic;
    else if (c.draining && c.draining->id == external_turn) wake = &*c.draining;
    else if (!c.running || turn_id != external_turn) return;
    if (method == "turn/completed") return finish(c, params.at("turn"), wake);
    auto& activity = wake ? wake->activity : foreground;
    if (method == "error") {
        if (params.at("willRetry").get<bool>()) {
            activity.streaming.clear();
            if (!wake) notice = retry_notice;
        }
        return;
    }
    if (method == "item/commandExecution/outputDelta" || method == "item/fileChange/patchUpdated")
        return activity.tool_event(c, frame);
    const bool delta = method == "item/agentMessage/delta";
    const auto& item = delta ? params : params.at("item");
    if (!delta && item.at("type") != "agentMessage") return activity.tool_event(c, frame);
    const auto& text = item.at(delta ? "delta" : "text").get_ref<const std::string&>();
    if (text.empty() && (method == "item/started" || delta)) return;
    if (!wake && !text.empty() && notice == retry_notice) notice.clear();

    const auto& item_id = item.at(delta ? "itemId" : "id").get_ref<const std::string&>();
    auto [pos, inserted] = activity.assistant_items.emplace(item_id, c.entries.size());
    if (inserted) c.add({"agent", "", "Partial"});
    auto& entry = c.entries[pos->second];
    if (entry.status.empty()) return;
    if (method == "item/completed") {
        if (entry.text != text) {
            entry.text = text;
            c.touch(pos->second, true);
        }
        entry.status.clear();
        activity.streaming.erase(item_id);
        if (!wake && item.contains("questions") && item.at("questions").is_array() && !item.at("questions").empty())
            async_questions(item);
    } else if (inserted || delta) {
        entry.text += text;
        activity.streaming.insert(item_id);
    }
    c.touch(pos->second);
}

void Desk::finish(Conversation& c, const Json& turn, AutomaticTurn* wake) {
    const auto& status = turn.at("status");
    if (status != "completed" && status != "interrupted" && status != "failed")
        return disconnect("The server didn’t confirm the end of the turn.");
    auto outcome = status == "completed" ? Activity::Complete : Activity::Stopped;
    Word terminal = status == "interrupted" ? Q_INTERRUPTED : Q_COMPLETED;
    const auto& completed_id = wake ? wake->id : turn_id;
    for (const auto& [id, delivery] : c.awaiting_receipt) {
        if (delivery.turn != completed_id) continue;
        c.entries[delivery.entry].status = "Unconfirmed";
        c.touch(delivery.entry);
    }
    if (wake) {
        wake->activity.settle_unfinished_tools(c);
        auto index = wake->entry;
        if (status == "completed") c.entries[index].status = "Completed";
        else if (status == "interrupted") c.entries[index].status = "Interrupted";
        else c.entries[index].status = "Failed";
        c.touch(index);
        if (wake->token != c.main_turn()) {
            c.draining.reset();
            return;
        }
        fact({terminal, static_cast<Word>(&c - conversations.data()) + 1, wake->token});
        c.automatic.reset();
        c.terminal = outcome;
        return;
    }
    fact({terminal, selected, c.running});
    c.terminal = outcome;
    foreground.settle_unfinished_tools(c);
    if (status == "interrupted")
        c.add({"system", "Response interrupted.", ""});
    else if (status == "failed")
        c.add({"system", failure_reason(turn), ""});
    else if (std::none_of(foreground.assistant_items.begin(), foreground.assistant_items.end(), [&](const auto& item) {
        const auto& entry = c.entries[item.second];
        return entry.status.empty() && !entry.text.empty();
    }))
        c.add({"system", "The server ended the turn without a complete text response.", ""});
    abandon_requests();
    notice.clear();
    turn_id.clear();
    foreground = {};
}
} // namespace cooldex
