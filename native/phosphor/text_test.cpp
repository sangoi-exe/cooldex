#include "text.h"

#include <cstdio>
#include <stdexcept>

namespace {
using namespace phosphor;

void expect(bool ok, const char* reason) {
    if (!ok) throw std::runtime_error(reason);
}

void editingCases(const Typeset& type, int width) {
    Editor editor;
    editor.reset(type, width, "a👽b");
    editor.editing = {5, 1};
    editor.replace(type, width, "é\n\t猫");
    expect(editor.draft.bytes == "aé\n\t猫b" && editor.editing.empty() && editor.editing.cursor == 8, "literal paste");
    expect(editor.undo(type, width, false) && editor.draft.bytes == "a👽b" &&
           editor.editing.anchor == 5 && editor.editing.cursor == 1, "undo paste and reversed selection");
    expect(!editor.undo(type, width, false), "paste split across undo steps");
    expect(editor.undo(type, width, true) && editor.draft.bytes == "aé\n\t猫b" &&
           editor.editing.empty() && editor.editing.cursor == 8, "redo paste");
    editor.editing = {5, 8};
    editor.replace(type, width, "");
    expect(editor.draft.bytes == "aé\n\tb" && editor.editing.cursor == 5, "delete multibyte selection");
    expect(editor.undo(type, width, false), "undo deletion");
    editor.replace(type, width, "!");
    expect(!editor.undo(type, width, true) && editor.draft.bytes == "aé\n\t!b", "redo after branching");

    Editor other;
    other.reset(type, width, "\u0301!");
    other.editing.move(0);
    other.replace(type, width, "e");
    expect(other.editing.cursor == 3 && other.draft.adjacent(3, -1) == 0, "caret inside joined grapheme");
    editor.draftRow = 3;
    editor.reset(type, width, "fresh");
    expect(editor.draftRow == 0 && editor.editing.cursor == 5 && !editor.undo(type, width, false), "reset leaked history");
    expect(other.undo(type, width, false) && other.draft.bytes == "\u0301!", "other draft or joined splice lost");
    for (int i = 0; i < 81; ++i) editor.replace(type, width, "x");
    for (int i = 0; i < 80; ++i) expect(editor.undo(type, width, false), "short undo history");
    expect(!editor.undo(type, width, false) && editor.draft.bytes == "freshx", "undo history exceeded limit");
}

void crlfCases(const Typeset& type) {
    const int width = 4 * type.cell;
    const std::string source = "a bc\r\n\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n";
    Flow whole, split;
    whole.bytes = source;
    whole.wrap(type, width);
    split.append(type, width, "a bc\r");
    expect(split.count() == 2 && split.rows.back().end() == 5, "lone CR should occupy a cell");
    expect(split.append(type, width, "\n\r") == 0, "CRLF did not undo the word wrap");
    for (auto part : {"\n3\r", "\n4\r", "\n5\r", "\n6\r", "\n7\r", "\n8\r", "\n"})
        split.append(type, width, part);
    for (auto* flow : {&whole, &split}) {
        expect(flow->count() == 9 && flow->rows[0].end() == 4 && flow->rows[1].start() == 6 &&
               flow->rows[1].end() == 6 && flow->rows.back().start() == flow->size(), "CRLF row boundaries");
        for (int i = 1; i < flow->count(); ++i) {
            const int before = flow->rows[i - 1].end();
            const int after = flow->rows[i].start();
            expect(flow->bytes.substr(before, after - before) == "\r\n" &&
                   flow->adjacent(before, 1) == after && flow->adjacent(after, -1) == before, "split CRLF stop");
        }
        Selection selected{flow->rows[2].end(), flow->rows[0].at(type.cell)};
        flow->wrap(type, 2 * type.cell);
        expect(flow->count() == 10 && flow->rows[1].start() == 2 && flow->rows[1].end() == 4 &&
               flow->bytes == source && flow->bytes.substr(selected.start(), selected.end() - selected.start()) == " bc\r\n\r\n3",
               "rewrap changed CRLF selection");
    }
}

void exercise() {
    Typeset type;
    const int width = 54 * type.cell;
    editingCases(type, width);
    crlfCases(type);
    Flow text;
    text.bytes = "Ação, café! 👽";
    text.wrap(type, width);
    expect(text.count() == 1, "unexpected wrap");
    expect(text.adjacent(text.size(), -1) == text.size() - 4, "emoji split");
    const int afterAccent = static_cast<int>(text.bytes.find('!'));
    expect(text.adjacent(afterAccent, -1) == afterAccent - 3, "combining accent split");
    expect(text.rows[0].xAt(1) == type.cell, "caret advance");
    Flow spaces;
    spaces.bytes = "  ";
    spaces.wrap(type, width);
    expect(spaces.rows[0].at(type.cell) == 1 && spaces.rows[0].xAt(2) == 2 * type.cell, "spaces collapsed to their ink bounds");
    expect(text.rows[0].xAt(text.size()) > text.rows[0].xAt(text.size() - 4), "invisible emoji");
    expect(TTF_FontHasGlyph(type.emoji.get(), 0x1f47d) && TTF_FontHasGlyph(type.emoji.get(), 0x1f3a2), "missing demo glyph");
    const auto* initial = text.rows[0].ink.get();
    expect(text.append(type, width, "\nlinha 2\n") == 1 && text.rows[0].ink.get() == initial, "finished paragraph rebuilt");
    expect(text.count() == 3 && text.adjacent(text.size(), -1) == text.size() - 1, "trailing newline");

    std::string big;
    for (int i = 0; i < 2000; ++i) big += "Um trecho longo, sem quebras explícitas. ";
    text.append(type, width, big);
    int before = text.count();
    const auto* closed = text.rows[before - 2].ink.get();
    const int tailBytes = text.size() - text.rows.back().start();
    const int first = text.append(type, width, "Fim!");
    expect(before > 1000 && first == before - 1 && text.rows[first - 1].ink.get() == closed, "previous visual lines invalidated");
    expect(text.rows.front().ink.get() == initial && tailBytes < 100, "unbounded tail");
    for (int row = 1; row < text.count(); ++row) {
        const int at = text.rows[row].start();
        expect(text.adjacent(text.adjacent(at, -1), 1) == at, "non-reversible wrap navigation");
    }

    const int height = 5 * type.step;
    std::vector<std::uint32_t> buffer(width * height);
    std::unique_ptr<SDL_Surface, decltype(&SDL_DestroySurface)> surface(
        SDL_CreateSurfaceFrom(width, height, SDL_PIXELFORMAT_ARGB8888, buffer.data(), width * 4), SDL_DestroySurface);
    check(surface != nullptr);
    expect(surface->pixels == buffer.data(), "SDL did not use the supplied pixels");
    Flow tabs;
    tabs.append(type, 5 * type.cell, "a\t");
    tabs.append(type, 5 * type.cell, "b");
    const auto& row = tabs.rows.front();
    expect(tabs.bytes == "a\tb" && tabs.count() == 2 && row.end() == 2 && row.xAt(2) == 5 * type.cell, "tab wrap");
    expect(row.at(2 * type.cell) == 1 && row.at(4 * type.cell) == 2 && tabs.adjacent(2, -1) == 1, "tab hit test");
    expect(row.at(3 * type.cell) == 2, "tab midpoint should choose the following stop");
    Flow narrow;
    narrow.bytes = "👽 ";
    narrow.wrap(type, 1);
    expect(narrow.count() == 2 && narrow.rows[0].end() == 4 && narrow.adjacent(4, -1) == 0, "overwide first grapheme");
    narrow.paint(surface.get(), type, 0, 0, 0xffaaffaa, {}, 4);
    expect(buffer[width * (type.step + type.step / 2)] == 0xff9affae &&
           buffer[width * (type.step / 2) + narrow.rows[0].xAt(4)] != 0xff9affae, "caret must appear only on the continuation");
    std::fill(buffer.begin(), buffer.end(), 0);
    tabs.paint(surface.get(), type, 0, 0, 0xffaaffaa, {1, 2});
    for (int y = 0; y < type.step; ++y)
        for (int x = type.cell; x < 5 * type.cell; ++x)
            expect(buffer[y * width + x] == 0xff226448, "tab selection should cover four blank cells");
    std::fill(buffer.begin(), buffer.end(), 0);
    const int tail = height - text.count() * type.step;
    int drawn = text.paint(surface.get(), type, 0, tail, 0xffaaffaa);
    expect(drawn == 5 && std::any_of(buffer.begin(), buffer.end(), [](auto pixel) { return pixel != 0; }), "viewport paint");
    const auto prior = buffer;
    const SDL_Rect last{0, height - type.step, width, type.step};
    check(SDL_SetSurfaceClipRect(surface.get(), &last));
    int dirty = text.paint(surface.get(), type, 0, tail, 0xff55cc99, {}, text.size());
    expect(dirty == 1 && std::equal(prior.begin(), prior.begin() + width * last.y, buffer.begin()), "dirty row escaped");
    expect(text.paint(surface.get(), type, 0, height + 1, 0xffffffff) == 0, "offscreen rows painted");
    std::printf("%d bytes, %d rows; 4-byte append: %d prior rows retained, %d tail bytes revisited, %d rows laid out; painted %d in viewport, %d in dirty strip\n",
                text.size(), text.count(), first, tailBytes, text.count() - first, drawn, dirty);

    Flow split;
    split.wrap(type, width);
    for (auto part : {"Uma frase com café, ", "música, ação, ", "🎢 e uma ", "segunda linha de texto.\n", "Fim."})
        split.append(type, width, part);
    const auto source = split.bytes;
    const int originalRows = split.count();
    type.zoom(200);
    split.wrap(type, width);
    expect(split.bytes == source && split.count() > originalRows, "zoom should reflow, not edit");
}
} // namespace

int main() {
    if (!TTF_Init()) {
        std::fprintf(stderr, "%s\n", SDL_GetError());
        return 1;
    }
    try {
        exercise();
    } catch (const std::exception& error) {
        std::fprintf(stderr, "%s\n", error.what());
        TTF_Quit();
        return 1;
    }
    TTF_Quit();
}
