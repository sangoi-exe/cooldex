#include "transport.h"

#include <tcl.h>
#include <cerrno>
#include <climits>
#include <cstdlib>
#include <filesystem>
#include <stdexcept>
#include <utility>

#include <fcntl.h>
#include <netinet/in.h>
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
        if (fcntl(ends[end], F_SETFL, O_NONBLOCK) != 0 || ends[end] >= FD_SETSIZE)
            throw std::runtime_error("Cannot monitor the app-server pipe.");
    }
};

// Keep only the requested stdio streams, even when the window inherited other descriptors.
void redirect(int input, int output) {
    int sink = open("/dev/null", O_RDWR);
    if (sink < 0 || dup2(input, STDIN_FILENO) < 0 ||
        dup2(output < 0 ? sink : output, STDOUT_FILENO) < 0 ||
        dup2(sink, STDERR_FILENO) < 0 || close_range(3, UINT_MAX, 0) != 0)
        _exit(127);
    signal(SIGPIPE, SIG_DFL);
}

bool reap(pid_t& pid, int& status) {
    if (pid <= 0) {
        status = -1;
        return true;
    }
    pid_t result;
    do {
        result = waitpid(pid, &status, WNOHANG);
    } while (result < 0 && errno == EINTR);
    if (result == 0) return false;
    if (result < 0) status = -1;
    pid = -1;
    return true;
}

void shutdown_child(pid_t pid) {
    int status;
    for (int attempt = 0; attempt < 40; ++attempt) {
        if (reap(pid, status)) return;
        if (attempt == 20) kill(pid, SIGTERM);
        usleep(10000);
    }
    kill(pid, SIGKILL);
    while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {}
}

} // namespace

struct Transport::State {
    std::string base, profile, work, home, tmp;
    std::function<void(std::string)> on_line;
    std::function<void()> on_loss, browser_failure;
    pid_t server = -1, browser = -1;
    int reader = -1, writer = -1;
    std::string incoming, outgoing;
    size_t written = 0;
    Tcl_TimerToken timer = nullptr;
    struct sigaction old_pipe {};

    void disconnect() {
        for (int fd : {reader, writer}) {
            if (fd < 0) continue;
            Tcl_DeleteFileHandler(fd);
            close(fd);
        }
        reader = writer = -1;
        incoming.clear();
        outgoing.clear();
        written = 0;
    }

    bool receive() {
        char bytes[16384];
        ssize_t count;
        do {
            count = read(reader, bytes, sizeof bytes);
        } while (count < 0 && errno == EINTR);
        if (count < 0 && errno == EAGAIN) return false;
        if (count <= 0) {
            disconnect();
            on_loss();
            return false;
        }
        size_t start = 0;
        size_t search = incoming.size();
        incoming.append(bytes, count);
        for (;;) {
            auto end = incoming.find('\n', search);
            if (end == std::string::npos) break;
            on_line(incoming.substr(start, end - start));
            if (reader < 0) return false; // A fatal frame retired the session during the callback.
            search = start = end + 1;
        }
        incoming.erase(0, start);
        return true;
    }

    void flush() {
        auto count = write(writer, outgoing.data() + written, outgoing.size() - written);
        if (count < 0 && (errno == EAGAIN || errno == EINTR)) return;
        if (count <= 0) {
            // A final reply may already be queued on stdout when stdin closes.
            Tcl_DeleteFileHandler(writer);
            close(writer);
            writer = -1;
            while (receive()) {}
            if (reader >= 0) {
                disconnect();
                on_loss();
            }
            return;
        }
        written += count;
        if (written == outgoing.size()) {
            Tcl_DeleteFileHandler(writer);
            outgoing.clear();
            written = 0;
        }
    }

    static void poll_browser(ClientData data) {
        auto& self = *static_cast<State*>(data);
        int status;
        if (!reap(self.browser, status)) {
            self.timer = Tcl_CreateTimerHandler(100, poll_browser, data);
            return;
        }
        self.timer = nullptr;
        auto failure = std::move(self.browser_failure);
        if (status != 0) failure();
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
    if (state->timer) Tcl_DeleteTimerHandler(std::exchange(state->timer, nullptr));
    shutdown_child(std::exchange(state->server, -1));
    shutdown_child(std::exchange(state->browser, -1));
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
    char path[] = "PATH=/usr/bin:/bin", lang[] = "LANG=C.UTF-8", exec[] = "CODEX_EXEC_SERVER_URL=none";
    char* env[] = {path, lang, exec, home.data(), profile.data(), tmp.data(), nullptr};
    s.server = fork();
    if (s.server < 0) throw std::runtime_error("Cannot start the private app-server.");
    if (s.server == 0) {
        redirect(input.ends[0], output.ends[1]);
        if (chdir(s.work.c_str()) != 0) _exit(127);
        execle(COOLDEX_CODEX, COOLDEX_CODEX, "app-server", "--listen", "stdio://", "--strict-config",
               "-c", "tools.experimental_request_user_input.enabled=false", "-c", "web_search=\"disabled\"",
               "-c", "cli_auth_credentials_store=\"file\"", "--disable", "shell_tool", "--disable", "apps",
               "--disable", "plugins", "--disable", "multi_agent", "--disable", "computer_use",
               "--disable", "image_generation", "--disable", "view_image", "--disable", "goals",
               "--disable", "hooks", "--disable", "code_mode", nullptr, env);
        _exit(127);
    }
    s.on_line = std::move(on_line);
    s.on_loss = std::move(on_loss);
    s.reader = std::exchange(output.ends[0], -1);
    s.writer = std::exchange(input.ends[1], -1);
    Tcl_CreateFileHandler(s.reader, TCL_READABLE, [](ClientData data, int) {
        static_cast<State*>(data)->receive();
    }, &s);
}

void Transport::send(std::string line) {
    auto& s = *state;
    if (s.writer < 0) return;
    bool idle = s.outgoing.empty();
    s.outgoing += line;
    s.outgoing += '\n';
    if (idle) {
        Tcl_CreateFileHandler(s.writer, TCL_WRITABLE, [](ClientData data, int) {
            static_cast<State*>(data)->flush();
        }, &s);
    }
}

void Transport::open_browser(const std::string& url, std::function<void()> on_failure) try {
    auto& s = *state;
    if (url.size() >= PIPE_BUF || url.find_first_of("\r\n") != std::string::npos) {
        on_failure();
        return;
    }
    Pipe input;
    auto line = url + '\n';
    if (write(input.ends[1], line.data(), line.size()) != static_cast<ssize_t>(line.size())) {
        on_failure();
        return;
    }
    s.browser = fork();
    if (s.browser < 0) {
        on_failure();
        return;
    }
    if (s.browser == 0) {
        redirect(input.ends[0], -1);
        execl(COOLDEX_BROWSER, COOLDEX_BROWSER, "-NoProfile", "-NonInteractive", "-Command",
              "try { $url = [Console]::ReadLine(); Start-Process -FilePath $url -ErrorAction Stop } catch { exit 1 }",
              nullptr);
        _exit(127);
    }
    s.browser_failure = std::move(on_failure);
    s.timer = Tcl_CreateTimerHandler(100, State::poll_browser, &s);
} catch (const std::runtime_error&) {
    on_failure();
}

std::string Transport::login_blocker() const {
    // Cancelling OAuth releases the callback independently of the PowerShell launcher.
    if (state->browser > 0) return "Aguarde a abertura anterior do navegador terminar e tente novamente.";

    // The installed server tries to cancel a login already listening on 1455.
    int fd = socket(AF_INET, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0) return "Não foi possível verificar a porta de login.";
    sockaddr_in addr {};
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = htons(1455);
    bool available = bind(fd, reinterpret_cast<sockaddr*>(&addr), sizeof addr) == 0;
    close(fd);
    if (!available) return "Porta 1455 indisponível. Termine o outro login antes de tentar novamente.";
    return {};
}

} // namespace cooldex
