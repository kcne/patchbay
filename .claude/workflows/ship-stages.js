export const meta = {
  name: 'ship-stages',
  description: 'Runs build, qa, inspect and resolve for a planned Patchbay issue, each as a fresh agent in its worktree; resolve opens the PR. Started by /ship. args: {issue, worktree, from?}',
}

// Each stage follows .claude/skills/<stage>/SKILL.md from the checkout /ship ran in
// (so the worktree needn't have the skills yet) and hands over
// through files in <worktree>/.work/, never through this script.
const STAGES = ['build', 'qa', 'inspect', 'resolve']
const RECHECK_ROUNDS = 2

const { issue, worktree, from = 'build' } = args ?? {}
if (!issue || !worktree) throw new Error('args must be {issue, worktree, from?}')
if (!STAGES.includes(from)) throw new Error(`from must be one of: ${STAGES.join(', ')}`)

const RESULT = {
  type: 'object',
  required: ['status', 'summary'],
  properties: {
    status: { type: 'string', enum: ['done', 'recheck', 'blocked'] },
    summary: { type: 'string', description: 'What happened, in a few plain sentences' },
    pr_url: { type: 'string' },
  },
}

function stage(name, round) {
  const title = round > 1 ? `${name} (round ${round})` : name
  return agent(
    `You are the ${name} stage for Patchbay issue #${issue}, running unattended.

Worktree: ${worktree}
- Start every shell command with \`cd ${worktree} &&\`.
- Read and edit the issue's files only under that path, by absolute path. Never edit anything in your starting directory.

Read .claude/skills/${name}/SKILL.md in your starting directory (the checkout /ship ran from) and follow it exactly.
Nobody can answer questions. Where the skill says to stop or ask, stop and return status "blocked" with the question in summary.
Return status "done" when the skill's work is complete. Only resolve returns "recheck", under its recheck rule.`,
    { label: title, phase: title, schema: RESULT },
  )
}

let pending = STAGES.slice(STAGES.indexOf(from))
for (let round = 1; round <= RECHECK_ROUNDS; round++) {
  for (const name of pending) {
    const result = await stage(name, round)
    if (!result) return `${name} stopped before finishing. Resume with /ship ${issue}.`
    if (result.status === 'blocked') return `Blocked at ${name}: ${result.summary}`
    if (name !== 'resolve') continue
    if (result.status === 'done') return `PR opened: ${result.pr_url ?? '(see summary)'}\n${result.summary}`
    log(`resolve changed production code; running qa and inspect again`)
  }
  pending = ['qa', 'inspect', 'resolve']
}
return `resolve still asks for another review after ${RECHECK_ROUNDS} rounds. Read ${worktree}/.work/ and resume with /ship ${issue}.`
