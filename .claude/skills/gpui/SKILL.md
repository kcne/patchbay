---
name: gpui
description: Rules for building Patchbay UI in GPUI on gpui-component (pb-ui, pb-term, pb-theme) - components, views and the gallery, styled only through pb-theme tokens.
user-invocable: false
paths:
  - crates/pb-ui/**
  - crates/pb-term/**
  - crates/pb-theme/**
  - design/**
---

# GPUI conventions

## Before you start

- Read the issue's Design section and the design system reference it links. Each component issue gives the component's rules, its props (which become the Rust builder API) and its tokens.
- Read the existing components in `pb-ui`.
- Check gpui-component first. Build on its dock, virtual table, list, select, input and code editor instead of writing your own.

## Rules

- Styling only through `pb-theme` tokens: no literal colours, sizes, radii or fonts in `pb-ui` or `pb-term`. A missing token means a change to `design/tokens.json` and `just gen`, not a literal.
- Entities hold view state only. Domain state arrives over RPC subscriptions via the view-model store; the UI never reads files or the database.
- Props become a builder: `Chip::new(label).tone(Tone::NeedsYou).selected(true)`.
- Keyboard paths from `ARCHITECTURE.md` § UI and theme work without a mouse.
- Every ported component gets a gallery entry showing each state in both themes; compare it against the design system preview.

## Tests

Tests come first, like everywhere else: view-model logic and keyboard paths with `TestAppContext`, `insta` snapshots of view models.

Finish with `just lint`, `just test-touched`, `just gallery`, and screenshots of the gallery entry in dark and light for the PR.

## Look and feel: Instrument

Flat and matte, like Teenage Engineering or Elektron hardware, in Catppuccin (Mocha dark, Latte light). Token names are in `design/tokens.json`.

- Flat panels, no shadows (only the float elevation on menus and dialogs). Hairlines (`line`) separate regions; no boxes inside boxes.
- One filled key per region (`key-fill-*`, text-1 on ground); all other keys sit on `bg-raised`.
- LEDs (`size-led`) and meters (`meter-on` / `meter-off`) are the only ornament.
- JetBrains Mono only for machine text (numbers, ids, paths, times, the terminal); everything else in the system font. Importance comes from weight and grey (`text-1` to `text-3`), not size.
- Corners: 0 on docked panels, 3 px on keys, rows, chips, graph steps and code boxes, 4 px on the repo button, menus and dialogs, round only for LEDs.
- Amber (`needs-you`) means "needs you now" and nothing else. Quiet states (queued, waiting) use `text-3`.
- A patch's identity colour is `id-<number mod 7>`, a hint; the patch number is the cue.
- The terminal looks like the person's Ghostty: `term-*` tokens, 13 px mono.

Layout, left to right:

- **Title bar** (40 px): counts, Claude usage.
- **Patch list**: grouped Needs you / Running / Stuck / Waiting / Finished (the patch statuses of `VOCABULARY.md`, D32); stuck in the `failed` colour.
- **Patch page** (centre): header with Pop out ⌘O, a 300 px workflow graph panel, the terminal.
- **Right rail**: the next ask with Allow ⏎ / Deny ⎋, the patch's facts, its runs.
