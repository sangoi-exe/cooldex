#pragma once

#include "coaster.h"
#include "desk.h"
#include "text.h"

#include <SDL3/SDL.h>

#include <array>
#include <compare>
#include <deque>
#include <map>
#include <optional>
#include <string>
#include <vector>

namespace phosphor {

using Rect = SDL_Rect;
using cooldex::Word;

struct Post {
    static constexpr int gap = 12;
    Flow body;
    int top = 0, textTop = 0;
    int foldAt = 0, foldRows = 0;
    bool expanded = false;
    Selection selection;

    int hidden() const { return expanded ? 0 : foldRows; }
    int visibleRows() const { return body.count() - hidden() + (hidden() ? 1 : 0); }
    int displayRow(int row) const;
    int sourceRow(int row) const;
    void measure(const cooldex::Entry& entry);
};

// A command can keep growing above an already selected intervention.
struct HistoryPoint {
    size_t post = 0;
    int byte = 0;
    auto operator<=>(const HistoryPoint&) const = default;
};

// The view parks only presentation and unpublished drafts. Desk owns the
// active slot, project, messages, permission decisions and delivery facts.
struct View : Editor {
    struct Bookmark {
        size_t post;
        int byte, offset;
    };
    std::vector<Post> posts;
    HistoryPoint readingAnchor, readingCursor;
    int scroll = 0, wrappedWidth = 0, wrappedZoom = 0;
    std::optional<Bookmark> bookmark;
    std::vector<std::string> saved;
    std::map<Word, std::string> replies;

    HistoryPoint end() const;
    void select(HistoryPoint anchor, HistoryPoint cursor);
    std::string selected() const;
};

enum class Action {
    None, New, Project, Sessions, Submit, Steer, Queue, Stop, Release, Minus, Plus, Scale, Copy,
    Latest, Help, Find, Saved, Login, Link, Cancel, Pending, Option, Back, Fold, More, Settings
};

struct Control {
    Action action = Action::None;
    int index = 0;
    Word key = 0;
    bool operator==(const Control&) const = default;
};

struct Layout {
    int width, height, inset;
    Rect feed, dock, composer, input;
    int trackScale() const { return width >= 960 ? 2 : 1; }
    int historyWidth() const { return width - 2 * inset; }
    int textWidth() const { return historyWidth() - 64; }
    int messageX() const { return inset + 28; }
    int toolEdge() const { return width - inset; }
    int activityEdge(bool stopping, bool review, bool latest) const {
        return width - inset - (stopping ? 94 : 0) - (review ? 120 : 0) - (latest ? 100 : 0);
    }
};

enum class Pane { None, Help, Find, Picker, Drafts, Draft, Project, Inbox, Reply, Exit };

struct Panel : Editor {
    Pane kind = Pane::None;
    cooldex::ProjectTools tools;
    Word key = 0;
    std::string title;
    Flow info;
    bool field = false;
    int scroll = 0, focus = -1, first = 0;
    std::vector<cooldex::Choice> actions;
    Rect box{}, content{}, input{};
    int rows = 0;

    std::string folder, problem;
    bool toolsEdited = false, settings = false;
    std::vector<cooldex::Choice> directories;
    bool library() const { return kind == Pane::Picker || kind == Pane::Project; }
    Rect optionBox(int index) const;
    bool* projectOption(int index);
};

class Studio {
public:
    explicit Studio(cooldex::Desk& desk);
    void resize(int width, int height);
    void event(const SDL_Event& event);
    void sync();
    void tick(Uint64 now);
    int paint(SDL_Surface* target, Rect damage);
    int wait(Uint64 now) const;
    std::vector<Rect> take_damage();
    Rect caretArea() const;
    bool done() const { return closing; }
    bool quitting() const { return closing || panel.kind == Pane::Exit; }

private:
    cooldex::Desk& desk;
    Typeset type;
    std::deque<View> chats{1};
    Layout layout{};
    Panel panel;
    Coaster coaster;
    Rect damage{};
    bool trainDirty = false;
    int zoom = 100;
    Uint64 toastUntil = 0;
    std::string toast, composition, loginNote, findText;
    bool workspaceOpen = false, writing = true, closing = false, loginError = false;
    enum class Drag { None, Draft, History, Scrollbar } drag = Drag::None;
    int thumbGrab = 0, pointerY = -1;
    Control hot, pressed, clickOrigin, focus;
    Word panelSerial = 0;
    struct Observation {
        size_t agents;
        Word automatic;
        bool lost;
        size_t queued;
        bool pending;
        bool operator==(const Observation&) const = default;
    };
    struct State {
        Word slot, starting, running, stopping, hold;
        bool offline;
        cooldex::Activity activity;
        std::string auth, notice;
        std::vector<Word> requests;
        std::array<Observation, QUEUE_THREADS> work{};
        bool operator==(const State&) const = default;
    };
    State seen{};
    Word libraryRevision = 0;
    bool attaching = false;

    const cooldex::Conversation& session() const { return desk.threads()[desk.current() - 1]; }
    View& chat() { return chats[desk.current() - 1]; }
    const View& chat() const { return chats[desk.current() - 1]; }
    Rect rideBox() const;
    int maxScroll() const;
    Rect thumb() const;
    int topOf(const Post& post) const;
    int bottomOf(const Post& post) const;
    bool overMessage(int index, int y) const;
    Rect copyBox(const Post& post) const;
    void positionPosts(size_t first = 0);
    void toggleOutput(size_t index);
    void arrange();
    void invalidate(Rect rect);
    void refresh();
    void flash(std::string message);
    void changeZoom(int percent);
    void scroll(int to);
    void editChanged();
    void insert(std::string_view value);
    bool copy(std::string_view text);
    void key(SDL_Keycode key, SDL_Keymod mod);
    int draftByteAt(int x, int y) const;
    HistoryPoint historyAt(int x, int y) const;
    void cancelPointer();
    void pointer(int x, int y, SDL_EventType event, bool extend, int clicks = 0);
    std::vector<std::pair<Control, Rect>> windowControls() const;
    std::vector<std::pair<Control, Rect>> controls() const;
    void activate(Control control);
    bool act(const std::string& action, const std::string& value = {}, Word token = 0, Word slot = 0);
    Editor& editor();
    int editWidth() const;
    void cycle(bool reverse);
    void show(Pane pane, Word key = 0);
    void back();
    void dismiss();
    void layoutPanel();
    void choose(int index);
    void filter();
    void browse(const std::string& path);
    void newProject();
    void settings();
    void libraryChanged();
    void libraryChoice(int index);
    void reveal(int index);
    void find();
    const cooldex::Prompt* prompt(Word key) const;
    void paintPanel(SDL_Surface* surface, Rect dirty);
};

} // namespace phosphor
