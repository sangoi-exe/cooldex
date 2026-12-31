#pragma once

#include "policy.h"
#include "raster.h"

#define COASTER_RIDE 0
#define COASTER_NOSE 4
#define COASTER_TICK 8
#define COASTER_WIDTH 126
#define COASTER_HEIGHT 69
#define COASTER_STATION 13
#ifndef __ASSEMBLER__
namespace phosphor {

class Coaster {
public:
    static constexpr int width = COASTER_WIDTH, height = COASTER_HEIGHT;
    bool update(cooldex::Activity state, std::uint64_t now_ms) asm("phosphor_coaster_update");
    bool moving() const asm("phosphor_coaster_moving");
    void draw(const Canvas& canvas, int left, int top, int scale) const asm("phosphor_coaster_draw");

private:
    struct State {
        cooldex::Activity ride = cooldex::Activity::Idle;
        std::int32_t nose = COASTER_STATION;
        std::uint64_t tick = 0;
    } state;
    static_assert(offsetof(State, ride) == COASTER_RIDE);
    static_assert(offsetof(State, nose) == COASTER_NOSE);
    static_assert(offsetof(State, tick) == COASTER_TICK);
};

static_assert(std::is_standard_layout_v<Coaster> && sizeof(Coaster) == 16);

} // namespace phosphor
#endif
