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

    void project_turn() {
        expect(desk.act("project", 1, folder).accepted, "open project");
        studio.sync();
        type("inspect");
        key(SDLK_RETURN);
        Json roots = Json::array({folder});
        Json local = Json::array({{{"environmentId", "local"}, {"cwd", folder}, {"runtimeWorkspaceRoots", roots}}});
        reply({{"cwd", folder}, {"approvalPolicy", "on-request"}, {"approvalsReviewer", "user"}, {"runtimeWorkspaceRoots", roots},
               {"thread", {{"id", "thread"}, {"ephemeral", true}, {"canAcceptDirectInput", true}, {"cwd", folder}, {"environments", local}}},
               {"sandbox", {{"type", "workspaceWrite"}, {"writableRoots", Json::array()}, {"networkAccess", false},
                            {"excludeTmpdirEnvVar", true}, {"excludeSlashTmp", true}}}});
        reply({{"turn", {{"id", "turn"}, {"status", "inProgress"}}}});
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
    w.last_option(1);
    expect(w.desk.current() == 2 && w.desk.threads()[1].project == w.folder, "fresh project confirmation");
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
    for (auto test : {project_clicks, approval_clicks, held_send, concurrent_output, search_during_output, boundary_selection}) {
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
