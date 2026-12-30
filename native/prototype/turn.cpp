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

Json environment(const std::string& path) {
    return Json::array({{{"environmentId", "local"}, {"cwd", path}, {"runtimeWorkspaceRoots", Json::array({path})}}});
}

Json thread_options(const Conversation& c, const std::string& work) {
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
    return {{"ephemeral", true}, {"cwd", project}, {"runtimeWorkspaceRoots", Json::array({project})},
            {"environments", environment(project)}, {"approvalPolicy", "on-request"},
            {"approvalsReviewer", "user"}, {"sandbox", "workspace-write"}, {"config", std::move(config)}};
}

bool matches_scope(const Json& result, const std::string& project, const std::string& work) {
    const auto& thread = result.at("thread");
    const auto& sandbox = result.at("sandbox");
    const auto& cwd = project.empty() ? work : project;
    if (thread.at("ephemeral") != true || thread.at("canAcceptDirectInput") != true ||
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

Effect Desk::fact(Event event) {
    Effect effect{};
    if (cooldex_queue_step(&book, &event, &effect) != Q_OK)
        throw std::logic_error("Unexpected native queue event");
    return effect;
}

Result Desk::submit(const std::string& text, bool intervene, const Prompt* answer) {
    if (current_thread().automatic_target())
        return {false, "The agent resumed work. Your draft is still here."};
    auto first = text.find_first_not_of(" \t\r\n");
    if (first == std::string::npos) return {false, "Enter a message first."};
    Event input{Word(intervene ? Q_INTERVENE : Q_ENTER), selected, ++sequence, Word(answer ? Q_ANSWER : Q_PROMPT)};
    Effect effect{};
    auto result = cooldex_queue_step(&book, &input, &effect);
    if (result == Q_FULL) return {false, "Too many unconfirmed messages. Start a new conversation."};
    if (result != Q_OK || effect.kind != static_cast<Word>(intervene ? Q_STEER : Q_START))
        throw std::logic_error("The selected slot must match the delivery requested");

    auto& c = current_thread();
    notice.clear();
    const auto index = c.add({"user", text, intervene ? intervention_pending : "Starting", effect.id, effect.attempt});
    if (answer) pending_answers.emplace(effect.attempt, *answer);
    if (intervene) {
        auto params = turn_input(c, c.entries[index], answer);
        params["expectedTurnId"] = turn_id;
        c.awaiting_receipt.emplace(client_id(effect.attempt), Delivery{turn_id, index});
        request("turn/steer", std::move(params), effect.attempt);
        return {};
    }

    prompt = index;
    c.starting = effect.attempt;
    if (prompt == 0 && c.project.empty()) c.title = text.substr(first, text.find_first_of("\r\n", first) - first);
    if (c.thread_id.empty()) request("thread/start", thread_options(c, work));
    else start_turn();
    return {};
}

void Desk::start_turn() {
    const auto& c = current_thread();
    auto it = pending_answers.find(c.starting);
    request("turn/start", turn_input(c, c.entries.at(prompt), it == pending_answers.end() ? nullptr : &it->second));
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
    fact({Q_REJECT, selected, c.starting});
    restore(selected, prompt, fact({Q_POLL, selected}));
    c.hold = c.starting;
    c.starting = 0;
    c.terminal = Activity::Stopped;
    notice = "Message rejected. Check your draft and select Release.";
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
            if (c.running) {
                fact({Q_INTERRUPT_REFUSED, pending.slot, c.stopping});
                notice = "The server declined the stop request. The turn is still running.";
            } else {
                c.add({"system", "The server declined the stop request.", ""});
            }
            c.stopping = 0;
        }
        return; // An acknowledgement doesn't establish the terminal outcome.
    }
    if (pending.method == "thread/start") {
        if (frame.contains("error")) return refuse_start();
        const auto& result = frame.at("result");
        auto id = result.at("thread").at("id").get<std::string>();
        if (id.empty() || std::any_of(conversations.begin(), conversations.end(),
                                      [&](const auto& other) { return other.thread_id == id; }) ||
            !matches_scope(result, c.project, work))
            return disconnect("The server didn’t confirm permissions. No text was sent.");
        c.thread_id = std::move(id);
        return start_turn();
    }
    if (frame.contains("error")) {
        if (definite_refusal(frame)) return refuse_start();
        fact({Q_DISCONNECT, selected});
        c.entries.at(prompt).status = "Unconfirmed";
        c.touch(prompt);
        c.add({"system", "Delivery is uncertain. Copy your text and start another conversation.", ""});
        c.offline = true;
        c.starting = 0;
        replay_early();
        return;
    }

    const auto& turn = frame.at("result").at("turn");
    turn_id = turn.at("id").get<std::string>();
    if (turn_id.empty() || turn.at("status") != "inProgress")
        return disconnect("The server didn’t confirm the start of the turn.");
    if (c.project_tools.subagents)
        c.project_turns.emplace(turn_id, turn.at("rootTurnId").get<std::string>());
    c.running = ++sequence;
    fact({Q_STARTED, selected, c.starting, c.running});
    c.awaiting_receipt.emplace(client_id(c.starting), Delivery{turn_id, prompt});
    c.entries[prompt].status = "Sent";
    c.touch(prompt);
    c.starting = 0;
    replay_early();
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
        auto row = c.add({"system", "The agent resumed this project automatically.", c.running ? "Awaiting result" : "Running"});
        c.automatic = AutomaticTurn{id, ++sequence, row, {}};
        return;
    }
    const auto& id = method == "turn/completed" ? params.at("turn").at("id") : params.at("turnId");
    auto external_turn = id.get<std::string>();

    if (method == "item/started" || method == "item/completed") {
        const auto& item = params.at("item");
        if (item.at("type") == "subAgentActivity") return child_event(frame);
        if (item.at("type") == "userMessage" && item.contains("clientId") && item.at("clientId").is_string()) {
            auto waiting = c.awaiting_receipt.find(item.at("clientId").get_ref<const std::string&>());
            if (waiting != c.awaiting_receipt.end() && waiting->second.turn == external_turn) {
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
    const bool automatic = c.automatic && c.automatic->id == external_turn;
    if (!automatic && (!c.running || turn_id != external_turn)) return;
    if (method == "turn/completed") return finish(c, params.at("turn"), automatic);
    auto& activity = automatic ? c.automatic->activity : foreground;
    if (method == "error") {
        if (params.at("willRetry").get<bool>()) {
            activity.streaming.clear();
            if (!automatic) notice = retry_notice;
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
    if (!automatic && !text.empty() && notice == retry_notice) notice.clear();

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
        if (!automatic && item.contains("questions") && item.at("questions").is_array() && !item.at("questions").empty())
            async_questions(item);
    } else if (inserted || delta) {
        entry.text += text;
        activity.streaming.insert(item_id);
    }
    c.touch(pos->second);
}

void Desk::finish(Conversation& c, const Json& turn, bool automatic) {
    const auto& status = turn.at("status");
    if (status != "completed" && status != "interrupted" && status != "failed")
        return disconnect("The server didn’t confirm the end of the turn.");
    auto outcome = status == "completed" ? Activity::Complete : Activity::Stopped;
    if (automatic) {
        c.automatic->activity.settle_unfinished_tools(c);
        auto index = c.automatic->entry;
        if (status == "completed") c.entries[index].status = "Completed";
        else if (status == "interrupted") c.entries[index].status = "Interrupted";
        else c.entries[index].status = "Failed";
        c.touch(index);
        c.automatic.reset();
        if (!c.running) {
            c.terminal = outcome;
            c.stopping = 0;
        }
        return;
    }
    Word terminal = status == "interrupted" ? Q_INTERRUPTED : Q_COMPLETED;
    fact({terminal, selected, c.running});
    c.terminal = outcome;
    for (const auto& [id, delivery] : c.awaiting_receipt) {
        if (delivery.turn != turn_id) continue;
        c.entries[delivery.entry].status = "Unconfirmed";
        c.touch(delivery.entry);
    }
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
    c.running = c.stopping = 0;
}
} // namespace cooldex
