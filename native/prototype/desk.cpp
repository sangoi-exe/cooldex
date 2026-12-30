#include "desk.h"

#include <algorithm>
#include <filesystem>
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
           std::function<void()> stop_transport)
    : profile(std::move(profile)), work(std::move(work)),
      login_blocker(std::move(login_blocker)), stop_transport(std::move(stop_transport)) {
    request("initialize", {
        {"clientInfo", {{"name", "cooldex"}, {"title", "Cooldex"}, {"version", "0.1.0"}}},
        {"capabilities", {{"experimentalApi", true}}}
    });
}

void Desk::request(const std::string& method, Json params, Word token) {
    requests.emplace(++request_id, Request{method, token, selected});
    output.push_back({{"id", request_id}, {"method", method}, {"params", std::move(params)}});
}

std::vector<Json> Desk::take_output() { return std::exchange(output, {}); }
std::vector<Restored> Desk::take_restored() { return std::exchange(restored, {}); }
Changes Desk::take_changes() { return std::exchange(changes, {}); }

void Desk::touch(size_t index, bool replaced) {
    auto& dirty = changes[{selected, index}];
    dirty = dirty || replaced;
}

size_t Desk::add(Entry entry) {
    auto& entries = current_thread().entries;
    const size_t index = entries.size();
    entries.push_back(std::move(entry));
    touch(index);
    return index;
}

Activity Desk::activity() const {
    const auto& c = conversations[selected - 1];
    if (c.offline) return Activity::Stopped;
    if (c.starting) return Activity::Waiting;
    if (!c.running) return c.terminal;
    bool awaiting_answer = false;
    for (const auto& request : c.prompts) {
        if (request.kind == PromptKind::Approval || request.blocking) return Activity::Decision;
        if (request.kind == PromptKind::Question) awaiting_answer = true;
    }
    if (!compacting.empty()) return Activity::Compact;
    if (!active_tools.empty()) return Activity::Tool;
    if (!streaming.empty()) return Activity::Streaming;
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

void Desk::disconnect(std::string reason) {
    if (account == "offline") return;
    stop_transport();
    settle_unfinished_tools();
    abandon_requests();
    for (Word slot = 1; slot <= conversations.size(); ++slot) {
        auto& c = conversations[slot - 1];
        fact({Q_DISCONNECT, slot});
        if (c.starting) {
            c.entries.at(prompt).status = "Sem confirmação";
            changes[{slot, prompt}] = false;
        }
        for (const auto& [id, delivery] : c.awaiting_receipt) {
            c.entries[delivery.entry].status = "Sem confirmação";
            changes[{slot, delivery.entry}] = false;
        }
        if (c.running) add({"system", "Conexão perdida antes do fim da resposta.", ""});
        c.prompts.clear();
        c.starting = c.running = c.stopping = 0;
        c.offline = true;
    }
    account = "offline";
    notice = std::move(reason);
    pending_login = {};
    output.clear();
    requests.clear();
    early.clear();
}

Result Desk::act(const std::string& action, Word slot, const std::string& value, Word token) {
    if (!slot || slot > conversations.size()) return denied("Conversa inexistente.");
    if (action == "login" && account == "signedOut") {
        notice = login_blocker();
        if (!notice.empty()) return denied(notice);
        account = "loginStarting";
        request("account/login/start", {{"type", "chatgpt"}});
        return {};
    }
    if (action == "copyLink") {
        if (!can_copy_login()) return denied("O link de login não está mais disponível.");
        pending_login.copy_requested = true;
        return {};
    }
    if (action == "cancel" && account == "waiting") {
        cancel_login("Login cancelado.");
        return {};
    }

    auto& c = current_thread();
    if (action == "focus" || action == "new" || action == "project") {
        if (c.starting || c.running) return denied("Aguarde a resposta ou interrompa o turno.");
        if (action != "focus") {
            if (account != "ready") return denied("Entre com o ChatGPT para começar.");
            if (conversations.size() == QUEUE_THREADS) return denied("Limite de oito conversas nesta janela.");
            Conversation next;
            if (action == "project") {
                namespace fs = std::filesystem;
                std::error_code error;
                if (!fs::path(value).is_absolute()) return denied("Informe o caminho absoluto da pasta no Linux.");
                const auto path = fs::canonical(value, error);
                if (error || !fs::is_directory(path, error)) return denied("A pasta do projeto não está disponível.");
                if (path != value) return denied("O destino da pasta mudou. Volte e confira o novo caminho.");
                const auto base = fs::path(profile).parent_path();
                auto contains = [](const fs::path& parent, const fs::path& child) {
                    return std::mismatch(parent.begin(), parent.end(), child.begin(), child.end()).first == parent.end();
                };
                if (contains(base, path) || contains(path, base))
                    return denied("Escolha uma pasta separada dos dados privados do Cooldex.");
                next.project = path.string();
                next.title = path.filename().string();
            }
            conversations.push_back(std::move(next));
            slot = conversations.size();
        }
        selected = slot;
        fact({Q_FOCUS, selected, account == "ready" && !current_thread().offline});
        if (account == "ready") notice.clear();
        return {};
    }
    if (slot != selected) return denied("Abra a conversa antes de continuar.");
    if (account != "ready" || c.offline) return denied("Esta conversa não está disponível para envio.");
    if (action == "respond" || action == "skip") return respond(token, value, action == "skip");
    if (action == "steer") {
        if (c.project.empty() || !c.running || c.running != token || c.stopping)
            return denied("Este turno não aceita mais intervenções. O rascunho foi mantido.");
        return submit(value, true);
    }
    if (action == "send") {
        if (c.starting || c.running) return denied("Aguarde o fim da resposta. Seu rascunho foi mantido.");
        if (c.hold) return denied("Libere o envio antes de continuar.");
        return submit(value, false);
    }
    if (action == "stop" && (!token || token == c.running)) {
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
        pending_login.id = login.at("loginId").get<std::string>();
        if (pending_login.id.empty() || login.at("type") != "chatgpt")
            return disconnect("O servidor não iniciou o login do ChatGPT.");
        auto url = login.at("authUrl").get<std::string>();
        if (!authorization_url(url))
            return cancel_login("O endereço de login recebido não é de auth.openai.com.");
        pending_login.url = std::move(url);
        pending_login.copy_requested = true;
        account = "waiting";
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
        if (pending_login.id.empty() || params.at("loginId") != pending_login.id) return;
        if (!params.at("success").get<bool>() && account != "cancelling")
            notice = "O login não foi concluído. Tente entrar novamente.";
        read_account();
    } else if (method == "account/updated") {
        if (account == "signedOut") read_account();
        if (account == "ready" && frame.at("params").at("authMode") != "chatgpt")
            disconnect("A sessão do ChatGPT mudou. Reabra o Cooldex para entrar.");
    } else if (method == "serverRequest/resolved") {
        const auto& params = frame.at("params");
        const auto& thread = params.at("threadId").get_ref<const std::string&>();
        if (current_thread().thread_id != thread) return;
        if (current_thread().starting) early.push_back(frame);
        else abandon_requests(&params.at("requestId"));
    } else if (method == "item/started" || method == "item/completed" ||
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
            return disconnect("Resposta inválida do servidor. Reabra o Cooldex.");
        auto pending = requests.extract(id.get<Word>());
        if (!pending.empty()) reply(pending.mapped(), frame);
    } catch (const Json::exception&) {
        disconnect("O protocolo do servidor é incompatível com esta janela.");
    }
}
} // namespace cooldex
