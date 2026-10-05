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
- `.work/plan.md`, `.work/build.md`.
- `git fetch origin`, then `git diff origin/main...HEAD` and `git log origin/main..HEAD`.

## Steps

1. For each acceptance test and each new `pub` item, list the edge cases that matter for the issue's behaviour: empty and invalid input, boundaries, error paths, ordering in actors, serde/TOML/JSON round-trips, contracts between crates.
2. Write tests for the ones that can be automated, in the style of the existing tests. Run `cargo nextest run -p <crate>`.
3. A test that fails is a finding. Keep it, and mark it `#[ignore = "qa: <one line>"]` so hooks and `just test-touched` stay green. `resolve` fixes the code and removes the attribute.
4. The rest become manual scenarios: given / steps / expected.
5. Write `.work/qa.md` (overwrite):

```markdown
## Failing
Per case: test name, file, observed vs expected.
## Tests added
Passing tests, uncommitted.
## Manual
Given / steps / expected, plain prose.
```

Only test cases that can happen. No tests for states the types already rule out.

## Never

- Read `.work/logs/`: the runner's transcripts, for humans only. Hand over through the `.work/*.md` reports.
- Commit or push.
- Change production code: report the bug instead.
- Edit or weaken an existing test.
- Comment on GitHub.
