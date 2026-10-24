---
name: tui
description: Rules for building and polishing `patchbay tui` (pb-tui, ratatui) - layout, keys and help, empty and error states, narrow terminals, colour, and how to test and drive it.
user-invocable: false
paths:
  - crates/pb-tui/**
---

# TUI conventions

The goal is a TUI we drive our own work with, every day. Drivable beats pretty: a missing key, a blank pane or a broken layout costs more than a plain colour. Ship the usable version, then polish from real use.

## Before you start

- Read the issue, then `crates/pb-tui/src/view.rs` (state and keys) and `render.rs` (drawing). The view is pure: keys in, `View` out, calls as values. Keep it that way; `shell.rs` is the only part that does I/O.
- Run it (see Driving) and look at the screen you are changing at 80×24 before you change it.

## Layout

- One header line: where you are (`patchbay ▸ alpha`), the daemon state, and `? help`.
- Master on the left, detail on the right: the patch list or a patch's steps on the left, the selected thing's detail on the right. Under about 100 columns, stack them or show only the focused one; never squeeze both into unreadable columns.
- A one-line summary under or above a list (`3 patches · 1 running · 1 needs you`), so a glance says what matters.
- Detail as labelled sections: a dim `── ASK ──` rule, then `label:  value` rows with the labels dim and aligned.
- The focused pane is obvious (border or title colour, and the `▶` row marker); one selection per pane.

## Keys and help

- One table of keys per screen and pane is the only source for the footer and for `?` help. Never write the same key list twice by hand: a key that exists without a footer or help entry is a bug.
- The footer shows the focused pane's keys, most used first, and always ends with `? help · q quit` (or `Esc back`). If it does not fit, drop keys from the end, not `?`.
- Same key, same meaning on every screen: `j`/`k` and arrows move, `Enter` opens, `Esc` goes back, `Tab` changes pane, `q` quits, `?` help. A screen-specific key never reuses a global one.
- Keys that cannot act right now (nothing selected, wrong state) are absent from the footer, or shown dim; pressing one says why on the status line instead of doing nothing silently.

## States

- Nothing is ever blank without saying why and what to do next: no patches → how to start one (`patchbay start …`); no asks → "nothing needs you"; output not yet available → why.
- Errors say what happened and the key or command that fixes it: daemon down → how to start it; reconnecting → a visible `reconnecting…` in the header, the last data kept on screen, dimmed; stuck patch → the reason and its keys.
- A refused or failed call shows on the status line until the next key, never only in a log.

## Narrow terminals and long text

- Works at 80×24. Test that size and a wide one.
- Long names, paths and outputs truncate with `…` (keep the end of a path, the start of a name); they never wrap the layout or push the footer off screen.
- Tables drop low-value columns by priority when narrow instead of shrinking every column.

## Colour and glyphs

- Colour by meaning, not by hue: one small set of named styles in `render.rs` (ok, attention, error, dim, accent, selection) used everywhere; no `Color::Yellow` scattered through draw code.
- State never by colour alone: pair it with a glyph or word (`● running`, `◆ needs you`, `× failed`, `○ paused`), so it reads in `NO_COLOR` and in a screenshot.
- Respect `NO_COLOR`; the default terminal background, never a painted one.

## Words

Patch, Step, Run, Ask, Workdir, Handoff, Terminal: the words in `VOCABULARY.md`, on screen as in code.

## Tests

- Tests come first. Keys and state in `view.rs` tests; screens as `insta` snapshots in `render.rs` at 80×24, plus a wide size when the layout changes with width.
- Each empty, error and reconnecting state gets a snapshot.
- A test that every key a screen handles appears in its footer or help.

## Driving

Check the real thing, not just snapshots: run `patchbay tui` in a detached tmux session against a real daemon (`tmux new -d -s tui -x 80 -y 24 …`, `tmux send-keys`, `tmux capture-pane -p`). Walk the screens you touched, resize to 80×24 and wide, stop and restart the daemon while it runs. Do it yourself; don't hand the owner steps.
