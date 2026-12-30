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
} // namespace

Effect Desk::fact(Event event) {
    Effect effect{};
    if (cooldex_queue_step(&book, &event, &effect) != Q_OK)
        throw std::logic_error("Unexpected native queue event");
    return effect;
}

Result Desk::submit(const std::string& text) {
    auto first = text.find_first_not_of(" \t\r\n");
    if (first == std::string::npos) return {false, "Digite uma mensagem antes de enviar."};
    Event input{Q_ENTER, selected, ++sequence, Q_PROMPT};
    Effect effect{};
    auto result = cooldex_queue_step(&book, &input, &effect);
    if (result == Q_FULL) return {false, "Há envios sem confirmação demais. Inicie outra conversa."};
    if (result != Q_OK || effect.kind != Q_START)
        throw std::logic_error("The foreground slot must be idle before a submission");

    auto& c = current_thread();
    notice.clear();
    prompt = c.entries.size();
    c.starting = effect.attempt;
    c.entries.push_back({"user", text, "Iniciando", effect.id, effect.attempt});
    if (prompt == 0) c.title = text.substr(first, text.find_first_of("\r\n", first) - first);
    if (c.thread_id.empty()) {
        request("thread/start", {
            {"ephemeral", true}, {"cwd", work}, {"environments", Json::array()},
            {"approvalPolicy", "never"}, {"sandbox", "read-only"}
        });
    } else {
        start_turn();
    }
    return {};
}

void Desk::start_turn() {
    const auto& c = current_thread();
    request("turn/start", {
        {"threadId", c.thread_id}, {"clientUserMessageId", client_id(c.starting)},
        {"input", Json::array({{{"type", "text"}, {"text", c.entries.at(prompt).text}}})}
    });
}

void Desk::refuse_start() {
    auto& c = current_thread();
    fact({Q_REJECT, selected, c.starting});
    auto effect = fact({Q_POLL, selected});
    auto& entry = c.entries.at(prompt);
    if (effect.kind != Q_RESTORE || effect.attempt != c.starting || effect.id != entry.occurrence)
        throw std::logic_error("Refused start did not return to the composer");
    restored.push_back({effect.thread, effect.source, entry.text});
    entry.status = "Devolvida";
    c.hold = effect.attempt;
    c.starting = 0;
    early.clear();
    notice = "O servidor recusou o envio. Revise o rascunho antes de liberar.";
}

void Desk::turn_reply(const Request& pending, const Json& frame) {
    auto& c = current_thread();
    if (pending.method == "turn/interrupt") {
        if (pending.token == c.stopping && frame.contains("error")) {
            fact({Q_INTERRUPT_REFUSED, selected, pending.token});
            c.stopping = 0;
            notice = "O servidor recusou a interrupção. A resposta continua.";
        }
        return; // An acknowledgement doesn't establish the terminal outcome.
    }
    if (pending.method == "thread/start") {
        if (frame.contains("error")) return refuse_start(); // No text sent yet.
        const auto& result = frame.at("result");
        const auto& thread = result.at("thread");
        const auto& sandbox = result.at("sandbox");
        auto id = thread.at("id").get<std::string>();
        if (id.empty() || std::any_of(conversations.begin(), conversations.end(),
                                      [&](const auto& other) { return other.thread_id == id; }) ||
            thread.at("ephemeral") != true || thread.at("canAcceptDirectInput") != true ||
            thread.at("environments") != Json::array() || thread.at("cwd") != work ||
            result.at("cwd") != work || result.at("approvalPolicy") != "never" ||
            sandbox.at("type") != "readOnly" || sandbox.at("networkAccess") != false)
            return disconnect("O servidor não confirmou uma conversa isolada. Nenhum texto foi enviado.");
        c.thread_id = std::move(id);
        return start_turn();
    }
    if (frame.contains("error")) {
        const auto& code = frame.at("error").at("code");
        if (code == -32600 || code == -32602 || code == -32001) return refuse_start();
        // An internal error is not proof that no work reached the server.
        fact({Q_DISCONNECT, selected});
        c.entries.at(prompt).status = "Sem confirmação";
        c.entries.push_back({"system", "Envio incerto. Copie o texto e inicie outra conversa.", ""});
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
    fact({Q_STARTED, selected, c.starting, c.running});
    c.awaiting_receipt.emplace(turn_id, prompt);
    c.entries[prompt].status = "Enviada";
    c.starting = 0;
    for (const auto& event : std::exchange(early, {})) turn_event(event);
}

void Desk::turn_event(const Json& frame) {
    const auto& params = frame.at("params");
    const auto& method = frame.at("method");
    auto thread_id = params.at("threadId").get<std::string>();
    auto it = std::find_if(conversations.begin(), conversations.end(),
                           [&](const auto& c) { return !c.thread_id.empty() && c.thread_id == thread_id; });
    if (it == conversations.end()) return;
    auto& c = *it;
    const auto& id = method == "turn/completed" ? params.at("turn").at("id") : params.at("turnId");
    auto external_turn = id.get<std::string>();

    if (method == "item/started" || method == "item/completed") {
        const auto& item = params.at("item");
        if (item.at("type") == "userMessage") {
            auto waiting = c.awaiting_receipt.find(external_turn);
            if (waiting != c.awaiting_receipt.end()) {
                auto& entry = c.entries[waiting->second];
                if (item.contains("clientId") && item.at("clientId") == client_id(entry.attempt)) {
                    auto slot = static_cast<Word>(it - conversations.begin()) + 1;
                    fact({Q_RECEIPT, slot, entry.attempt});
                    entry.status = "Registrada";
                    c.awaiting_receipt.erase(waiting);
                }
                return;
            }
        } else if (item.at("type") != "agentMessage") {
            return;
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
        if (params.at("willRetry").get<bool>()) notice = retry_notice;
        return;
    }
    bool delta = method == "item/agentMessage/delta";
    const auto& item = delta ? params : params.at("item");
    if (!delta && item.at("type") != "agentMessage") return;
    const auto& text = item.at(delta ? "delta" : "text").get_ref<const std::string&>();
    if (method == "item/started" && text.empty()) return;
    if (!text.empty() && notice == retry_notice) notice.clear();

    // A retry can start a different item without completing the first one.
    // Only the completed snapshot makes that item's text authoritative.
    const auto& item_id = item.at(delta ? "itemId" : "id").get_ref<const std::string&>();
    auto [pos, inserted] = assistant_items.emplace(item_id, c.entries.size());
    if (inserted) c.entries.push_back({"agent", "", "Parcial"});
    auto& entry = c.entries[pos->second];
    if (method == "item/completed") {
        entry.text = text;
        entry.status.clear();
    } else if (inserted || delta) {
        entry.text += text;
    }
}

void Desk::finish(const Json& turn) {
    auto& c = current_thread();
    const auto& status = turn.at("status");
    if (status != "completed" && status != "interrupted" && status != "failed")
        return disconnect("O servidor não confirmou o fim da resposta.");
    // There are no steers or queued follow-ups in this client. A failure closes
    // the slot like any other non-interruption, without reporting success.
    Word terminal = status == "interrupted" ? Q_INTERRUPTED : Q_COMPLETED;
    fact({terminal, selected, c.running});
    if (c.awaiting_receipt.contains(turn_id)) c.entries[prompt].status = "Sem confirmação";
    if (status == "interrupted")
        c.entries.push_back({"system", "Resposta interrompida.", ""});
    else if (status == "failed")
        c.entries.push_back({"system", failure_reason(turn), ""});
    else if (std::none_of(assistant_items.begin(), assistant_items.end(), [&](const auto& item) {
        const auto& entry = c.entries[item.second];
        return entry.status.empty() && !entry.text.empty();
    }))
        c.entries.push_back({"system", "O servidor encerrou o turno sem concluir uma resposta de texto.", ""});
    notice.clear();
    turn_id.clear();
    assistant_items.clear();
    c.running = c.stopping = 0;
}
} // namespace cooldex
