#include "studio.h"

#include <cstdio>
#include <cstring>
#include <filesystem>
#include <stdexcept>

namespace {
using namespace phosphor;
using cooldex::Json;

void expect(bool ok, const char* message) {
    if (!ok) throw std::runtime_error(message);
}

// Feed the real window controller without a display, clipboard or server process.
struct Window {
    static constexpr int width = 1180, height = 788;
    const std::string folder = std::filesystem::canonical(std::filesystem::current_path()).string();
    cooldex::Desk desk{"/private/profile", "/neutral", [] { return ""; }, [] {}};
    Studio studio{desk};

    Window() {
        studio.resize(width, height);
        reply({{"codexHome", "/private/profile"}});
        reply({{"account", {{"type", "chatgpt"}}}});
        studio.sync();
    }

    void reply(Json result) {
        auto calls = desk.take_output();
        desk.receive({{"id", calls.at(calls.size() - 1).at("id")}, {"result", std::move(result)}});
    }

    void key(SDL_Keycode code, SDL_Keymod mod = SDL_KMOD_NONE) {
        SDL_Event event{};
        event.key.type = SDL_EVENT_KEY_DOWN;
        event.key.key = code;
        event.key.mod = mod;
        studio.event(event);
    }

    void type(const char* value) {
        SDL_Event event{};
        event.text.type = SDL_EVENT_TEXT_INPUT;
        event.text.text = value;
        studio.event(event);
    }

    void button(SDL_EventType action, int x, int y, int clicks) {
        SDL_Event event{};
        event.button.type = action;
        event.button.button = SDL_BUTTON_LEFT;
        event.button.clicks = clicks;
        event.button.x = x;
        event.button.y = y;
        studio.event(event);
    }

    void last_option(int clicks) {
        button(SDL_EVENT_MOUSE_BUTTON_DOWN, 540, 615, clicks);
        button(SDL_EVENT_MOUSE_BUTTON_UP, 540, 615, clicks);
    }

    void project_turn(cooldex::ProjectTools tools = {}) {
        expect(desk.open_project(folder, tools).accepted, "open project");
        studio.sync();
        type("inspect");
        key(SDLK_RETURN);
        Json roots = Json::array({folder});
        Json local = Json::array({{{"environmentId", "local"}, {"cwd", folder}, {"runtimeWorkspaceRoots", roots}}});
        reply({{"cwd", folder}, {"approvalPolicy", "on-request"}, {"approvalsReviewer", "user"}, {"runtimeWorkspaceRoots", roots},
               {"thread", {{"id", "thread"}, {"ephemeral", true}, {"canAcceptDirectInput", true}, {"cwd", folder}, {"environments", local}}},
               {"sandbox", {{"type", "workspaceWrite"}, {"writableRoots", Json::array()}, {"networkAccess", false},
                            {"excludeTmpdirEnvVar", true}, {"excludeSlashTmp", true}}}});
        reply({{"turn", {{"id", "turn"}, {"rootTurnId", "turn"}, {"status", "inProgress"}}}});
        studio.sync();
    }

    void receive(const char* method, Json params) {
        params["threadId"] = "thread";
        params["turnId"] = "turn";
        desk.receive({{"method", method}, {"params", std::move(params)}});
    }
};

void project_clicks() {
    Window w;
    w.key(SDLK_O, SDL_KMOD_CTRL);
    w.type(w.folder.c_str());
    w.last_option(1);
    w.last_option(2);
    expect(w.desk.threads().size() == 1, "double-click admitted the project");
    w.button(SDL_EVENT_MOUSE_BUTTON_DOWN, 540, 577, 1);
    w.button(SDL_EVENT_MOUSE_BUTTON_UP, 540, 577, 1);
    expect(w.desk.threads().size() == 1, "web toggle admitted the project");
    w.last_option(1);
    expect(w.desk.current() == 2 && w.desk.threads()[1].project == w.folder, "fresh project confirmation");
    const auto tools = w.desk.threads()[1].project_tools;
    expect(!tools.subagents && tools.web, "web alone by pointer");
}

void project_keys() {
    Window w;
    w.studio.resize(640, 480);
    auto review = [&] {
        w.key(SDLK_O, SDL_KMOD_CTRL);
        w.type(w.folder.c_str());
        w.key(SDLK_RETURN);
    };
    review();
    w.key(SDLK_DOWN);
    w.key(SDLK_SPACE);
    w.key(SDLK_TAB);
    w.key(SDLK_RETURN);
    expect(w.desk.threads().size() == 1 && w.desk.take_output().empty(), "toggles must not open or send");
    w.key(SDLK_DOWN);
    w.key(SDLK_SPACE);
    expect(w.desk.threads().size() == 1, "space must not open a project");
    w.key(SDLK_RETURN);
    const auto tools = w.desk.threads().at(1).project_tools;
    expect(tools.subagents && tools.web, "enable both by keyboard");
    review();
    w.key(SDLK_UP);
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
    w.last_option(1);
    expect(w.desk.take_output() == std::vector<Json>{{{"id", 32}, {"result", {{"decision", "accept"}}}}},
           "a fresh decision must approve exactly once");
}

void held_send() {
    Window w;
    w.type("first");
    const int firstCaret = w.studio.caretArea().x;
    w.key(SDLK_N, SDL_KMOD_CTRL);
    w.type("second");
    w.key(SDLK_1, SDL_KMOD_CTRL);
    w.button(SDL_EVENT_MOUSE_BUTTON_DOWN, 1080, 710, 1);
    w.key(SDLK_2, SDL_KMOD_CTRL);
    w.button(SDL_EVENT_MOUSE_BUTTON_UP, 1080, 710, 1);
    expect(w.desk.current() == 2 && w.desk.take_output().empty(), "held send crossed slots");
    w.key(SDLK_1, SDL_KMOD_CTRL);
    expect(w.studio.caretArea().x == firstCaret, "first draft was lost");
    w.key(SDLK_2, SDL_KMOD_CTRL);
    w.button(SDL_EVENT_MOUSE_BUTTON_DOWN, 1080, 710, 1);
    w.button(SDL_EVENT_MOUSE_BUTTON_UP, 1080, 710, 1);
    expect(w.desk.threads()[1].entries.at(0).text == "second", "fresh send must retain the second draft");
}

struct Image {
    std::unique_ptr<SDL_Surface, decltype(&SDL_DestroySurface)> surface{
        SDL_CreateSurface(Window::width, Window::height, SDL_PIXELFORMAT_ARGB8888), SDL_DestroySurface};

    void draw(Studio& studio) {
        for (auto rect : studio.take_damage()) studio.paint(surface.get(), rect);
    }

    void full(Studio& studio) {
        studio.paint(surface.get(), {0, 0, Window::width, Window::height});
    }

    bool operator==(const Image& other) const {
        return std::memcmp(surface->pixels, other.surface->pixels, surface->pitch * surface->h) == 0;
    }
};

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
        return static_cast<const char*>(image.surface->pixels) + 140 * image.surface->pitch;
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
    w.key(SDLK_RETURN, SDL_KMOD_CTRL);
    expect(w.desk.take_output().empty(), "Enter and Ctrl+Enter must not steer automatic work");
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
    expect(w.desk.take_output().empty(), "ordinary Enter must keep the draft");
    w.key(SDLK_RETURN, SDL_KMOD_CTRL);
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
    w.key(SDLK_RETURN, SDL_KMOD_CTRL);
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
    if (!TTF_Init()) {
        std::fprintf(stderr, "%s\n", SDL_GetError());
        return 1;
    }
    int failures = 0;
    for (auto test : {project_clicks, project_keys, approval_clicks, held_send, parked_search, parked_wake, delayed_wake_terminal, concurrent_output, search_during_output, boundary_selection}) {
        try {
            test();
        } catch (const std::exception& error) {
            std::fprintf(stderr, "%s\n", error.what());
            ++failures;
        }
    }
    TTF_Quit();
    return failures != 0;
}
