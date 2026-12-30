#pragma once

#define CANVAS_PIXELS 0
#define CANVAS_PITCH 8
#define CANVAS_LEFT 12
#define CANVAS_TOP 16
#define CANVAS_RIGHT 20
#define CANVAS_BOTTOM 24
#define BEVEL_FACE 0
#define BEVEL_LIGHT 4
#define BEVEL_SHADOW 8

#ifndef __ASSEMBLER__
#include <cstddef>
#include <cstdint>
#include <type_traits>

namespace phosphor {

// Opaque 0xAARRGGBB pixels, byte pitch, half-open clip within the surface.
struct Canvas {
    std::uint32_t* pixels;
    int pitch, left, top, right, bottom;
};

struct Bevel {
    std::uint32_t face, light, shadow;
};

static_assert(std::is_standard_layout_v<Canvas> && std::is_standard_layout_v<Bevel>);
static_assert(offsetof(Canvas, pixels) == CANVAS_PIXELS);
static_assert(offsetof(Canvas, pitch) == CANVAS_PITCH);
static_assert(offsetof(Canvas, left) == CANVAS_LEFT);
static_assert(offsetof(Canvas, top) == CANVAS_TOP);
static_assert(offsetof(Canvas, right) == CANVAS_RIGHT);
static_assert(offsetof(Canvas, bottom) == CANVAS_BOTTOM);
static_assert(offsetof(Bevel, face) == BEVEL_FACE);
static_assert(offsetof(Bevel, light) == BEVEL_LIGHT);
static_assert(offsetof(Bevel, shadow) == BEVEL_SHADOW);

extern "C" {
void phosphor_fill(const Canvas*, int x, int y, int w, int h, std::uint32_t color) noexcept;
void phosphor_panel(const Canvas*, int x, int y, int w, int h, const Bevel* palette) noexcept;
// Eight bytes, most significant bit on the left. Scale is 1..8.
void phosphor_glyph(const Canvas*, int x, int y, int scale, const std::uint8_t* rows, std::uint32_t color) noexcept;
}

} // namespace phosphor
#endif
