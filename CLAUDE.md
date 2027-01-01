# Patchbay

Patchbay is a local-first macOS app for running coding agents (Claude Code, Codex, ACP agents) in parallel, each patch in its own workdir (a git worktree by default), as one agent session or through a workflow designed as a graph. A human comes back only when an agent needs them, through one ask queue.

`ARCHITECTURE.md` is the source of truth: decisions (D1–D47), protocol, engine, formats. Read the sections your issue references before you start. Change a decision by editing its row there, in the same PR. The plan lives in GitHub issues of `kcne/patchbay`; every issue is self-contained. Detailed issues exist only for the current and next epic (D33).

`VOCABULARY.md` names every Patchbay concept (D32). Use its words in code, tests, docs and issues, and never a word from its retired list. A new concept gets its entry there in the same PR.

## Crates

| Crate | Job | May depend on |
| --- | --- | --- |
| `pb-core` | Domain types, workflow model + validation, decider, autonomy rules. No I/O, async, GPUI or SQLite. | nothing internal |
| `pb-proto` | JSON-RPC types, JSON Schema, protocol version | `pb-core` |
| `pb-store` | SQLite event log, projections, migrations, upcasters | `pb-core` |
| `pb-git` | Workdirs (worktree, copy, dir), branches, diffs, restore points; shells out to `git` | `pb-core` |
| `pb-pty` | Terminals in PTYs (`TerminalHost`), recorder | `pb-core` |
| `pb-harness` | Claude Code / Codex / ACP adapters | `pb-core`, `pb-proto` |
| `pb-devices` | Device manifests, device package script runner | `pb-core` |
| `pb-daemon` | `patchbayd`: RPC server, patch actors, wiring | every library crate except `pb-ui`, `pb-term`, `pb-theme` |
| `pb-client` | The daemon connection the CLI, TUI and app share: calls, events, reconnect | `pb-proto` |
| `pb-tui` | `patchbay tui`: patches and ask queue, live, in a terminal; `patchbay attach`'s terminal passthrough | `pb-proto`, `pb-client` |
| `pb-cli` | `patchbay`: hook, statusline, init, start, status, watch, asks, answer, tui, report, attach, export; `mcp` from v0.1 | `pb-proto`, `pb-harness`, `pb-client`, `pb-tui` |
| `pb-theme` | Generated from `design/tokens.json` | nothing internal |
| `pb-term` | `libghostty-vt` → GPUI element | `pb-theme` |
| `pb-ui` | Patchbay.app (bin `patchbay-app`). Talks only RPC, through two daemon connections `pb-client` holds: one for typing and resizes, one for the rest. | `pb-proto`, `pb-client`, `pb-theme`, `pb-term` |

Tools: `tools/fake-agent`, `tools/mock-anthropic`, `tools/mock-daemon`, `tools/tokens2rust`, and `tools/xtask` (repo checks).

**Dependency rule.** The "May depend on" column is enforced by `cargo xtask check-deps` (rules in `tools/xtask/src/deps.rs`). Adding an edge means editing that file and § Crates in `ARCHITECTURE.md` in the same PR, with a reason. Ports live with their adapters: each adapter crate defines its trait and an in-memory fake behind a `fake` feature (D21).

## Commands

| Command | Does |
| --- | --- |
| `just test` | nextest for the whole workspace |
| `just test-touched` | nextest for crates changed vs `origin/main`, plus their dependents; a changed `tests/<name>.rs` runs only its binary. `pb-daemon`'s integration tests run only for changed files: CI runs them all |
| `just test-since-green` | the same, but only for what changed since the last passing run in this worktree (what `just gate` runs) |
| `just gate` | `lint`, then `test-since-green`, once per tree; fails on a changed locked test (`cargo xtask lock`) |
| `just lint` | fmt, clippy `-D warnings`, dependency rule, licences, cargo-deny, cargo-machete |
| `just ledger` | A row per run of this repo's patches (time, outcome, tokens, meta-harness version) in the main checkout's `.ledger/runs.jsonl` |
| `just gen` | Regenerate `pb-theme` and `schema/` |
| `just vt` | Download the pinned, prebuilt libghostty-vt into `target/vt` (no Zig needed); `pb-term` and what depends on it build only with it |
| `just ui` / `just gallery` | Run the app / the component gallery |
| `just e2e` | Real Claude Code against `mock-anthropic` |
| `cargo check -p <crate>` | Fast feedback on one crate |

Hooks in `.claude/settings.json`: a workflow step or `ship` stage cannot merge a PR or push to `main`; every `.rs` edit runs `cargo check -p <crate>`; stopping runs `just gate` and blocks on failures.

CI is where the full suite runs. A daemon test makes a program with `script()` or `program::write`, never with its own execute bit: macOS scans each new one, one at a time.

## How to work an issue

One issue = one crate (two at most), one behaviour, about 400–1000 lines including tests. One PR per issue, and at most ten open PRs at a time (lanes: `ARCHITECTURE.md` § Milestones, v0.1).

`/ship <n>` takes an issue to a PR. It plans with you, then `just ship-stages <n>` (`cargo xtask ship`) runs each later stage as a fresh headless `claude -p` in the issue's worktree:

| Stage | Does | Writes |
| --- | --- | --- |
| `/plan` | Reads the issue, explains the behaviour, interviews you on domain edge cases and open decisions with their trade-offs, creates the worktree | `.work/plan.md` |
| `/build` | Red tests first, under the issue's names; then the least code that passes; refactor; `just gate` | commits, `.work/build.md` |
| `/qa` | Fresh context. Attacks the domain's invariants with tests, uncommitted; failing ones `#[ignore = "qa: …"]` | `.work/qa.md` |
| `/inspect` | Fresh context. Reviews the diff and its design against the issue, the next issues, this file, `ARCHITECTURE.md` and `VOCABULARY.md`. Read-only | `.work/inspect.md` |
| `/resolve` | Fixes the qa and inspect findings, gets `just gate` green, opens the PR and gets CI green. Big fixes go back through qa and inspect first | commits, PR |

`/autoship <n>` does the same without the interview: it takes the recommended answer to each open decision, asks you only for the ones that are yours (stored formats, decision rows, new edges, lost work, splits, unclear calls), and comments its choices on the PR.

Stages hand over only through `.work/` in the worktree (git-ignored), never through a shared conversation. You can run any stage by hand from a session in the worktree. Worktrees live in `.worktrees/<n>-<slug>`: `just wt-new <n>` makes one from `origin/main`, `just wt-done <n>` removes it after the merge.

## PR checklist

- [ ] Tests came first; the issue's acceptance tests exist under their names. (CI fails a PR that changes `src/` without tests unless labelled `no-tests-needed`.)
- [ ] One issue per PR; nothing from "Out of scope".
- [ ] `just gate` passes and CI is green.
- [ ] No new internal dependency edge, or `deps.rs` and `ARCHITECTURE.md` updated together.
- [ ] Public enums are `#[non_exhaustive]`; protocol/schema snapshots updated with `cargo insta review` when they change on purpose.
- [ ] UI changes: screenshots in both themes, and the gallery entry.

## CUPID (the review checklist)

- **Composable**: small crates, narrow `pub` surfaces. Make it `pub` only when another crate needs it.
- **Unix**: one job per crate and per CLI subcommand.
- **Predictable**: the engine is deterministic; time and IDs come in through commands. Tests are the spec.
- **Idiomatic**: rustfmt, `clippy -D warnings`.
- **Domain-based**: the words in `VOCABULARY.md`: Patch, Workdir, Phase, Step, Edge, Run, Terminal, Lane, Handoff, Ask, Device, Harness… Never `Manager`, `Handler`, `Util`, `Helper`.

## Rust conventions

- Edition 2024; toolchain pinned in `rust-toolchain.toml`. Exact versions for GPUI crates (`gpui-component =1.2.0`); add dependencies through `[workspace.dependencies]`.
- Errors: `thiserror` in libraries, `anyhow` only in binaries and tools. No `unwrap`/`expect` outside tests (clippy denies them); return errors with `?`.
- Functional core, imperative shell: `pb-core` is pure. The decider is `decide(state, cmd) -> Result<Vec<Event>>`, `evolve(state, event) -> state` and `wants(state) -> Vec<Want>`; it never calls I/O, and effects are wants the daemon makes true, never stored events.
- Actors over locks: one Tokio task per patch owns its state; talk to it through channels. No `Arc<Mutex<…>>` around domain state.
- Types that rule out bugs: newtype IDs (`PatchId(Uuid)`), typestate lifecycles, parse don't validate.
- Events carry `type` and `v`. Until a release promises to read older logs, change a stored event's shape in place: no new version, no upcaster. After that, never change one; add a version and an upcaster in `pb-store`.
- Prefer plain, readable code: owned values and `.clone()` over lifetime puzzles, small functions, comments that say why.
- Logging with `tracing`: spans `patch{id}` > `run{key}`, nested like the run tree.

## GPUI conventions

The `gpui` skill holds them; it loads on its own when you touch `pb-ui`, `pb-term`, `pb-theme` or `design/`. In short: build on gpui-component, entities hold view state only, style only through `pb-theme` tokens.

## Reading the code

Every turn re-reads the whole conversation, so what you read stays a cost until the session ends.

- `grep -n` first, then `sed -n '<from>,<to>p'` the lines you need. Never `cat` a file over about 300 lines.
- Don't re-read a file you've read this session unless it changed.
- Keep command output short: `| tail -20`, `just test-touched` over `just test`, `git status -s`.

## Never

- Edit generated files: `crates/pb-theme/src/generated/`, `schema/`, `docs/protocol.md`. Change the input and run `just gen`.
- Edit `~/.claude` or anything outside the repo and its worktrees.
- Add markdown files beyond `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `ARCHITECTURE.md`, `VOCABULARY.md`, `CLAUDE.md` and `.claude/skills/*/SKILL.md` and `plugin/commands/*.md` (D26). Document code with rustdoc, formats with JSON Schema.
- Skip or weaken a test, a lint or a hook to get green.
