#include "desk.h"

#include <algorithm>
#include <stdexcept>
#include <utility>

namespace cooldex {
namespace {
constexpr auto retry_notice = "O servidor está tentando retomar a resposta.";

std::string client_id(Word attempt) {
    return "cooldex-" + std::to_string(attempt);
}

std::string failure_reason(const Json& turn) {
    if (turn.contains("error") && turn.at("error").contains("codexErrorInfo")) {
        const auto& code = turn.at("error").at("codexErrorInfo");
        if (code == "unauthorized") return "A conta não autorizou a resposta. Verifique o acesso ao Codex.";
        if (code == "usageLimitExceeded" || code == "rateLimitExceeded")
            return "Limite de uso atingido. Tente novamente mais tarde.";
        if (code == "contextWindowExceeded") return "A conversa atingiu o limite de contexto. Inicie outra conversa.";
    }
    return "Não foi possível concluir a resposta. A mensagem não será reenviada automaticamente.";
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
    auto first = text.find_first_not_of(" \t\r\n");
    if (first == std::string::npos) return {false, "Digite uma mensagem antes de enviar."};
    Event input{Word(intervene ? Q_INTERVENE : Q_ENTER), selected, ++sequence, Word(answer ? Q_ANSWER : Q_PROMPT)};
    Effect effect{};
    auto result = cooldex_queue_step(&book, &input, &effect);
    if (result == Q_FULL) return {false, "Há envios sem confirmação demais. Inicie outra conversa."};
    if (result != Q_OK || effect.kind != static_cast<Word>(intervene ? Q_STEER : Q_START))
        throw std::logic_error("The selected slot must match the delivery requested");

    auto& c = current_thread();
    notice.clear();
    const auto index = c.add({"user", text, intervene ? "Intervenção" : "Iniciando", effect.id, effect.attempt});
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
    entry.status = "Devolvida";
    c.touch(index);
}

void Desk::refuse_start() {
    auto& c = current_thread();
    fact({Q_REJECT, selected, c.starting});
    restore(selected, prompt, fact({Q_POLL, selected}));
    c.hold = c.starting;
    c.starting = 0;
    c.terminal = Activity::Stopped;
    early.clear();
    notice = "Envio recusado. Confira o rascunho e libere o envio.";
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
        if (selected == pending.slot) notice = "Intervenção recusada. O texto foi devolvido.";
        return;
    }
    if (frame.contains("error") || frame.at("result").at("turnId") != it->second.turn) {
        fact({Q_UNCERTAIN, pending.slot, pending.token});
        entry.status = "Sem confirmação";
    } else if (entry.status == "Intervenção") {
        entry.status = "Enviada";
    }
    c.touch(index);
}

void Desk::turn_reply(const Request& pending, const Json& frame) {
    if (pending.method == "turn/steer") return steer_reply(pending, frame);
    auto& c = current_thread();
    if (pending.method == "turn/interrupt") {
        if (pending.slot == selected && pending.token == c.stopping && frame.contains("error")) {
            fact({Q_INTERRUPT_REFUSED, selected, pending.token});
            c.stopping = 0;
            notice = "O servidor recusou a interrupção. A resposta continua.";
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
            return disconnect("O servidor não confirmou as permissões. Nenhum texto foi enviado.");
        c.thread_id = std::move(id);
        return start_turn();
    }
    if (frame.contains("error")) {
        if (definite_refusal(frame)) return refuse_start();
        fact({Q_DISCONNECT, selected});
        c.entries.at(prompt).status = "Sem confirmação";
        c.touch(prompt);
        c.add({"system", "Envio incerto. Copie o texto e inicie outra conversa.", ""});
        stop_observing(c);
        c.offline = true;
        c.starting = 0;
        early.clear();
        return;
    }

    const auto& turn = frame.at("result").at("turn");
    turn_id = turn.at("id").get<std::string>();
    if (turn_id.empty() || turn.at("status") != "inProgress")
        return disconnect("O servidor não confirmou o início da resposta.");
    c.running = ++sequence;
    if (c.project_tools.subagents) c.project_turns.insert(turn_id);
    fact({Q_STARTED, selected, c.starting, c.running});
    c.awaiting_receipt.emplace(client_id(c.starting), Delivery{turn_id, prompt});
    c.entries[prompt].status = "Enviada";
    c.touch(prompt);
    c.starting = 0;
    for (const auto& event : std::exchange(early, {})) receive(event);
}

void Desk::turn_event(const Json& frame) {
    const auto& params = frame.at("params");
    const auto& method = frame.at("method");
    auto thread_id = params.at("threadId").get<std::string>();
    auto it = std::find_if(conversations.begin(), conversations.end(),
                           [&](const auto& c) { return !c.thread_id.empty() && c.thread_id == thread_id; });
    if (it == conversations.end()) return child_event(frame);
    if (method == "turn/started") return;
    auto& c = *it;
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
                entry.status = "Registrada";
                c.touch(waiting->second.entry);
                pending_answers.erase(entry.attempt);
                c.awaiting_receipt.erase(waiting);
                return;
            }
        }
    }
    if (&c != &current_thread() || c.offline) return;
    if (c.starting) {
        // Only the RPC result identifies our turn. Replay early evidence in wire order.
        early.push_back(frame);
        return;
    }
    if (!c.running || turn_id != external_turn) return;
    if (method == "turn/completed") return finish(params.at("turn"));
    if (method == "error") {
        if (params.at("willRetry").get<bool>()) {
            streaming.clear();
            notice = retry_notice;
        }
        return;
    }
    if (method == "item/commandExecution/outputDelta" || method == "item/fileChange/patchUpdated")
        return tool_event(frame);
    const bool delta = method == "item/agentMessage/delta";
    const auto& item = delta ? params : params.at("item");
    if (!delta && item.at("type") != "agentMessage") return tool_event(frame);
    const auto& text = item.at(delta ? "delta" : "text").get_ref<const std::string&>();
    if (text.empty() && (method == "item/started" || delta)) return;
    if (!text.empty() && notice == retry_notice) notice.clear();

    const auto& item_id = item.at(delta ? "itemId" : "id").get_ref<const std::string&>();
    auto [pos, inserted] = assistant_items.emplace(item_id, c.entries.size());
    if (inserted) c.add({"agent", "", "Parcial"});
    auto& entry = c.entries[pos->second];
    if (entry.status.empty()) return;
    if (method == "item/completed") {
        if (entry.text != text) {
            entry.text = text;
            c.touch(pos->second, true);
        }
        entry.status.clear();
        streaming.erase(item_id);
        if (item.contains("questions") && item.at("questions").is_array() && !item.at("questions").empty())
            async_questions(item);
    } else if (inserted || delta) {
        entry.text += text;
        streaming.insert(item_id);
    }
    c.touch(pos->second);
}

void Desk::finish(const Json& turn) {
    auto& c = current_thread();
    const auto& status = turn.at("status");
    if (status != "completed" && status != "interrupted" && status != "failed")
        return disconnect("O servidor não confirmou o fim da resposta.");
    Word terminal = status == "interrupted" ? Q_INTERRUPTED : Q_COMPLETED;
    fact({terminal, selected, c.running});
    c.terminal = status == "completed" ? Activity::Complete : Activity::Stopped;
    for (const auto& [id, delivery] : c.awaiting_receipt) {
        if (delivery.turn != turn_id) continue;
        c.entries[delivery.entry].status = "Sem confirmação";
        c.touch(delivery.entry);
    }
    settle_unfinished_tools();
    if (status == "interrupted")
        c.add({"system", "Resposta interrompida.", ""});
    else if (status == "failed")
        c.add({"system", failure_reason(turn), ""});
    else if (std::none_of(assistant_items.begin(), assistant_items.end(), [&](const auto& item) {
        const auto& entry = c.entries[item.second];
        return entry.status.empty() && !entry.text.empty();
    }))
        c.add({"system", "O servidor encerrou o turno sem concluir uma resposta de texto.", ""});
    abandon_requests();
    notice.clear();
    turn_id.clear();
    assistant_items.clear();
    tools.clear();
    streaming.clear();
    compacting.clear();
    c.running = c.stopping = 0;
}
} // namespace cooldex
