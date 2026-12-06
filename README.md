<p align="center">
  <img src="assets/icon-256.png" width="128" height="128" alt="The RustedChat icon: a rusty chat bubble with a command prompt">
</p>

# RustedChat

[![CI](https://github.com/hrushevsky/RustedChat/actions/workflows/ci.yml/badge.svg)](https://github.com/hrushevsky/RustedChat/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

A Linux desktop app for talking to **local LLMs** (Ollama, llama.cpp
`llama-server`, LM Studio, anything OpenAI-compatible) that also works as a
**coding agent**: in Code mode the model can read and search a project folder
and, with your approval for every change, edit files and run commands. One
native binary written in Rust with [egui](https://github.com/emilk/egui): no
Electron, no browser, no Python.

![A chat with a code answer, in the dark theme](docs/screenshots/chat.png)

**Status:** early (0.x), used daily by its author. **Linux only**: developed on
Ubuntu with GNOME (Wayland and X11). macOS and Windows are not supported yet:
starting servers, the command sandbox and voice recording are Linux-specific.

## Highlights

- **Two modes.** *Chat* is a plain conversation (the web is the only tool).
  *Code* works on a folder: read, search, edit and write files, run commands.
- **You stay in control.** Every file change is shown as a diff and needs your
  click; commands run in a sandbox (bubblewrap) when it is available. Undo the
  last change, or review all changes and revert files one by one.
- **Made for small context windows** (8k-32k): a live context meter and
  automatic summarizing of older messages keep long sessions going.
- **Starts the model server for you** (Ollama or llama.cpp) and stops it on exit;
  download, delete and unload Ollama models from the app.
- **Find things again:** pinned and tagged chats, full-text search across all
  chats (Ctrl+F), a command palette for everything (Ctrl+K), edit a message or
  regenerate a reply, export a chat to Markdown or HTML.
- **Details:** `AGENTS.md` project instructions, slash commands, attached files
  and read links, tokens per second, light and dark themes, any installed font.

| Review and revert what the model changed | Search all chats | Command palette (Ctrl+K) |
|---|---|---|
| ![Changes window](docs/screenshots/changes.png) | ![Search results](docs/screenshots/search.png) | ![Command palette](docs/screenshots/palette.png) |

## Install

**From a release** (x86_64 Linux): download `rustedchat-vX.Y.Z-x86_64-linux.tar.gz`
from the [releases page](https://github.com/hrushevsky/RustedChat/releases), then

```bash
tar xzf rustedchat-v*-x86_64-linux.tar.gz
cd rustedchat-v*-x86_64-linux
./install.sh
```

It installs `~/.local/bin/rustedchat`, a **RustedChat** entry in the application
menu and the icons; `./uninstall.sh` removes them again. Then set up a model
server: see *Local models in five minutes* below.

**From source:** see *Build*.

## Build

Developed and tested on Ubuntu with GNOME on Wayland. The first build takes a minute or two.

**1. System packages**

```bash
sudo apt install build-essential curl git
```

The window needs the usual desktop libraries (libxkbcommon, Wayland or X11,
OpenGL/EGL). A normal Ubuntu desktop already has them; they are loaded at
runtime, so no `-dev` packages are required to build.

**2. Rust** (once; skip if `cargo --version` already works)

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"
```

The exact Rust version is pinned in `rust-toolchain.toml` (currently 1.100.0, with
clippy and rustfmt). rustup installs it by itself on the first `cargo` command in
this folder, so updating your system-wide stable Rust never changes how this
project builds. To move to a newer Rust, change `channel` there and run the checks
from *Development*.

**3. Get the code, build and run**

```bash
git clone https://github.com/hrushevsky/RustedChat.git
cd RustedChat
cargo build --release
./target/release/rustedchat
```

**4. Install with the icon and a launcher (recommended)**

```bash
./scripts/install.sh
```

This builds the release binary and installs

- `~/.local/bin/rustedchat` — the program,
- a **"RustedChat"** entry in the application menu with the rusty icon shown at
  the top of this page (press Super and type its name),
- a shortcut on `~/Desktop` (marked as trusted, so GNOME does not ask),
- the icon in all sizes (`~/.local/share/icons/hicolor/…`).

The icon is also **embedded in the binary**, so the window has it even when you
run `target/release/rustedchat` directly. Run the script again after every
update. To remove everything it installed: `./scripts/uninstall.sh`.

RustedChat used to be called **llm-gui-rs**. The install script removes the old
launcher, and on its first start RustedChat moves your chats and settings from
`~/.local/share/llm-gui-rs` and `~/.config/llm-gui-rs` to the new `rustedchat`
folders (only when the new folders do not exist yet).

The PNG icons in `assets/` are committed; `python3 scripts/make_icons.py`
(needs `pip install pillow`) regenerates them after you change the design.

## Local models in five minutes

The easiest backend is [Ollama](https://ollama.com):

```bash
curl -fsSL https://ollama.com/install.sh | sh
ollama pull qwen3-coder:30b        # or any other model
```

Start the app. It talks to `http://127.0.0.1:11434` by default, starts
`ollama serve` itself if nothing answers there, lists the installed models in the
dropdown and stops the server it started when you close the window. A server that
was already running (for example the systemd service the Ollama installer creates)
is never touched.

Things worth knowing:

- **Context size.** Ollama's default window is small. The app passes
  `OLLAMA_CONTEXT_LENGTH` (= `default_context_tokens` from the config) when it
  starts the server itself. If you run Ollama as a service, set the same value
  in its environment, otherwise the meter and the real window disagree.
- **A non-default address.** If your Ollama listens elsewhere (`OLLAMA_HOST`),
  put that address into `base_url` of the `ollama` provider.
- **llama.cpp.** Add a `[providers.autostart]` with your model path to the
  `llama-server` provider (example in the config) and the app will start it. Use
  `--jinja` so tool calls work.
- **Logs** of servers started by the app: `~/.local/share/rustedchat/logs/`.

## Using the app

- **Chat | Code** (top of the left panel): two kinds of work, each with its own
  list of chats. **Chat** is a plain conversation: the model cannot see your files
  or run commands, and the only thing it can reach is the web (on from the start;
  untick *Allow web* in the right panel or set `chat_web_tools = false`; Code keeps
  its own `allow_web_tools`, off by default). **Code** is work on a project folder: the model
  reads, searches and edits its files and can run commands (every change and every
  command still asks first). A chat keeps its kind: switching while a chat has
  messages opens a fresh chat in the other mode, and the old one stays in its own
  list. The right panel shows only what belongs to the mode (project folder, Undo
  and *Allow run_command* exist only in Code).
- **Files** (right panel, Code mode): the project's file tree. Folders open on
  demand and follow `.gitignore`; **click a file to attach it** to your next message.
  Files the model read or changed in this chat are marked `(read)` / `(edited)` (and
  their folders are coloured), so you can see what it has been looking at. *Refresh*
  re-reads the folders (it also happens after every answer).
- **Plan first** (right panel, Code mode, off by default): the model may only look at
  the project (`list_dir`, `read_file`, `search`) and answers with a plan; changing
  files and running commands are not offered and are refused if the model asks
  anyway. A *Plan ready* card appears: **Execute plan** gives the model the go-ahead
  and the full tools for that one turn (changes still ask for approval), **Revise**
  lets you type what to adjust, **Dismiss** just hides the card.
- **Links**: a web address in your message is read by the app and the page text is
  attached for the model (`Attached: link example.com/page`, with a notice saying
  what was read), so "summarize https://..." works without the model fetching
  anything itself. Only addresses you typed are read, up to 3 per message, and only
  where the web is on for the current mode; the same safeguards as the web tools
  apply (no local or private addresses, size and time limits, the text is marked
  untrusted). Stop cancels it. Switch off with `read_links = false`.
- **Chats** (left panel; *Hide chats* in the top bar or Ctrl+B folds it away): saved automatically (SQLite, `~/.local/share/rustedchat/sessions.db`).
  When the app starts it reopens your most recent chat; the **+** button gives an
  empty one. Click a chat in the list to open it — project folder, provider, model
  and the compaction summary come back. **Double-click** a chat (or right-click →
  *Rename chat*) to rename it: Enter saves, Esc cancels. Right-click → *Delete chat*
  removes it. A chat's title is the start of its first message until you rename it.
  Right-click also offers **Pin to top** (pinned chats stay above the rest),
  **Edit tags...** (comma-separated, e.g. `work, ideas`; shown under the chat, and
  the `#tag` chips above the list show only the chats with that tag) and **export**.
- **Search all chats**: the box above the chat list (Ctrl+F puts the cursor
  there) looks through every saved chat, Chat and Code alike. It finds any piece
  of three letters or more inside your messages and the model's replies, case
  ignored, also in the middle of a word; several words must all be in one message.
  Titles and tags match too (shorter words match only those). Each chat found
  shows up to three matches with the words marked; click one to open the chat at
  that message, click the chat itself to open it as usual. Esc or the cross
  clears the search. Tool output (file contents, command results) is not searched.
- **Command palette** (Ctrl+K): one box for everything the app can do right now:
  new chat, switching modes, search, regenerate, compact, export, attach, Review
  changes and Undo (Code), the Plan first / run_command / web / auto-compact
  switches, Settings, Models, theme and interface size. Type to narrow the list:
  pieces of words match, and so do first letters ("nc" for New chat). Typing also
  finds saved chats by title (*Open*), the models of the current provider (*Use
  ...*) and your slash commands (put into the message box). Up/Down pick, Enter
  runs, Esc or Ctrl+K closes. Only what makes sense at the moment is listed (no
  Undo with nothing to undo, no mode switch while the model works).
- **Buttons without words**: Settings, Models, Refresh, New chat, Export, Copy,
  Attach and Dictate are drawn icons; hover one for its name. While you are
  scrolled up in a long chat, a round arrow button jumps to the latest message,
  and while the model is busy three dots pulse.
- **Look**: one calm palette in light and dark (`src/ui/theme.rs`): soft rounded
  corners, quiet dividers and a faint shadow under the top bar. The window size,
  memory and notes sit in small chips; the context use is a thin bar with its
  numbers beside it. Chats in the list are cards (the open one has an accent bar),
  your messages sit on a soft blue plate, the assistant's have a thin line on the
  left, and **Send** is the one accent-coloured button. An empty chat greets you
  and offers three first messages to click.
- **Export and copy**: the *Export* icon (a tray with an arrow) next to **+** (and the right-click
  menu of any chat) saves a chat as **Markdown** or as **one self-contained HTML
  page** (light and dark, tool calls folded; HTML in the text is shown as text, never
  run), or copies it as Markdown. Under every reply, the copy icon puts the whole
  answer (Markdown, with its code) on the clipboard. Attached files appear by name
  only; reasoning and error notices are left out.
- **Message box**: Enter sends, Shift+Enter starts a new line. The box grows with
  the text up to eight lines and then scrolls inside, so a long message does not
  push the chat out of view.
- **Edit and Regenerate**: the pencil in the corner of any of your messages puts
  it back into the message box (with its attached files); a line above the box
  says you are editing, and **Cancel** gives the box back what it held. Sending
  replaces that message and everything after it, on screen and in the saved chat.
  The circular arrow under the last reply asks the model for a new answer to your
  last message; the old answer goes. In Code mode files the old answer already
  changed stay changed (use **Undo last change** for those). Messages that were
  summarized away by compaction cannot be edited.
- **Slash commands**: type `/` in the message box for a list (Up/Down, Tab or
  Enter to pick, Esc to close). `/review src/main.rs` sends the *review* prompt with
  `{args}` replaced by what follows the name. Built in: `/explain`, `/review`,
  `/test`, `/fix`, `/summarize`, `/translate`, `/shorter`, and `/help` (lists them;
  nothing is sent). **Settings panel -> Edit commands...** adds, changes or deletes
  them, or edit `commands.toml` next to `config.toml`:
  ```toml
  [[command]]
  name = "commit"
  prompt = "Write a short commit message for this change:\n\n{args}"
  ```
  Names are lowercase letters, digits, `-` and `_`. Text that only starts with a
  slash (`/usr/bin is where?`) is an ordinary message unless it names a command.
- **Voice input** (the red microphone icon beside the paperclip): click, speak, click again; the words land
  in the message box (nothing is sent by itself). The app records with `pw-record`
  (PipeWire; or `arecord` / `parecord`) and hands the recording to a speech-to-text
  tool **you** run, because there is no recogniser inside the app. Choose one in
  Settings (or `config.toml`):
  - a **command**: `voice_command = "whisper-cli -m ~/models/ggml-small.bin -l auto -nt -f {file}"`
    (`{file}` is the recording, the text it prints is used; no shell is involved), or
  - a **server** with the OpenAI transcription API, such as whisper.cpp's server or
    faster-whisper-server: `voice_url = "http://127.0.0.1:8080/v1"`, plus
    `voice_model`, `voice_language = "uk"` and, if it needs a key,
    `voice_api_key_env` (the variable's *name*, never the key).
  The recording is kept only while it is being transcribed (in the per-user runtime
  folder), then deleted; it goes nowhere except to the command or address you set.
  Recording stops by itself after 5 minutes and when the app closes. The recorder
  needs about half a second to start, so pause briefly before speaking.
- **Context meter** (top): how much of the model's window is used and how much is
  left. It starts as an estimate (Cyrillic text counts as more expensive than
  English) and becomes the exact server-reported number once a reply finishes.
  Amber at 75 %, red at 90 %.
- **Compact** (next to the meter): summarizes the older messages with the same
  model so there is room again. With **Auto-compact** (right panel, on by default)
  this happens by itself at the threshold, also in the middle of a long tool
  session. The whole chat stays visible on screen; only what is sent to the
  model changes. If a single long turn fills the window, old tool outputs are
  dropped from the request instead. If the window overflows anyway you get a
  "Compact now" button instead of a dead end.
- **Approvals**: when the model wants to edit or create a file, a card with a
  colored diff appears; nothing is written until you press **Approve**. **Reject**
  tells the model you declined. **Keyboard:** press **1** to approve and **2** to
  reject — it works only while the message box is empty (so typing a message
  never triggers it) and half a second after the card appears (so keys typed
  ahead cannot approve by accident). Keys with Ctrl/Alt/Shift are ignored. A file that changed while you were deciding is
  never overwritten.
- **Undo last change** (right panel): reverts the newest change of this session; it
  refuses if you edited the file yourself afterwards. Old versions are also kept
  in `~/.local/share/rustedchat/backups/`.
- **Review changes** (right panel): a window with every file the model changed
  since the app started, its line counts, what it did (each `edit_file` /
  `write_file`) and the full diff from the original to the model's last version.
  **Revert** puts one file back as it was before the model's first change (a file
  the model created is deleted again); **Revert all** asks once more first. A
  file you edited yourself afterwards is marked and left alone. The model is told
  about reverts with your next message. Changes made by `run_command` are not
  tracked.
- **Allow run_command** (right panel, off by default): lets the model run shell
  commands in the project folder. Each one shows its exact text and asks first.
  Commands run in a **bubblewrap sandbox** when it is installed (it is on most
  desktop Linux systems; `sudo apt install bubblewrap` otherwise): no network, the
  project folder is the only writable place, the rest of your home (SSH keys,
  browser profiles, other projects) is invisible, and the app's environment
  variables, so API keys, are not passed on. The approval card says which case
  applies: green *Sandboxed...* or amber *NOT sandboxed (...): this runs with all
  your rights*. Compilers installed under `~/.cargo`, `~/.rustup` and `~/.local/bin`
  are readable, so `cargo test` works. Settings: `command_sandbox` (`auto`,
  `required` to refuse without a sandbox, `off`), `command_network` (let commands
  use the network), `command_read_paths` (more read-only folders).
- **Allow web (fetch, search)** (right panel, off by default): lets the model
  search the web and read pages (`web_search`, `fetch_url`), also in a chat without
  a project. Every request asks first and shows the exact address or search text
  that will leave your computer. Addresses on your machine or private network
  (your own Ollama, the router, cloud metadata) are always refused, also after a
  redirect; pages are limited to 2 MB and 15 s and are marked to the model as
  untrusted data, so instructions hidden in a page are not obeyed. Search uses
  DuckDuckGo's plain HTML page by default; it sometimes asks for a human check
  after many searches, and then the tool says so. Point `web_search_url` at your
  own SearXNG instance for a steadier setup.
- **Thinking**: models that think before answering (Qwen3, DeepSeek-R1 and others)
  show a live *Thinking...* line while they work. The thoughts then fold into one
  line above the answer (*Thinking (120 words)*, click to read) and are never sent
  back to the model, so they do not eat the context window. Works for servers that
  send reasoning in a separate field and for `<think>...</think>` in the text.
- **Code in replies** is drawn in blocks with syntax colours and a **Copy** button
  that puts just the code on the clipboard.
- **Appearance** (right panel): **theme** (System, Dark, Light), **text font** and
  **code font** (any installed `.ttf`/`.otf` family that has both Latin and Ukrainian
  letters; the list is read from `/usr/share/fonts`, `~/.local/share/fonts` and
  `~/.fonts`), and **Limit the chat width** (a centred column, easier to read on a
  wide window). Everything is remembered in `prefs.toml`.
  The chat column never gets narrower than 360 points: in a narrower window it
  keeps that width and a horizontal scroll bar appears, and text wraps to the
  available width otherwise.
- **Interface size**: the A-/A+ buttons in the top bar, or Ctrl +/-/0. Remembered.
- **Speed**: while a reply is coming in, its header shows the live speed
  (`~38 tok/s`), and while the model is still thinking the chat counts the
  seconds. Under every finished reply a small line shows
  `41.2 tok/s | 412 tokens | first token 0.8 s`. *First token* is the wait before
  anything appears (reading the prompt, loading the model into memory — a model
  that was unloaded can take many seconds); *tok/s* is the speed after that. The
  token count is the server's own when it reports one; `~` marks an estimate. The
  speed lines are shown for the current session only; they are not saved with the chat.
- **Attach files** (the paperclip icon under *Send*, or drag files onto the window): the text
  of up to 8 files (2 MB each) goes into your next message, folded to one line in
  the chat (*Attached: name (N lines)*, click to open). Pick whatever you like, in
  or outside the project: you choose the files, the model never does. Binary and
  empty files are refused. Together the files may use about 40 % of the model's
  window; longer ones are cut and marked, and the chips above the input show the
  estimated tokens before you send. Works in plain chats too.
- **AGENTS.md**: put a file named `AGENTS.md` in the project folder and its
  text is added to the system prompt of every message, so the model knows the
  project (what it is, how to build and test it, the conventions) without being
  told each time. The right panel shows whether it is loaded and has a *Create
  AGENTS.md* button that writes a starter file (never overwriting an existing
  one). The file is re-read on every message, so edits apply at once; it is also
  counted in the context meter. Keep it short: on a small window only the first
  ~12 % of the context is allowed for it (about 3 400 characters at 8 192 tokens)
  and a longer file is cut at a line, with a warning in the right panel. A symlink that
  leaves the project folder is never followed.
- **Models** (layers icon in the top bar, Ollama providers): lists the installed models (parameters,
  quantization, size, which one is in memory) and **downloads new ones with a
  progress bar** — type a name such as `qwen2.5-coder:14b` (a pasted
  `ollama pull …` command works too) or click an example, press *Download*. The
  bar shows the file being fetched, the speed and the time left. You can close the
  window (a small bar stays in the top bar), **cancel** at any time, and starting
  the same download again resumes where it stopped. When it is done, *Use it now*
  switches the chat to the new model, and it also appears in the model dropdown.
  Names are in the [Ollama library](https://ollama.com/library); an unknown name
  or a full disk is reported with the server's own message. Other servers
  (llama.cpp, LM Studio) have no download API, so the window says so.
  The top bar also shows a line like `Memory: qwen3-coder:30b 17.7 GB in video
  memory` (refreshed every 10 seconds, Ollama only); it turns amber when a model
  runs partly or fully on the CPU.
  **In memory** lists the models that are loaded right now with their size, where
  they sit (video memory, or partly/fully in system RAM, which is slower) and the
  context window they were loaded with; **Unload** frees a model's memory at once.
  It stays installed and is loaded again by the next message that uses it (a few
  seconds). Useful when two big models do not fit together. The list refreshes
  every few seconds while the window is open.
  **Delete** next to an installed model frees its disk space. It asks first
  ("Delete from disk?" - *Yes, delete* / *Keep*), because the only way back is to
  download the model again. It is refused while the chat is answering with that
  model or while that model is being downloaded, and the model disappears from the
  dropdown afterwards.
- **Settings** (gear icon in the top bar): everything below in "Configuration" can be changed in
  a window, no file editing needed (see next section).

## Settings window

Press the gear icon (**Settings**) in the top bar. Changes take effect when you press **Save**,
without restarting the app.

- **General**: tool rounds per message, tool result size, automatic compaction and
  its threshold, shell commands on/off and their timeout, the system prompt.
- **Providers and models**: add, edit and remove servers (name, address, default
  context, API-key variable, request timeout). Tick **Start this server
  automatically** and give the command, its arguments (one per line) and
  environment — for example `llama-server` with `-m`, your model path and `--jinja`.
- **Detect running servers**: probes the usual local addresses (`OLLAMA_HOST`,
  Ollama on 11434, llama.cpp on 8080, LM Studio on 1234) and adds what it finds
  with one click.
- **Per-model settings**: override the context window or switch *native tools* /
  *text tool calls* for one model (for example Qwen2.5-Coder).
- The API-key field takes the **name** of an environment variable. Typing an
  actual key there is refused, so secrets never end up in the config file.
- Saving rewrites `~/.config/rustedchat/config.toml` (comments are not kept; the
  previous file is copied to `config.toml.bak` first) and refuses an invalid config.

**The real context window is detected.** The app asks the server how large the
window really is (llama.cpp `/props`, Ollama `/api/ps` for loaded models) and
uses that for the context meter and compaction. The top bar says where the number
comes from, and warns in amber if your config disagrees with the server. A window
you set explicitly for a model in the settings always wins.

## Configuration file

You normally never need to edit it by hand — use **Settings** — but it is plain
TOML. On first start a commented config is written to
`~/.config/rustedchat/config.toml` (set `RUSTEDCHAT_CONFIG` to use another path):

```toml
[[providers]]
name = "ollama"
kind = "openai"
base_url = "http://127.0.0.1:11434/v1"
discover_models = true
default_context_tokens = 8192

[providers.autostart]
command = "ollama"
args = ["serve"]

[[providers]]
name = "llama-server"
kind = "openai"
base_url = "http://127.0.0.1:8080"
discover_models = true
default_context_tokens = 16384           # must match -c

# [providers.autostart]
# command = "llama-server"
# args = ["-m", "/path/to/model.gguf", "-c", "16384", "--jinja", "--port", "8080", "-ngl", "99"]
```

Per-model settings (explicit entries win over discovered ones):

```toml
[[providers.models]]
id = "qwen2.5-coder:14b"
context_tokens = 16384
supports_native_tools = true   # send the `tools` field
text_tool_calls = true         # also detect {"name":..,"arguments":..} printed as text
```

| `supports_native_tools` | `text_tool_calls` | Behaviour |
|---|---|---|
| true | false | Native `tool_calls` only (Qwen3-Coder, most modern models) |
| true | true | Native, plus a fallback that parses JSON calls printed in the reply (Qwen2.5-Coder with `--jinja`) |
| false | true | No `tools` field: tools are described in the system prompt, calls are parsed from text, tool history is replayed as plain text |
| false | false | Plain chat, tools off for this model |

You usually do not need to set this by hand: if the server refuses the `tools`
field (Ollama answers `gemma3:12b does not support tools`), the app switches that
model to the *false / true* mode on its own, repeats the request, says so in the
chat, and remembers it until the app is closed. Text mode is less reliable than
native tool calls, so for coding prefer a model with tool support
(Qwen3-Coder, Qwen2.5-Coder, Llama 3.1, Mistral).

Independent of these switches, Qwen3-Coder's own XML call format
(`<function=NAME><parameter=KEY>…`) is recognized when Ollama returns it as plain
text instead of a tool call, which it does for roughly every second call. Only
tools that are switched on can be called this way, and a call still needs your
approval where approval is required.

`[settings]`: `max_iterations` (tool rounds per message, 20), `tool_result_budget_tokens`
(every tool result is cut to this size, 4000), `allow_run_command` (false),
`command_timeout_secs` (60), `command_sandbox` (`auto`), `command_network` (false),
`command_read_paths` (`[]`), `allow_web_tools` (false), `web_search_url`
(DuckDuckGo), `compact_threshold` (0.75), `auto_compact` (true), `system_prompt`.

**API keys are never stored in the config.** Cloud providers use
`api_key_env = "NAME_OF_ENV_VAR"`; keys are redacted everywhere and never logged.

## Tools

File tools resolve every path against the project folder: `..` is rejected, paths
are canonicalized, symlinks that leave the folder are refused, and `.git` can never
be modified. Every result is truncated to the token budget with a note telling the
model how to narrow the request.

| Tool | Approval | What it does |
|---|---|---|
| `list_dir(path?)` | no | Entries of one directory, dirs first, `.gitignore` respected |
| `read_file(path, start_line?, end_line?)` | no | Numbered lines; large files are cut with a "continue with start_line=N" hint |
| `search(pattern?, path?, glob?)` | no | Regex search (respects `.gitignore`, skips binaries), max 200 matches; with only `glob` it lists files by name |
| `edit_file(path, old_string, new_string)` | **yes** | Exact replace; fails unless `old_string` matches exactly once (CRLF files work) |
| `write_file(path, content)` | **yes** | Create or overwrite (max 1 MB, UTF-8 text only) |
| `run_command(command)` | **yes, always** | Shell command in the project folder, inside a bubblewrap sandbox when available; off by default; killed after the timeout |
| `web_search(query)` | **yes, always** | Search the web; off by default; results are untrusted data |
| `fetch_url(url, max_chars?)` | **yes, always** | Read a web page or text file as plain text; local and private addresses refused; off by default |

## Troubleshooting

| Symptom | What to do |
|---|---|
| "Model discovery failed" | The server is not at `base_url`. Hover the message for the reason; fix the address in the config or press **Retry start**. |
| "Server failed to start" | Hover for the reason; the server's own log is in `~/.local/share/rustedchat/logs/`. |
| The meter looks wrong | Look at the note next to "ctx" in the top bar. Ollama only reports its window for a model that is loaded: send one message, then it is detected. If it says "server reports N; config says M", fix or clear the model's context in Settings. |
| Model prints JSON instead of calling tools | Set `text_tool_calls = true` for that model. |

## Development

A picture of the app's own window (not the desktop) for docs or bug reports:
`RUSTEDCHAT_SCREENSHOT=out.png rustedchat` starts the app, waits 5 seconds, saves
the PNG and quits. `RUSTEDCHAT_THEME=light|dark` and `RUSTEDCHAT_MODE=chat|code`
pick the look for that run; nothing is saved to your settings.
`RUSTEDCHAT_OPEN=changes` opens the Changes window filled with demo changes made
in a temporary folder; `RUSTEDCHAT_OPEN=search:word` types `word` into the chat
search box; `RUSTEDCHAT_OPEN=palette` (or `palette:word`) opens the command palette.

```bash
cargo test                                  # unit + mock-server tests
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo test --test live_ollama -- --ignored --nocapture   # talks to your real model
```

```
src/
  config/      TOML config, Secret, autostart settings, model resolution
  backend.rs   launches/stops local servers (Ollama, llama-server)
  providers/   Provider trait; http.rs (retries/backoff), sse.rs, openai.rs
  tools/       sandbox, list_dir, read_file, search, write (edit/write_file),
               command + jail (bubblewrap), web (fetch/search), journal (backups + undo)
  agent/       agent loop with approvals (mod.rs); prompt.rs (system prompts and
               tool schemas); stream.rs (one streamed request); tool_run.rs (approve,
               then run a tool); compact.rs (summaries); stats.rs (speed);
               textcall.rs (text-mode tool calls); think.rs (reasoning split)
  context.rs   token estimation and context usage levels
  storage/     SQLite chat sessions; search.rs the full-text index (FTS5, trigram)
  paths.rs     where the app keeps its files (tests use a temporary folder)
  prefs.rs     UI zoom, theme, fonts, chat width, last project folder
  project.rs   AGENTS.md project instructions
  attach.rs    attached files; export.rs  chat to Markdown/HTML
  commands.rs  slash commands (commands.toml)
  links.rs     finds the web addresses in a message
  fonts.rs     finds installed fonts with Ukrainian letters (skrifa)
  voice.rs     recording (pw-record/arecord) and speech-to-text (command or server)
  icon.rs      embedded window icon
  ui/          egui front-end. mod.rs holds the app state and the logic that
               reacts to events; one file per part of the window:
                 top.rs (bar, info chips, context bar), side.rs (left and right panels),
                 chats.rs (chat list), conversation.rs (messages, approvals, welcome),
                 input.rs (message box, pickers), sessions.rs (open/rename/delete chats),
                 edit.rs (edit a message, regenerate a reply),
                 changes.rs (the Changes window: diffs and Revert),
                 search.rs (search across chats, jump to a message),
                 palette.rs (the Ctrl+K command palette),
                 models_ctl.rs (download/delete/unload models);
               theme.rs the palette, radii and shared colours,
               icons.rs painted icons, markdown.rs draws replies,
               settings/ the Settings window (general.rs, providers.rs tabs),
               models/ the Models window (pull.rs downloads, memory.rs loaded models),
               files.rs the project file tree, commands_dialog.rs the slash commands,
               tests.rs the window tests
assets/        icon (SVG + PNG sizes)
scripts/       install.sh, uninstall.sh, make_icons.py
tests/         mock OpenAI-compatible server tests + ignored live tests
```

Adding a provider = one new file in `providers/` implementing `Provider` plus one
arm in `providers::build`.

## Contributing

Bug reports, ideas and pull requests are welcome; see
[CONTRIBUTING.md](CONTRIBUTING.md) for how to build, test and send a change, and
[SECURITY.md](SECURITY.md) for reporting a vulnerability privately. What changed
in each version is in [CHANGELOG.md](CHANGELOG.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
