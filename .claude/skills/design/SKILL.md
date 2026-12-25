---
name: design
description: Design a Patchbay screen, component or flow before its issue is written - for any UI question in pb-ui or pb-tui: layout, toolbar, list, dialog, empty state, "how should this look".
---

# design

Design for a developer who keeps the app open all day, runs several agents at once and comes back only when one needs them. They know keyboards, terminals and git. Optimise for a glance and a keystroke, not for a first visit.

## 1. Ground it

- Read the issue, `VOCABULARY.md`, the `ARCHITECTURE.md` rows it touches (D55: the window) and the canvas boards already picked.
- List what **exists** today: actions and keys in `pb-ui`, fields in `pb-proto`. Every element you draw is backed now, or is labelled with the issue that builds it. No dead buttons.
- Say in one sentence the job: who looks, after what, to decide what. If you can't, ask.

## 2. Judge every element

In this order:

1. **Is it needed here?** Remove it if it repeats something on screen or answers no question. Devs call that clutter.
2. **Attention.** One thing per region is loudest. What needs a person beats what runs, which beats what finished. Calm by default: colour and motion mean something or aren't there.
3. **Recognition over recall.** Show the branch, step and state; don't make the person remember them.
4. **Grouping.** Proximity and alignment before lines, lines before boxes. Never a box in a box.
5. **Cost of acting.** Frequent actions are near, large and keyed (Fitts). Fewer, ordered choices (Hick). Every mouse action has a key; the key is shown.
6. **Feedback.** Answer in under 100 ms. Past 400 ms say what is happening; past a few seconds, say how far.
7. **Stability.** Nothing moves, re-sorts, steals focus or opens on its own.
8. **Errors.** Prevent, then undo, then confirm. A confirm names what is lost, and a repeated ⏎ must never destroy. An error says what happened and what to do next.
9. **Familiarity.** Behave as Mac apps, editors and terminals already do, unless there is a stated reason not to.

## 3. Be a Mac app

- The menu bar holds every action; a toolbar or button is a shortcut to some of them.
- Standard keys keep their meaning: ⌘, ⌘Q ⌘W ⌘N ⌘F ⌘C ⌘V ⌘Z. Esc leaves the nearest layer. The terminal keeps its own keys.
- Right-click gives the actions of the thing under the pointer. Text a dev would reuse (paths, branches, ids, errors) can be copied.
- Size, layout and selection survive a restart. The window works at 960 px wide and in full screen.
- Light and dark both designed. Contrast 4.5:1; never colour alone; respect Reduce Motion.

## 4. Stay buildable

- Look and tokens: the `gpui` skill (Instrument). For the TUI: the `tui` skill. No literal colours or sizes.
- Check gpui-component for the part before inventing one; say which you'd use, or that none fits and what that costs.
- The UI holds view state only. Data the protocol doesn't carry is a daemon issue first: name it.
- Lists may hold hundreds of rows; terminals redraw constantly. Say what is virtualised.

## 5. Cover the states

Empty · loading · one item · very many · long names · narrow · daemon gone or stale · error · needs you. A design without them isn't finished.

## 6. Show, then ask

- Draw on the Design canvas, never as ASCII: two or three options that differ in **structure**, not colour, each inside the real window with real-looking data. One line each on what it gives up.
- Recommend one and say why.
- First walk the person through the problem. Then one question at a time, with `AskUserQuestion`; put "(my pick)" on your choice and not first. Say where on the screen the thing sits.
- Before finishing, cut once: remove whatever the design still works without.

## 7. Write it down

The issue gets the choice, the board's link, the states, keys and copy, what is out of scope and acceptance test names. A changed decision edits its `ARCHITECTURE.md` row in the same PR.

impeccable, if installed, is a second opinion on hierarchy and clutter. It is built for the web and phones: this file wins.
