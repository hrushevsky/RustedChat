# Contributing to RustedChat

Thank you for helping. This file says how to build the project, what the checks
are and what a good change looks like.

## Before you start

- For a bug, open an issue with the steps to reproduce it, what you expected and
  what happened. The app can save a picture of its own window (see
  *Development* in the README), which often says more than a description.
- For a larger feature, open an issue first so we can agree on the shape before
  you spend time on it.
- The app is **Linux only** for now. Changes that make it work elsewhere are
  welcome, but they must not break Linux.

## Building

You need Rust (via [rustup](https://rustup.rs)), a C compiler (`build-essential`
on Debian/Ubuntu; SQLite is compiled from source) and `git`. The Rust version is
pinned in `rust-toolchain.toml`; rustup installs it on the first `cargo` command.

```bash
cargo build
cargo run
```

## The checks

CI runs exactly these; please run them before you open a pull request:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Tests that need a real model server or a microphone are `#[ignore]`d. With a
local Ollama running, `cargo test --test live_ollama -- --ignored --nocapture`
exercises the whole agent against a real model.

The window is tested headless: tests in `src/ui/tests.rs` draw frames with egui,
find buttons by their accessible names and click them. A change to the interface
usually comes with such a test.

## Style

- Code, comments, docs and messages in the app are in plain English. Prefer the
  words a user would use ("the model changed 3 files") over internal terms.
- Keep modules small and focused; the README's *Development* section shows where
  things live. One file per part of the window under `src/ui/`.
- Icons are painted (`src/ui/icons.rs`), not font glyphs, so they look the same
  everywhere; avoid unusual Unicode symbols in interface text.
- API keys are never stored: the config holds the *name* of an environment
  variable.
- No `unwrap()` on anything that can fail at run time; show the user what went
  wrong and what to do.

## Pull requests

- One topic per pull request, with a short description of what changes for the
  user and how you checked it.
- Add an entry under `## [Unreleased]` in `CHANGELOG.md` for anything a user
  would notice.
- By submitting a contribution you agree that it is dual licensed under MIT OR
  Apache-2.0, like the rest of the project.
