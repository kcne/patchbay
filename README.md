# Patchbay

[![CI](https://github.com/kcne/patchbay/actions/workflows/ci.yml/badge.svg)](https://github.com/kcne/patchbay/actions/workflows/ci.yml)

Run coding agents in parallel, each in its own git worktree, and come back only when one needs you.

Patchbay is a local-first tool for macOS. You give it a brief; it creates a **patch** with its own workdir and runs it as one agent session, or through a **workflow** you design as a graph of steps. Questions, permissions and decisions from every patch land in one **ask queue**.

> [!WARNING]
> Patchbay is early (`0.0.0`, no releases). Commands, file formats and stored data change without migration.

## What works

- A daemon (`patchbayd`) that runs patches and keeps their event log
- A CLI and a full-screen terminal UI (`patchbay tui`)
- Claude Code as the harness
- Workflows in `.patchbay/workflows/*.toml`; this repo's own are good examples
- A native app (GPUI), still in development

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

## Quick start

From the repo you want to work on:

```sh
patchbay start "add a --json flag to the export command"   # one Claude Code session
patchbay start ship-light "#12"                            # or a workflow from .patchbay/workflows/
patchbay status                                            # open patches and their asks
patchbay tui                                               # the same, live
patchbay answer <patch> continue                           # answer an ask
```

`patchbay help <command>` describes the rest. To run the app from the source tree, use `just ui` (needs [just](https://github.com/casey/just)).

## Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md): decisions, protocol, engine and formats
- [VOCABULARY.md](VOCABULARY.md): what each Patchbay word means
- [docs/protocol.md](docs/protocol.md): the daemon's JSON-RPC protocol

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). To report a vulnerability, see [SECURITY.md](SECURITY.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
