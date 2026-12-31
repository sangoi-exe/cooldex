#include "coaster.h"

#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <source_location>
#include <utility>
#include <vector>

using namespace phosphor;

namespace {
void check(bool condition, std::source_location source = std::source_location::current()) {
    if (!condition) {
        std::fprintf(stderr, "Coaster check failed at line %u\n", source.line());
        std::exit(1);
    }
}

auto frame(const Coaster& coaster) {
    constexpr int width = 182, height = 90, left = 32, top = 6;
    std::vector<std::uint32_t> pixels(width * height);
    coaster.draw({pixels.data(), width * 4, 0, 0, width, height}, left, top, 1);
    for (int y = 0; y < height; ++y)
        for (int x = 0; x < width; ++x)
            if (x < left || x >= left + 126 || y < top || y >= top + 69) check(!pixels[y * width + x]);
    return pixels;
}
} // namespace

int main() {
    Coaster coaster;
    auto parked = frame(coaster);
    auto last = parked;
    std::uint64_t now = 0;
    auto step = [&](Ride ride, int elapsed) {
        now += elapsed;
        bool changed = coaster.update(ride, now);
        auto pixels = frame(coaster);
        if (changed != (last != pixels)) {
            std::fprintf(stderr, "Damage mismatch at %llu ms\n", static_cast<unsigned long long>(now));
            std::exit(1);
        }
        last = std::move(pixels);
        return changed;
    };
    check(!coaster.moving() && !step(Ride::Idle, 5000));
    step(Ride::Lift, 0);
    check(coaster.moving() && step(Ride::Lift, 300));
    check(step(Ride::Lift, 5000) && !coaster.moving());
    check(!step(Ride::Lift, 5000));
    check(step(Ride::Decision, 0) && !coaster.moving());
    check(!step(Ride::Decision, 1000));
    check(step(Ride::Brake, 0) && !coaster.moving());
    check(!step(Ride::Brake, 1000));
    check(step(Ride::Streaming, 0) && step(Ride::Streaming, 120));
    step(Ride::Tool, 0);
    auto start = last;
    int hidden = 0;
    for (int i = 0; i < 126; ++i) {
        if (!step(Ride::Tool, 40)) ++hidden;
    }
    check(hidden == 4 && last == start && coaster.moving());
    check(!step(Ride::Lift, 0) && last != parked);
    check(step(Ride::Lift, 120) && last != parked);
    step(Ride::Returning, 0);
    check(step(Ride::Returning, 400) && coaster.moving());
    check(step(Ride::Returning, 5000) && last == parked);
    check(step(Ride::Brake, 0) && !coaster.moving());
    check(!step(Ride::Brake, 1000));
    check(step(Ride::Compact, 0) && coaster.moving());
    check(step(Ride::Compact, 2000) && !coaster.moving());
    check(!step(Ride::Compact, 1000));
    check(std::count(last.begin(), last.end(), 0xffffd386u) < std::count(parked.begin(), parked.end(), 0xffffd386u));
    step(Ride::Returning, 0);
    check(step(Ride::Returning, 400) && coaster.moving());
    check(step(Ride::Returning, 5000) && !coaster.moving());
    check(last == parked && !step(Ride::Returning, 5000));
}
