#include "text.h"
#include "lines.h"
#include "raster.h"

#include <unicode/ubrk.h>
#include <unicode/utext.h>

#include <stdexcept>

namespace phosphor {

void check(bool ok) {
    if (!ok) throw std::runtime_error(SDL_GetError());
}

namespace {
Font openFont(const char* path, int pixels) {
    Font font(TTF_OpenFont(path, static_cast<float>(pixels)), TTF_CloseFont);
    check(font != nullptr);
    return font;
}

// ICU gives byte offsets in the native representation of the UText. Keep
// combining accents and emoji sequences intact even across a soft wrap.
std::vector<Measure> measure(const Typeset& type, const std::string& bytes, int from) {
    UErrorCode status = U_ZERO_ERROR;
    std::unique_ptr<UText, decltype(&utext_close)> text(
        utext_openUTF8(nullptr, bytes.data() + from, bytes.size() - from, &status), utext_close);
    std::unique_ptr<UBreakIterator, decltype(&ubrk_close)> breaks(
        ubrk_open(UBRK_CHARACTER, "en_US", nullptr, 0, &status), ubrk_close);
    if (U_SUCCESS(status)) ubrk_setUText(breaks.get(), text.get(), &status);
    if (U_FAILURE(status)) throw std::runtime_error(u_errorName(status));
    std::vector<Measure> result;
    int start = from + ubrk_first(breaks.get());
    for (int at = ubrk_next(breaks.get()); at != UBRK_DONE; at = ubrk_next(breaks.get())) {
        const int end = from + at;
        const int length = end - start;
        // ICU treats CRLF as one grapheme. A lone CR still occupies a cell.
        const int first = bytes[start] == '\r' && length == 2 ? '\n' : bytes[start];
        int advance = type.cell;
        if (length > 1 && first != '\n')
            check(TTF_GetStringSize(type.body.get(), bytes.data() + start, length, &advance, nullptr));
        result.push_back({end, advance, first});
        start = end;
    }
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

void Selection::move(int to, bool extend) {
    phosphor_move(this, to, extend);
}

int Line::at(int x) const {
    return phosphor_hit(stops.data(), static_cast<int>(stops.size()), x);
}

int Line::xAt(int byte) const {
    return phosphor_x(stops.data(), static_cast<int>(stops.size()), byte);
}

int Flow::rowAt(int byte) const {
    auto next = std::upper_bound(rows.begin(), rows.end(), byte, [](int value, const Line& line) { return value < line.start(); });
    return static_cast<int>(next - rows.begin()) - 1;
}

int Flow::adjacent(int byte, int direction) const {
    int row = rowAt(byte);
    const auto& stops = rows[row].stops;
    const Stop* prior = row ? &rows[row - 1].stops.back() : nullptr;
    const int next = row + 1 < count() ? rows[row + 1].start() : size();
    return phosphor_adjacent(stops.data(), static_cast<int>(stops.size()), byte, direction, prior, next);
}

void Flow::wrap(const Typeset& type, int width) {
    rows.clear();
    layout(type, width, 0);
}

int Flow::append(const Typeset& type, int width, std::string_view delta) {
    int from = size();
    const int reopen = phosphor_reflow(count(), delta.empty() ? 0 : delta.front(), bytes.empty() ? 0 : bytes.back(),
                                      count() < 2 ? -1 : rows[count() - 2].end(), rows.empty() ? -1 : rows.back().start());
    if (reopen < 0) ++from;
    for (int i = 0; i < reopen; ++i) {
        from = rows.back().start();
        rows.pop_back();
    }
    const int first = count();
    bytes.append(delta);
    layout(type, width, from);
    return first;
}

void Flow::layout(const Typeset& type, int width, int from) {
    const auto measured = measure(type, bytes, from);
    std::vector<Stop> scratch(measured.size() + 1);
    const int count = static_cast<int>(measured.size());
    int start = 0;
    for (;;) {
        scratch.front() = {from, 0};
        const auto [used, consumed] = phosphor_line(measured.data() + start, count - start, width, scratch.data() + 1);
        auto& line = rows.emplace_back();
        line.stops.assign(scratch.begin(), scratch.begin() + used + 1);
        if (used) {
            auto source = std::string_view(bytes).substr(from, line.end() - from);
            std::string expanded;
            for (auto tab = source.find('\t'); tab != source.npos; tab = source.find('\t')) {
                expanded.append(source.substr(0, tab)).append(TAB_CELLS, ' ');
                source.remove_prefix(tab + 1);
            }
            if (!expanded.empty()) source = expanded.append(source);
            line.ink = type.make(type.body.get(), source);
        }
        if (start + used == count) break;
        start += consumed;
        from = measured[start - 1].end;
    }
}

void Flow::paintRow(SDL_Surface* target, const Typeset& type, int x, int y, int row, Color color, Selection selection, int caret) const {
    const auto& line = rows[row];
    const int height = TTF_GetFontHeight(type.body.get());
    const int top = y + (type.step - height) / 2;
    const int next = row + 1 < count() ? rows[row + 1].start() : -1;
    const auto marks = phosphor_marks(line.stops.data(), static_cast<int>(line.stops.size()), selection, caret, next);
    SDL_Rect clip{};
    if (marks.left >= 0 || marks.caret >= 0) check(SDL_GetSurfaceClipRect(target, &clip));
    Canvas canvas{static_cast<std::uint32_t*>(target->pixels), target->pitch, clip.x, clip.y, clip.x + clip.w, clip.y + clip.h};
    if (marks.left >= 0)
        phosphor_fill(&canvas, x + marks.left, y, marks.right - marks.left, type.step, 0xff226448);
    if (line.ink) drawText(target, line.ink.get(), x, top, color);
    if (marks.caret >= 0) {
        SDL_Rect block{x + marks.caret, top, type.cell, height};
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
    const auto [start, length] = phosphor_splice(editing, static_cast<int>(value.size()));
    if (start < 0) return;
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
    const int index = phosphor_history(static_cast<int>(applied), static_cast<int>(history.size()), redo);
    if (index < 0) return false;
    const auto& edit = history[index];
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
