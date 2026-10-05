#!/usr/bin/env bash
# PostToolUse: after an edit to a .rs file, `cargo check` the crate it belongs to.
# Exit 2 sends the errors back to Claude.
set -uo pipefail
export PATH="$HOME/.cargo/bin:$PATH"

file=$(jq -r '.tool_input.file_path // empty')
[[ "$file" == *.rs ]] || exit 0

# Walk up to the nearest Cargo.toml with a package name.
dir=$(dirname "$file")
crate=""
while [[ "$dir" == "$CLAUDE_PROJECT_DIR"* ]]; do
    if [[ -f "$dir/Cargo.toml" ]]; then
        crate=$(sed -n 's/^name = "\(.*\)"$/\1/p' "$dir/Cargo.toml" | head -1)
        break
    fi
    dir=$(dirname "$dir")
done
[[ -n "$crate" ]] || exit 0

if ! out=$(cd "$CLAUDE_PROJECT_DIR" && cargo check --quiet --all-targets --message-format short --package "$crate" 2>&1); then
    echo "cargo check -p $crate failed:" >&2
    echo "$out" | tail -40 >&2
    exit 2
fi
