#include "desk.h"
#include "transport.h"
#include "ui.h"

#include <tcl.h>
#include <tk.h>

#include <iostream>
#include <string_view>
#include <utility>

namespace {
using namespace cooldex;

// Tcl 8.6 uses modified UTF-8 internally, including surrogate pairs for non-BMP
// characters. JSON requires standard UTF-8. Never evaluate conversation text.
Tcl_Obj* object(const std::string& value) {
    Tcl_DString buffer;
    Tcl_ExternalToUtfDString(nullptr, value.data(), static_cast<int>(value.size()), &buffer);
    auto* result = Tcl_NewStringObj(Tcl_DStringValue(&buffer), Tcl_DStringLength(&buffer));
    Tcl_DStringFree(&buffer);
    return result;
}

Tcl_Obj* object(Word value) {
    return Tcl_NewWideIntObj(static_cast<Tcl_WideInt>(value));
}

std::string string_arg(Tcl_Obj* value) {
    int length;
    const auto* bytes = Tcl_GetStringFromObj(value, &length);
    Tcl_DString buffer;
    Tcl_UtfToExternalDString(nullptr, bytes, length, &buffer);
    std::string result(Tcl_DStringValue(&buffer), Tcl_DStringLength(&buffer));
    Tcl_DStringFree(&buffer);
    return result;
}

void put(Tcl_Obj* dict, const char* key, Tcl_Obj* value) {
    Tcl_DictObjPut(nullptr, dict, Tcl_NewStringObj(key, -1), value);
}

Tcl_Obj* state(Desk& desk) {
    auto* result = Tcl_NewDictObj();
    put(result, "current", object(desk.current()));
    put(result, "auth", object(desk.auth()));
    put(result, "message", object(desk.message()));
    auto* threads = Tcl_NewDictObj();
    Word slot = 0;
    for (const auto& thread : desk.threads()) {
        auto* view = Tcl_NewDictObj();
        ++slot;
        put(view, "id", object("T0" + std::to_string(slot)));
        put(view, "title", object(thread.title));
        put(view, "offline", object(thread.offline));
        put(view, "running", object(thread.running));
        put(view, "starting", object(thread.starting));
        put(view, "stopping", object(thread.stopping));
        put(view, "hold", object(thread.hold));
        auto* entries = Tcl_NewListObj(0, nullptr);
        for (const auto& entry : thread.entries) {
            Tcl_Obj* parts[] = {object(entry.role), object(entry.text), object(entry.status),
                                object(entry.occurrence), object(entry.attempt)};
            Tcl_ListObjAppendElement(nullptr, entries, Tcl_NewListObj(5, parts));
        }
        put(view, "entries", entries);
        Tcl_DictObjPut(nullptr, threads, object(slot), view);
    }
    put(result, "threads", threads);
    auto* restored = Tcl_NewListObj(0, nullptr);
    for (const auto& edit : desk.take_restored()) {
        Tcl_Obj* parts[] = {object(edit.slot), object(edit.source), object(edit.text)};
        Tcl_ListObjAppendElement(nullptr, restored, Tcl_NewListObj(3, parts));
    }
    put(result, "restored", restored);
    return result;
}

class ChatWindow {
public:
    explicit ChatWindow(Tcl_Interp* interp)
        : interp(interp), desk(server.profile(), server.work(), [this] { return server.login_blocker(); },
                              [this] { server.stop(); }) {
        Tcl_CreateObjCommand(interp, "desk", bridge, this, nullptr);
    }

    ~ChatWindow() {
        if (refresh) Tcl_DeleteTimerHandler(refresh);
    }

    void run() {
        server.start([this](std::string line) {
            try {
                desk.receive(Json::parse(line));
                dispatch();
            } catch (const std::exception&) {
                desk.disconnect("Resposta inválida do servidor. Reabra o Cooldex.");
            }
            redraw();
        }, [this] {
            desk.disconnect("O serviço de conversa parou. Verifique o codex instalado e reabra o Cooldex.");
            redraw();
        });
        dispatch();
        Tk_MainLoop();
    }

private:
    Tcl_Interp* interp;
    Transport server;
    Desk desk;
    Tcl_TimerToken refresh = nullptr;

    // Keep the wire ordered while coalescing bursts of text into one paint.
    void redraw() {
        if (refresh) return;
        refresh = Tcl_CreateTimerHandler(25, [](ClientData data) {
            auto& self = *static_cast<ChatWindow*>(data);
            self.refresh = nullptr;
            if (Tcl_EvalEx(self.interp, "refresh", -1, TCL_EVAL_GLOBAL) != TCL_OK)
                Tcl_BackgroundException(self.interp, TCL_ERROR);
        }, this);
    }

    void dispatch() {
        for (const auto& frame : desk.take_output()) server.send(frame.dump());
        auto login = desk.take_login();
        if (!login.id.empty()) {
            server.open_browser(login.url, [this, id = login.id] {
                desk.browser_failed(id);
                dispatch();
                redraw();
            });
        }
    }

    static int bridge(ClientData data, Tcl_Interp* interp, int count, Tcl_Obj* const args[]) try {
        auto& self = *static_cast<ChatWindow*>(data);
        const std::string_view command = count > 1 ? Tcl_GetString(args[1]) : "";
        if (command == "state" && count == 2) {
            Tcl_SetObjResult(interp, state(self.desk));
        } else if (command == "act" && count == 6) {
            Tcl_WideInt slot, token;
            if (Tcl_GetWideIntFromObj(interp, args[3], &slot) != TCL_OK ||
                Tcl_GetWideIntFromObj(interp, args[5], &token) != TCL_OK) return TCL_ERROR;
            const auto reply = self.desk.act(string_arg(args[2]), slot, string_arg(args[4]), token);
            self.dispatch();
            Tcl_Obj* parts[] = {Tcl_NewBooleanObj(reply.accepted), object(reply.notice)};
            Tcl_SetObjResult(interp, Tcl_NewListObj(2, parts));
        } else {
            Tcl_WrongNumArgs(interp, 1, args, "state | act action slot value token");
            return TCL_ERROR;
        }
        return TCL_OK;
    } catch (const std::exception&) {
        auto& self = *static_cast<ChatWindow*>(data);
        self.desk.disconnect("Não foi possível processar a ação. Reabra o Cooldex.");
        self.redraw();
        Tcl_SetObjResult(interp, Tcl_NewStringObj("Cooldex: erro ao processar a ação", -1));
        return TCL_ERROR;
    }
};
} // namespace

int main(int, char** argv) {
    Tcl_FindExecutable(argv[0]);
    Tcl_Interp* interp = Tcl_CreateInterp();
    int result = 1;
    try {
        if (Tcl_Init(interp) != TCL_OK || Tcl_SetSystemEncoding(interp, "utf-8") != TCL_OK ||
            Tk_Init(interp) != TCL_OK)
            throw std::runtime_error(Tcl_GetStringResult(interp));
        ChatWindow window(interp);
        if (Tcl_EvalEx(interp, screen, sizeof(screen) - 1, TCL_EVAL_GLOBAL) != TCL_OK)
            throw std::runtime_error(Tcl_GetStringResult(interp));
        window.run();
        result = 0;
    } catch (const std::exception& error) {
        std::cerr << "Cooldex: " << error.what() << '\n';
    }
    Tcl_DeleteInterp(interp);
    Tcl_Finalize();
    return result;
}
