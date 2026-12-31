#pragma once

#include <functional>
#include <memory>
#include <string>

namespace cooldex {

class Transport {
public:
    Transport();
    ~Transport();
    Transport(const Transport&) = delete;
    Transport& operator=(const Transport&) = delete;

    const std::string& profile() const;
    const std::string& work() const;
    void start(std::function<void(std::string)> on_line, std::function<void()> on_loss);
    void stop();
    // True once at least one byte of this line has entered the pipe.
    bool try_send(std::string line);
    bool ready_to_submit() const;
    // True only after draining the currently available input batch.
    bool pump();
    bool pending_write() const;
    static std::string login_blocker();

private:
    struct State;
    std::unique_ptr<State> state;
};

} // namespace cooldex
