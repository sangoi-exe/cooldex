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

Desk::Desk(std::string profile, std::string work, bool (*port_available)())
    : profile(std::move(profile)), work(std::move(work)), port_available(port_available) {
    request("initialize", {
        {"clientInfo", {{"name", "cooldex"}, {"title", "Cooldex"}, {"version", "0.1.0"}}},
        {"capabilities", {{"experimentalApi", true}}}
    });
}

void Desk::request(const std::string& method, Json params, Word token) {
    requests.emplace(++request_id, Request{method, token});
    output.push_back({{"id", request_id}, {"method", method}, {"params", std::move(params)}});
}

std::vector<Json> Desk::take_output() { return std::exchange(output, {}); }
std::vector<Restored> Desk::take_restored() { return std::exchange(restored, {}); }
Login Desk::take_login() { return std::exchange(browser, {}); }

void Desk::read_account() {
    login_id.clear();
    account = "checking";
    request("account/read", {{"refreshToken", false}});
}

void Desk::cancel_login(std::string reason) {
    account = "cancelling";
    notice = std::move(reason);
    request("account/login/cancel", {{"loginId", login_id}});
}

void Desk::browser_failed(const std::string& id) {
    if (account == "waiting" && id == login_id)
        cancel_login("Não foi possível abrir o navegador. Verifique o PowerShell do Windows.");
}

void Desk::disconnect(std::string reason) {
    if (account == "offline") return;
    for (Word slot = 1; slot <= conversations.size(); ++slot) {
        auto& c = conversations[slot - 1];
        fact({Q_DISCONNECT, slot});
        if (c.starting) c.entries.at(prompt).status = "Sem confirmação";
        for (const auto& [id, index] : c.awaiting_receipt)
            c.entries[index].status = "Sem confirmação";
        if (c.running) c.entries.push_back({"system", "Conexão perdida antes do fim da resposta.", ""});
        c.starting = c.running = c.stopping = 0;
        c.offline = true;
    }
    account = "offline";
    notice = std::move(reason);
    browser = {};
    output.clear();
    requests.clear();
    early.clear();
}

Result Desk::act(const std::string& action, Word slot, const std::string& value, Word token) {
    if (!slot || slot > conversations.size()) return denied("Conversa inexistente.");
    if (action == "login" && account == "signedOut") {
        // The installed server tries to cancel a login already listening on 1455.
        if (!port_available()) {
            notice = "Porta 1455 indisponível. Termine o outro login antes de tentar novamente.";
            return denied(notice);
        }
        notice.clear();
        account = "loginStarting";
        request("account/login/start", {{"type", "chatgpt"}});
        return {};
    }
    if (action == "cancel" && account == "waiting") {
        cancel_login("Login cancelado.");
        return {};
    }

    auto& c = current_thread();
    if (action == "focus" || action == "new") {
        if (c.starting || c.running) return denied("Aguarde a resposta ou interrompa o turno.");
        if (action == "new") {
            if (account != "ready") return denied("Entre com o ChatGPT para começar.");
            if (conversations.size() == QUEUE_THREADS) return denied("Limite de oito conversas nesta janela.");
            conversations.emplace_back();
            slot = conversations.size();
        }
        selected = slot;
        fact({Q_FOCUS, selected, account == "ready" && !current_thread().offline});
        if (account == "ready") notice.clear();
        return {};
    }
    if (slot != selected) return denied("Abra a conversa antes de continuar.");
    if (account != "ready" || c.offline) return denied("Esta conversa não está disponível para envio.");
    if (action == "send") {
        if (c.starting || c.running) return denied("Aguarde o fim da resposta. Seu rascunho foi mantido.");
        if (c.hold) return denied("Libere o envio antes de continuar.");
        return submit(value);
    }
    if (action == "stop") {
        auto effect = fact({Q_ESC, slot});
        if (effect.kind != Q_INTERRUPT) return denied("Não há outra resposta para interromper.");
        c.stopping = effect.attempt;
        request("turn/interrupt", {{"threadId", c.thread_id}, {"turnId", turn_id}}, c.stopping);
        return {};
    }
    if (action == "release" && token && token == c.hold) {
        fact({Q_RELEASE, slot, token});
        c.hold = 0;
        notice.clear();
        return {};
    }
    return denied("Ação indisponível.");
}

void Desk::reply(const Request& pending, const Json& frame) {
    const auto& method = pending.method;
    bool failed = frame.contains("error");
    if (method == "initialize") {
        if (failed || frame.at("result").at("codexHome") != profile)
            return disconnect("Não foi possível confirmar o perfil privado do Cooldex.");
        output.push_back({{"method", "initialized"}});
        read_account();
    } else if (method == "account/read") {
        if (failed) return disconnect("Não foi possível verificar a conta. Reabra o Cooldex.");
        const auto& user = frame.at("result").at("account");
        if (user.is_null()) {
            account = "signedOut";
        } else if (user.at("type") == "chatgpt") {
            account = "ready";
            notice.clear();
            fact({Q_FOCUS, selected, 1});
        } else {
            disconnect("O perfil do Cooldex exige uma conta do ChatGPT.");
        }
    } else if (method == "account/login/start") {
        if (failed) {
            account = "signedOut";
            notice = "Não foi possível iniciar o login. Verifique se já existe um login em andamento.";
            return;
        }
        const auto& login = frame.at("result");
        login_id = login.at("loginId").get<std::string>();
        if (login_id.empty() || login.at("type") != "chatgpt")
            return disconnect("O servidor não iniciou o login do ChatGPT.");
        auto url = login.at("authUrl").get<std::string>();
        if (!authorization_url(url))
            return cancel_login("O endereço de login recebido não é de auth.openai.com.");
        account = "waiting";
        browser = {login_id, std::move(url)};
    } else if (method == "account/login/cancel") {
        // The completion notification can precede this reply.
        if (account != "cancelling") return;
        if (failed) {
            account = "waiting";
            notice = "O servidor não confirmou o cancelamento. Tente cancelar novamente.";
            return;
        }
        const auto& status = frame.at("result").at("status");
        if (status != "canceled" && status != "notFound")
            return disconnect("Resposta de cancelamento inválida.");
        read_account();
    } else {
        turn_reply(pending, frame);
    }
}

void Desk::notify(const Json& frame) {
    const auto& method = frame.at("method");
    if (method == "account/login/completed") {
        const auto& params = frame.at("params");
        if (login_id.empty() || params.at("loginId") != login_id) return;
        if (!params.at("success").get<bool>() && account != "cancelling")
            notice = "O login não foi concluído. Tente entrar novamente.";
        read_account();
    } else if (method == "account/updated") {
        if (account == "signedOut") read_account();
        if (account == "ready" && frame.at("params").at("authMode") != "chatgpt")
            disconnect("A sessão do ChatGPT mudou. Reabra o Cooldex para entrar.");
    } else if (method == "item/started" || method == "item/completed" ||
               method == "item/agentMessage/delta" || method == "turn/completed" || method == "error") {
        turn_event(frame);
    }
}

void Desk::receive(const Json& frame) {
    if (account == "offline") return;
    try {
        if (frame.contains("method")) {
            if (!frame.contains("id")) return notify(frame);
            // Server requests have a separate ID space. Never grant a tool or file operation.
            const auto& method = frame.at("method");
            Json response = {{"id", frame.at("id")}};
            if (method == "item/commandExecution/requestApproval" || method == "item/fileChange/requestApproval")
                response["result"] = {{"decision", "decline"}};
            else
                response["error"] = {{"code", -32601}, {"message", "Unsupported request"}};
            output.push_back(std::move(response));
            notice = "O servidor solicitou um recurso não disponível nesta conversa.";
            return;
        }
        const auto& id = frame.at("id");
        if (!id.is_number_integer() || frame.contains("result") == frame.contains("error"))
            return disconnect("Resposta inválida do servidor. Reabra o Cooldex.");
        auto pending = requests.extract(id.get<Word>());
        if (!pending.empty()) reply(pending.mapped(), frame);
    } catch (const Json::exception&) {
        disconnect("O protocolo do servidor é incompatível com esta janela.");
    }
}
} // namespace cooldex
