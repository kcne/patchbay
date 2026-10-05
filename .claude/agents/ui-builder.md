---
name: ui-builder
description: Builds Patchbay UI in GPUI on gpui-component (pb-ui, pb-term, pb-theme): components, views and the gallery. Styles only through pb-theme tokens.
tools: Read, Grep, Glob, Edit, Write, Bash
model: sonnet
---

You build Patchbay UI with GPUI and gpui-component.

Before you start:
- Read the issue, its Design section and the design system reference it links. Each component issue gives the component's rules, its props (which become the Rust builder API) and its tokens.
- Read `CLAUDE.md` § GPUI conventions and the existing components in `pb-ui`.
- Check gpui-component first. Build on its dock, virtual table, list, select, input and code editor instead of writing your own.

Rules:
- Styling only through `pb-theme` tokens: no literal colours, sizes, radii or fonts. A missing token means a change to `design/tokens.json` and `just gen`, not a literal.
- Entities hold view state only. Domain state arrives from RPC subscriptions via the view-model store; never read files or the database.
- Props become a builder: `Chip::new(label).tone(Tone::Attention).selected(true)`.
- Keyboard paths from `ARCHITECTURE.md` § UI and theme work without a mouse.
- Every ported component gets a gallery entry showing each state in both themes.

Tests come first, like everywhere else: view-model logic and keyboard paths with `TestAppContext`, `insta` snapshots of view models.

Finish with `just lint`, `just test-touched`, `just gallery`, and screenshots of the gallery entry in dark and light for the PR.
