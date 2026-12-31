#include "transport.h"

#include <cerrno>
#include <climits>
#include <cstdlib>
#include <filesystem>
#include <stdexcept>
#include <utility>

#include <fcntl.h>
#include <netinet/in.h>
#include <poll.h>
#include <signal.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

namespace cooldex {
namespace {

std::string private_directory(const std::string& path) {
    struct stat info {};
    if ((mkdir(path.c_str(), 0700) != 0 && errno != EEXIST) ||
        lstat(path.c_str(), &info) != 0 || !S_ISDIR(info.st_mode) ||
        info.st_uid != geteuid() || (info.st_mode & 0777) != 0700) {
        throw std::runtime_error("Cooldex needs private application directories.");
    }
    return path;
}

struct Pipe {
    int ends[2];

    Pipe() {
        if (pipe2(ends, O_CLOEXEC) != 0)
            throw std::runtime_error("Cannot create a private pipe.");
        if (ends[0] <= STDERR_FILENO) {
            close(ends[0]);
            close(ends[1]);
            throw std::runtime_error("Missing standard descriptors.");
        }
    }
    ~Pipe() {
        for (int fd : ends)
            if (fd >= 0) close(fd);
    }

    void nonblocking(int end) {
        if (fcntl(ends[end], F_SETFL, O_NONBLOCK) != 0)
            throw std::runtime_error("Cannot monitor the app-server pipe.");
    }
};

// Keep only the requested stdio streams, even when the window inherited other descriptors.
void redirect(int input, int output) {
    int sink = open("/dev/null", O_RDWR);
    if (sink < 0 || dup2(input, STDIN_FILENO) < 0 ||
        dup2(output, STDOUT_FILENO) < 0 ||
        dup2(sink, STDERR_FILENO) < 0 || close_range(3, UINT_MAX, 0) != 0)
        _exit(127);
    signal(SIGPIPE, SIG_DFL);
}

void shutdown_child(pid_t pid) {
    if (pid <= 0) return;
    for (int attempt = 0; attempt < 40; ++attempt) {
        pid_t result;
        do {
            result = waitpid(pid, nullptr, WNOHANG);
        } while (result < 0 && errno == EINTR);
        if (result != 0) return;
        if (attempt == 20) kill(pid, SIGTERM);
        usleep(10000);
    }
    kill(pid, SIGKILL);
    while (waitpid(pid, nullptr, 0) < 0 && errno == EINTR) {}
}

} // namespace

struct Transport::State {
    std::string base, profile, work, home, tmp;
    std::function<void(std::string)> on_line;
    std::function<void()> on_loss;
    pid_t server = -1;
    int reader = -1, writer = -1;
    std::string incoming, outgoing;
    size_t searched = 0, written = 0;
    struct sigaction old_pipe {};

    void disconnect() {
        for (int fd : {reader, writer}) {
            if (fd < 0) continue;
            close(fd);
        }
        reader = writer = -1;
        incoming.clear();
        searched = 0;
        outgoing.clear();
        written = 0;
    }

    void lost() {
        disconnect();
        on_loss();
    }

    void dispatch(int& frames) {
        size_t start = 0;
        while (frames > 0) {
            auto end = incoming.find('\n', searched);
            if (end == std::string::npos) {
                searched = incoming.size();
                break;
            }
            on_line(incoming.substr(start, end - start));
            if (reader < 0) return; // A fatal frame retired the session during the callback.
            --frames;
            searched = start = end + 1;
        }
        incoming.erase(0, start);
        searched -= start;
    }

    bool flush() {
        ssize_t count;
        do {
            count = write(writer, outgoing.data() + written, outgoing.size() - written);
        } while (count < 0 && errno == EINTR);
        if (count < 0 && errno == EAGAIN) return false;
        if (count <= 0) {
            // Drain any final stdout reply before reporting the broken pipe.
            close(writer);
            writer = -1;
            return false;
        }
        written += count;
        if (written == outgoing.size()) {
            outgoing.clear();
            written = 0;
        }
        return true;
    }
};

Transport::Transport() : state(std::make_unique<State>()) {
    auto home = getenv("HOME");
    if (!home || home[0] != '/') throw std::runtime_error("Cooldex requires an absolute HOME.");
    std::error_code error;
    auto share = std::filesystem::path(home) / ".local/share";
    std::filesystem::create_directories(share, error);
    if (error) throw std::runtime_error("Cannot create the application data directory.");
    share = std::filesystem::canonical(share, error);
    if (error) throw std::runtime_error("Cannot resolve the application data directory.");
    auto& s = *state;
    s.base = private_directory(share / "cooldex");
    s.profile = private_directory(s.base + "/profile");
    s.work = private_directory(s.base + "/work");
    s.home = private_directory(s.base + "/home");
    s.tmp = private_directory(s.base + "/tmp");
    struct sigaction ignore {};
    ignore.sa_handler = SIG_IGN;
    if (sigaction(SIGPIPE, &ignore, &s.old_pipe) != 0)
        throw std::runtime_error("Cannot configure pipe handling.");
}

Transport::~Transport() {
    stop();
    sigaction(SIGPIPE, &state->old_pipe, nullptr);
}

void Transport::stop() {
    state->disconnect();
    shutdown_child(std::exchange(state->server, -1));
}

const std::string& Transport::profile() const { return state->profile; }
const std::string& Transport::work() const { return state->work; }

void Transport::start(std::function<void(std::string)> on_line, std::function<void()> on_loss) {
    auto& s = *state;
    if (s.server > 0) throw std::runtime_error("App-server already started.");
    Pipe input, output;
    input.nonblocking(1);
    output.nonblocking(0);
    std::string home = "HOME=" + s.home, profile = "CODEX_HOME=" + s.profile, tmp = "TMPDIR=" + s.tmp;
    char path[] = "PATH=/usr/bin:/bin", lang[] = "LANG=C.UTF-8";
    char* env[] = {path, lang, home.data(), profile.data(), tmp.data(), nullptr};
    s.server = fork();
    if (s.server < 0) throw std::runtime_error("Cannot start the private app-server.");
    if (s.server == 0) {
        redirect(input.ends[0], output.ends[1]);
        if (chdir(s.work.c_str()) != 0) _exit(127);
        execle(COOLDEX_CODEX, COOLDEX_CODEX, "app-server", "--listen", "stdio://", "--strict-config",
               "-c", "projects.trust_level=\"untrusted\"", "-c", "agents.enabled=false",
               "-c", "tools.experimental_request_user_input.enabled=false", "-c", "web_search=\"disabled\"",
               "-c", "cli_auth_credentials_store=\"file\"", "--disable", "shell_tool", "--disable", "apps",
               "--disable", "plugins", "--disable", "multi_agent", "--disable", "multi_agent_v2",
               "--disable", "request_permissions_tool", "--disable", "computer_use",
               "--disable", "image_generation", "--disable", "view_image", "--disable", "goals",
               "--disable", "hooks", "--disable", "code_mode", nullptr, env);
        _exit(127);
    }
    s.on_line = std::move(on_line);
    s.on_loss = std::move(on_loss);
    s.reader = std::exchange(output.ends[0], -1);
    s.writer = std::exchange(input.ends[1], -1);
}

bool Transport::try_send(std::string line) {
    auto& s = *state;
    if (s.writer < 0 || pending_write()) return false;
    line += '\n';
    s.outgoing = std::move(line);
    if (s.flush()) return true;
    s.outgoing.clear();
    return false;
}

bool Transport::ready_to_submit() const {
    const auto& s = *state;
    if (s.reader < 0 || s.writer < 0 || !s.incoming.empty() || pending_write()) return false;
    // Input can arrive during SDL's wait. Check without consuming it or
    // changing the meaning of the gesture on the displayed surface.
    pollfd pipes[] = {{s.reader, POLLIN, 0}, {s.writer, POLLOUT, 0}};
    return poll(pipes, 2, 0) == 1 && pipes[1].revents == POLLOUT;
}

bool Transport::pending_write() const { return !state->outgoing.empty(); }

bool Transport::pump() {
    auto& s = *state;
    constexpr int frame_budget = 128, read_budget = 8;
    int frames = frame_budget;
    int reads = read_budget;
    while (s.reader >= 0) {
        s.dispatch(frames);
        if (s.reader < 0) return false;
        if (!frames && s.incoming.find('\n') != std::string::npos) return false;

        // Finish buffered frames before writing, but don't let fresh output starve an interrupt.
        pollfd pipes[] = {{s.reader, POLLIN, 0}, {pending_write() ? s.writer : -1, POLLOUT, 0}};
        if (poll(pipes, 2, 0) < 0) {
            if (errno != EINTR) s.lost();
            return false;
        }
        bool served_input = reads < read_budget || frames < frame_budget;
        if (!pipes[0].revents || (served_input && pipes[0].revents == POLLIN && pipes[1].revents == POLLOUT)) {
            if (s.writer < 0) s.lost();
            else if (pipes[1].revents) s.flush();
            return s.writer >= 0 && !pipes[0].revents && s.incoming.empty();
        }
        if (!frames || !reads) return false;

        char bytes[16384];
        auto count = read(s.reader, bytes, sizeof bytes);
        if (count < 0 && (errno == EINTR || errno == EAGAIN)) return false;
        if (count <= 0) {
            s.lost();
            return false;
        }
        s.incoming.append(bytes, count);
        --reads;
    }
    return false;
}

std::string Transport::login_blocker() {
    // The installed server tries to cancel a login already listening on 1455.
    int fd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0) return "Couldn’t check the sign-in port.";
    sockaddr_in addr {};
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = htons(1455);
    bool available = bind(fd, reinterpret_cast<sockaddr*>(&addr), sizeof addr) == 0;
    close(fd);
    if (!available) return "Port 1455 is busy. Finish the other sign-in and try again.";
    return {};
}

} // namespace cooldex
