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
- Props become a builder: `Chip::new(label).tone(Tone::Attention).selected(true)`.
- Keyboard paths from `ARCHITECTURE.md` § UI and theme work without a mouse.
- Every ported component gets a gallery entry showing each state in both themes; compare it against the design system preview.

## Tests

Tests come first, like everywhere else: view-model logic and keyboard paths with `TestAppContext`, `insta` snapshots of view models.

Finish with `just lint`, `just test-touched`, `just gallery`, and screenshots of the gallery entry in dark and light for the PR.
