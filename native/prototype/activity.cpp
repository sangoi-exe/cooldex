#include "activity.h"

#include <algorithm>
#include <utility>

namespace cooldex {
namespace {
using Phase = AgentTurn::Phase;
static_assert(sizeof(Phase) == 4 && static_cast<int>(Phase::Running) == CHILD_RUNNING &&
              static_cast<int>(Phase::ReportedComplete) == CHILD_REPORTED && static_cast<int>(Phase::Closed) == CHILD_CLOSED);

void describe_changes(Entry& entry, const Json& changes) {
    std::string text;
    std::vector<FileSpan> files;
    for (const auto& change : changes) {
        const auto& kind = change.at("kind");
        const auto& action = kind.at("type").get_ref<const std::string&>();
        if (!text.empty()) text += "\n\n";
        text += action + "  " + change.at("path").get<std::string>();
        if (kind.contains("move_path") && kind.at("move_path").is_string())
            text += " → " + kind.at("move_path").get<std::string>();
        text += '\n';
        const size_t start = text.size();
        text += change.at("diff").get_ref<const std::string&>();
        files.push_back({start, text.size(), action});
    }
    entry.text = std::move(text);
    entry.files = std::move(files);
}

std::string outcome(const Json& item) {
    const auto& status = item.at("status");
    if (status == "failed") return "Failed";
    if (status == "declined") return "Declined";
    if (status != "completed") return "Unconfirmed";
    return "Completed";
}

// Search results are opaque provider JSON. Show only fields actually
// supplied as text, never a fabricated URL or an inferred success count.
std::string text_field(const Json& object, const char* key) {
    auto it = object.find(key);
    if (it == object.end() || !it->is_string()) return {};
    return it->get<std::string>();
}

std::string search_text(const Json& item, bool done) {
    std::string text;
    const auto& action = item.at("action");
    auto kind = text_field(action, "type");
    if (kind == "search") {
        if (action.contains("queries") && action.at("queries").is_array()) {
            for (const auto& query : action.at("queries")) {
                if (!text.empty()) text += "\n";
                text += query.get_ref<const std::string&>();
            }
        }
        if (text.empty()) text = text_field(action, "query");
    } else if (kind == "openPage") {
        text = text_field(action, "url");
    } else if (kind == "findInPage") {
        text = text_field(action, "pattern");
        auto url = text_field(action, "url");
        if (!url.empty()) text += (text.empty() ? "" : "\n") + url;
    }
    if (text.empty()) text = item.at("query").get<std::string>();
    if (!done) return text.empty() ? "Query not yet reported." : text;

    bool sources = false;
    if (item.contains("results") && item.at("results").is_array()) {
        for (const auto& result : item.at("results")) {
            auto title = text_field(result, "title");
            auto url = text_field(result, "url");
            if (title.empty() && url.empty()) continue;
            if (!sources) text += text.empty() ? "Sources:" : "\n\nSources:";
            sources = true;
            if (!title.empty()) text += "\n" + title;
            if (!url.empty()) text += "\n" + url;
        }
    }
    if (!sources) text += text.empty() ? "No sources reported." : "\n\nNo sources reported.";
    return text;
}

std::optional<size_t> search_event(Conversation& c, Searches& calls, const Json& item, bool done, const std::string& origin) {
    const auto& id = item.at("id").get_ref<const std::string&>();
    auto pos = calls.find(id);
    const bool known = pos != calls.end();
    const auto effect = cooldex_stream_step(known, known && !pos->second.finished, done ? STREAM_END : STREAM_START);
    if (effect == STREAM_IGNORE) return {};
    auto entry = search_entry(item, done, origin);
    if (effect == STREAM_CREATE) {
        const auto row = c.add(std::move(entry));
        calls.emplace(id, Search{row, done});
        return row;
    }
    auto& call = pos->second;
    c.entries[call.entry] = std::move(entry);
    c.touch(call.entry, true);
    call.finished = true;
    return {};
}

void settle_searches(Conversation& c, Searches& calls) {
    for (const auto& [id, call] : calls) {
        if (call.finished) continue;
        c.entries[call.entry].status = "Unconfirmed";
        c.touch(call.entry);
    }
    calls.clear();
}

std::string agent_label(const Subagent& agent) {
    return agent.model.empty() ? agent.path : agent.path + "  ·  " + agent.model;
}

unsigned child_terminal(const Json& status) {
    if (status == "completed") return CHILD_SUCCESS;
    if (status == "interrupted") return CHILD_INTERRUPT;
    if (status == "failed") return CHILD_FAILURE;
    return CHILD_UNKNOWN;
}

void update_child(Conversation& c, AgentTurn& run, unsigned event) {
    const auto effect = cooldex_child_step(&run.phase, event);
    if (effect == CHILD_IGNORE) return;
    auto& label = c.entries[run.entry].status;
    if (effect == CHILD_COMPLETED) {
        label = "Completed";
    } else if (effect == CHILD_STARTED) {
        label = "Running";
    } else if (effect == CHILD_INTERRUPTED) {
        label = "Interrupted";
    } else if (effect == CHILD_FAILED) {
        label = "Failed";
    } else if (effect == CHILD_UNCONFIRMED) {
        label = "Unconfirmed";
    }
    if (run.phase == Phase::Closed) settle_searches(c, run.searches);
    c.touch(run.entry);
}

void claim_child_row(Conversation& c, Subagent& agent, AgentTurn& run) {
    if (agent.launch) {
        run = std::move(*agent.launch);
        agent.launch.reset();
    } else {
        run.entry = c.add({"subagent", agent_label(agent), ""});
    }
}

void reject_child(Conversation& c, Subagent& agent, const std::string& id) {
    auto [it, inserted] = agent.turns.try_emplace(id);
    if (!inserted) return;
    // A rejected follow-up has no turn envelope from which to learn its root.
    claim_child_row(c, agent, it->second);
    update_child(c, it->second, CHILD_FAILURE);
}

void bind_rejections(Conversation& c, Subagent& agent, const std::string& thread,
                     std::map<std::string, std::vector<std::string>>& unlinked) {
    auto pending = unlinked.extract(thread);
    if (pending.empty()) return;
    for (const auto& id : pending.mapped()) reject_child(c, agent, id);
}
} // namespace

void Desk::agent_activity(Conversation& c, const Json& item, const std::string& root) {
    const auto& kind = item.at("kind");
    const auto& thread = item.at("agentThreadId").get_ref<const std::string&>();
    // The two item envelopes describe the same activity. A message need
    // not start a turn, and an interrupt request is not its outcome.
    if (kind == "completed") {
        auto it = c.agents.find(thread);
        if (it != c.agents.end() && it->second.launch && it->second.launch->root == root) {
            // The child listener can still be draining its own turns and searches.
            update_child(c, *it->second.launch, CHILD_PARENT_COMPLETE);
        }
        return;
    }
    // A live message can identify a restored child without a new spawn.
    // Messages addressed back to the project do not name a child.
    const bool started = kind == "started";
    if (!started && (kind != "interacted" || thread == c.thread_id)) return;
    auto& agent = c.agents[thread];
    const auto& path = item.at("agentPath").get_ref<const std::string&>();
    if (!started && agent.path == path) return;
    agent.path = path;
    if (started) agent.model = text_field(item, "model");
    for (auto row : agent.unnamed_searches) {
        c.entries[row].text.replace(0, thread.size(), agent.path);
        c.touch(row, true);
    }
    agent.unnamed_searches.clear();
    if (agent.launch) return;
    Phase phase = Phase::Running;
    if (started && cooldex_child_step(&phase, CHILD_LAUNCH, !agent.turns.empty()) == CHILD_STARTING) {
        size_t row = c.add({"subagent", agent_label(agent), "Starting"});
        agent.launch = AgentTurn{root, row, phase, {}};
    } else {
        // The child's stream and the parent's spawn notice have different listeners.
        for (const auto& [id, run] : agent.turns) {
            c.entries[run.entry].text = agent_label(agent);
            c.touch(run.entry, true);
        }
    }
    bind_rejections(c, agent, thread, unlinked_rejections);
}

Entry search_entry(const Json& item, bool done, const std::string& origin) {
    auto text = search_text(item, done);
    if (!origin.empty()) text = origin + "\n" + text;
    return {"web", std::move(text), done ? "Search ended" : "Searching"};
}

size_t Conversation::running_agents() const {
    return std::ranges::count_if(agents, [](const auto& pair) {
        const auto& agent = pair.second;
        if (agent.launch) return agent.launch->phase == AgentTurn::Phase::Running;
        return std::ranges::any_of(agent.turns, [](const auto& turn) { return turn.second.phase == AgentTurn::Phase::Running; });
    });
}

void Desk::stop_observing(Conversation& c) {
    c.lost_work = c.automatic || c.draining || c.running_agents() != 0;
    for (auto* stream : {&c.automatic, &c.draining}) {
        if (!*stream) continue;
        auto& wake = stream->value();
        wake.activity.settle_unfinished_tools(c);
        c.entries[wake.entry].status = "Unconfirmed";
        c.touch(wake.entry);
        stream->reset();
    }
    for (auto& [thread, agent] : c.agents) {
        if (agent.launch) update_child(c, *agent.launch, CHILD_LOST);
        for (auto& [id, run] : agent.turns) update_child(c, run, CHILD_LOST);
    }
}

void Desk::child_event(const Json& frame) {
    const auto& method = frame.at("method");
    const auto& params = frame.at("params");
    const auto& thread = params.at("threadId").get_ref<const std::string&>();
    if (method == "error") {
        const auto& id = params.at("turnId").get_ref<const std::string&>();
        if (thread.empty() || id.empty() || params.at("willRetry").get<bool>()) return;
        // A buffered run owns its terminal and precedes later rejections on
        // that child's listener. Other projects need not wait for admission.
        bool buffered = false;
        for (const auto& event : early) {
            const auto& kind = event.at("method");
            if (kind != "turn/started" && kind != "turn/completed") continue;
            const auto& p = event.at("params");
            if (p.at("threadId") != thread) continue;
            if (p.at("turn").at("id") == id) return;
            buffered = true;
        }
        if (buffered) {
            early.push_back(frame);
            return;
        }
        for (auto& c : conversations) {
            auto agent = c.agents.find(thread);
            if (agent != c.agents.end()) return reject_child(c, agent->second, id);
        }
        auto& pending = unlinked_rejections[thread];
        if (std::ranges::find(pending, id) == pending.end()) pending.push_back(id);
        return;
    }
    if (method == "turn/started" || method == "turn/completed") {
        const auto& turn = params.at("turn");
        auto root = text_field(turn, "rootTurnId");
        const auto& id = turn.at("id").get_ref<const std::string&>();
        if (root.empty() || root == id) return;
        for (auto& c : conversations) {
            if (!c.project_turns.contains(root)) continue;
            auto& agent = c.agents[thread];
            if (agent.path.empty()) agent.path = thread;
            auto [it, inserted] = agent.turns.try_emplace(id);
            auto& run = it->second;
            if (inserted) {
                // Reserve the linking run before settling earlier IDs in listener order.
                bind_rejections(c, agent, thread, unlinked_rejections);
                claim_child_row(c, agent, run);
                run.root = root;
            }
            if (run.root != root) return;
            update_child(c, run, method == "turn/started" ? CHILD_START : child_terminal(turn.at("status")));
            return;
        }
    } else if (method == "item/started" || method == "item/completed") {
        const auto& item = params.at("item");
        const auto& kind = item.at("type");
        if (kind != "subAgentActivity" && kind != "webSearch") return;
        const auto& id = params.at("turnId").get_ref<const std::string&>();
        for (auto& c : conversations) {
            if (thread == c.thread_id) {
                auto turn = c.project_turns.find(id);
                if (turn != c.project_turns.end()) return agent_activity(c, item, turn->second);
                continue;
            }
            auto agent = c.agents.find(thread);
            if (agent == c.agents.end()) continue;
            auto it = agent->second.turns.find(id);
            if (it == agent->second.turns.end()) continue;
            auto& run = it->second;
            if (kind == "subAgentActivity") return agent_activity(c, item, run.root);
            if (c.project_tools.web && run.phase != AgentTurn::Phase::Closed) {
                auto row = search_event(c, run.searches, item, method == "item/completed", agent->second.path);
                if (row && agent->second.path == thread) agent->second.unnamed_searches.push_back(*row);
            }
            return;
        }
    } else return;

    // A new root is not ours until turn/start replies. Already admitted
    // projects above keep receiving their own late events in the meantime.
    if (current_thread().starting && current_thread().project_tools.subagents) early.push_back(frame);
}

void TurnActivity::settle_unfinished_tools(Conversation& c) {
    settle_searches(c, searches);
    for (const auto& id : active_tools) {
        auto index = tools.at(id);
        c.entries[index].status = "Unconfirmed";
        c.touch(index);
    }
    active_tools.clear();
}

void TurnActivity::tool_event(Conversation& c, const Json& frame) {
    const auto& method = frame.at("method");
    const auto& params = frame.at("params");
    if (method == "item/commandExecution/outputDelta" || method == "item/fileChange/patchUpdated") {
        const auto& id = params.at("itemId").get_ref<const std::string&>();
        auto pos = tools.find(id);
        if (cooldex_stream_step(pos != tools.end(), active_tools.contains(id), STREAM_DELTA) == STREAM_IGNORE) return;
        auto index = pos->second;
        auto& entry = c.entries[index];
        if (method == "item/commandExecution/outputDelta" && entry.role == "command") {
            entry.text += params.at("delta").get_ref<const std::string&>();
            c.touch(index);
        } else if (method == "item/fileChange/patchUpdated" && entry.role == "file") {
            describe_changes(entry, params.at("changes"));
            c.touch(index, true);
        }
        return;
    }

    const auto& item = params.at("item");
    const auto& kind = item.at("type");
    const bool done = method == "item/completed";
    if (kind == "webSearch" && c.project_tools.web) {
        search_event(c, searches, item, done, {});
        return;
    }
    if (kind == "contextCompaction") {
        const auto& id = item.at("id").get_ref<const std::string&>();
        if (done) compacting.erase(id);
        else compacting.insert(id);
        return;
    }
    if (kind != "commandExecution" && kind != "fileChange") return;
    const auto& id = item.at("id").get_ref<const std::string&>();
    auto pos = tools.find(id);
    const auto effect = cooldex_stream_step(pos != tools.end(), active_tools.contains(id), done ? STREAM_END : STREAM_START);
    if (effect == STREAM_IGNORE) return;
    const bool inserted = effect == STREAM_CREATE;
    if (inserted) {
        auto row = c.add({kind == "fileChange" ? "file" : "command", "", "In progress"});
        pos = tools.emplace(id, row).first;
    }
    auto& entry = c.entries[pos->second];
    if (kind == "fileChange") {
        describe_changes(entry, item.at("changes"));
    } else if (inserted || (item.contains("aggregatedOutput") && item.at("aggregatedOutput").is_string())) {
        entry.text = item.at("cwd").get<std::string>() + "\n$ " + item.at("command").get<std::string>() + "\n";
        entry.output_start = entry.text.size();
        if (item.contains("aggregatedOutput") && item.at("aggregatedOutput").is_string())
            entry.text += item.at("aggregatedOutput").get_ref<const std::string&>();
    }
    if (done) {
        active_tools.erase(id);
        entry.status = outcome(item);
        if (item.contains("exitCode") && item.at("exitCode").is_number_integer())
            entry.status += " · exit code " + item.at("exitCode").dump();
    } else {
        active_tools.insert(id);
    }
    c.touch(pos->second, !inserted);
}
} // namespace cooldex
