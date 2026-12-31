#pragma once

#include "policy.h"

#include <nlohmann/json.hpp>

#include <cstdint>
#include <filesystem>
#include <functional>
#include <map>
#include <optional>
#include <set>
#include <string>
#include <vector>

namespace cooldex {
using Json = nlohmann::json;

struct FileSpan {
    size_t start, end;
    std::string kind;
};

struct Entry {
    std::string role, text, status;
    Word occurrence = 0, attempt = 0;
    size_t output_start = 0;
    std::vector<FileSpan> files{};
};

Entry search_entry(const Json& item, bool done, const std::string& origin);

struct Choice {
    std::string label, value;
};

struct Prompt {
    Word key = 0;
    PromptKind kind = PromptKind::Approval;
    std::string title, detail;
    std::vector<Choice> choices;
    bool free_text = false;
    bool blocking = false;
    std::string draft;
    Json rpc_id;
    std::string question_id;
    Json answers = Json::object();
    Json remaining = Json::array();
};

struct Delivery {
    // Empty until turn/start replies. A recording can arrive before admission.
    std::string turn;
    size_t entry;
};

struct ProjectTools {
    bool subagents = false;
    bool web = false;
};

struct SavedProject {
    std::string id, path, title;
    std::int64_t updated = 0;
};

struct ProjectLibrary {
    ProjectTools defaults;
    std::vector<SavedProject> saved;
    std::string error;
    bool loading = false;
    Word revision = 0;
};

struct Search {
    size_t entry;
    bool finished = false;
};
using Searches = std::map<std::string, Search>;

struct AgentTurn {
    enum class Phase { Running, ReportedComplete, Closed };
    std::string root;
    size_t entry;
    Phase phase = Phase::Running;
    Searches searches;
};

struct Subagent {
    std::string path, model;
    std::optional<AgentTurn> launch;
    std::map<std::string, AgentTurn> turns;
    std::vector<size_t> unnamed_searches;
};

struct Conversation;

struct TurnActivity {
    std::map<std::string, size_t> assistant_items, tools;
    std::set<std::string> active_tools, compacting, streaming;
    Searches searches;

    void tool_event(Conversation& c, const Json& frame);
    void settle_unfinished_tools(Conversation& c);
};

// A child error can wake its parent without a new local submission.
// The work is observable and interruptible even when an in-flight start joins it.
struct AutomaticTurn {
    std::string id;
    Word token;
    size_t entry;
    TurnActivity activity;
};

// A completed snapshot can replace a prefix. Coalesce edits in their owning
// conversation until its view is selected, including late child activity.
using Changes = std::map<size_t, bool>;

struct Conversation : QueueView {
    std::string title = "New conversation";
    std::string thread_id, project;
    ProjectTools project_tools;
    std::vector<Entry> entries;
    Changes changes;
    // More than one occurrence can target a turn. Late recording evidence
    // is still meaningful after completion, including on a parked slot.
    std::map<std::string, Delivery> awaiting_receipt;
    // The reducer orders occurrences. Only the window owns unsent text.
    std::map<Word, std::string> queued;
    std::vector<Prompt> prompts;
    Activity terminal = Activity::Idle;
    // Maps each admitted main turn (including a wake) to its original lineage.
    std::map<std::string, std::string> project_turns;
    std::optional<AutomaticTurn> automatic;
    // A start reply can identify the live target before the ordered thread
    // listener finishes reporting a previous wake. Only its results are late.
    std::optional<AutomaticTurn> draining;
    bool lost_work = false;
    std::map<std::string, Subagent> agents;

    bool automatic_target() const { return automatic.has_value(); }
    Word main_turn() const { return target; }
    size_t add(Entry entry);
    void touch(size_t index, bool replaced = false);
    size_t running_agents() const;
};

struct Restored {
    Word slot, source;
    std::string text;
};

struct Result {
    bool accepted = true;
    std::string notice;
};

class Desk {
public:
    Desk(std::string profile, std::string work, std::function<std::string()> login_blocker,
         std::function<void()> stop_transport, std::function<bool()> transport_ready);
    const std::vector<Conversation>& threads() const { return conversations; }
    Word current() const { return selected; }
    Auth auth() const { return account; }
    const std::string& message() const { return notice; }
    Activity activity() const;

    const ProjectLibrary& library() const { return projects; }
    std::filesystem::path private_root() const { return std::filesystem::path(profile).parent_path(); }
    bool resuming() const { return loading_project.has_value(); }
    void refresh_projects();
    Result resume_project(const std::string& id, ProjectTools tools);
    Result open_project(const std::string& path, ProjectTools tools);
    Targets targets() const;
    void dispatch_queued();
    void edit_reply(Word key, const std::string& draft);
    Result act(const std::string& action, Word slot, const std::string& value = {}, Word token = 0);
    void receive(const Json& frame);
    void disconnect(std::string reason);
    std::vector<Restored> take_restored();
    bool flush_output(const std::function<bool(const Json&)>& send);
    std::vector<Json> take_output();
    Changes take_changes();
    bool can_copy_login() const;
    std::string take_login_copy();

private:
    struct Request {
        std::string method;
        Word token, slot;
    };

    // Only user text has a recovery slot. A nonzero attempt names a queue
    // occurrence; a grouped RPC reply carries its answers in the frame itself.
    struct Outgoing {
        Json frame;
        Word slot = 0, attempt = 0;
    };

    std::string profile, work;
    std::function<std::string()> login_blocker;
    std::function<void()> stop_transport;
    std::function<bool()> transport_ready;
    Auth account = Auth::Connecting;
    std::string notice;
    struct PendingLogin {
        std::string id, url;
        bool copy_requested = false;
    } pending_login;
    Word request_id = 0;
    std::map<Word, Request> requests;
    std::vector<Outgoing> output;

    Book book{};
    Word selected = 1, sequence = 0;
    std::vector<Conversation> conversations{1};
    std::vector<Restored> restored;
    ProjectLibrary projects;
    std::optional<Conversation> loading_project;

    // One foreground start or turn. Steers are bound to this exact turn.
    size_t prompt = 0;
    std::string turn_id;
    TurnActivity foreground;
    std::map<Word, Prompt> pending_answers;
    std::vector<Json> early;
    // Preserve listener order until a child turn or the parent identifies the project.
    std::map<std::string, std::vector<std::string>> unlinked_rejections;

    Conversation& current_thread() { return conversations[selected - 1]; }
    bool ready_to_submit() const { return output.empty() && transport_ready(); }
    Result open(Conversation next);
    void request(const std::string& method, Json params, Word token = 0);
    void login_event(unsigned event);
    void reply(const Request& pending, const Json& frame);
    void project_reply(const Request& pending, const Json& frame);
    Json thread_options(const Conversation& c) const;
    bool matches_scope(const Json& result, const std::string& project) const;
    std::string project_problem(const std::string& path) const;
    void request_projects(const std::string& cursor);
    void read_history_page(const Json& page);
    void notify(const Json& frame);
    unsigned apply(Event event, Effect& effect);
    Effect fact(Event event);
    Result submit(const std::string& text, bool intervene, const Prompt* answer = nullptr);
    void begin_start(Effect effect, std::string text, const Prompt* answer = nullptr);
    void retire_delivery(Word slot, bool disconnected);
    void recover_input(Word slot, Word attempt);
    void recover_answers(Word slot, const Json& answers);
    void start_turn();
    void observe_wake(Conversation& c, const std::string& id, Word token);
    void replay_early();
    void refuse_start();
    void restore(Word slot, size_t index, Effect effect);
    void steer_reply(const Request& pending, const Json& frame);
    void turn_reply(const Request& pending, const Json& frame);
    void turn_event(const Json& frame);
    void finish(Conversation& c, const Json& turn, AutomaticTurn* wake);
    void child_event(const Json& frame);
    void agent_activity(Conversation& c, const Json& item, const std::string& root);
    void stop_observing(Conversation& c);
    void server_request(const Json& frame);
    void abandon_requests(Word slot, const Json* rpc_id = nullptr);
    void async_questions(Conversation& owner, const Json& item);
    Result respond(Word key, const std::string& value, bool skip);
};

} // namespace cooldex
