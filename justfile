# Patchbay: one way to build, test and pick up work. `just` lists the recipes.

nextest := "cargo nextest run --no-tests=warn"

default:
    @just --list

# Run every test in the workspace; a pass is the new green mark
test:
    #!/usr/bin/env bash
    set -euo pipefail
    # Not a dependency: the recipe also runs in workspaces that link no libghostty-vt.
    if [ -f tools/xtask/vt.sha256 ]; then cargo xtask vt; fi
    # The tree is taken before the tests start: an edit during the run is not marked green.
    tree=$(cargo xtask tree 2>/dev/null || true)
    {{nextest}} --workspace
    if [ -n "$tree" ]; then cargo xtask green "$tree"; fi

# Test crates changed vs origin/main, plus the crates that depend on them
test-touched:
    @just _test-selected ""

# Like test-touched, but only what changed since the last passing run in this worktree (what `gate` runs)
test-since-green:
    @just _test-selected "--since-green"

_test-selected mode: vt
    #!/usr/bin/env bash
    set -euo pipefail
    tree=$(cargo xtask tree)
    packages=$(cargo xtask touched {{mode}})
    if [ -z "$packages" ]; then
        echo "test: nothing changed to test"
        cargo xtask green "$tree"
        exit 0
    fi
    # pb-cli's tests spawn `patchbayd` from beside `patchbay`. A test never
    # builds it (that would replace the binary other tests run), and
    # `--workspace` builds it on its own; a pb-cli-only run doesn't.
    if [[ " $packages " == *" --package pb-cli "* ]]; then
        cargo build --quiet -p pb-daemon --bin patchbayd
    fi
    {{nextest}} $packages
    cargo xtask green "$tree"

# lint, then test-since-green, once per tree; locked tests must be as written
gate:
    @cargo xtask gate

# fmt, clippy, dependency rule, licences, cargo-deny, cargo-machete
lint: vt
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo xtask check-deps
    cargo xtask licences
    cargo xtask test-programs
    # What CI's tests-first job checks; the PR label that waives it counts only there.
    cargo xtask tests-first "$(git merge-base origin/main HEAD)"
    cargo deny check licenses bans
    # Called directly: cargo-machete 0.9 reads the `machete` arg from `cargo machete` as a path.
    cargo-machete

# Regenerate generated files: pb-theme from design/tokens.json, schema/
gen:
    cargo run --quiet --package tokens2rust
    # pb-proto's protocol schemas join schema/ in the same subcommand (#54).
    cargo xtask schema

# Install patchbay and patchbayd from the main checkout, keep the ones replaced as .prev, restart the daemon
install:
    #!/usr/bin/env bash
    set -euo pipefail
    root=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")
    bin="${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin"
    target="$root/target/install"
    # `patchbay status` names a daemon from another build by this.
    export PATCHBAY_BUILD=$(git -C "$root" rev-parse --short HEAD 2>/dev/null || echo dev)
    # Both build before anything is replaced, so a failed build leaves the
    # installed pair and its .prev copies as they were; `cargo install` then
    # reuses the build.
    for crate in pb-cli pb-daemon; do
        cargo build --locked --release --manifest-path "$root/Cargo.toml" --target-dir "$target" --package "$crate"
    done
    for name in patchbay patchbayd; do
        if [[ -f "$bin/$name" ]]; then cp -f "$bin/$name" "$bin/$name.prev"; fi
    done
    for crate in pb-cli pb-daemon; do
        cargo install --locked --target-dir "$target" --path "$root/crates/$crate"
    done
    # The daemon and its runs inherit its environment: without the build stamp,
    # builds inside patches stay `dev`.
    env -u PATCHBAY_BUILD "$bin/patchbay" daemon restart
    just --justfile "$root/justfile" install-plugin

# Copy the Claude Code plugin to <data dir>/plugin; add it once in Claude Code with `/plugin` from that path
install-plugin:
    #!/usr/bin/env bash
    set -euo pipefail
    data="${PATCHBAY_HOME:-$HOME/Library/Application Support/Patchbay}"
    rm -rf "$data/plugin"
    mkdir -p "$data"
    cp -R "{{justfile_directory()}}/plugin" "$data/plugin"
    echo "plugin: $data/plugin (add it once in Claude Code: /plugin, from that path)"
    # A plugin can't set the statusline or allow tools, and Patchbay never
    # edits ~/.claude (D20): the owner adds these once.
    echo 'statusline: to see open asks, set "statusLine": {"type": "command", "command": "patchbay statusline --then-user"}'
    echo '  in ~/.claude/settings.json if you have no statusline of your own, or else in a repo'"'"'s .claude/settings.local.json:'
    echo '  --then-user runs your own ~/.claude/settings.json statusline after ours'
    echo 'tools: to read and answer asks without a prompt each call, add to "permissions": {"allow": [...]} in ~/.claude/settings.json:'
    echo '  "mcp__plugin_patchbay_patchbay__patches", "mcp__plugin_patchbay_patchbay__patch", "mcp__plugin_patchbay_patchbay__asks",'
    echo '  "mcp__plugin_patchbay_patchbay__handoff", "mcp__plugin_patchbay_patchbay__answer"'

# Put the binaries `just install` replaced back, and restart the daemon
rollback:
    #!/usr/bin/env bash
    set -euo pipefail
    bin="${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin"
    for name in patchbay patchbayd; do
        [[ -f "$bin/$name.prev" ]] || { echo "rollback: no $bin/$name.prev" >&2; exit 1; }
    done
    echo "rollback: logs the build being replaced wrote may not load in the older one if it changed stored events (PR label stored-format); if 'patchbay status' then shows patches stuck with an unknown event or field, move their folders out of patches/" >&2
    # A new file renamed over the old one: on macOS, writing into the file a
    # running daemon was started from gets its next exec SIGKILLed.
    for name in patchbay patchbayd; do
        cp -f "$bin/$name.prev" "$bin/.$name.rollback"
        mv -f "$bin/.$name.rollback" "$bin/$name"
    done
    "$bin/patchbay" daemon restart

# A row per run of this repo's patches in .ledger/runs.jsonl, and a line per issue
ledger:
    cargo xtask ledger

# Fetch the pinned, prebuilt libghostty-vt into target/vt, without Zig
vt:
    cargo xtask vt

# Run Patchbay.app
ui: vt
    cargo run --package pb-ui --bin patchbay-app

# Open the component gallery, on `entry` or `entry/state` if given, else where you left off
gallery *args: vt
    cargo run --package pb-ui --bin gallery -- {{args}}

# Draw gallery entries to PNG in both themes, off-screen (no window, no Screen Recording permission): `just shots [entry[/state]...] [--out dir] [--height px]`, all entries, `target/shots/` and 700px tall by default
shots *args: vt
    cargo run --package pb-ui --features offscreen --bin gallery -- --shots {{args}}

# Time one tick of a running patch's spinner by the number of patch rows (12 and 100 by default), as `just ui` builds it and as a release
bench-ui *rows: vt
    cargo run --quiet --package pb-ui --features offscreen --bin gallery -- --bench {{rows}}
    cargo run --quiet --release --package pb-ui --features offscreen --bin gallery -- --bench {{rows}}

# The Claude Code the e2e tests and the recorded hook fixtures are of
claude_version := "2.1.296"

# End-to-end tests: the pinned Claude Code on mock-anthropic, no cost; needs npm the first time
e2e:
    #!/usr/bin/env bash
    set -euo pipefail
    root="{{justfile_directory()}}"
    # A cache of its own: the person's `claude` is never touched.
    cache="$root/target/e2e/claude-code-{{claude_version}}"
    claude="$cache/node_modules/.bin/claude"
    if [[ "$("$claude" --version 2>/dev/null || true)" != "{{claude_version}} "* ]]; then
        npm install --prefix "$cache" --no-audit --no-fund "@anthropic-ai/claude-code@{{claude_version}}"
    fi
    # The tests start the daemon, and its runs' hooks call the `patchbay` beside it.
    cargo build --quiet -p pb-cli -p pb-daemon --bin patchbay --bin patchbayd
    PATCHBAY_E2E_CLAUDE="$claude" {{nextest}} -p mock-anthropic --test e2e --run-ignored all

# Real Claude Code, one agent step and one shell step, through a background daemon on a temp data dir; costs a little
smoke:
    #!/usr/bin/env bash
    set -euo pipefail
    root="{{justfile_directory()}}"
    cargo build --quiet --manifest-path "$root/Cargo.toml" -p pb-cli -p pb-daemon --bin patchbay --bin patchbayd
    bin="$(cargo metadata --manifest-path "$root/Cargo.toml" --format-version 1 --no-deps | sed -n 's|.*"target_directory":"\([^"]*\)".*|\1|p')/debug"
    # Short, so the socket path stays under macOS's limit.
    home=$(mktemp -d /tmp/pbsmoke.XXXXXX)
    repo="$home/repo"
    export PATCHBAY_HOME="$home/data"
    log="$PATCHBAY_HOME/patches"
    mkdir -p "$PATCHBAY_HOME" "$repo/.patchbay/workflows"
    cleanup() {
        pid=$(lsof -t "$PATCHBAY_HOME/patchbayd.sock" 2>/dev/null | head -1 || true)
        if [ -n "$pid" ]; then kill "$pid" 2>/dev/null || true; fi
    }
    trap cleanup EXIT
    fail() { echo "smoke: FAILED: $1 (logs: $log, daemon: $PATCHBAY_HOME/patchbayd.log)" >&2; exit 1; }
    git -C "$repo" init -q -b main
    git -C "$repo" -c user.name=smoke -c user.email=smoke@example.com commit -q --allow-empty -m init
    cat > "$repo/.patchbay/workflows/smoke.toml" <<'TOML'
    name = "Smoke"
    start = "write"
    max_runs = 1

    [[step]]
    id = "write"
    kind = "agent"
    harness = "claude-code"
    model = "haiku"
    prompt = "Create the file hello.txt containing exactly the word hello. Then write your handoff with `## What I did` and `## For the next step` sections. Do nothing else."

    [[step]]
    id = "check"
    kind = "shell"
    command = "test \"$(cat hello.txt)\" = hello"

    [[edge]]
    from = "write"
    to = "check"
    TOML
    started=$(date +%s)
    patch=$("$bin/patchbay" start smoke "write hello" --repo "$repo" --name smoke --autonomy auto) || fail "start"
    echo "smoke: patch $patch"
    # A success end finishes the patch (D36); anything else needs a person.
    while true; do
        status=$("$bin/patchbay" status --all)
        case "$status" in
            *" finished"*) break ;;
            *" needs-you"*|*" closed"*) echo "$status" >&2; "$bin/patchbay" asks >&2 || true; fail "the patch did not finish" ;;
        esac
        if (( $(date +%s) - started > 600 )); then fail "no end after 10 minutes"; fi
        sleep 2
    done
    echo "$status"
    # The agent run's recording ends with its cost.
    cost=$(grep -rhoE '"cost_usd":[0-9.]+' "$PATCHBAY_HOME/recordings" 2>/dev/null | tail -1 | sed 's/.*://' || true)
    echo "smoke: ok in $(( $(date +%s) - started ))s, cost \$${cost:-unknown}"

# Worktree for issue <issue> at .worktrees/<issue>-<slug>, branched from origin/main. Prints its path.
wt-new issue slug="":
    #!/usr/bin/env bash
    set -euo pipefail
    root=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")
    cd "$root"
    shopt -s nullglob
    existing=(.worktrees/{{issue}}-*/)
    if (( ${#existing[@]} )); then
        cd "${existing[0]}" && pwd
        exit 0
    fi
    branch=$(git branch --list '{{issue}}-*' --format '%(refname:short)' | head -1)
    if [[ -n "$branch" ]]; then
        dir=".worktrees/$branch"
        git worktree add --quiet "$dir" "$branch"
    else
        slug="{{slug}}"
        if [[ -z "$slug" ]]; then
            title=$(gh issue view {{issue}} --json title --jq .title)
            slug=$(echo "${title#*: }" | tr '[:upper:]' '[:lower:]' | tr -cs 'a-z0-9' '-' | cut -d- -f1-4 | sed 's/-$//')
        fi
        branch="{{issue}}-$slug"
        dir=".worktrees/$branch"
        git fetch --quiet origin main
        git worktree add --quiet --no-track -b "$branch" "$dir" origin/main
    fi
    mkdir -p "$dir/.work"
    cd "$dir" && pwd

# Run build → qa → inspect → resolve for planned issue <issue>, each a fresh headless agent
ship-stages issue from="build":
    cargo xtask ship {{issue}} --from {{from}}

# Remove issue <issue>'s worktree and branch once its PR is merged
wt-done issue:
    #!/usr/bin/env bash
    set -euo pipefail
    root=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")
    cd "$root"
    shopt -s nullglob
    dirs=(.worktrees/{{issue}}-*/)
    (( ${#dirs[@]} == 1 )) || { echo "wt-done: expected one worktree for #{{issue}}, found ${#dirs[@]}" >&2; exit 1; }
    dir="${dirs[0]%/}"
    branch=$(git -C "$dir" branch --show-current)
    [[ -z "$(git -C "$dir" status --porcelain)" ]] || { echo "wt-done: $dir has uncommitted changes" >&2; exit 1; }
    state=$(gh pr view "$branch" --json state --jq .state 2>/dev/null || echo NONE)
    [[ "$state" == MERGED ]] || { echo "wt-done: PR for $branch is $state, not MERGED" >&2; exit 1; }
    git worktree remove --force "$dir"
    git branch -D "$branch"
    git fetch --quiet --prune origin
    echo "wt-done: removed $dir and $branch"
