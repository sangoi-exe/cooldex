#pragma once

#include <SDL3_ttf/SDL_ttf.h>

#include <algorithm>
#include <cstdint>
#include <deque>
#include <memory>
#include <string>
#include <string_view>
#include <vector>

namespace phosphor {

using Color = std::uint32_t;
using Font = std::unique_ptr<TTF_Font, decltype(&TTF_CloseFont)>;
using Text = std::unique_ptr<TTF_Text, decltype(&TTF_DestroyText)>;

void check(bool ok);

struct Typeset {
    std::unique_ptr<TTF_TextEngine, decltype(&TTF_DestroySurfaceTextEngine)> engine;
    std::vector<Font> labelEmoji;
    Font symbols, emoji, body, label, small, title;
    int cell, step;

    Typeset();
    void zoom(int percent);
    Text make(TTF_Font* font, std::string_view value) const;
};

void drawText(SDL_Surface* target, TTF_Text* text, int x, int y, Color color);

struct Selection {
    int anchor = 0, cursor = 0;
    int start() const { return std::min(anchor, cursor); }
    int end() const { return std::max(anchor, cursor); }
    bool empty() const { return anchor == cursor; }
    void move(int to, bool extend = false) {
        cursor = to;
        if (!extend) anchor = to;
    }
};

struct Stop {
    int byte, x;
};

struct Line {
    std::vector<Stop> stops;
    Text ink{nullptr, TTF_DestroyText};

    int start() const { return stops.front().byte; }
    int end() const { return stops.back().byte; }
    int at(int x) const;
    int xAt(int byte) const;
};

// All text offsets are UTF-8 byte positions. Soft wraps share a position;
// hard breaks keep their newline in the original selection and clipboard.
class Flow {
public:
    std::string bytes;
    std::vector<Line> rows;

    int size() const { return static_cast<int>(bytes.size()); }
    int count() const { return static_cast<int>(rows.size()); }
    int rowAt(int byte) const;
    int adjacent(int byte, int direction) const;
    void wrap(const Typeset& type, int width);
    int append(const Typeset& type, int width, std::string_view delta);
    void paintRow(SDL_Surface* target, const Typeset& type, int x, int y, int row,
                  Color color, Selection selection, int caret = -1) const;
    int paint(SDL_Surface* target, const Typeset& type, int x, int y,
              Color color, Selection selection = {}, int caret = -1) const;

private:
    void layout(const Typeset& type, int width, int from);
};

struct Editor {
    Flow draft;
    Selection editing;
    int draftRow = 0;

    void replace(const Typeset& type, int width, std::string_view value);
    bool undo(const Typeset& type, int width, bool redo);
    void reset(const Typeset& type, int width, std::string value = {});

private:
    struct Edit {
        Selection before, after;
        std::string removed, inserted;
    };
    std::deque<Edit> history;
    size_t applied = 0;
};

} // namespace phosphor
