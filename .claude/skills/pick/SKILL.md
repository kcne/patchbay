---
name: pick
description: Suggests which workflow to run a Patchbay issue with, and drafts one when none fits. Starts nothing until the person says yes.
argument-hint: "<issue-number>"
arguments: [issue]
---

# pick

Say which workflow issue #$issue should run with, and why. Read only, until the person says yes.

## Pick

1. `gh issue view $issue --json number,title,body,labels`: the contract (size, files, risk) and the labels.
2. Read `.patchbay/workflows/*.toml`; each file's first comment says what it is for.
3. `bouncer` is the default. Take another only for a reason you state, such as a `ship-light` or `ship-full` label. When no repo workflow fits the shape of the work, draft one (below).
4. Print the choice, a one-line reason and the command, then stop and ask:

   ```
   patchbay start <workflow> "$issue <the title's first words>"
   ```

The title's first words go into a shell command: plain words only, with no backticks, `$`, quotes or backslashes. The same holds for the draft's command below.

Run it only after a yes.

## Draft

Only for a shape no repo workflow covers, such as no code to test, or a stage a repo workflow lacks.

1. Write `.work/pick/issue-$issue.toml` (git-ignored), starting from the closest repo workflow. The floor:
   - every path to the step that opens the pull request passes the `just gate` step, and then a reviewer;
   - the reviewer is `glance` or `patdown` copied unchanged (its `id`, `label` and `max_runs` are yours); it passes on `done` and sends findings to an agent step or an end;
   - every shell step is copied unchanged from a repo workflow, so write no command of your own, and the pull request is opened by one of them;
   - no agent step uses `project:resolve`, `project:ship` or `project:autoship`, which open the pull request themselves;
   - no `max_runs` over the repo's highest, `max_phases` 1, no `[conductor]`, no `permissions.allow`.

   The draft must also be able to finish, which the check does not test:
   - keep `verify_first` whenever the issue has acceptance tests, and leave it out when it has none (it reports `fail` with nothing to test);
   - the agent step before the gate uses `project:builder`, or is told to commit its work and to write `.work/pr.md` and `.work/resolve.md`: the gate refuses uncommitted work and the pull request step fails without `.work/pr.md`.
2. `cargo xtask check-draft .work/pick/issue-$issue.toml`. Fix the draft, never the check or the repo's workflows. If the work can't keep the floor, say so and pick a repo workflow.
3. Before asking, show the graph (each step, its model and its edges) and every shell command in full, and say what the agent steps are told: the check does not read that.
4. Ask. After a yes:

   ```
   patchbay start .work/pick/issue-$issue.toml "$issue <the title's first words>"
   ```

## Never

- Start a patch without a yes.
- Save a draft under `.patchbay/workflows/`: one that proved useful is moved there by hand, in a pull request.
