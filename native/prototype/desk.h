#pragma once

#include "queue.h"

#include <nlohmann/json.hpp>

#include <functional>
#include <map>
#include <string>
#include <vector>

namespace cooldex {
using Json = nlohmann::json;

struct Entry {
    std::string role, text, status;
    Word occurrence = 0, attempt = 0;
};

struct Conversation {
    std::string title = "Nova conversa";
    std::string thread_id;
    Word running = 0, starting = 0, stopping = 0, hold = 0;
    bool offline = false;
    std::vector<Entry> entries;
    // A recording can arrive after a terminal, even after switching slots.
    std::map<std::string, size_t> awaiting_receipt;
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
         std::function<void()> stop_transport);
    const std::vector<Conversation>& threads() const { return conversations; }
    Word current() const { return selected; }
    const std::string& auth() const { return account; }
    const std::string& message() const { return notice; }

    Result act(const std::string& action, Word slot, const std::string& value = {}, Word token = 0);
    void receive(const Json& frame);
    void disconnect(std::string reason);
    std::vector<Restored> take_restored();
    std::vector<Json> take_output();
    bool can_copy_login() const;
    std::string take_login_copy();

private:
    struct Request {
        std::string method;
        Word token;
    };

    std::string profile, work;
    std::function<std::string()> login_blocker;
    std::function<void()> stop_transport;
    std::string account = "connecting", notice;
    struct PendingLogin {
        std::string id, url;
        bool copy_requested = false;
    } pending_login;
    Word request_id = 0;
    std::map<Word, Request> requests;
    std::vector<Json> output;

    Book book{};
    Word selected = 1, sequence = 0;
    std::vector<Conversation> conversations{1};
    std::vector<Restored> restored;

    // Only one foreground start or turn can be in flight. The app-server's
    // turn/start would otherwise steer an already running turn.
    size_t prompt = 0;
    std::string turn_id;
    std::map<std::string, size_t> assistant_items;
    std::vector<Json> early;

    Conversation& current_thread() { return conversations[selected - 1]; }
    void request(const std::string& method, Json params, Word token = 0);
    void read_account();
    void cancel_login(std::string reason);
    void reply(const Request& pending, const Json& frame);
    void notify(const Json& frame);
    Effect fact(Event event);
    Result submit(const std::string& text);
    void start_turn();
    void refuse_start();
    void turn_reply(const Request& pending, const Json& frame);
    void turn_event(const Json& frame);
    void finish(const Json& turn);
};
} // namespace cooldex
