# Cooldex native chat

Run the Linux x86-64 client on WSLg from the repository root:

```sh
./build/native-chat/cooldex
```

The green window uses the installed Codex app-server. It is not a terminal emulator. It sends plain text to a ChatGPT account with Codex access. The server chooses the model. The client does not open a project, request shell access, import the TUI history or attach to another session.

## First conversation

1. Finish any other Codex login first. Select **Entrar com ChatGPT**. The window copies a sign-in link to the clipboard without opening a browser. Paste it in the address bar of the browser where you use ChatGPT. Check that the address starts with `https://auth.openai.com/` and complete sign-in there. Keep Cooldex open. While sign-in is pending, **Copiar link** copies the same link again without starting a new login. **Cancelar login** or **Esc** cancels the attempt.
2. Type a message and press **Enter**. **Shift+Enter** adds a line. The response appears as text arrives. **Parcial** marks a fragment until the server confirms that message. If the server starts a replacement or the turn stops early, the unconfirmed fragment keeps its label. **Registrada** means the server reported your specific message in the conversation, not that it saved a history file.
3. Ask a follow-up in the same conversation. You can type the next draft during a response. The client does not send it until the response ends and you deliberately press **Enter** or **Enviar**. Use **Esc** or **Parar** to request a stop. A response can finish before the stop takes effect.
4. Use **Ctrl+N** to start with no prior messages. **F2** switches between the eight available slots. Each conversation keeps its own draft. **Ctrl+F** searches the transcript. **Ctrl+End** returns to the latest text. **F1** lists the shortcuts.
5. **Ctrl+Q** asks before closing. Closing discards this window's temporary conversations and drafts. It does not log you out. This is not a guarantee about service-side or diagnostic retention.

If the server refuses a start, the text returns to the editor, or to **F7** if you already typed another draft. **Liberar envio** removes the hold. It does not resend anything. **Sem confirmação** means the client lacks recording evidence. Check the text before sending another message. If the whole session goes offline, the window discards pending writes and closes its private server. This does not undo messages that already reached the server. Copy what you need before closing. The window never reconnects or replays the conversation automatically.

## Account and process boundary

The client starts a private stdio child from the Codex selector found at build time. It supplies an isolated home, temporary directory, neutral working directory and `CODEX_HOME` below `$HOME/.local/share/cooldex/`. The server stores credentials in the private `profile/` directory using file storage, not the TUI's login or the shared system keyring. Protect this directory. The client does not read credentials. It asks the server to verify the account before sending anything.

The link replaces the current clipboard text and can remain in clipboard history. Do not share the link. If copying fails, select **Copiar link** to try again. After the attempt ends, the window no longer offers the link. It does not clear or restore your system clipboard.

Sign-in needs clipboard sharing between the window and your browser and browser access to the WSL loopback callback on port 1455. If the port is busy, the client refuses to start login. Do not start another login during this one: the preflight check does not reserve the port. If an interrupted setup leaves the window offline, close it and check the installed selector before restarting.

Each temporary thread requires an empty execution environment list, a read-only sandbox with network access off, and no approvals. The client checks the effective thread settings before sending the prompt. Those settings concern tools, not the server's own connections for authentication and model responses. The client declines command and file approvals and rejects unsupported server requests.

## Build and test

Use CMake 3.20 or newer, GCC or Clang with C++20, pkg-config, Tcl/Tk 8.6 development files and nlohmann/json headers (tested with 3.11.3). The current target is WSLg with `$HOME/.cargo/bin/codex`. The [app-server protocol](https://developers.openai.com/codex/app-server/) was exercised with Codex 0.177.3, including experimental environment selection. A different version must support the same flags, handshake and thread settings.

If the headers are outside the system include path, set `JSON_INCLUDE` to the directory containing `nlohmann/json.hpp`. Otherwise omit the `-D` option for that path.

```sh
cmake -S native/prototype -B build/native-chat -DCMAKE_BUILD_TYPE=Release -DNLOHMANN_JSON_INCLUDE_DIR="${JSON_INCLUDE:?set the JSON include directory}"
cmake --build build/native-chat --parallel 3
ctest --test-dir build/native-chat --output-on-failure --no-tests=error
```

The build embeds the Tk view. The executable still needs the system Tcl/Tk runtime and a graphical display. CTest exercises the [assembly queue](../../docs/native-queue.md) and the session adapter with local protocol examples. It does not launch a browser, sign in, or verify an account's access to a hosted model.
