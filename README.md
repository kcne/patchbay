# Patchbay

[![CI](https://github.com/kcne/patchbay/actions/workflows/ci.yml/badge.svg)](https://github.com/kcne/patchbay/actions/workflows/ci.yml)

Run coding agents in parallel, each in its own git worktree, and come back only when one needs you.

Patchbay is a local-first tool for macOS. You give it a brief; it creates a **patch** with its own workdir and runs it as one agent session, or through a **workflow** you design as a graph of steps. Questions, permissions and decisions from every patch land in one **ask queue**.

You control it from [a native app](#the-app) or from the terminal (`patchbay tui` and the CLI). All of them talk to the same daemon, so a patch started in one shows up in the others.

> [!WARNING]
> Patchbay is early (`0.0.0`, no releases). Commands, file formats and stored data change without migration.

## What works

- A daemon (`patchbayd`) that runs patches and keeps their event log
- A CLI and a full-screen terminal UI (`patchbay tui`)
- Claude Code as the harness
- Workflows in `.patchbay/workflows/*.toml`; this repo's own are good examples
- A [native app](#the-app) (GPUI), still in development

Codex and ACP agents are planned.

## Requirements

- macOS
- [Claude Code](https://claude.com/claude-code), installed and signed in
- git
- [rustup](https://rustup.rs), to build from source; the toolchain is pinned in `rust-toolchain.toml`

Agents run on your machine with your user's access, and use your own Claude Code account.

## Install

```sh
git clone https://github.com/kcne/patchbay
cd patchbay
cargo install --locked --path crates/pb-daemon
cargo install --locked --path crates/pb-cli
```

This puts `patchbayd` and `patchbay` in `~/.cargo/bin`. The daemon starts on first use.

## The app

The app is where you run patches and watch them. It is still in development and has no packaged download, so you run it from your clone, after the install steps above. It needs an Apple silicon Mac.

```sh
cargo xtask vt                                   # downloads the terminal library, libghostty-vt
cargo run --locked -p pb-ui --bin patchbay-app
```

With [just](https://github.com/casey/just), `just ui` does both.

The first build takes several minutes. The app starts the daemon if none is running.

| Where | What you do there |
| --- | --- |
| **Patches** (left) | See every patch and its state. `⌘N` starts one: pick the repo, write the brief, choose one session or a workflow, and how much it may do on its own. `⌘P` searches |
| **Patch page** (centre) | Talk to the patch's **Conductor**, its own chat, in a real terminal. `⌘T` adds a shell tab, `⌘⇧E` leaves the terminal |
| **Asks** (right) | Answer questions, permissions and decisions from every patch. `⌘K` shows the queue |
| **Review page** | Read the diff and the handoffs, comment on lines, approve or ask for changes |
| **Main Conductor** (pinned above the patches) | One chat that can act on any patch |

**View** in the menu bar adds widgets, resets the layout and switches between the dark and light themes.

## Quick start

From the repo you want to work on:

```sh
patchbay start "add a --json flag to the export command"   # one Claude Code session
patchbay start ship-light "#12"                            # or a workflow from .patchbay/workflows/
patchbay status                                            # open patches and their asks
patchbay tui                                               # the same, live
patchbay answer <patch> continue                           # answer an ask
```

`patchbay help <command>` describes the rest.

## Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md): decisions, protocol, engine and formats
- [VOCABULARY.md](VOCABULARY.md): what each Patchbay word means
- [docs/protocol.md](docs/protocol.md): the daemon's JSON-RPC protocol

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). To report a vulnerability, see [SECURITY.md](SECURITY.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
