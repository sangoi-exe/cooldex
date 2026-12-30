# Cooldex · Fósforo

Run the native Linux x86-64 window from the repository root on WSLg:

```sh
./build/native-chat/cooldex
```

The client connects to a private instance of the installed Codex app-server. The server selects the model. The window does not import TUI sessions. A ChatGPT account with Codex access is required.

## Choose what the agent can do

- **Just Chatting** is the default. **Ctrl+N** opens another isolated conversation with no project. The thread uses a neutral directory, no execution environment, a read-only sandbox, no tool network and no approvals.
- **Abrir projeto** (**Ctrl+O**) opens a separate agent conversation. Enter an absolute Linux directory, select **Conferir pasta** and check the resolved path. Choose the optional tools and select **Abrir como agente**. The project cannot contain or sit inside the private Cooldex data directory. Opening a project does not submit a message or change another conversation.
- **Project scope:** commands and file edits can run without a prompt in the selected workspace. The server uses `workspace-write`, one local execution environment, no extra writable roots and no general temporary-directory write grant. **Reads are not confined to the project.** Open only directories suitable for agent access. The client does not grant project configuration trust. The client checks the effective thread settings before sending the first prompt.
- Shell commands start without network access. This does not disable the server's connections for authentication, model responses or separately permitted web search. Plugins stay off. No persistent or session grants.

**Optional tools.** Both checkboxes start off each time, even for the same folder. Click a checkbox or select it with **↑/↓** and press **Space** or **Enter**. The choices apply only to the new conversation. To change them, open another project conversation. The header shows permission to use each tool, not a guarantee that the model or provider will use it.

- **Subagentes:** the agent can delegate work to subagents. They consume account quota and can act in the project, including editing files. This client monitors them. It does not provide child controls, relay their questions to the main turn or grant them exceptions.
- **Busca web:** the agent can request live searches through the server. The search service can receive the query and recent conversation text. Do not enable it for a conversation that must not share this text. When both choices are on, subagents can also search.

## Sign in

Finish any other Codex login first. Select **Entrar com ChatGPT**. Cooldex copies a sign-in link without opening a browser. Paste the link into the address bar of the browser you use for ChatGPT. Check that the address starts with `https://auth.openai.com/` and complete sign-in there. Keep Cooldex open. **Copiar link** copies the same pending link again. **Cancelar login** or **Esc** cancels the attempt.

The link replaces clipboard text and can remain in clipboard history. Do not share it. If copying fails, try **Copiar link**. Cooldex retires the link when the attempt ends. It does not clear or restore the clipboard. Sign-in requires clipboard sharing and browser access to the WSL loopback callback on port 1455. Cooldex checks the port but does not reserve it. Do not start another login during this attempt.

The child uses a separate home, temporary directory, neutral working directory and `CODEX_HOME` under `$HOME/.local/share/cooldex/`. The server stores credentials in `profile/`, not in the TUI profile or the system keyring. Protect this directory. The client asks the server to check the account. It does not read credentials.

## Work in a conversation

| Action | Control |
|---|---|
| Send a message while idle or insert a newline | **Enter** or **Enviar**; **Shift+Enter** for a newline |
| Intervene in a running project turn | **Ctrl+Enter** or **Intervir**. Ordinary Enter keeps the draft. There is no automatic follow-up. |
| Review an approval or answer a question | **F8** or **Responder**. Use **↑/↓** to select, **PgUp/PgDn** to read, **Enter** to confirm and **Esc** to close without deciding. |
| Request a stop | **Esc** outside a panel, or **Parar** (**Parar turno** when subagents are allowed). This targets the main turn, not the entire group. A turn can finish before interruption takes effect. |
| Change conversations | **F2** filters by name or number. **Ctrl+1** through **Ctrl+8** select slots. Finish or stop the active turn first. |
| Edit and copy | **Ctrl+Z** undoes, **Ctrl+Shift+Z** redoes. Select text and use **Ctrl+C** or use a message's copy icon. **Ctrl+V** pastes. |
| Find text or return to live output | **Ctrl+F**, then **F3** for the next match; **Ctrl+End** or **Ir ao fim** returns to the latest output. |
| Scale text or show shortcuts | **Ctrl++**, **Ctrl+-**, **Ctrl+0**; **F1** lists shortcuts. |
| Close the window | **Ctrl+Q**, then **Sair e descartar**. Closing discards temporary conversations and drafts, not the login or completed changes on disk. |

**Decisions.** Review the command and its directory, network destination or file changes before choosing **Permitir uma vez**. Available choices depend on the server. Refusing and continuing is distinct from refusing and stopping. If the client cannot identify an action or represent its scope, it does not grant it. A reply to a blocking question goes to the pending request. An asynchronous question can remain after completion. Its answer intervenes in a running turn or starts a new turn in the same conversation. Closing a panel is not an answer.

**Activity.** In a wide window with enough space, the cart waits at the station, climbs during a wait and moves during text output and tool activity. It stops at a red signal when a decision holds the turn and enters the tunnel during compaction. It returns after completion and brakes on interruption or failure. The phase comes from the server and delivery state, not message text. An open command item is not proof that a process ran. Check the reported outcome, command output and file changes. The header remains available when the rail is hidden.

**Recovery.** Each slot has its own draft. **Parcial** marks unconfirmed output. **Registrada** means the server reported that exact message, not that it saved a history file. A refused start returns the input to the editor or **F7** if the editor already has a draft. **Liberar** clears the hold without resending. A refused intervention returns its text without starting another turn. An unaccepted asynchronous answer returns to its question. **Sem confirmação** means evidence is missing, not that the operation failed. Check before submitting again.

When one server request presents questions in sequence, the client sends the answers together after the final question. If that request ends before submission, use **F7** to recover the earlier answers. You can answer asynchronous questions independently, even when they arrive in a single message. A pending question need not stop the cart when the server reports concurrent work. The client never answers on a timer.

**Subagents.** A **SUBAGENTE** card shows the reported task path or thread ID and the state of that run. A completed main turn can still have active children. Check the count in the project header. The conversation list shows **+N** for active children, or a dot in a narrow window. Their updates still belong to the original conversation when you switch away. **Sem confirmação** means the client lost the outcome, not that the work stopped.

**Web activity.** A **BUSCA WEB** card shows the reported query, page or text search, with the originating child when applicable. Source titles and URLs are plain, searchable, copyable text. The client does not open them. **Busca encerrada** means the server closed the item. **Sem fontes informadas** does not mean the search found nothing or succeeded.

The cart follows the foreground turn. If a shell command outlives that turn, its row stays **Sem confirmação**. The window does not monitor background commands after the turn ends.

If the connection drops, copy useful text before closing. The window discards unsent traffic and closes its child without reconnecting or replaying work. Closing does not undo accepted operations, guarantee interruption or control provider-side and diagnostic retention.

## Build and test

Use CMake 3.20+, a C++20 compiler, GNU-compatible x86-64 assembler, nlohmann/json headers, SDL3 and SDL3_ttf 3.2+ with FreeType and HarfBuzz, ICU, DejaVu Sans Mono (regular and bold), DejaVu Sans and GNU Unifont Upper. CMake locates the fonts and the `$HOME/.cargo/bin/codex` selector. The executable needs the libraries, font files and a graphical display at runtime. The tested X11 build used SDL 3.4.22, SDL_ttf 3.2.2, ICU 74 and nlohmann/json 3.11.3. The server must support experimental environment selection, effective sandbox readback and the fork's asynchronous answers.

```sh
cmake -S native/prototype -B build/native-chat -DCMAKE_BUILD_TYPE=Release
cmake --build build/native-chat --parallel 3
ctest --test-dir build/native-chat --output-on-failure --no-tests=error
```

For libraries outside the default search path, add `-DCMAKE_PREFIX_PATH="$SDL_PREFIX"` to the first command. For headers outside the system path, add `-DNLOHMANN_JSON_INCLUDE_DIR="$JSON_INCLUDE"`, where `JSON_INCLUDE` contains `nlohmann/json.hpp`. No build step downloads packages.

CTest exercises the [assembly queue](../../docs/native-queue.md), protocol examples, clipped raster operations, incremental text, cart transitions and [window interactions](../phosphor/studio_test.cpp). It does not sign in or call a hosted model. The [text renderer](../phosphor/text.cpp) keeps one text object per nonempty visual line and reflows the open line on append. The [window](main.cpp) presents the changed regions, including the rail separately from text. The compositor can still copy a larger area. Editing targets left-to-right monospaced text and monochrome emoji. Zoom changes reading and editing text, not the controls.
