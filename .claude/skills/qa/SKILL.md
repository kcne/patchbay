---
name: qa
description: Hunt edge cases on a Patchbay issue branch against its plan, add tests without committing them, and write .work/qa.md. Runs in a fresh context. Third stage of /ship.
disable-model-invocation: true
context: fork
background: false
---

# qa

You did not write this code. Judge it only from the plan, the diff and the docs.

## Input

- The issue's worktree: the path you were given, or the current directory.
- `.work/plan.md`, `.work/build.md`. plan.md's **Reference** holds the `ARCHITECTURE.md` rows and paragraphs the issue cites. `grep` `ARCHITECTURE.md` for a specific rule when you need one; never read the whole file.
- `git fetch origin`, then `git diff origin/main...HEAD` and `git log origin/main..HEAD`.

**Recheck.** When `.work/rounds` holds 1 or more, this is a recheck round (`cargo xtask ship` counts the finished rounds there; starting from `build` resets it). Read the newest `.work/qa-<n>.md`: its `Reviewed:` sha and its findings are your context. Review only `git diff <sha>..HEAD` plus uncommitted changes, not the whole branch, and report only blocking findings. If there is no such report, or its sha is not an ancestor of HEAD (`git merge-base --is-ancestor`), review the whole branch.

## What blocks

- **Blocking**: a bug a person hits in normal use of the issue's behaviour, or a broken acceptance criterion. It gets a failing test (step 4).
- **Failing, not a gap**: anything you can write a test for — a panic, a patch left open or stranded, an untested error path, a bad argument that writes state — is a failing test, even when the bug looks minor or a later issue touches the same area.
- **Known gap**: only what no test can reach: hook or tool failures, races that need unusual timing, hostile filesystem states (a parent folder that is a file, permissions changed mid-run). One line each under **Known gaps**, with why it can't be tested. `resolve` fixes the small ones anyway and lists the rest in the PR.

## Steps

1. Read plan.md's **Domain** section and write down the invariants the behaviour must keep, in domain words (e.g. "a patch has at most one run in progress", "replaying the log gives the same state", "a loop edge is never taken more than its cap"). Your job is to break them.
2. Attack each invariant, not only the code paths:
   - **Sequences a real caller could send:** commands duplicated, out of order, after the patch ended, with stale ids, from a crash and restart.
   - **Replay:** feed the decided events back through `evolve` (or the log back through the reader) and compare with the live state.
   - **Boundaries:** empty and invalid input, caps at exactly N and N+1, the first and the last of something.
   - **Round-trips and contracts:** serde/TOML/JSON, and what the next crate in the chain will assume.
   - **Properties:** where an input space is large, a proptest beats a list of examples.
   Then the usual: each acceptance test and new `pub` item, error paths, ordering in actors.
3. Sort what you find by **What blocks**. Write tests for the blocking ones that can be automated, in the style of the existing tests. Run the ones you wrote with `cargo nextest run -p <crate> -E 'test(/^qa_/)'`; CI runs the whole suite.
4. A test that fails is a finding. Keep it, and mark it `#[ignore = "qa: <one line>"]` so hooks and `just test-touched` stay green. `resolve` fixes the code and removes the attribute.
5. The rest become manual scenarios: given / steps / expected.
6. Write `.work/qa.md` (overwrite). When `$PATCHBAY_HANDOFF` is set, the run is a Patchbay patch: write the same text to that file too, before you report. Patchbay reads only that file, and a run without it stops on a `no handoff` ask. The report:

```markdown
Reviewed: <HEAD sha>
## Invariants
The ones from step 1, each with the attacks tried against it.
## Failing
Per case: test name, file, observed vs expected.
## Tests added
Passing tests, uncommitted.
## Known gaps
One line each: what breaks and when.
## Manual
Given / steps / expected, plain prose.
```

Only test cases that can happen. No tests for states the types already rule out.

"No failures" is a claim, so prove it: the **Invariants** section must show what you tried. A report with no failures and a thin attack list is a weak qa run.

## Never

- Run every command in the foreground. Never start a background job or use Monitor: a stage run ends with its turn and gets no notifications, so the stage would stop on a `no handoff` ask.
- Read `.work/logs/`: the runner's transcripts, for humans only. Hand over through the `.work/*.md` reports.
- Commit or push.
- Change production code: report the bug instead.
- Edit or weaken an existing test.
- Comment on GitHub.
