# Cooldex · Phosphor

Phosphor is the native Cooldex window for Linux x86-64. The interface uses US English. Messages, questions and source text keep their original language. From the repository root on WSLg, run:

```sh
./build/native-chat/cooldex
```

The client connects to a private instance of the installed Codex app-server. The server selects the model. The window does not import TUI sessions. A ChatGPT account with Codex access is required.

## Open a conversation

After sign-in, **Sessions** lists open conversations and saved Phosphor projects for this account. Search by title or folder. **F2** refreshes the list, including titles for open projects. If saved rows look alike, a number distinguishes them in the current list. Click a row or use **↑/↓** and **Enter**. With a single search result, press **Enter** directly. No path or thread ID is required.

- **Just Chatting** or **Ctrl+N** opens a temporary chat with no project. The thread uses a neutral directory, no execution environment, a read-only sandbox, no tool network and no approvals.
- **New project** or **Ctrl+O** starts in the folder where you launched the window. Browse the folder list, check the resolved directory and choose **Open here**. The folder cannot contain or sit inside the private Cooldex data directory. The server creates the saved thread when you send the first message.
- Select a saved project to resume it. The window checks the returned identity, directory and permissions before showing its history. While the project opens, the list and filter are locked. A failed check leaves the current conversation in place and shows the error with the original filter. Opening history does not send a message, reactivate old questions or start queued work. The server’s parent history may omit details from separate child streams.

## Choose what the agent can do

- **Project scope:** commands and file edits can run without a prompt in the selected workspace. The server uses `workspace-write`, one local execution environment, no extra writable roots and no general temporary-directory write grant. **Reads are not confined to the project.** Open only directories suitable for agent access. The client does not grant project configuration trust. The client checks the effective thread settings before sending the first prompt.
- Shell commands start without network access. This does not disable the server's connections for authentication, model responses or separately permitted web search. Plugins stay off. No persistent or session grants.

Open **Settings** or press **Ctrl+,** in Sessions or New project. Use **Space**, **Enter** or a click to toggle each tool. **Esc** returns to the list with the filter intact. These choices apply to the project you open or resume, not an already open session. They do not edit the config file. The project header shows permission, not actual tool use.

Defaults come from the private base file `$HOME/.local/share/cooldex/profile/config.toml`, not from the CLI or project settings. Subagents use `features.multi_agent_v2` (a boolean or a table with `enabled`). Web search uses `web_search = "live"`. Absent options are off. If the window cannot read the defaults, it reports the failure and starts with both off.

- **Subagents:** the agent can delegate work to subagents. They consume account quota and can act in the project, including editing files. This client monitors them. It does not provide child controls, relay their questions to the main turn or grant them exceptions.
- **Web search:** the agent can request live searches through the server. The search service can receive the query and recent conversation text. Do not enable it for a conversation that must not share this text. When both choices are on, subagents can also search.

## Sign in

Finish any other Codex login first. Select **Sign in with ChatGPT**. Cooldex copies a sign-in link without opening a browser. Paste the link into the address bar of the browser you use for ChatGPT. Check that the address starts with `https://auth.openai.com/` and complete sign-in there. Keep Cooldex open. **Copy link** copies the same pending link again. **Cancel sign-in** or **Esc** cancels the attempt.

The link replaces clipboard text and can remain in clipboard history. Do not share it. If copying fails, try **Copy link**. Cooldex retires the link when the attempt ends. It does not clear or restore the clipboard. Sign-in requires clipboard sharing and browser access to the WSL loopback callback on port 1455. Cooldex checks the port but does not reserve it. Do not start another login during this attempt.

The child uses a separate home, temporary directory, neutral working directory and `CODEX_HOME` under `$HOME/.local/share/cooldex/`. The server stores credentials in `profile/`, not in the TUI profile or the system keyring. Protect this directory. The client asks the server to check the account. It does not read credentials.

## Work in a conversation

| Action | Control |
|---|---|
| Send a message while idle or insert a newline | **Enter** or **Send**; **Shift+Enter** for a newline |
| Adjust a turn you started | **Enter** or **Steer**, including in Just Chatting. This targets the running turn once. |
| Wait for a later turn | **Tab** or **Queue** with a nonempty draft while a turn starts or runs. The activity line shows the count and the next message. |
| Inspect command output | Click the arrows beside **COMMAND** to expand or fold that output. Clicking the hidden line count also expands it. Search reveals a hidden match. |
| Review an approval or answer a question | **F8** or **Review**. Use **↑/↓** to select, **PgUp/PgDn** to read, **Enter** to confirm and **Esc** to close without deciding. |
| Request a stop | **Esc** outside a panel, or **Stop** (**Stop turn** when subagents are allowed). This targets the main turn, not the entire group. A turn can finish before interruption takes effect. |
| Change conversations | **F2** opens Sessions. **Ctrl+1** through **Ctrl+8** select open slots. Finish or stop your own active turn first. You can switch away during an automatic turn. |
| Edit and copy | **Ctrl+Z** undoes, **Ctrl+Shift+Z** redoes. Select text and use **Ctrl+C**, or copy a complete entry with its icon. Only the last icon stays visible. Hover over an earlier entry or focus its control to reveal it. Copy includes folded text. **Ctrl+V** pastes. |
| Find text or return to live output | **Ctrl+F**, then **F3** for the next match; **Ctrl+End** or **Latest** returns to the latest output. |
| Scale text or show shortcuts | **Ctrl++**, **Ctrl+-**, **Ctrl+0**; **F1** lists shortcuts. |
| Close the window | **Ctrl+Q**, then **Quit and discard**. Saved projects, sign-in details and completed file changes remain. Temporary chats, unsaved drafts and unsent queued messages do not. |

**Decisions.** Review the command and its directory, network destination or file changes before choosing **Allow once**. Available choices depend on the server. Refusing and continuing is distinct from refusing and stopping. If the client cannot identify an action or represent its scope, it does not grant it. A reply to a blocking question goes to the pending request. If the window asks you to wait for an update, review the request again before answering. An asynchronous question can remain after completion. Its answer intervenes in a turn you started or starts a new turn in the same conversation. Wait for an automatic turn to finish before answering. Closing a panel is not an answer.

**Activity.** The cart to the left of the prompt waits at the station, climbs during a wait and moves during text output and tool activity. It stops at a red signal when a decision holds the turn and enters the tunnel during compaction. It returns after completion and brakes on interruption or failure. The phase comes from the server and delivery state, not message text. An open command item is not proof that a process ran. Check the reported outcome, command output and inline file changes.

**Queue.** The window keeps each conversation’s queue in memory. The next message can start only in the selected conversation after the active turn ends and outstanding delivery evidence settles. Opening the exit dialog pauses dispatch. An interruption returns unsent messages to the editor or **F7**. A normal finish can win a race with Stop. An unanswered delivery can keep the queue waiting. **Release** after a refused start allows other queued messages to proceed. It never retries the refused input.

**Recovery.** Each conversation keeps its own draft. **Partial** marks unconfirmed output. **Recorded** means the server reported that exact message, not that it wrote a history file or finished a turn. If the connection fails before the first byte of a prompt or intervention leaves the window, the text returns to the empty editor in the selected conversation or to **F7** in its original conversation. An unwritten answer goes to **F7**, never into the main prompt. A partial write without a receipt remains **Unconfirmed**. Check before submitting again. No automatic replay occurs.

A refused start returns the text. **Release** clears the hold without resending. A refused intervention returns its text without starting another turn. If the server explicitly rejects an asynchronous answer, the text returns to its question. If the conversation can no longer send, the question closes and **F7** keeps the latest draft in that conversation. The list updates even if it is already open. Returning a draft does not complete a click that started before the text appeared.

When a request presents questions in sequence, the client sends the answers together after the final question. If the request ends before submission, use **F7** to recover the earlier answers. If the connection fails before the first byte of the grouped reply leaves the window, **F7** retains all the answers, including the final one. A skipped question has no draft. You can answer asynchronous questions independently, even when they arrive in a single message. A pending question need not stop the cart when the server reports concurrent work. The client never answers on a timer.

**Subagents.** A **SUBAGENT** entry shows the reported task path or thread ID and the state of that run. A follow-up rejected before it starts has a separate **Failed** entry. A completed main turn can still have active children. Check the count in the project header. Their updates still belong to the original conversation when you switch away. **Unconfirmed** means the client lost the outcome, not that the work stopped.

**Automatic turns.** If a subagent fails after the main turn finishes, the server can resume the agent without a new message from you. While **AUTO-RESUMED** is visible, **Enter** keeps your draft. Use **Tab** to queue it, **Esc** to request a stop, or switch conversations. If the main agent asks a structured asynchronous question during automatic work, open **F8** in that conversation. Wait for the automatic turn to finish before sending the answer. If a refused start put sending on hold, you can still queue text during the automatic turn. Select **Release** after the turn ends. Blocked delivery and a pending stop disable Queue.

If the window is still receiving updates, it can keep your draft instead of starting a turn. Check the activity line before sending again. A message already in transit can join an automatic turn or start a new one. Joining does not enable **Steer**. When the server confirms a new turn, the controls target that turn. **Awaiting result** marks earlier automatic work whose final status has not arrived. If the connection drops before the server confirms your message, the window keeps the text and sources it already received for the earlier turn.

**Web activity.** A **WEB SEARCH** entry shows the reported query, page or text search, with the originating child when applicable. Source titles and URLs are plain, searchable, copyable text. The client does not open them. **Search ended** means the server closed the item. **No sources reported** does not mean the search found nothing or succeeded.

The cart follows the selected conversation’s main turn. If a shell command outlives that turn, its row stays **Unconfirmed**. The window does not monitor background commands after the turn ends.

**Send blocked** means a submission is uncertain. If the service is still connected, the window can show earlier activity without closing Sessions, Find or your recovered drafts. A failed project opening keeps the filter and shows the error in Sessions, including when you return from the quit confirmation. **Tracking lost** means the window cannot confirm whether the work stopped. Copy useful text before closing. The window closes its server without reconnecting or replaying work. Closing does not undo accepted operations, guarantee interruption or control provider-side and diagnostic retention.

## Build and test

Use CMake 3.20+, a C++20 compiler, GNU-compatible x86-64 assembler, nlohmann/json headers, SDL3 and SDL3_ttf 3.2+ with FreeType and HarfBuzz, ICU, DejaVu Sans Mono (regular and bold), DejaVu Sans and GNU Unifont Upper. CMake locates the fonts and the `$HOME/.cargo/bin/codex` selector. The executable needs the libraries, font files and a graphical display at runtime. The tested X11 build used SDL 3.4.22, SDL_ttf 3.2.2, ICU 74 and nlohmann/json 3.11.3. The server must support experimental environment selection, effective sandbox readback and the fork's asynchronous answers.

```sh
cmake -S native/prototype -B build/native-chat -DCMAKE_BUILD_TYPE=Release
cmake --build build/native-chat --parallel 3
ctest --test-dir build/native-chat --output-on-failure --no-tests=error
```

For libraries outside the default search path, add `-DCMAKE_PREFIX_PATH="$SDL_PREFIX"` to the first command. For headers outside the system path, add `-DNLOHMANN_JSON_INCLUDE_DIR="$JSON_INCLUDE"`, where `JSON_INCLUDE` contains `nlohmann/json.hpp`. No build step downloads packages.

CTest exercises the [assembly engine](../../docs/native-workstation-prd.md#phosphor-engine-boundary), private defaults, saved history, protocol examples, first-write recovery, [window interactions](../phosphor/studio_test.cpp) and [incremental presentation](../phosphor/presentation_test.cpp). It does not sign in or call a hosted model. [Text measurement](../phosphor/text.cpp) uses ICU and SDL_ttf. The [line breaker](../phosphor/lines.S) consumes grapheme advances and reopens only the affected tail on append. The [window](main.cpp) can update the [cart](../phosphor/coaster.S) separately from the transcript. The compositor can still copy a larger area. Editing targets left-to-right monospaced text and monochrome emoji. Zoom changes reading and editing text, not the controls.
