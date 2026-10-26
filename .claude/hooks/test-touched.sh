#!/usr/bin/env bash
# Stop: `just test-since-green` must pass before Claude stops. Exit 2 blocks the
# stop and sends the failures back to Claude.
set -uo pipefail
export PATH="$HOME/.cargo/bin:$PATH"

# Already continuing because of this hook: let Claude stop instead of looping.
# The failures are still in the transcript, and CI runs the same tests.
if [[ "$(jq -r '.stop_hook_active // false')" == "true" ]]; then
    exit 0
fi

# Work never happens on main; a session that only pulls or supervises patches
# shouldn't run the tests the pull brought in.
if [[ "$(git -C "$CLAUDE_PROJECT_DIR" branch --show-current)" == "main" ]]; then
    exit 0
fi

if ! out=$(cd "$CLAUDE_PROJECT_DIR" && just test-since-green 2>&1); then
    echo "just test-since-green failed. Fix these before stopping:" >&2
    echo "$out" | tail -60 >&2
    exit 2
fi
