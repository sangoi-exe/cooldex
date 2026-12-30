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
    void send(std::string line);
    std::string login_blocker() const;
    void open_browser(const std::string& url, std::function<void()> on_failure);

private:
    struct State;
    std::unique_ptr<State> state;
};

} // namespace cooldex
