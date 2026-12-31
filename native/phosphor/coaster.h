#pragma once

#include "raster.h"

namespace phosphor {

enum class Ride { Idle, Lift, Streaming, Tool, Decision, Compact, Returning, Brake };

class Coaster {
public:
    static constexpr int width = 126, height = 69;
    bool update(Ride state, std::uint64_t now_ms);
    bool moving() const;
    void draw(const Canvas& canvas, int left, int top, int scale) const;

private:
    static constexpr int station = 13;
    Ride ride = Ride::Idle;
    int nose = station;
    std::uint64_t tick = 0;
};

} // namespace phosphor
