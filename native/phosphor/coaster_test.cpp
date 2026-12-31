#include "coaster.h"

#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <source_location>
#include <utility>
#include <vector>

using namespace phosphor;
using cooldex::Activity;

namespace {
constexpr int width = 182, height = 90, left = 32, top = 6;

void check(bool condition, std::source_location source = std::source_location::current()) {
    if (!condition) {
        std::fprintf(stderr, "Coaster check failed at line %u\n", source.line());
        std::exit(1);
    }
}

auto frame(const Coaster& coaster) {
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
    // Both rails must bridge the steep climb above the station platform.
    auto at = [&](int y) { return parked[(top + Coaster::height - 1 - y) * width + left + 14]; };
    for (int y = 18; y <= 20; ++y) check(at(y) == 0xff79c995u);
    for (int y = 16; y <= 17; ++y) check(at(y) == 0xff458560u);
    auto last = parked;
    std::uint64_t now = 0;
    auto step = [&](Activity ride, int elapsed) {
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
    check(!coaster.moving() && !step(Activity::Idle, 5000));
    step(Activity::Waiting, 0);
    check(coaster.moving() && step(Activity::Waiting, 300));
    check(step(Activity::Waiting, 5000) && !coaster.moving());
    check(!step(Activity::Waiting, 5000));
    check(step(Activity::Decision, 0) && !coaster.moving());
    check(!step(Activity::Decision, 1000));
    check(step(Activity::Stopped, 0) && !coaster.moving());
    check(!step(Activity::Stopped, 1000));
    check(step(Activity::Streaming, 0) && step(Activity::Streaming, 120));
    step(Activity::Tool, 0);
    auto start = last;
    int hidden = 0;
    for (int i = 0; i < 126; ++i) {
        if (!step(Activity::Tool, 40)) ++hidden;
    }
    check(hidden == 4 && last == start && coaster.moving());
    check(!step(Activity::Waiting, 0) && last != parked);
    check(step(Activity::Waiting, 120) && last != parked);
    step(Activity::Complete, 0);
    check(step(Activity::Complete, 400) && coaster.moving());
    check(step(Activity::Complete, 5000) && last == parked);
    check(step(Activity::Stopped, 0) && !coaster.moving());
    check(!step(Activity::Stopped, 1000));
    check(step(Activity::Compact, 0) && coaster.moving());
    check(step(Activity::Compact, 2000) && !coaster.moving());
    check(!step(Activity::Compact, 1000));
    check(std::count(last.begin(), last.end(), 0xffffd386u) < std::count(parked.begin(), parked.end(), 0xffffd386u));
    step(Activity::Complete, 0);
    check(step(Activity::Complete, 400) && coaster.moving());
    check(step(Activity::Complete, 5000) && !coaster.moving());
    check(last == parked && !step(Activity::Complete, 5000));
}
