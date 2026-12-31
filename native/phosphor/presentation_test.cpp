#include "gestures.h"
#include "studio_fixture.h"

namespace {
using namespace phosphor;
using namespace phosphor::test;

void focus_and_enter() {
    for (bool idle : {false, true}) {
        Window w;
        if (!idle) w.project_turn();
        w.type("draft");
        if (idle) {
            // Cycle back from the wide toolbar's last item to 100%.
            for (int i = 0; i < 3; ++i) w.key(SDLK_TAB, SDL_KMOD_SHIFT);
        } else {
            w.key(SDLK_TAB, SDL_KMOD_CTRL);
            w.key(SDLK_TAB); // Queue
        }
        Image visible, full;
        visible.draw(w.studio);
        if (idle) w.key(SDLK_RETURN); // Already at 100%.
        else w.click(5, 5);
        w.studio.sync();
        expect(w.desk.take_output().empty(), "unfocus must not submit");
        visible.draw(w.studio);
        full.full(w.studio);
        expect(visible == full, "stale focus rails or composer caret");
        w.key(SDLK_RETURN);
        auto calls = w.desk.take_output();
        expect(calls.size() == 1 && calls.front().at("method") == (idle ? "thread/start" : "turn/steer"),
               "Enter must target the newly visible editor");
    }

    Window w;
    w.key(SDLK_TAB, SDL_KMOD_SHIFT); // + Chat
    w.studio.resize(720, 600);
    w.key(SDLK_RETURN);
    expect(w.desk.current() == 1 && w.desk.take_output().empty(), "Enter activated a hidden toolbar control");
}

void draft_resize() {
    const std::string text(50, 'A');
    Window fresh;
    fresh.studio.resize(906, 650);
    fresh.type(text.c_str());
    const auto expected = fresh.studio.caretArea();
    for (bool parked : {false, true}) {
        Window w;
        w.studio.resize(890, 650);
        w.type(text.c_str());
        if (parked) w.key(SDLK_N, SDL_KMOD_CTRL);
        w.studio.resize(906, 650);
        if (parked) w.key(SDLK_1, SDL_KMOD_CTRL);
        const auto actual = w.studio.caretArea();
        expect(SDL_RectsEqual(&expected, &actual), "the composer kept the transcript's old wrap width");
    }
}

std::string rows(int count) {
    std::string text = "first";
    for (int i = 1; i < count; ++i) text += "\nrow";
    return text;
}

void draining_command() {
    Window w;
    w.project_turn({.subagents = true});
    w.receive("turn/completed", {{"turn", {{"id", "turn"}, {"status", "completed"}}}});
    w.studio.sync();
    w.type("new");
    w.key(SDLK_RETURN);
    w.receive("turn/started", {{"turn", {{"id", "wake"}, {"rootTurnId", "turn"}, {"status", "inProgress"}}}});
    w.reply({{"turn", {{"id", "new"}, {"rootTurnId", "new"}, {"status", "inProgress"}}}});
    // Keep the wake's own marker outside the damage region of the visible command.
    w.receive("item/completed", {{"item", {{"type", "agentMessage"}, {"text", rows(45)}, {"id", "earlier"}}}}, "wake");
    w.receive("item/started", {{"item", {{"type", "commandExecution"}, {"id", "cmd"}, {"command", "ls"},
                                      {"cwd", w.folder}, {"status", "inProgress"}}}}, "wake");
    w.receive("item/commandExecution/outputDelta", {{"itemId", "cmd"}, {"delta", "abc"}}, "wake");
    w.studio.sync();
    Image visible, full;
    visible.draw(w.studio);
    w.receive("item/commandExecution/outputDelta", {{"itemId", "cmd"}, {"delta", "d"}}, "wake");
    w.receive("turn/completed", {{"turn", {{"id", "wake"}, {"status", "completed"}}}});
    w.studio.sync();
    visible.draw(w.studio);
    full.full(w.studio);
    const auto& c = w.desk.threads()[1];
    expect(c.running && !c.draining && c.entries.back().status == "Unconfirmed" && visible == full,
           "last command append left an obsolete status on the draining wake");
}

void shrink_to_bottom() {
    Window w, following;
    // The 20-pixel partial-message header alone pushes these rows past the viewport.
    const auto text = rows(20);
    for (auto* window : {&w, &following}) {
        window->project_turn();
        window->receive("item/agentMessage/delta", {{"itemId", "shrink"}, {"delta", text}});
        window->studio.sync();
    }
    Image visible, bottom;
    bottom.full(following.studio);
    w.key(SDLK_HOME, SDL_KMOD_CTRL);
    visible.draw(w.studio);
    expect(!(visible == bottom), "control must overflow before completion");
    for (auto* window : {&w, &following}) {
        window->receive("item/completed", {{"item", {{"type", "agentMessage"}, {"id", "shrink"}, {"text", text}}}});
        window->studio.sync();
    }
    visible.draw(w.studio);
    bottom.full(following.studio);
    expect(visible == bottom, "Latest survived a shrink to the exact bottom");
    for (auto* window : {&w, &following}) {
        window->receive("item/completed", {{"item", {{"type", "agentMessage"}, {"id", "last"}, {"text", rows(10)}}}});
        window->studio.sync();
    }
    visible.draw(w.studio);
    bottom.full(following.studio);
    expect(visible == bottom, "the next message did not follow the bottom");
}

void signed_lines() {
    Window w;
    w.project_turn();
    Json file{{"kind", {{"type", "update"}}}, {"path", "example.sql"}, {"diff", "@@\n-old\n--- note\n+new\n+++ note"}};
    w.receive("item/completed", {{"item", {{"type", "fileChange"}, {"id", "patch"}, {"status", "completed"},
                                          {"changes", Json::array({file})}}}});
    w.studio.sync();
    Image frame;
    frame.full(w.studio);
    for (auto background : {0xff462323u, 0xff0d3f24u}) {
        int painted = 0;
        for (int y = 120; y < 470; ++y) {
            auto* row = static_cast<const unsigned char*>(frame.surface->pixels) + frame.surface->pitch * y;
            if (reinterpret_cast<const std::uint32_t*>(row)[800] == background) ++painted;
        }
        expect(painted == 2 * w.studio.caretArea().h, "signed hunk content lost its changed-line ink");
    }
}

void wheel_axis() {
    const int picker = G_MODAL | G_LIBRARY | G_FIELD;
    expect(ph_wheel(picker, 2, 180, 130, -1) == WHEEL_LIST &&
           !ph_wheel(picker | G_LOCKED_BROWSER, 2, 180, 130, -1), "wheel scrolled a locked picker");
    const int facts = G_CTRL | G_WORKSPACE;
    expect(!ph_wheel(facts, 0, 0, 0, 0) && ph_wheel(facts, 0, 0, 0, 1) == ACT_PLUS &&
           ph_wheel(facts, 0, 0, 0, -1) == ACT_MINUS, "only vertical wheel movement changes zoom");
}
} // namespace

int main() {
    return phosphor::test::runWindowTests({focus_and_enter, draft_resize, draining_command, shrink_to_bottom,
                                           signed_lines, wheel_axis});
}
