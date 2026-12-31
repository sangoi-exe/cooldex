#include "coaster.h"

#include <algorithm>
#include <cmath>

namespace phosphor {
namespace {
constexpr int summit = 36, tunnel = 70;
constexpr std::uint32_t bright = 0xff91ffb0, amber = 0xffffd386, red = 0xffff715f;

int track(int x) {
    if (x <= 13) return 17;
    if (x >= 118) return x - 108;
    auto hill = [x](double crest, double span) { return std::exp(-std::pow((x - crest) / span, 2)); };
    return static_cast<int>(6 + 37 * hill(34, 21) + 20 * hill(96, 19));
}

std::uint32_t signal(Ride ride) {
    if (ride == Ride::Brake || ride == Ride::Decision) return red;
    if (ride == Ride::Compact) return 0xff38644d;
    return bright;
}
} // namespace

bool Coaster::moving() const {
    switch (ride) {
    case Ride::Lift: return nose != summit;
    case Ride::Streaming:
    case Ride::Tool: return true;
    case Ride::Compact: return nose < tunnel;
    case Ride::Returning: return nose != station;
    default: return false;
    }
}

bool Coaster::update(Ride state, std::uint64_t now_ms) {
    const int previous = nose;
    const bool braking = ride == Ride::Brake;
    const auto lamp = signal(ride);
    if (state != ride) {
        const bool departing = ride == Ride::Idle || ride == Ride::Brake || ride == Ride::Returning;
        ride = state;
        tick = now_ms;
        switch (ride) {
        case Ride::Idle: nose = station; break;
        case Ride::Lift:
            if (departing) nose = station;
            break;
        case Ride::Streaming: nose = std::max(nose, summit); break;
        case Ride::Decision: nose = summit; break;
        case Ride::Compact: nose = 51; break;
        case Ride::Tool:
        case Ride::Returning:
        case Ride::Brake: break;
        }
    } else if (moving() && now_ms > tick) {
        const int period = ride == Ride::Lift && nose < summit ? 110 : 40;
        const auto steps = (now_ms - tick) / period;
        tick += steps * period;
        int distance = width;
        if (ride == Ride::Lift) distance = (summit + width - nose) % width;
        if (ride == Ride::Compact) distance = tunnel - nose;
        if (ride == Ride::Returning) distance = (station + width - nose) % width;
        const auto advance = distance == width ? steps % width : std::min<std::uint64_t>(steps, distance);
        nose = (nose + advance) % width;
    }
    auto visible = [](int x) { return x >= tunnel && x <= 74 ? tunnel : x; };
    return visible(previous) != visible(nose) || lamp != signal(ride) || braking != (ride == Ride::Brake);
}

void Coaster::draw(const Canvas& canvas, int left, int top, int scale) const {
    const int floor = top + (height - 1) * scale;
    auto fill = [&](int x, int y, int w, int h, std::uint32_t color) {
        phosphor_fill(&canvas, left + x * scale, floor - y * scale, w * scale, h * scale, color);
    };
    auto dot = [&](int x, int y, std::uint32_t color) { fill(x, y, 1, 1, color); };
    for (int y = -12; y <= 12; ++y) {
        if (y < 0 && y % 3 == 0) continue;
        int span = static_cast<int>(std::sqrt(150 - y * y));
        fill(86 - span, 43 + y, 2 * span + 1, 1, y > 0 ? 0xff346648 : 0xff264e39);
    }
    for (int i = 1; i <= 23; ++i) {
        int x = (i * 53) % 123, y = 18 + (i * 37) % 44;
        if (i % 6 == 0) {
            fill(x - 1, y, 3, 1, 0xff719780);
            fill(x, y + 1, 1, 3, 0xff719780);
        }
        dot(x, y, 0xff346349);
    }
    for (int x = 0; x < width; ++x) {
        int height = 8 + ((x / 5) * 23 % 11);
        fill(x, height, 1, height, 0xff143124);
        if (x % 5 == 2) dot(x, height - 3, 0xff346447);
    }
    int previous = track(0);
    for (int x = 0; x < width; ++x) {
        int y = track(x);
        if (x % 7 == 0) fill(x, y - 2, 1, y - 2, 0xff326447);
        for (int h = 2; h < y - 1; ++h)
            if ((x + h) % 14 == 0 || (x - h) % 14 == 0) dot(x, h, 0xff214933);
        for (int a = std::min(previous, y); a <= std::max(previous, y); ++a) {
            dot(x, a, 0xff79c995);
            dot(x, a - 3, 0xff458560);
        }
        if (x % 3 == 0) fill(x, y, 1, 3, 0xff589d73);
        previous = y;
    }

    fill(0, 15, 15, 3, 0xff326447);
    fill(0, 15, 15, 1, 0xff79c995);
    for (int x : {1, 7, 13}) {
        fill(x, 12, 2, 12, 0xff458560);
        dot(x, 14, amber);
    }
    fill(40, 54, 1, 13, 0xff589d73);
    fill(38, 56, 5, 6, 0xff143124);
    fill(39, 55, 3, 3, signal(ride));
    if (ride == Ride::Decision || ride == Ride::Brake) {
        constexpr std::uint8_t attention[] = {24, 24, 24, 24, 24, 0, 24, 0};
        phosphor_glyph(&canvas, left + 38 * scale, floor - 65 * scale, scale, attention, ride == Ride::Decision ? amber : red);
    }

    for (int offset : {0, 5, 10}) {
        for (int i = 0; i < 4; ++i) {
            int x = (nose - offset - i + width) % width;
            int y = track(x);
            fill(x, y + 4, 1, 3, ride == Ride::Brake ? red : bright);
            if (i == 0 || i == 3) dot(x, y + 1, 0xff458560);
            if (i == 2) {
                dot(x, y + 5, bright);
                fill(x, y + 7, std::min(2, width - x), 2, amber);
            }
        }
    }

    // The foreground cut covers the train on every lap, not just during compaction.
    for (int x = 57; x <= 74; ++x) {
        int roof = 28 - std::max(0, std::abs(x - 65) - 4);
        fill(x, roof, 1, roof, 0xff10291f);
        dot(x, roof, 0xff458560);
        if (x % 3 == 0) fill(x, roof - 2, 1, 2, 0xff214933);
    }
    for (int x : {57, 74}) {
        fill(x, 19, 1, 19, 0xff326447);
        dot(x, 20, ride == Ride::Compact ? amber : 0xff79c995);
    }
}

} // namespace phosphor
