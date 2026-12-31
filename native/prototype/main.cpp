#include "studio.h"
#include "transport.h"

#include <cstdio>

namespace {
using namespace phosphor;

class Frame {
    std::vector<std::uint32_t> pixels;
    std::unique_ptr<SDL_Surface, decltype(&SDL_DestroySurface)> surface{nullptr, SDL_DestroySurface};
    SDL_Window* window;

public:
    explicit Frame(SDL_Window* window) : window(window) {}

    void resize(Studio& studio) {
        int width, height;
        check(SDL_GetWindowSize(window, &width, &height));
        if (width <= 0 || height <= 0) return;
        if (surface && surface->w == width && surface->h == height) return;
        // The surface borrows the vector. Release it before resizing the storage.
        surface.reset();
        pixels.resize(static_cast<size_t>(width) * height);
        surface.reset(SDL_CreateSurfaceFrom(width, height, SDL_PIXELFORMAT_ARGB8888, pixels.data(), width * 4));
        check(surface != nullptr);
        studio.resize(width, height);
    }

    void present(Studio& studio) {
        auto damage = studio.take_damage();
        if (damage.empty()) return;
        auto* screen = SDL_GetWindowSurface(window);
        check(screen != nullptr);
        for (const auto& rect : damage) {
            studio.paint(surface.get(), rect);
            check(SDL_BlitSurface(surface.get(), &rect, screen, &rect));
        }
        check(SDL_UpdateWindowSurfaceRects(window, damage.data(), static_cast<int>(damage.size())));
        const auto caret = studio.caretArea();
        check(SDL_SetTextInputArea(window, &caret, 0));
    }
};

void run() {
    std::unique_ptr<SDL_Window, decltype(&SDL_DestroyWindow)> window(
        SDL_CreateWindow("Cooldex  ·  Phosphor", 1180, 788, SDL_WINDOW_RESIZABLE), SDL_DestroyWindow);
    check(window != nullptr);
    check(SDL_SetWindowMinimumSize(window.get(), 640, 480));
    cooldex::Transport server;
    cooldex::Desk desk(server.profile(), server.work(), cooldex::Transport::login_blocker, [&] { server.stop(); });
    Studio studio(desk);
    Frame frame(window.get());
    frame.resize(studio);
    check(SDL_StartTextInput(window.get()));
    server.start([&](std::string line) {
        try {
            desk.receive(cooldex::Json::parse(line));
        } catch (const std::exception&) {
            desk.disconnect("Invalid service response. Reopen Cooldex.");
        }
    }, [&] { desk.disconnect("Connection lost. Check the installed codex and reopen Cooldex."); });

    SDL_Event event{};
    bool have_event = false;
    while (!studio.done()) {
        // Read the server again after waiting for input. An idle-looking
        // composer must not start a turn across an undrained wake notification.
        const bool drained = server.pump();
        desk.finish_batch(drained, studio.quitting() || (have_event &&
            (event.type == SDL_EVENT_QUIT || event.type == SDL_EVENT_WINDOW_CLOSE_REQUESTED)));
        studio.sync();
        if (have_event) {
            int left = 64;
            do {
                if (event.type == SDL_EVENT_WINDOW_RESIZED) frame.resize(studio);
                else studio.event(event);
            } while (!studio.done() && --left && SDL_PollEvent(&event));
        }
        if (studio.done()) break;
        for (const auto& msg : desk.take_output()) server.send(msg.dump());
        studio.tick(SDL_GetTicks());
        frame.present(studio);
        have_event = SDL_WaitEventTimeout(&event, server.pending_write() ? 1 : studio.wait(SDL_GetTicks()));
    }
    check(SDL_StopTextInput(window.get()));
}
} // namespace

int main() {
    int result = 0;
    try {
        SDL_SetHint(SDL_HINT_FRAMEBUFFER_ACCELERATION, "0");
        check(SDL_Init(SDL_INIT_VIDEO));
        check(TTF_Init());
        run();
    } catch (const std::exception& error) {
        std::fprintf(stderr, "Cooldex: %s\n", error.what());
        result = 1;
    }
    TTF_Quit();
    SDL_Quit();
    return result;
}
