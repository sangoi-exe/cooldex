#include "studio_fixture.h"

namespace {
using namespace phosphor;
using namespace phosphor::test;

void project_clicks() {
    Window w(Launch::Sessions);
    w.library_row(1);
    w.library_row(0, 2);
    expect(w.desk.threads().size() == 1, "double-click admitted the project");
    w.click(970, 47);
    w.click(200, 152);
    expect(w.desk.threads().size() == 1, "web toggle admitted the project");
    w.click(1090, 47);
    w.library_row(0);
    expect(w.desk.current() == 2 && w.desk.threads()[1].project == w.folder, "fresh project confirmation");
    const auto tools = w.desk.threads()[1].project_tools;
    expect(!tools.subagents && tools.web, "web alone by pointer");
}

void project_keys() {
    Window w;
    w.studio.resize(640, 480);
    w.key(SDLK_O, SDL_KMOD_CTRL);
    const auto empty = w.studio.caretArea().x;
    w.key(SDLK_COMMA, SDL_KMOD_CTRL);
    w.key(SDLK_SPACE);
    w.type(" ");
    w.key(SDLK_TAB);
    w.key(SDLK_RETURN);
    expect(w.desk.threads().size() == 1 && w.desk.take_output().empty(), "toggles must not open or send");
    w.key(SDLK_ESCAPE);
    expect(w.studio.caretArea().x == empty, "a Settings shortcut leaked into the folder filter");
    w.key(SDLK_DOWN);
    w.key(SDLK_RETURN);
    const auto tools = w.desk.threads().at(1).project_tools;
    expect(tools.subagents && tools.web, "enable both by keyboard");
    w.key(SDLK_O, SDL_KMOD_CTRL);
    w.key(SDLK_DOWN);
    w.key(SDLK_RETURN);
    const auto& reopened = w.desk.threads().at(2);
    expect(reopened.project == w.folder && !reopened.project_tools.subagents && !reopened.project_tools.web,
           "reopening the same folder must start with both options off");
}

void approval_clicks() {
    Window w;
    w.project_turn();
    w.receive("item/completed", {{"item", {{"type", "agentMessage"}, {"id", "prior"}, {"text", "Choose"},
                                           {"questions", Json::array({{{"title", "Where?"}}})}}}});
    w.desk.receive({{"id", 32}, {"method", "item/commandExecution/requestApproval"},
                    {"params", {{"threadId", "thread"}, {"turnId", "turn"}, {"itemId", "cmd"}, {"kind", "command"},
                                {"cwd", w.folder}, {"command", "ls"}, {"availableDecisions", {"accept", "cancel"}}}}});
    w.studio.sync();
    w.key(SDLK_F8);
    w.last_option(1);
    w.last_option(2);
    expect(w.desk.take_output().empty(), "opening the review granted an exception");
    w.ready = false;
    w.last_option(1);
    expect(w.desk.take_output().empty() && w.desk.threads()[1].prompts.size() == 2,
           "an unseen service update must not commit a decision or drop the question");
    w.ready = true;
    w.last_option(1);
    expect(w.desk.take_output() == std::vector<Json>{{{"id", 32}, {"result", {{"decision", "accept"}}}}},
           "a fresh decision must approve exactly once");
}

void delayed_defaults() {
    Window w;
    w.key(SDLK_F2);
    w.key(SDLK_O, SDL_KMOD_CTRL);
    w.key(SDLK_DOWN);
    w.key(SDLK_RETURN);
    expect(w.desk.current() == 1, "opened with provisional project defaults");
    Json layer{{"name", {{"type", "user"}, {"file", "/private/profile/config.toml"}, {"profile", nullptr}}},
               {"config", {{"web_search", "live"}}}};
    w.reply({{"layers", Json::array({layer})}});
    w.reply({{"data", Json::array()}, {"nextCursor", nullptr}});
    w.studio.sync();
    w.library_row(0);
    expect(w.desk.current() == 2 && w.desk.threads()[1].project_tools.web, "private default not applied after loading");
}

void exit_during_account_check() {
    Window w(Launch::Checking);
    w.key(SDLK_Q, SDL_KMOD_CTRL);
    w.reply({{"account", {{"type", "chatgpt"}}}});
    w.studio.sync();
    expect(w.studio.quitting() && w.desk.take_output().empty(), "account verification replaced Exit");
    w.key(SDLK_RETURN);
    w.studio.sync();
    auto config = w.desk.take_output();
    expect(!w.studio.quitting() && config.size() == 1 && config[0].at("method") == "config/read", "Stay skipped private settings");
    Json layer{{"name", {{"type", "user"}, {"file", "/private/profile/config.toml"}, {"profile", nullptr}}},
               {"config", {{"web_search", "live"}}}};
    w.desk.receive({{"id", config[0].at("id")}, {"result", {{"layers", Json::array({layer})}}}});
    w.reply({{"data", Json::array()}, {"nextCursor", nullptr}});
    w.studio.sync();
    w.library_row(1);
    w.library_row(0);
    expect(w.desk.threads().at(1).project_tools.web && w.desk.take_output().empty(), "first project ignored the private default");
}

void compose(Window& w, const char* text) {
    SDL_Event event{};
    event.edit.type = SDL_EVENT_TEXT_EDITING;
    event.edit.text = text;
    w.studio.event(event);
}

void unavailable_folder() {
    const auto profile = (std::filesystem::current_path() / "profile").string();
    Window w(Launch::Sessions, profile), blank(Launch::Sessions, profile);
    w.type("other");
    for (auto* window : {&w, &blank}) window->key(SDLK_O, SDL_KMOD_CTRL);
    Image opened, control, browsed;
    opened.full(w.studio);
    control.full(blank.studio);
    expect(opened == control, "the session filter hid the filesystem root after a failed browse");
    Window composing(Launch::Sessions, profile);
    compose(composing, "partial");
    composing.library_row(1);
    opened.full(composing.studio);
    expect(opened == control, "the prior composition leaked into an unavailable folder");
    w.library_row(0);
    browsed.full(w.studio);
    expect(!(opened == browsed) && w.desk.current() == 1 && w.desk.take_output().empty(), "filesystem root is not selectable");
}

void held_send() {
    Window w;
    w.type("first");
    const int firstCaret = w.studio.caretArea().x;
    w.key(SDLK_N, SDL_KMOD_CTRL);
    w.type("second");
    w.key(SDLK_1, SDL_KMOD_CTRL);
    w.button(SDL_EVENT_MOUSE_BUTTON_DOWN, 1080, 734, 1);
    w.key(SDLK_2, SDL_KMOD_CTRL);
    w.button(SDL_EVENT_MOUSE_BUTTON_UP, 1080, 734, 1);
    expect(w.desk.current() == 2 && w.desk.take_output().empty(), "held send crossed slots");
    w.key(SDLK_1, SDL_KMOD_CTRL);
    expect(w.studio.caretArea().x == firstCaret, "first draft was lost");
    w.key(SDLK_2, SDL_KMOD_CTRL);
    w.button(SDL_EVENT_MOUSE_BUTTON_DOWN, 1080, 734, 1);
    w.button(SDL_EVENT_MOUSE_BUTTON_UP, 1080, 734, 1);
    expect(w.desk.threads()[1].entries.at(0).text == "second", "fresh send must retain the second draft");
}

void returned_during_press() {
    for (Action action : {Action::Submit, Action::Steer, Action::Queue}) {
        Window w;
        w.project_turn();
        w.type("returned");
        w.key(SDLK_RETURN);
        auto sent = w.desk.take_output().at(0);
        if (action == Action::Submit) {
            w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
            w.studio.sync();
        }
        const auto& queue = w.desk.threads()[1].queued;
        int x = action == Action::Steer ? 1024 : 1110;
        w.button(SDL_EVENT_MOUSE_BUTTON_DOWN, x, 721, 1);
        w.refuse(sent);
        w.studio.sync();
        w.button(SDL_EVENT_MOUSE_BUTTON_UP, x, 721, 1);
        w.button(SDL_EVENT_MOUSE_BUTTON_DOWN, x, 721, 2);
        w.button(SDL_EVENT_MOUSE_BUTTON_UP, x, 721, 2);
        expect(w.desk.take_output().empty() && queue.empty(), "held activation took a returned draft");
        w.click(x, 721);
        auto calls = w.desk.take_output();
        if (action == Action::Queue) {
            expect(calls.empty() && queue.size() == 1 && queue.begin()->second == "returned", "fresh click must queue once");
        } else {
            expect(calls.size() == 1 && calls[0].at("method") == (action == Action::Steer ? "turn/steer" : "turn/start") &&
                   calls[0].at("params").at("input").at(0).at("text") == "returned", "fresh click must submit once");
        }
    }
}

void answer_during_wake() {
    Window w;
    w.project_question({.subagents = true});
    w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
    w.receive("turn/started", {{"turn", {{"id", "wake"}, {"rootTurnId", "turn"}, {"status", "inProgress"}}}});
    w.studio.sync();
    w.key(SDLK_F8);
    w.type("north");
    w.button(SDL_EVENT_MOUSE_BUTTON_DOWN, 540, 574, 1);
    w.receive("turn/completed", {{"turn", {{"id", "wake"}, {"status", "completed"}}}});
    w.studio.sync();
    w.button(SDL_EVENT_MOUSE_BUTTON_UP, 540, 574, 1);
    expect(w.desk.take_output().empty(), "held answer became a new submission after a wake");
    w.click(540, 574);
    auto calls = w.desk.take_output();
    expect(calls.size() == 1 && calls.front().at("params").at("inputSource") == "asyncQuestionAnswer",
           "fresh answer did not target the original question");
}

void answer_during_recovery() {
    Window w;
    w.project_question();
    w.studio.sync();
    w.type("queued edit");
    const int returned = w.studio.caretArea().x;
    w.key(SDLK_TAB);
    w.type("keep");
    const int original = w.studio.caretArea().x;
    w.key(SDLK_ESCAPE);
    expect(w.desk.take_output().at(0).at("method") == "turn/interrupt", "interrupt before queue recovery");
    w.key(SDLK_F8);
    w.type("north");
    w.ready = false;
    w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "interrupted"}}}});
    w.desk.dispatch_queued();
    w.studio.sync();
    expect(w.desk.targets().poll && !w.desk.targets().send, "the unpolled edit must block submission");
    w.button(SDL_EVENT_MOUSE_BUTTON_DOWN, 540, 574, 1);
    w.ready = true;
    w.desk.dispatch_queued();
    w.studio.sync();
    expect(w.desk.targets().send, "recovery must reopen submission");
    w.button(SDL_EVENT_MOUSE_BUTTON_UP, 540, 574, 1);
    w.button(SDL_EVENT_MOUSE_BUTTON_DOWN, 540, 574, 2);
    w.button(SDL_EVENT_MOUSE_BUTTON_UP, 540, 574, 2);
    expect(w.desk.take_output().empty(), "a held answer became a new turn when the queue drained");
    w.click(540, 574);
    const auto calls = w.desk.take_output();
    expect(calls.size() == 1 && calls[0].at("method") == "turn/start" && calls[0].at("params").at("inputSource") == "asyncQuestionAnswer" &&
           w.desk.threads()[1].entries.back().text == "north" && w.studio.caretArea().x == original,
           "a fresh answer must leave the composer alone");
    w.key(SDLK_F7);
    w.last_option(1);
    w.key(SDLK_DOWN);
    w.key(SDLK_RETURN);
    expect(w.studio.caretArea().x == returned && w.desk.take_output().empty(), "the queued edit did not reach F7");
}

void steer_and_queue() {
    for (bool mouse : {false, true}) {
        Window w;
        w.project_turn();
        w.type("later");
        if (mouse) w.click(1110, 721);
        else w.key(SDLK_TAB);
        const auto& c = w.desk.threads()[1];
        expect(w.desk.take_output().empty() && c.queued.size() == 1 && c.queued.begin()->second == "later",
               "Queue must leave the edit local");
        w.type("now");
        if (mouse) w.click(1024, 721);
        else w.key(SDLK_RETURN);
        auto calls = w.desk.take_output();
        expect(calls.size() == 1 && calls[0].at("method") == "turn/steer" &&
               calls[0].at("params").at("expectedTurnId") == "turn" &&
               calls[0].at("params").at("input").at(0).at("text") == "now", "Steer must target the active turn");
        w.key(SDLK_Q, SDL_KMOD_CTRL);
        expect(w.studio.quitting() && !w.studio.done(), "queued edit needs exit confirmation");
        w.key(SDLK_ESCAPE);
        expect(c.queued.size() == 1 && !w.studio.quitting(), "canceling exit must keep the edit");
    }
}

void empty_review() {
    Window w;
    Image idle, opened, synced;
    idle.full(w.studio);
    w.key(SDLK_F8);
    opened.full(w.studio);
    w.studio.sync();
    synced.full(w.studio);
    expect(!(opened == idle) && synced == opened, "an unchanged empty inbox must stay visible");
}

Json saved_session(Window& w) {
    w.key(SDLK_F2);
    w.reply({{"layers", Json::array()}});
    Json saved{{"id", "saved"}, {"name", "Saved session"}, {"cwd", w.folder}, {"updatedAt", 123},
               {"source", "vscode"}, {"originator", "cooldex"}, {"parentThreadId", nullptr},
               {"status", {{"type", "notLoaded"}}}, {"canAcceptDirectInput", nullptr}, {"ephemeral", false}};
    w.reply({{"data", Json::array({saved})}, {"nextCursor", nullptr}});
    w.studio.sync();
    w.type("Saved session");
    return saved;
}

void composition_before_resume() {
    Window w, blank;
    for (auto* window : {&w, &blank}) {
        saved_session(*window);
        if (window == &w) compose(w, "partial");
        window->library_row(0);
        expect(window->desk.resuming(), "pointer did not select the saved session");
    }
    Image locked, control;
    locked.full(w.studio);
    control.full(blank.studio);
    compose(w, "");
    w.refuse(w.desk.take_output().at(0));
    w.studio.sync();
    const auto filter = w.studio.caretArea();
    w.key(SDLK_ESCAPE);
    expect(locked == control && !w.desk.library().error.empty() && w.studio.caretArea().y != filter.y,
           "the previous composition survived the lock or blocked Escape after refusal");
}

void composition_on_local_refusal() {
    Window w;
    w.project_turn();
    const auto editor = w.studio.caretArea();
    saved_session(w);
    const auto filter = w.studio.caretArea();
    compose(w, "partial");
    w.library_row(0);
    const auto refused = w.studio.caretArea();
    expect(!w.desk.resuming() && w.desk.take_output().empty() && refused.x == filter.x && refused.y > filter.y,
           "local refusal must keep the filter and show its error above it without requesting a resume");
    w.key(SDLK_ESCAPE);
    expect(w.studio.caretArea().y == editor.y && w.desk.threads()[1].running && w.desk.take_output().empty(),
           "the old composition blocked Escape after a local refusal");
}

Json pending_history(Window& w) {
    auto saved = saved_session(w);
    w.key(SDLK_RETURN);
    saved["status"]["type"] = "idle";
    saved["canAcceptDirectInput"] = true;
    auto result = w.project_result(saved);
    result["initialTurnsPage"] = {{"data", Json::array()}, {"nextCursor", "more"}};
    w.reply(result);
    w.studio.sync();
    auto pages = w.desk.take_output();
    expect(w.desk.resuming() && pages.size() == 1 && pages.front().at("method") == "thread/turns/list", "pending history page");
    return {{"id", pages.front().at("id")}, {"result", {{"data", Json::array()}, {"nextCursor", nullptr}}}};
}

void resume_exit() {
    for (bool settleInExit : {false, true}) {
        Window w;
        w.project_question();
        w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
        w.studio.sync();
        w.key(SDLK_F8);
        w.type("old answer");
        w.key(SDLK_ESCAPE);
        const auto page = pending_history(w);
        const int pickerY = w.studio.caretArea().y;
        w.key(SDLK_Q, SDL_KMOD_CTRL);
        w.key(SDLK_RETURN); // Stay
        expect(!w.studio.quitting() && w.studio.caretArea().y == pickerY, "Stay lost the locked picker");
        SDL_Event close{};
        close.type = SDL_EVENT_WINDOW_CLOSE_REQUESTED;
        w.studio.event(close);
        w.click(900, 135); // Back
        expect(!w.studio.quitting() && w.studio.caretArea().y == pickerY, "Back lost the locked picker");
        w.key(SDLK_Q, SDL_KMOD_CTRL);
        if (!settleInExit) {
            w.key(SDLK_ESCAPE);
            w.key(SDLK_F7);
            w.key(SDLK_F8);
            w.key(SDLK_RETURN);
            expect(w.studio.caretArea().y == pickerY && w.desk.take_output().empty(), "Escape exposed old session actions");
        }
        w.desk.receive(page);
        w.studio.sync();
        if (settleInExit) {
            expect(w.studio.quitting(), "attachment canceled exit");
            w.key(SDLK_ESCAPE);
        }
        expect(w.desk.current() == 3 && !w.desk.resuming() && w.desk.threads()[2].prompts.empty(), "finish attachment");
        w.key(SDLK_2, SDL_KMOD_CTRL);
        w.key(SDLK_F8);
        w.key(SDLK_RETURN);
        expect(w.desk.current() == 2 && w.desk.threads()[1].entries.back().text == "old answer", "reply must remain with its original project");
    }
}

int quarantine(Window& w) {
    w.project_turn({.subagents = true});
    w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
    w.studio.sync();
    w.type("in transit");
    w.key(SDLK_RETURN);
    auto start = w.desk.take_output();
    expect(start.size() == 1 && start.front().at("method") == "turn/start", "pending submission");
    w.type("first");
    w.key(SDLK_TAB);
    w.type("saved for later");
    const int savedCaret = w.studio.caretArea().x;
    w.key(SDLK_TAB);
    expect(w.desk.threads()[1].queued.size() == 2, "two unsent edits");
    w.receive("turn/started", {{"turn", {{"id", "wake"}, {"rootTurnId", "turn"}, {"status", "inProgress"}}}});
    w.desk.receive({{"id", start.front().at("id")}, {"error", {{"code", -32603}}}});
    w.studio.sync();
    const auto& old = w.desk.threads()[1];
    expect(old.offline && old.automatic && old.queued.empty() && w.desk.auth() == cooldex::Auth::Ready, "slot-only quarantine");
    return savedCaret;
}

void resume_quarantined() {
    Window w;
    const int savedCaret = quarantine(w);
    const auto& old = w.desk.threads()[1];
    const auto page = pending_history(w);
    const int pickerY = w.studio.caretArea().y;
    w.receive("turn/completed", {{"turn", {{"id", "wake"}, {"status", "completed"}}}});
    w.studio.sync();
    w.key(SDLK_F7);
    expect(!old.automatic && w.desk.resuming() && w.studio.caretArea().y == pickerY, "old wake exposed drafts during attachment");
    w.desk.receive(page);
    w.studio.sync();
    expect(w.desk.current() == 3 && !w.desk.resuming(), "new slot attached");
    w.key(SDLK_2, SDL_KMOD_CTRL);
    w.key(SDLK_F7);
    w.last_option(1);
    w.key(SDLK_DOWN);
    w.key(SDLK_RETURN);
    expect(w.desk.current() == 2 && w.studio.caretArea().x == savedCaret && w.desk.take_output().empty(),
           "second edit must be recoverable in the retired slot");
}

void refused_history() {
    for (bool covered : {false, true}) {
        Window w;
        quarantine(w);
        const auto editor = w.studio.caretArea();
        const auto page = pending_history(w);
        const int filterX = w.studio.caretArea().x;
        Image locked, attempted;
        locked.full(w.studio);
        w.type("noise");
        w.key(SDLK_BACKSPACE);
        w.click(72, w.studio.caretArea().y + 5);
        compose(w, "more");
        attempted.full(w.studio);
        expect(locked == attempted, "text, composition or a field click changed the locked browser");
        if (covered) w.key(SDLK_Q, SDL_KMOD_CTRL);
        w.desk.receive({{"id", page.at("id")}, {"error", {{"code", -32603}}}});
        w.studio.sync();
        if (covered) {
            expect(w.studio.quitting(), "the refusal replaced Exit");
            w.key(SDLK_ESCAPE);
        }
        const auto filter = w.studio.caretArea();
        expect(filter.y != editor.y && filter.x == filterX && w.desk.current() == 2 &&
               !w.desk.library().error.empty() && w.desk.take_output().empty(), "the failed picker or its filter disappeared");
        w.key(SDLK_ESCAPE);
        w.key(SDLK_F, SDL_KMOD_CTRL);
        w.type("needle");
        const auto find = w.studio.caretArea();
        w.receive("turn/completed", {{"turn", {{"id", "wake"}, {"status", "completed"}}}});
        w.studio.sync();
        expect(w.studio.caretArea().y == find.y && w.studio.caretArea().x == find.x, "a wake dismissed Find");
        w.desk.disconnect("EOF");
        w.studio.sync();
        expect(w.studio.caretArea().y == editor.y, "real connection loss left the panel open");
    }
}

void unwritten_answer() {
    for (bool idle : {false, true}) {
        Window w;
        w.project_question();
        if (idle) w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
        w.studio.sync();
        const auto empty = w.studio.caretArea();
        w.key(SDLK_F8);
        w.type("north");
        w.key(SDLK_RETURN);
        expect(!w.desk.flush_output([](const Json&) { return false; }), "answer never reached the outbox");
        w.desk.disconnect("EOF");
        w.studio.sync();
        expect(w.studio.caretArea().x == empty.x, "a bare answer replaced the main prompt");
        w.key(SDLK_F7);
        for (int i = 0; i < 2; ++i) {
            w.key(SDLK_DOWN);
            w.key(SDLK_RETURN);
        }
        expect(w.studio.caretArea().x == empty.x + 5 * empty.w && w.desk.take_output().empty(), "answer not recoverable through F7");
    }
}

void parked_refusal() {
    for (bool exit : {false, true}) {
        Window w;
        w.project_question();
        w.studio.sync();
        w.key(SDLK_F8);
        w.type("here");
        w.key(SDLK_RETURN);
        const auto steer = w.desk.take_output();
        expect(steer.size() == 1 && steer.front().at("method") == "turn/steer", "answer during active turn");
        w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
        w.studio.sync();
        w.key(SDLK_1, SDL_KMOD_CTRL);
        expect(w.desk.current() == 1 && w.desk.threads()[1].prompts.empty(), "park answered project");
        if (exit) w.key(SDLK_Q, SDL_KMOD_CTRL);
        else {
            w.key(SDLK_F2);
            w.reply({{"layers", Json::array()}});
            w.reply({{"data", Json::array()}, {"nextCursor", nullptr}});
            w.studio.sync();
        }
        Image before, after;
        before.full(w.studio);
        w.desk.receive({{"id", steer.front().at("id")}, {"error", {{"code", -32602}}}});
        w.studio.sync();
        after.full(w.studio);
        expect(w.desk.threads()[1].prompts.at(0).draft == "here" && w.desk.take_output().empty(), "restore only the parked question");
        expect(!(before == after), exit ? "Exit missed the pending question warning" : "Sessions missed the Review status");
    }
}

void refused_answer_loss() {
    enum class State { Selected, Parked, Editing };
    for (auto state : {State::Selected, State::Parked, State::Editing}) {
        Window w;
        w.project_question();
        w.studio.sync();
        const auto empty = w.studio.caretArea();
        w.key(SDLK_F8);
        w.type("north");
        w.key(SDLK_RETURN);
        auto sent = w.desk.take_output().at(0);
        w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
        w.studio.sync();
        if (state == State::Parked) w.key(SDLK_1, SDL_KMOD_CTRL);
        w.refuse(sent);
        if (state == State::Editing) {
            w.studio.sync();
            w.key(SDLK_F8);
            w.type(" west");
            expect(w.desk.threads()[1].prompts.at(0).draft == "north west", "the question lost its latest edit");
        }
        w.desk.disconnect("EOF");
        w.studio.sync();
        if (state == State::Parked) w.key(SDLK_2, SDL_KMOD_CTRL);
        expect(w.studio.caretArea().x == empty.x, "answer entered the prompt on loss");
        w.key(SDLK_F7);
        w.last_option(1);
        w.key(SDLK_DOWN);
        w.key(SDLK_RETURN);
        int cells = state == State::Editing ? 10 : 5;
        expect(w.studio.caretArea().x == empty.x + cells * empty.w && w.desk.take_output().empty(),
               "lost the effective answer on connection loss");
    }
}

void open_draft_list() {
    Window w;
    w.project_turn();
    w.type("returned");
    const int end = w.studio.caretArea().x;
    w.key(SDLK_RETURN);
    auto sent = w.desk.take_output().at(0);
    w.type("other");
    w.key(SDLK_F7);
    w.refuse(sent);
    w.studio.sync();
    w.last_option(1);
    w.key(SDLK_DOWN);
    w.key(SDLK_RETURN);
    expect(w.studio.caretArea().x == end && w.desk.take_output().empty(), "F7 missed a new draft until reopening");
}

void open_drafts_on_loss() {
    for (bool latest : {false, true}) {
        Window w;
        w.project_question();
        w.studio.sync();
        const auto empty = w.studio.caretArea();
        w.type("earlier");
        w.key(SDLK_RETURN);
        const auto sent = w.desk.take_output().at(0);
        w.type("keep");
        w.refuse(sent);
        w.studio.sync();
        w.key(SDLK_F8);
        w.type("north");
        w.key(SDLK_ESCAPE);
        w.key(SDLK_F7);
        w.key(SDLK_DOWN); // Select the earlier draft before the list grows.
        w.desk.disconnect("EOF");
        w.studio.sync();
        if (latest) w.key(SDLK_DOWN);
        w.key(SDLK_RETURN);
        w.key(SDLK_DOWN);
        w.key(SDLK_RETURN);
        const int cells = latest ? 5 : 7;
        expect(w.studio.caretArea().x == empty.x + cells * empty.w && w.desk.take_output().empty(),
               "EOF lost the existing selection or the recovered answer in the open list");
    }
}

void session_status() {
    Window w;
    w.project_turn();
    w.key(SDLK_F2);
    w.reply({{"layers", Json::array()}});
    w.reply({{"data", Json::array()}, {"nextCursor", nullptr}});
    w.studio.sync();
    Image running, ended;
    running.full(w.studio);
    w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
    w.studio.sync();
    ended.full(w.studio);
    expect(!(running == ended) && w.desk.take_output().empty(), "session status must update without another list request");
}

void late_session_title() {
    Window w;
    w.project_turn();
    w.key(SDLK_F2);
    w.key(SDLK_ESCAPE);
    w.reply({{"layers", Json::array()}});
    w.studio.sync();
    Image partial, full;
    partial.draw(w.studio);
    Json warm{{"id", "thread"}, {"name", "Updated project title"}, {"cwd", w.folder}, {"updatedAt", 123},
              {"source", "vscode"}, {"originator", "cooldex"}, {"parentThreadId", nullptr},
              {"status", {{"type", "idle"}}}, {"canAcceptDirectInput", true}, {"ephemeral", false}};
    w.reply({{"data", Json::array({warm})}, {"nextCursor", nullptr}});
    w.studio.sync();
    partial.draw(w.studio);
    full.full(w.studio);
    expect(w.desk.threads()[1].title == "Updated project title" && partial == full, "late list reply left a stale header");
}

void copy_hover() {
    Window w;
    w.project_turn();
    Image partial, full;
    partial.draw(w.studio);
    auto copyArea = [](const Image& image) {
        std::vector<std::uint32_t> area;
        for (int y = 74; y < 95; ++y) {
            auto* row = static_cast<std::uint32_t*>(image.surface->pixels) + y * image.surface->pitch / 4;
            area.insert(area.end(), row + 1130, row + 1160);
        }
        return area;
    };
    auto latest = copyArea(partial);
    w.receive("item/completed", {{"item", {{"type", "agentMessage"}, {"id", "a"}, {"text", "Next"}}}});
    w.studio.sync();
    partial.draw(w.studio);
    const auto quiet = copyArea(partial);
    expect(quiet != latest, "older copy icon did not retire on append");
    SDL_Event event{};
    event.motion.type = SDL_EVENT_MOUSE_MOTION;
    event.motion.x = 130;
    event.motion.y = 100;
    w.studio.event(event);
    partial.draw(w.studio);
    expect(copyArea(partial) == latest, "hover over the text should reveal its copy icon");
    w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
    w.studio.sync();
    partial.draw(w.studio);
    expect(copyArea(partial) == latest, "turn completion lost a stationary hover");
    w.key(SDLK_F1);
    partial.draw(w.studio);
    event.motion.y = 50;
    w.studio.event(event);
    partial.draw(w.studio);
    full.full(w.studio);
    expect(partial == full && copyArea(partial) == quiet, "an older Copy stayed visible under Help");
    event.motion.y = 100;
    w.studio.event(event);
    partial.draw(w.studio);
    full.full(w.studio);
    expect(partial == full && copyArea(partial) == quiet, "Help exposed an inactive Copy on motion");
    w.key(SDLK_ESCAPE);
    partial.draw(w.studio);
    expect(copyArea(partial) == latest, "closing Help lost the current hover");
    event.motion.y = 200;
    w.studio.event(event);
    partial.draw(w.studio);
    full.full(w.studio);
    expect(partial == full && copyArea(partial) == quiet, "copy icon survived pointer movement");
}

void folded_output() {
    Window w;
    w.project_turn();
    const std::string output = "one\r\ntwo\r\nthree\r\nneedle\r\nfive\r\nsix\r\nseven\r\neight";
    Json command{{"type", "commandExecution"}, {"id", "cmd"}, {"cwd", w.folder}, {"command", "inspect"},
                 {"status", "completed"}, {"exitCode", 0}, {"aggregatedOutput", output}};
    w.receive("item/completed", {{"item", command}});
    w.studio.sync();
    Image folded, expanded, result;
    folded.draw(w.studio);
    w.click(32, 141);
    expanded.draw(w.studio);
    expect(!(expanded == folded), "disclosure didn't reveal output");
    w.click(32, 141);
    result.full(w.studio);
    expect(result == folded, "fold did not restore the original transcript");
    w.key(SDLK_F, SDL_KMOD_CTRL);
    w.type("needle");
    w.key(SDLK_RETURN);
    result.full(w.studio);
    const auto* pixels = static_cast<const std::uint32_t*>(result.surface->pixels);
    auto selected = std::count(pixels, pixels + Window::width * Window::height, 0xff226448);
    expect(selected > 0 && !(result == expanded), "search must highlight a match in hidden output");
    const auto& entry = w.desk.threads()[1].entries.back();
    expect(entry.text.substr(entry.output_start) == output, "folding or searching modified source bytes");
}

void disappearing_fold() {
    Layout layout{};
    layout.width = Window::width;
    layout.inset = 20;
    const std::string output = "1\n2\n3\n4\n5\n" + std::string(layout.textWidth() / Typeset{}.cell, 'x') + "\r";
    auto feed = [](Window& w, const std::string& bytes) {
        w.project_turn();
        Json command{{"type", "commandExecution"}, {"id", "cmd"}, {"cwd", w.folder}, {"command", "ls"}, {"status", "inProgress"}};
        w.receive("item/started", {{"item", command}});
        w.receive("item/commandExecution/outputDelta", {{"itemId", "cmd"}, {"delta", bytes}});
        w.receive("item/agentMessage/delta", {{"itemId", "msg"}, {"delta", "Following post"}});
        w.studio.sync();
    };
    Window whole;
    feed(whole, output + "\n");
    Image fresh;
    fresh.full(whole.studio);
    Image folded;
    for (bool expanded : {false, true}) {
        Window split;
        feed(split, output);
        if (expanded) {
            split.click(32, 141);
            split.click(1, 1);
        } else folded.full(split.studio);
        Image partial;
        partial.draw(split.studio);
        if (expanded) expect(!(partial == folded), "sixth row and lone CR must produce a disclosure");
        split.receive("item/commandExecution/outputDelta", {{"itemId", "cmd"}, {"delta", "\n"}});
        split.studio.sync();
        partial.draw(split.studio);
        expect(partial == fresh, expanded ? "stale expanded disclosure after LF" : "stale fold or following post after LF");
    }
}

void parked_search() {
    Window w;
    w.project_turn({.subagents = true, .web = true});
    w.receive("item/completed", {{"item", {{"type", "subAgentActivity"}, {"id", "spawn"}, {"kind", "started"},
                                           {"agentThreadId", "child"}, {"agentPath", "/root/leitor"}}}});
    w.desk.receive({{"method", "turn/started"}, {"params", {{"threadId", "child"},
                    {"turn", {{"id", "read"}, {"rootTurnId", "turn"}, {"status", "inProgress"}}}}}});
    w.receive("item/completed", {{"item", {{"type", "agentMessage"}, {"id", "answer"}, {"text", "PRONTO"}}}});
    w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
    w.studio.sync();
    w.key(SDLK_1, SDL_KMOD_CTRL);
    expect(w.desk.current() == 1 && w.desk.threads()[1].running_agents() == 1, "park project with a running child");
    Json search{{"type", "webSearch"}, {"id", "run"}, {"query", "child test search"},
                {"action", {{"type", "search"}, {"query", "child test search"}}},
                {"results", Json::array({{{"type", "text_result"}, {"title", "Trilhos"}, {"url", "https://example.org/ride"}}})}};
    w.desk.receive({{"method", "item/completed"}, {"params", {{"threadId", "child"}, {"turnId", "read"}, {"item", search}}}});
    w.studio.sync();
    w.key(SDLK_2, SDL_KMOD_CTRL);
    Image before, after;
    before.full(w.studio);
    w.key(SDLK_F, SDL_KMOD_CTRL);
    w.type("example.org/ride");
    w.key(SDLK_RETURN);
    after.full(w.studio);
    // Only the feed should count: a failed lookup also changes the footer.
    auto feed = [](const Image& image) {
        return static_cast<const char*>(image.surface->pixels) + 62 * image.surface->pitch;
    };
    expect(std::memcmp(feed(before), feed(after), 480 * before.surface->pitch) != 0, "parked source was not highlighted");
    w.type("continue");
    w.key(SDLK_RETURN);
    const auto calls = w.desk.take_output();
    expect(calls.size() == 1 && calls.front().at("method") == "turn/start" &&
           calls.front().at("params").at("threadId") == "thread" &&
           calls.front().at("params").at("input").at(0).at("text") == "continue", "next send must target the parent");
}

void parked_wake() {
    Window w;
    w.project_turn({.subagents = true});
    w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
    w.studio.sync();
    w.type("send after wake");
    w.key(SDLK_1, SDL_KMOD_CTRL);
    expect(w.desk.current() == 1, "park the project before it resumes");
    w.desk.receive({{"method", "turn/started"}, {"params", {{"threadId", "thread"},
                    {"turn", {{"id", "wake"}, {"rootTurnId", "turn"}, {"status", "inProgress"}}}}}});
    w.studio.sync();
    w.key(SDLK_2, SDL_KMOD_CTRL);
    expect(w.desk.current() == 2 && w.desk.threads()[1].automatic, "return to the resumed project");
    w.key(SDLK_RETURN);
    expect(w.desk.take_output().empty(), "Enter must not steer automatic work");
    w.key(SDLK_ESCAPE);
    const auto stop = w.desk.take_output();
    expect(stop.size() == 1 && stop.front().at("method") == "turn/interrupt" &&
           stop.front().at("params") == Json{{"threadId", "thread"}, {"turnId", "wake"}}, "stop only the resumed main turn");
    w.key(SDLK_RETURN);
    expect(w.desk.take_output().empty(), "stop must wait for completion");
    w.desk.receive({{"method", "turn/completed"}, {"params", {{"threadId", "thread"},
                    {"turn", {{"id", "wake"}, {"rootTurnId", "turn"}, {"status", "interrupted"}}}}}});
    w.studio.sync();
    w.key(SDLK_RETURN);
    const auto send = w.desk.take_output();
    expect(send.size() == 1 && send.front().at("method") == "turn/start" &&
           send.front().at("params").at("input").at(0).at("text") == "send after wake", "send the preserved draft after completion");
}

void joined_wake() {
    Window w;
    w.project_turn({.subagents = true});
    w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
    w.ready = false;
    w.studio.sync();
    w.type("in transit");
    w.key(SDLK_RETURN);
    w.click(1110, 721);
    expect(w.desk.take_output().empty(), "neither Enter nor Send may bypass buffered server input");
    w.ready = true;
    w.key(SDLK_RETURN);
    auto calls = w.desk.take_output();
    expect(calls.size() == 1 && calls[0].at("method") == "turn/start" &&
           calls[0].at("params").at("input").at(0).at("text") == "in transit", "fresh gesture sends the retained draft");
    Json wake{{"id", "wake"}, {"rootTurnId", "turn"}, {"status", "inProgress"}};
    w.desk.receive({{"id", calls[0].at("id")}, {"result", {{"turn", wake}}}});
    w.receive("turn/started", {{"turn", wake}});
    w.studio.sync();
    w.type("after");
    w.key(SDLK_RETURN);
    w.click(1024, 721);
    w.click(1110, 721);
    const auto& c = w.desk.threads()[1];
    expect(w.desk.take_output().empty() && c.queued.size() == 1 && c.queued.begin()->second == "after",
           "the joined turn offers Queue, not another steer");
    w.key(SDLK_ESCAPE);
    auto stop = w.desk.take_output();
    expect(stop.size() == 1 && stop[0].at("method") == "turn/interrupt" &&
           stop[0].at("params").at("turnId") == "wake", "Stop targets the joined automatic turn");
}

void unsent_prompt() {
    Window w;
    w.type("unsent");
    const int caret = w.studio.caretArea().x;
    w.key(SDLK_RETURN);
    auto start = w.desk.take_output();
    expect(start.size() == 1 && start[0].at("method") == "thread/start", "only the handshake left the client");
    w.desk.disconnect("EOF");
    w.studio.sync();
    expect(w.studio.caretArea().x == caret && w.desk.take_output().empty() &&
           w.desk.threads()[0].entries.front().status == "Returned", "handshake loss returns the prompt to the editor");
}

void delayed_wake_terminal() {
    Window w;
    w.project_turn({.subagents = true});
    w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
    w.studio.sync();
    w.type("new input");
    w.key(SDLK_RETURN);
    w.receive("turn/started", {{"turn", {{"id", "wake"}, {"rootTurnId", "turn"}, {"status", "inProgress"}}}});
    w.reply({{"turn", {{"id", "new"}, {"rootTurnId", "new"}, {"status", "inProgress"}}}});
    w.studio.sync();
    w.type("change direction");
    w.key(SDLK_RETURN);
    auto steer = w.desk.take_output();
    expect(steer.size() == 1 && steer[0].at("method") == "turn/steer" &&
           steer[0].at("params").at("expectedTurnId") == "new" &&
           steer[0].at("params").at("input").at(0).at("text") == "change direction", "intervene in the newly admitted turn");
    w.key(SDLK_ESCAPE);
    auto stop = w.desk.take_output();
    expect(stop.size() == 1 && stop[0].at("method") == "turn/interrupt" &&
           stop[0].at("params").at("turnId") == "new", "stop the same turn");
    w.receive("turn/completed", {{"turn", {{"id", "wake"}, {"status", "completed"}}}});
    w.studio.sync();
    const auto& project = w.desk.threads()[1];
    expect(project.running && project.stopping && !project.automatic, "the earlier terminal cannot release a pending stop");
}

void concurrent_output() {
    Window w;
    w.project_turn();
    Json command{{"type", "commandExecution"}, {"id", "cmd"}, {"cwd", w.folder}, {"command", "ls"}, {"status", "inProgress"}};
    w.receive("item/started", {{"item", command}});
    w.receive("item/agentMessage/delta", {{"itemId", "msg"}, {"delta", "part"}});
    w.studio.sync();
    Image partial, full;
    partial.draw(w.studio);
    w.receive("item/agentMessage/delta", {{"itemId", "msg"}, {"delta", "ial"}});
    w.receive("item/completed", {{"item", {{"type", "agentMessage"}, {"id", "msg"}, {"text", "partial"}}}});
    w.studio.sync();
    partial.draw(w.studio);
    full.full(w.studio);
    expect(partial == full, "coalesced completion left stale status pixels");
}

void search_during_output() {
    Window w;
    w.project_turn();
    Json command{{"type", "commandExecution"}, {"id", "cmd"}, {"cwd", w.folder}, {"command", "ls"}, {"status", "inProgress"}};
    w.receive("item/started", {{"item", command}});
    w.studio.sync();
    w.type("seguir até o fim");
    w.key(SDLK_RETURN);
    w.key(SDLK_F, SDL_KMOD_CTRL);
    w.type("até");
    w.key(SDLK_RETURN);
    Image original, refound;
    original.draw(w.studio);
    auto verify = [&] {
        w.studio.sync();
        original.draw(w.studio);
        w.key(SDLK_F3);
        refound.full(w.studio);
        expect(original == refound, "earlier output displaced the only search match");
        original.draw(w.studio);
    };
    w.receive("item/commandExecution/outputDelta", {{"itemId", "cmd"}, {"delta", "file"}});
    verify();
    command.update({{"status", "completed"}, {"aggregatedOutput", "a longer filename\n"}});
    w.receive("item/completed", {{"item", command}});
    verify();
}

void boundary_selection() {
    Typeset type;
    for (bool reverse : {false, true}) {
        View view;
        view.posts.resize(2);
        auto& command = view.posts.front().body;
        command.bytes = "Primeira linha.\n";
        command.wrap(type, 400);
        view.posts.back().body.bytes = "farol azul";
        HistoryPoint blank{0, command.rows.back().at(0)};
        auto last = view.end();
        if (reverse) std::swap(blank, last);
        view.select(blank, last);
        expect(view.selected() == "farol azul", "empty first row of selection");
        command.append(type, 400, "Segunda linha.\n");
        expect(view.posts.front().selection.empty() && view.selected() == "farol azul", "append entered selection");
        command.bytes = "Primeira linha confirmada com mais texto.\n";
        command.wrap(type, 400);
        expect(view.posts.front().selection.empty() && view.selected() == "farol azul", "replacement entered selection");
    }
}
} // namespace

int main() {
    return phosphor::test::runWindowTests({
        project_clicks, project_keys, delayed_defaults, exit_during_account_check, unavailable_folder, approval_clicks,
        held_send, returned_during_press, answer_during_wake, answer_during_recovery, steer_and_queue, empty_review, resume_exit,
        resume_quarantined, composition_before_resume, composition_on_local_refusal, refused_history,
        unwritten_answer, parked_refusal, refused_answer_loss,
        open_draft_list, open_drafts_on_loss,
        session_status, late_session_title, copy_hover, folded_output, disappearing_fold, parked_search,
        parked_wake, joined_wake, unsent_prompt, delayed_wake_terminal, concurrent_output, search_during_output, boundary_selection
    });
}
