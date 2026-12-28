---
name: build
description: Implement a Patchbay issue's .work/plan.md test-first in its worktree - red tests, then green, then refactor - and write the .work/build.md handoff. Second stage of /ship.
disable-model-invocation: true
---

# build

## Input

- The issue's worktree: the path you were given, or the current directory. `.work/plan.md` there. Missing: stop and say so.
- The branch must not be `main`.

## Steps

1. **Red.** Write the plan's acceptance tests under their exact names, then its extra tests. Add only the scaffolding they need to compile: signatures whose bodies are `todo!()`. Run `cargo nextest run -p <crate>`. Every new test must fail for the reason it names (a `todo!` or a wrong value), not a compile error. Commit `test(<crate>): red tests for <behaviour>` with `Refs #<n>`. `cargo xtask tests-first` (in `just lint` and CI) checks the order: this commit may touch `src/` only with tests and `todo!()` stubs; real code comes in later commits.
2. **Green.** Work through the plan's tasks in order with the least code that passes. Commit each one: `feat(<crate>): <what>`.
3. Never edit, skip or weaken a test to make it pass. If a test looks wrong, stop and explain why.
4. **Refactor** with the tests green: names from the domain, small functions, narrow `pub`.
5. `just gate` (lint, then the tests changed since the last pass) must pass. Fix every warning.
6. Write the handoff (below).

UI work in `pb-ui`, `pb-term`, `pb-theme` or `design/` first reads `.claude/skills/gpui/SKILL.md` and follows it.

## Test style

- Unit tests next to the code in `#[cfg(test)] mod tests`; cross-crate or I/O tests in `tests/`.
- One behaviour per test; arrange / act / assert separated by blank lines.
- Decider tests use the given/when/then helper: given events, when command, then events.
- `proptest` for validation rules, `insta` for protocol JSON and TOML round-trips.
- Fakes from the adapter crate's `fake` feature, never mocks of `pb-core`.
- No sleeps or wall-clock time; inject a clock.

## Rules that matter most here

- `pb-core` stays pure: no I/O, no clock, no random IDs. Time and IDs arrive in commands.
- `thiserror` in libraries, `anyhow` only in binaries and tools. No `unwrap`/`expect` outside tests.
- No new internal dependency edge unless the plan says so and `deps.rs` + `ARCHITECTURE.md` change together.
- Never edit generated files; change the input and run `just gen`.
- Plain Rust over clever generics or lifetime tricks; the maintainer is learning Rust.

## Handoff

When `$PATCHBAY_HANDOFF` is set, the run is a Patchbay patch: write the same text to that file too, before you report. Patchbay reads only that file, and a run without it stops on a `no handoff` ask.

Write `.work/build.md` (overwrite):

```markdown
## What I did
## Decisions and why
## Known gaps
## For the next step
Where qa and inspect should look hardest.
```

## Never

- Run every command in the foreground. Never start a background job or use Monitor: a stage run ends with its turn and gets no notifications, so the stage would stop on a `no handoff` ask.
- Read `.work/logs/`: the runner's transcripts, for humans only. Hand over through the `.work/*.md` reports.
- Push or open a PR.
- Add scope beyond `plan.md`.
- Skip the red step.
- Commit `.work/`.
