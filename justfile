# Patchbay: one way to build, test and pick up work. `just` lists the recipes.

nextest := "cargo nextest run --no-tests=warn"

default:
    @just --list

# Run every test in the workspace
test:
    {{nextest}} --workspace

# Test crates changed vs origin/main, plus the crates that depend on them
test-touched:
    #!/usr/bin/env bash
    set -euo pipefail
    packages=$(cargo xtask touched)
    if [ -z "$packages" ]; then
        echo "test-touched: no crate changed"
        exit 0
    fi
    {{nextest}} $packages

# fmt, clippy, dependency rule, licences, cargo-deny, cargo-machete
lint:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo xtask check-deps
    cargo xtask licences
    cargo deny check licenses bans
    cargo machete

# Regenerate generated files: pb-theme from design/tokens.json, schema/
gen:
    cargo run --quiet --package tokens2rust
    @echo "gen: schema generation arrives with pb-proto (#54)"

# Run Patchbay.app
ui:
    cargo run --package pb-ui --bin patchbay-app

# Open the component gallery
gallery:
    @echo "gallery: arrives with the gallery binary (#80)" && exit 1

# End-to-end tests: real Claude Code on mock-anthropic
e2e:
    @echo "e2e: arrives with the E2E epic (#13)" && exit 1
