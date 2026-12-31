#include "text.h"
#include "raster.h"

#include <unicode/ubrk.h>
#include <unicode/utext.h>

#include <stdexcept>

namespace phosphor {

void check(bool ok) {
    if (!ok) throw std::runtime_error(SDL_GetError());
}

namespace {
constexpr int tabCells = 4;

Font openFont(const char* path, int pixels) {
    Font font(TTF_OpenFont(path, static_cast<float>(pixels)), TTF_CloseFont);
    check(font != nullptr);
    return font;
}

// ICU gives byte offsets in the native representation of the UText. Keep
// combining accents and emoji sequences intact even across a soft wrap.
std::vector<int> boundaries(const std::string& bytes, int from) {
    UErrorCode status = U_ZERO_ERROR;
    std::unique_ptr<UText, decltype(&utext_close)> text(
        utext_openUTF8(nullptr, bytes.data() + from, bytes.size() - from, &status), utext_close);
    std::unique_ptr<UBreakIterator, decltype(&ubrk_close)> breaks(
        ubrk_open(UBRK_CHARACTER, "en_US", nullptr, 0, &status), ubrk_close);
    if (U_SUCCESS(status)) ubrk_setUText(breaks.get(), text.get(), &status);
    if (U_FAILURE(status)) throw std::runtime_error(u_errorName(status));
    std::vector<int> result;
    for (int at = ubrk_first(breaks.get()); at != UBRK_DONE; at = ubrk_next(breaks.get()))
        result.push_back(from + at);
    return result;
}
} // namespace

Typeset::Typeset()
    : engine(TTF_CreateSurfaceTextEngine(), TTF_DestroySurfaceTextEngine),
      symbols(openFont(PHOSPHOR_SYMBOLS, 17)),
      emoji(openFont(PHOSPHOR_EMOJI, 17)),
      body(openFont(PHOSPHOR_MONO, 17)),
      label(openFont(PHOSPHOR_BOLD, 15)),
      small(openFont(PHOSPHOR_BOLD, 13)),
      title(openFont(PHOSPHOR_BOLD, 20)) {
    check(engine != nullptr);
    check(TTF_AddFallbackFont(body.get(), symbols.get()));
    check(TTF_AddFallbackFont(body.get(), emoji.get()));
    for (auto* font : {label.get(), small.get(), title.get()}) {
        auto& fallback = labelEmoji.emplace_back(openFont(PHOSPHOR_EMOJI, TTF_GetFontSize(font)));
        check(TTF_AddFallbackFont(font, fallback.get()));
    }
    zoom(100);
}

void Typeset::zoom(int percent) {
    const float pixels = static_cast<float>((17 * percent + 50) / 100);
    for (auto* font : {symbols.get(), emoji.get(), body.get()}) check(TTF_SetFontSize(font, pixels));
    check(TTF_GetStringSize(body.get(), "M", 1, &cell, nullptr));
    step = TTF_GetFontHeight(body.get()) + static_cast<int>(pixels / 3);
}

Text Typeset::make(TTF_Font* font, std::string_view value) const {
    Text text(TTF_CreateText(engine.get(), font, value.data(), value.size()), TTF_DestroyText);
    check(text != nullptr);
    return text;
}

void drawText(SDL_Surface* target, TTF_Text* text, int x, int y, Color color) {
    check(TTF_SetTextColor(text, (color >> 16) & 255, (color >> 8) & 255, color & 255, 255));
    check(TTF_DrawSurfaceText(text, x, y, target));
}

int Line::at(int x) const {
    for (size_t i = 1; i < stops.size(); ++i) {
        if (2 * x < stops[i - 1].x + stops[i].x) return stops[i - 1].byte;
    }
    return end();
}

int Line::xAt(int byte) const {
    auto it = std::lower_bound(stops.begin(), stops.end(), byte, [](Stop stop, int value) { return stop.byte < value; });
    return it == stops.end() ? stops.back().x : it->x;
}

int Flow::rowAt(int byte) const {
    auto next = std::upper_bound(rows.begin(), rows.end(), byte, [](int value, const Line& line) { return value < line.start(); });
    return static_cast<int>(next - rows.begin()) - 1;
}

int Flow::adjacent(int byte, int direction) const {
    int row = rowAt(byte);
    const auto& stops = rows[row].stops;
    auto it = std::lower_bound(stops.begin(), stops.end(), byte, [](Stop stop, int value) { return stop.byte < value; });
    if (direction < 0) {
        if (it != stops.begin()) return std::prev(it)->byte;
        if (!row) return 0;
        const auto& prev = rows[row - 1].stops;
        return prev.back().byte == byte ? prev[prev.size() - 2].byte : prev.back().byte;
    }
    if (it != stops.end() && it->byte == byte) ++it;
    if (it != stops.end()) return it->byte;
    return row + 1 < count() ? rows[row + 1].start() : size();
}

void Flow::wrap(const Typeset& type, int width) {
    rows.clear();
    layout(type, width, 0);
}

int Flow::append(const Typeset& type, int width, std::string_view delta) {
    int from = size();
    const bool joinsCR = delta.starts_with('\n') && bytes.ends_with('\r');
    if (!rows.empty() && delta.starts_with('\n') && !joinsCR) {
        ++from;
    } else if (!rows.empty()) {
        from = rows.back().start();
        rows.pop_back();
        // The former lone CR may have pushed a word onto a soft continuation.
        if (joinsCR && !rows.empty() && rows.back().end() == from) {
            from = rows.back().start();
            rows.pop_back();
        }
    }
    const int first = count();
    bytes.append(delta);
    layout(type, width, from);
    return first;
}

void Flow::layout(const Typeset& type, int width, int from) {
    const auto offsets = boundaries(bytes, from);
    const int last = static_cast<int>(offsets.size()) - 1;
    int start = 0;
    for (;;) {
        auto& line = rows.emplace_back();
        line.stops.push_back({offsets[start], 0});
        int end = start;
        int space = start;
        int x = 0;
        bool hardBreak = false;
        while (end < last) {
            const int length = offsets[end + 1] - offsets[end];
            const char first = bytes[offsets[end]];
            if (first == '\n' || (first == '\r' && bytes[offsets[end] + 1] == '\n')) {
                hardBreak = true;
                break;
            }
            // SDL_ttf's substring rectangles bound ink, not caret positions.
            // Spaces have no ink, and a fallback emoji can span more than a cell.
            int advance = first == '\t' ? tabCells * type.cell : type.cell;
            if (length > 1)
                check(TTF_GetStringSize(type.body.get(), bytes.data() + offsets[end], length, &advance, nullptr));
            if (x + advance > width && end > start) {
                if (space > start) {
                    end = space;
                    line.stops.resize(end - start + 1);
                }
                break;
            }
            if (first == ' ' || first == '\t') space = end + 1;
            x += advance;
            line.stops.push_back({offsets[++end], x});
        }
        if (end > start) {
            auto source = std::string_view(bytes).substr(offsets[start], offsets[end] - offsets[start]);
            std::string expanded;
            for (auto tab = source.find('\t'); tab != source.npos; tab = source.find('\t')) {
                expanded.append(source.substr(0, tab)).append(tabCells, ' ');
                source.remove_prefix(tab + 1);
            }
            if (!expanded.empty()) source = expanded.append(source);
            line.ink = type.make(type.body.get(), source);
        }
        if (end == last) break;
        start = end + hardBreak;
    }
}

void Flow::paintRow(SDL_Surface* target, const Typeset& type, int x, int y, int row, Color color, Selection selection, int caret) const {
    const auto& line = rows[row];
    const int height = TTF_GetFontHeight(type.body.get());
    const int top = y + (type.step - height) / 2;
    const bool highlight = !selection.empty() && selection.start() < line.end() && selection.end() > line.start();
    const bool cursor = caret >= line.start() && caret <= line.end() && row == rowAt(caret);
    SDL_Rect clip{};
    if (highlight || cursor) check(SDL_GetSurfaceClipRect(target, &clip));
    Canvas canvas{static_cast<std::uint32_t*>(target->pixels), target->pitch, clip.x, clip.y, clip.x + clip.w, clip.y + clip.h};
    if (highlight) {
        int left = line.xAt(selection.start());
        int right = line.xAt(selection.end());
        phosphor_fill(&canvas, x + left, y, right - left, type.step, 0xff226448);
    }
    if (line.ink) drawText(target, line.ink.get(), x, top, color);
    if (cursor) {
        SDL_Rect block{x + line.xAt(caret), top, type.cell, height};
        phosphor_fill(&canvas, block.x, block.y, block.w, block.h, 0xff9affae);
        SDL_Rect visible;
        if (line.ink && SDL_GetRectIntersection(&clip, &block, &visible)) {
            check(SDL_SetSurfaceClipRect(target, &visible));
            drawText(target, line.ink.get(), x, top, 0xff06140f);
            check(SDL_SetSurfaceClipRect(target, &clip));
        }
    }
}

int Flow::paint(SDL_Surface* target, const Typeset& type, int x, int y, Color color, Selection selection, int caret) const {
    SDL_Rect clip;
    check(SDL_GetSurfaceClipRect(target, &clip));
    const int first = std::max(0, (clip.y - y) / type.step);
    const int bottom = clip.y + clip.h;
    int painted = 0;
    for (int i = first; i < count() && y + i * type.step < bottom; ++i) {
        paintRow(target, type, x, y + i * type.step, i, color, selection, caret);
        ++painted;
    }
    return painted;
}

void Editor::replace(const Typeset& type, int width, std::string_view value) {
    if (editing.empty() && value.empty()) return;
    const int start = editing.start();
    const int length = editing.end() - start;
    Edit edit{editing, {}, draft.bytes.substr(start, length), std::string(value)};
    if (start == draft.size()) {
        draft.append(type, width, edit.inserted);
    } else {
        draft.bytes.replace(start, length, edit.inserted);
        draft.wrap(type, width);
    }
    // A splice can join the inserted bytes to a following combining mark.
    const int end = start + static_cast<int>(edit.inserted.size());
    editing.move(end == 0 ? 0 : draft.adjacent(end - 1, 1));
    edit.after = editing;
    history.resize(applied);
    history.push_back(std::move(edit));
    if (history.size() > 80) history.pop_front();
    applied = history.size();
}

bool Editor::undo(const Typeset& type, int width, bool redo) {
    if (redo ? applied == history.size() : applied == 0) return false;
    const auto& edit = history[redo ? applied : applied - 1];
    if (redo) {
        draft.bytes.replace(edit.before.start(), edit.removed.size(), edit.inserted);
        editing = edit.after;
        ++applied;
    } else {
        draft.bytes.replace(edit.before.start(), edit.inserted.size(), edit.removed);
        editing = edit.before;
        --applied;
    }
    draft.wrap(type, width);
    return true;
}

void Editor::reset(const Typeset& type, int width, std::string value) {
    history.clear();
    applied = 0;
    draftRow = 0;
    draft.bytes = std::move(value);
    draft.wrap(type, width);
    editing.move(draft.size());
}

} // namespace phosphor
