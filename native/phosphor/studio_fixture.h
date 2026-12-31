#pragma once

#include "studio.h"

#include <cstdio>
#include <cstring>
#include <filesystem>
#include <initializer_list>
#include <stdexcept>

namespace phosphor::test {
using cooldex::Json;

inline void expect(bool ok, const char* message) {
    if (!ok) throw std::runtime_error(message);
}

enum class Launch { Checking, Sessions, Chat };

// Feed the real window controller without a display, clipboard or server process.
struct Window {
    static constexpr int width = 1180, height = 788;
    const std::string folder = std::filesystem::canonical(std::filesystem::current_path()).string();
    bool ready = true;
    cooldex::Desk desk;
    Studio studio{desk};

    explicit Window(Launch launch = Launch::Chat, const std::string& profile = "/private/profile")
        : desk(profile, "/neutral", [] { return ""; }, [] {}, [this] { return ready; }) {
        studio.resize(width, height);
        reply({{"codexHome", profile}});
        if (launch == Launch::Checking) return;
        reply({{"account", {{"type", "chatgpt"}}}});
        studio.sync();
        reply({{"layers", Json::array()}});
        reply({{"data", Json::array()}, {"nextCursor", nullptr}});
        studio.sync();
        if (launch == Launch::Chat) key(SDLK_ESCAPE);
    }

    void reply(Json result) {
        auto calls = desk.take_output();
        desk.receive({{"id", calls.at(calls.size() - 1).at("id")}, {"result", std::move(result)}});
    }

    void refuse(const Json& request, int code = -32602) {
        desk.receive({{"id", request.at("id")}, {"error", {{"code", code}}}});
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

    void library_row(int row, int clicks = 1) {
        auto field = studio.caretArea();
        int y = field.y + field.h + 27 + row * 32;
        button(SDL_EVENT_MOUSE_BUTTON_DOWN, 200, y, clicks);
        button(SDL_EVENT_MOUSE_BUTTON_UP, 200, y, clicks);
    }

    void click(int x, int y) {
        button(SDL_EVENT_MOUSE_BUTTON_DOWN, x, y, 1);
        button(SDL_EVENT_MOUSE_BUTTON_UP, x, y, 1);
    }

    Json project_result(Json thread) const {
        Json roots = Json::array({folder});
        thread["environments"] = Json::array({{{"environmentId", "local"}, {"cwd", folder}, {"runtimeWorkspaceRoots", roots}}});
        return {{"cwd", folder}, {"approvalPolicy", "on-request"}, {"approvalsReviewer", "user"}, {"runtimeWorkspaceRoots", roots},
                {"thread", std::move(thread)},
                {"sandbox", {{"type", "workspaceWrite"}, {"writableRoots", Json::array()}, {"networkAccess", false},
                             {"excludeTmpdirEnvVar", true}, {"excludeSlashTmp", true}}}};
    }

    void project_turn(cooldex::ProjectTools tools = {}) {
        expect(desk.open_project(folder, tools).accepted, "open project");
        studio.sync();
        type("inspect");
        key(SDLK_RETURN);
        reply(project_result({{"id", "thread"}, {"ephemeral", false}, {"canAcceptDirectInput", true}, {"cwd", folder}}));
        reply({{"turn", {{"id", "turn"}, {"rootTurnId", "turn"}, {"status", "inProgress"}}}});
        studio.sync();
    }

    void receive(const char* method, Json params, const char* turn = "turn") {
        params["threadId"] = "thread";
        params["turnId"] = turn;
        desk.receive({{"method", method}, {"params", std::move(params)}});
    }

    void project_question(cooldex::ProjectTools tools = {}) {
        project_turn(tools);
        receive("item/completed", {{"item", {{"type", "agentMessage"}, {"id", "ask"}, {"text", "Choose"},
                                            {"questions", Json::array({{{"title", "Where?"}}})}}}});
    }
};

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

inline int runWindowTests(std::initializer_list<void (*)()> tests) {
    if (!TTF_Init()) {
        std::fprintf(stderr, "%s\n", SDL_GetError());
        return 1;
    }
    int failures = 0;
    for (auto test : tests) {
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
} // namespace phosphor::test
