# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0] - unreleased

The first public version.

### Added

- Chat with local and OpenAI-compatible servers (Ollama, llama.cpp
  `llama-server`, LM Studio and others), with streaming, reasoning shown apart,
  and tokens per second.
- Two modes: **Chat** (a plain conversation; the web is the only tool) and
  **Code** (work on a project folder).
- Agent tools in Code mode: list, read, search, edit and write files, run
  commands (in a bubblewrap sandbox when available), fetch pages and search the
  web. Every change and command asks for approval; changes show a diff.
- Undo the last change, and a **Changes** window with every file the model
  changed, its diff, and Revert per file or for all.
- Plan first: the model proposes a plan before it may change anything.
- Starting and stopping the model server (Ollama, llama.cpp); downloading,
  deleting and unloading Ollama models; the real context window detected from
  the server.
- A context meter and automatic summarizing of older messages for small context
  windows.
- Saved chats (SQLite) with pinning, tags, rename, export to Markdown or HTML,
  full-text search across all chats (Ctrl+F) and jumping to the match.
- Edit any of your messages or regenerate the last reply.
- A command palette (Ctrl+K) for commands, chats, models and slash commands.
- `AGENTS.md` project instructions, slash commands, attached files, links in a
  message read automatically.
- Voice input through a speech-to-text command or server of your choice.
- Settings window, light and dark themes, interface size, any installed font,
  chat width limit.

[Unreleased]: https://github.com/hrushevsky/RustedChat/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/hrushevsky/RustedChat/releases/tag/v0.1.0
