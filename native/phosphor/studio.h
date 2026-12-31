#pragma once

#include "actions.h"
#include "coaster.h"
#include "desk.h"
#include "text.h"

#include <SDL3/SDL.h>

#include <array>
#include <compare>
#include <deque>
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

    HistoryPoint end() const;
    void select(HistoryPoint anchor, HistoryPoint cursor);
    std::string selected() const;
};

enum class Action {
    None = ACT_NONE,
    New = ACT_NEW,
    Project = ACT_PROJECT,
    Sessions = ACT_SESSIONS,
    Submit = ACT_SUBMIT,
    Steer = ACT_STEER,
    Queue = ACT_QUEUE,
    Stop = ACT_STOP,
    Release = ACT_RELEASE,
    Minus = ACT_MINUS,
    Plus = ACT_PLUS,
    Scale = ACT_SCALE,
    Copy = ACT_COPY,
    Latest = ACT_LATEST,
    Help = ACT_HELP,
    Find = ACT_FIND,
    Saved = ACT_SAVED,
    Login = ACT_LOGIN,
    Link = ACT_LINK,
    Cancel = ACT_CANCEL,
    Pending = ACT_PENDING,
    Option = ACT_OPTION,
    Back = ACT_BACK,
    Fold = ACT_FOLD,
    More = ACT_MORE,
    Settings = ACT_SETTINGS
};

struct Control {
    Action action = Action::None;
    int index = 0;
    Word key = 0;
    bool operator==(const Control&) const = default;
};

struct Button {
    Control control;
    Rect box;
};

struct Layout {
    int width, height, inset;
    Rect feed, dock, composer, input;
    int trackScale() const asm("phosphor_track_scale");
    int historyWidth() const asm("phosphor_history_width");
    int textWidth() const asm("phosphor_text_width");
    int messageX() const asm("phosphor_message_x");
    int toolEdge() const asm("phosphor_tool_edge");
    int activityEdge(bool stopping, bool review, bool latest) const asm("phosphor_activity_edge");
};

enum class Pane {
    None = PANE_NONE,
    Help = PANE_HELP,
    Find = PANE_FIND,
    Picker = PANE_PICKER,
    Drafts = PANE_DRAFTS,
    Draft = PANE_DRAFT,
    Project = PANE_PROJECT,
    Inbox = PANE_INBOX,
    Reply = PANE_REPLY,
    Exit = PANE_EXIT
};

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
    std::optional<Panel> suspendedPicker;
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
        cooldex::Targets targets;
        bool offline;
        cooldex::Activity activity;
        cooldex::Auth auth;
        std::string notice;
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
    int inputContext() const;
    void editChanged(bool textChanged = false);
    void insert(std::string_view value);
    bool copy(std::string_view text);
    void key(SDL_Keycode key, SDL_Keymod mod);
    int draftByteAt(int x, int y) const;
    HistoryPoint historyAt(int x, int y) const;
    void clearFocus();
    void checkFocus();
    void cancelPointer();
    void pointer(int x, int y, SDL_EventType event, bool extend, int clicks = 0);
    std::vector<Button> windowControls() const;
    std::vector<Button> controls() const;
    void activate(Control control);
    bool act(const std::string& action, const std::string& value = {}, Word token = 0, Word slot = 0);
    Editor& editor();
    int editWidth() const;
    void cycle(bool reverse);
    void enterWorkspace();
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
