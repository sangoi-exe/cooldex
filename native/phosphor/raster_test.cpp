#include "raster.h"

#include <array>
#include <cstdio>
#include <cstdlib>
#include <string_view>

namespace {
using namespace phosphor;

constexpr Bevel palette{0xff427781, 0xffadfeda, 0xff091a31};
constexpr std::uint32_t untouched = 0x12345678;

// Eight visible columns, two padding words per row and a guard row on either side.
struct Surface {
    std::array<std::uint32_t, 100> storage;
    Canvas canvas{storage.data() + 10, 40, 0, 0, 8, 8};

    Surface() { storage.fill(untouched); }

    void expect(const char* name, std::array<std::string_view, 8> rows) const {
        for (int i = 0; i < 100; ++i) {
            const int y = i / 10 - 1;
            const int x = i % 10;
            const char mark = y >= 0 && y < 8 && x < 8 ? rows[y].at(x) : '.';
            std::uint32_t expected = untouched;
            switch (mark) {
            case 'L': expected = palette.light; break;
            case 'S': expected = palette.shadow; break;
            case 'F': expected = palette.face; break;
            case '.': break;
            default: std::abort();
            }
            if (storage[i] != expected) {
                std::fprintf(stderr, "%s at (%d,%d): expected %08x, got %08x\n", name, x, y, expected, storage[i]);
                std::exit(EXIT_FAILURE);
            }
        }
    }
};
} // namespace

int main() {
    Surface fill;
    fill.canvas.left = 2;
    fill.canvas.top = 1;
    phosphor_fill(&fill.canvas, -2, -1, 7, 4, palette.face);
    fill.expect("padded fill", {
        "........",
        "..FFF...",
        "..FFF...",
        "........",
        "........",
        "........",
        "........",
        "........",
    });

    Surface panel;
    phosphor_panel(&panel.canvas, 1, 1, 5, 4, &palette);
    phosphor_panel(&panel.canvas, 7, 2, 1, 3, &palette);
    panel.expect("bevel and narrow edge", {
        "........",
        ".LLLLS..",
        ".LFFFS.S",
        ".LFFFS.S",
        ".SSSSS.S",
        "........",
        "........",
        "........",
    });

    Surface cropped;
    cropped.canvas.left = 2;
    cropped.canvas.bottom = 5;
    phosphor_panel(&cropped.canvas, 0, 1, 6, 6, &palette);
    cropped.expect("no bevel at clip", {
        "........",
        "..LLLS..",
        "..FFFS..",
        "..FFFS..",
        "..FFFS..",
        "........",
        "........",
        "........",
    });

    constexpr std::uint8_t icon[]{0xa1, 0x40, 0x10, 0, 0, 0, 0, 0x01};
    Surface glyph;
    phosphor_glyph(&glyph.canvas, 0, 0, 1, icon, palette.light);
    glyph.expect("bit order and final row", {
        "L.L....L",
        ".L......",
        "...L....",
        "........",
        "........",
        "........",
        "........",
        ".......L",
    });
    glyph.canvas.right = 6;
    phosphor_glyph(&glyph.canvas, -1, 1, 2, icon, palette.face);
    glyph.expect("scaled overlay", {
        "L.L....L",
        "FL.FF...",
        "F..FF...",
        ".FF.....",
        ".FF.....",
        ".....F..",
        ".....F..",
        ".......L",
    });

    Surface empty;
    phosphor_panel(&empty.canvas, 2, 1, 0, 5, &palette);
    phosphor_panel(&empty.canvas, 2, 3, 4, -1, &palette);
    phosphor_fill(&empty.canvas, 1, 1, -1, 4, palette.face);
    empty.canvas.left = empty.canvas.right = 3;
    phosphor_fill(&empty.canvas, 1, 1, 4, 4, palette.light);
    empty.expect("empty geometry", {
        "........", "........", "........", "........",
        "........", "........", "........", "........",
    });
}
