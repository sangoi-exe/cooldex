#include "desk.h"

#include <algorithm>
#include <stdexcept>

namespace cooldex {
namespace {
const Json& field(const Json& object, const char* name) {
    static const Json absent;
    auto it = object.find(name);
    return it == object.end() ? absent : *it;
}

bool blank(const std::string& text) {
    return text.find_first_not_of(" \t\r\n\v\f") == std::string::npos;
}

bool concrete(const Json& value) {
    return value.is_string() && !blank(value.get_ref<const std::string&>())
           && value.get_ref<const std::string&>().find('\0') == std::string::npos;
}

bool valid_questions(const Json& questions) {
    if (!questions.is_array() || questions.empty())
        return false;
    std::set<std::string> ids;
    for (const auto& question : questions) {
        const auto& options = field(question, "options");
        if (!concrete(field(question, "id")) || !ids.insert(question.at("id")).second
            || !concrete(field(question, "question"))
            || (question.contains("header") && !question.at("header").is_string())
            || (question.contains("isSecret") && question.at("isSecret") != false)
            || (question.contains("isOther") && !question.at("isOther").is_boolean())
            || (!options.is_null() && !options.is_array()))
            return false;
        for (const auto& option : options) {
            if (!concrete(field(option, "label")) || !field(option, "description").is_string())
                return false;
        }
    }
    return true;
}

void next_question(Prompt& p, Word key) {
    const auto& question = p.remaining.front();
    const auto& options = field(question, "options");
    p.key = key;
    p.question_id = question.at("id");
    p.title = question.at("question");
    p.detail = question.value("header", "");
    p.draft.clear();
    p.free_text = options.empty() || question.value("isOther", false);
    p.choices.clear();
    for (const auto& option : options) {
        const std::string label = option.at("label");
        p.choices.push_back({label, label});
        p.detail += "\n" + label + ": " + option.at("description").get<std::string>();
    }
    p.remaining.erase(p.remaining.begin());
}

bool command_details(Prompt& p, const Json& params) {
    // writeStdin has no independently identified recipient and input in this callback.
    if (params.contains("kind") && params.at("kind") != "command")
        return false;
    const auto& network = field(params, "networkApprovalContext");
    const auto& command = field(params, "command");
    const auto& cwd = field(params, "cwd");
    if (!network.is_null()) {
        const auto& protocol = field(network, "protocol");
        if (!concrete(field(network, "host"))
            || (protocol != "http" && protocol != "https" && protocol != "socks5Tcp" && protocol != "socks5Udp"))
            return false;
        p.title = "Sandbox exception · network access";
        p.detail = "Allow this external connection?\nDestination: " + network.dump();
        if (!command.is_null()) p.detail += "\nCommand: " + command.dump();
        if (!cwd.is_null()) p.detail += "\nDirectory: " + cwd.dump();
    } else {
        if (!concrete(command) || !concrete(cwd))
            return false;
        p.title = "Sandbox exception · run a command";
        p.detail = "This command can change files and access resources outside the project.\nDirectory: "
                   + cwd.get<std::string>() + "\nCommand:\n" + command.get<std::string>();
    }
    const auto& environment = field(params, "environmentId");
    if (!environment.is_null()) {
        if (environment != "local")
            return false;
        p.detail += "\nEnvironment: " + environment.get<std::string>();
    }
    const auto& permissions = field(params, "additionalPermissions");
    if (!permissions.is_null()) {
        if (!permissions.is_object())
            return false;
        p.detail += "\nAdditional permissions requested:\n" + permissions.dump(2);
    }
    return true;
}

bool offered(const Json& decisions, const std::string& decision) {
    return decisions.is_null() || (decisions.is_array() && std::ranges::find(decisions, Json(decision)) != decisions.end());
}

Json decision_reply(const Json& id, const std::string& decision) {
    return {{"id", id}, {"result", {{"decision", decision}}}};
}
} // namespace

void Desk::server_request(const Json& frame) {
    const auto& method = field(frame, "method");
    const auto& id = field(frame, "id");
    const auto& params = field(frame, "params");
    auto error = [&](int code, const char* message) {
        output.push_back({Json{{"id", id}, {"error", {{"code", code}, {"message", message}}}}});
    };
    const bool command = method == "item/commandExecution/requestApproval";
    const bool file = method == "item/fileChange/requestApproval";
    if (!command && !file && method != "item/tool/requestUserInput") {
        error(-32601, "Unsupported method");
        return;
    }

    auto& c = current_thread();
    if (!id.is_null() && std::ranges::find(c.prompts, id, &Prompt::rpc_id) != c.prompts.end())
        return;
    const auto& item = field(params, "itemId");
    const bool bound = (id.is_number_integer() || id.is_string()) && !c.project.empty() && c.running
                       && !c.stopping && !c.offline && !c.thread_id.empty() && !turn_id.empty()
                       && field(params, "threadId") == c.thread_id && field(params, "turnId") == turn_id
                       && concrete(item);
    Prompt p;
    p.rpc_id = id;
    if (!command && !file) {
        const auto& questions = field(params, "questions");
        if (!bound || !valid_questions(questions)) {
            output.push_back({Json{{"id", id}, {"result", {{"answers", Json::object()}}}}});
            return;
        }
        p.kind = PromptKind::Question;
        p.blocking = params.at("isBlocking").get<bool>();
        p.remaining = questions;
        next_question(p, ++sequence);
        c.prompts.push_back(std::move(p));
        return;
    }

    const auto& decisions = field(params, "availableDecisions");
    const auto& reason = field(params, "reason");
    bool eligible = bound && field(params, "grantRoot").is_null() && (reason.is_null() || reason.is_string());
    if (decisions.is_array()) {
        for (const auto& decision : decisions) {
            if (decision != "accept" && decision != "decline" && decision != "cancel" && decision != "acceptForSession"
                && !decision.contains("acceptWithExecpolicyAmendment") && !decision.contains("applyNetworkPolicyAmendment"))
                eligible = false;
        }
    }
    if (eligible && command) {
        eligible = command_details(p, params);
    } else if (eligible && file) {
        auto it = foreground.tools.find(item.get<std::string>());
        eligible = it != foreground.tools.end() && foreground.active_tools.contains(it->first)
                   && c.entries[it->second].role == "file" && !blank(c.entries[it->second].text)
                   && !params.contains("kind") && field(params, "additionalPermissions").is_null();
        if (eligible) {
            p.title = "Sandbox exception · change files";
            p.detail = "Apply these changes on disk?\n" + c.entries[it->second].text;
        }
    }
    const auto offer = cooldex_offer(eligible, offered(decisions, "decline"), offered(decisions, "cancel"), offered(decisions, "accept"));
    if (offer & OFFER_DECLINE)
        p.choices.push_back({"Decline and continue", "decline"});
    if (offer & OFFER_CANCEL)
        p.choices.push_back({"Decline and stop", "cancel"});
    if (!(offer & OFFER_SHOW)) {
        if (!offer)
            error(-32602, "Unsupported decision options");
        else
            output.push_back({decision_reply(id, p.choices.front().value)});
        return;
    }
    if (offer & OFFER_ONCE)
        p.choices.push_back({"Allow once", "accept"});
    if (reason.is_string())
        p.detail += "\nReason: " + reason.get<std::string>();
    p.key = ++sequence;
    c.prompts.push_back(std::move(p));
}

void Desk::recover_answers(Word slot, const Json& answers) {
    for (const auto& response : answers)
        for (const auto& answer : response.at("answers"))
            restored.push_back({slot, Q_ANSWER, answer.get<std::string>()});
}

void Desk::edit_reply(Word key, const std::string& draft) {
    auto& prompts = current_thread().prompts;
    auto it = std::ranges::find(prompts, key, &Prompt::key);
    if (it == prompts.end() || !it->free_text) throw std::logic_error("Missing question editor");
    it->draft = draft;
}

void Desk::abandon_requests(Word slot, const Json* rpc_id) {
    // Async questions outlive a turn, but not a retired sender. A group
    // keeps the answers to its earlier questions until the final submission.
    auto& c = conversations.at(slot - 1);
    std::erase_if(c.prompts, [&](const Prompt& pending) {
        if (pending.kind == PromptKind::Async && !c.offline) return false;
        if (rpc_id && pending.rpc_id != *rpc_id) return false;
        recover_answers(slot, pending.answers);
        if (!pending.draft.empty()) restored.push_back({slot, Q_ANSWER, pending.draft});
        return true;
    });
}

void Desk::async_questions(Conversation& owner, const Json& item) {
    const auto& questions = field(item, "questions");
    if (owner.offline || owner.project.empty() || !concrete(field(item, "id")) || !questions.is_array())
        return;
    for (size_t i = 0; i < questions.size(); ++i) {
        const auto& question = questions[i];
        const auto& options = field(question, "options");
        if (!concrete(field(question, "title")) || (!options.is_null() && !options.is_array())
            || !std::ranges::all_of(options, concrete))
            continue;
        Prompt p;
        p.kind = PromptKind::Async;
        p.key = ++sequence;
        p.question_id = Json::array({"request_user_input_async", item.at("id"), i}).dump();
        p.title = question.at("title");
        p.free_text = true;
        for (const auto& option : options)
            p.choices.push_back({option, option});
        owner.prompts.push_back(std::move(p));
    }
}

Result Desk::respond(Word key, const std::string& value, bool skip) {
    auto& c = current_thread();
    auto it = std::ranges::find(c.prompts, key, &Prompt::key);
    if (it == c.prompts.end() || c.offline)
        return {false, "This request is no longer available."};
    if (!skip && (blank(value) || (!it->free_text && std::ranges::find(it->choices, value, &Choice::value) == it->choices.end())))
        return {false, "Choose a valid answer."};
    const auto keys = targets();
    const auto action = cooldex_answer(it->kind, &keys, skip, !c.project.empty(), !it->remaining.empty());
    switch (action) {
    case ANSWER_WAIT:
        return {false, "Wait until this conversation can accept an answer."};
    case ANSWER_EXPIRED:
        return {false, "This request is no longer active."};
    case ANSWER_SKIP: break;
    case ANSWER_START: case ANSWER_STEER: {
        auto result = submit(value, action == ANSWER_STEER, &*it);
        if (!result.accepted) return result;
        break;
    }
    case ANSWER_DECISION: case ANSWER_MORE: case ANSWER_GROUP:
        // The server does not acknowledge a reply to a retired request.
        if (!ready_to_submit()) return {false, "Still receiving updates. Your answer is here."};
        if (action == ANSWER_DECISION) {
            // Refusal is always the first choice, even when only cancel is available.
            output.push_back({decision_reply(it->rpc_id, skip ? it->choices.front().value : value)});
            break;
        }
        it->answers[it->question_id] = {{"answers", skip ? Json::array() : Json::array({value})}};
        if (action == ANSWER_MORE) {
            next_question(*it, ++sequence);
            return {};
        }
        output.push_back({Json{{"id", it->rpc_id}, {"result", {{"answers", std::move(it->answers)}}}}, selected});
        break;
    }
    c.prompts.erase(it);
    return {};
}
} // namespace cooldex
