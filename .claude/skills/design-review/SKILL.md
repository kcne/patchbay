---
name: design-review
description: Review built UI against its design - a UI PR or branch in pb-ui, pb-term, pb-theme or pb-tui, before it merges, or "review how this looks". Read-only.
---

# design-review

Judge what a person would see and do, not the code. Change nothing; report.

## 1. Get the evidence

- Read the issue's design section, its canvas board and the `design` skill: its §2–5 are the checklist.
- App: `just shots <entry>...` draws gallery entries in both themes into `target/shots/`. Open the images and look. A state with no gallery entry is itself a finding.
- TUI: drive it in a detached tmux session, at 80 columns and wide.
- What a screenshot can't show (focus, keys, menus, resize, a live update), check in the tests, and list what nobody has tried.

## 2. Walk it

As the person: glance (what needs me?), act by keyboard only, act by mouse, make a mistake, come back after a restart. Then the states of `design` §5, narrowest window first.

## 3. Compare

Against the board: what is missing, added, moved or reworded. Added controls count. Then tokens: any literal colour, size or font.

## 4. Report

| Severity | Means |
| --- | --- |
| **blocking** | Loses work, misleads about state, or can't be done by keyboard |
| **fix** | A person notices: clipped, unaligned, low contrast, missing state, unlike the board |
| **later** | Better, but another issue's behaviour |

Each finding: where, what the person sees, the rule it breaks, the smallest fix, and the screenshot's path. Say what you did not check. No findings is a valid result; don't invent taste.
