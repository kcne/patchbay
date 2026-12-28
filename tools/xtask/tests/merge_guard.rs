//! `.claude/hooks/merge-guard.py`: a run working on its own cannot merge a
//! pull request or push to `main` (issue #479).

use std::fmt::Display;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::json;
use tempfile::TempDir;
use xtask::ship::{self, Stage};
use xtask::workspace;

const STEP: (&str, &str) = ("PATCHBAY_HANDOFF", "/runs/r1/handoff.md");

fn or_panic<T, E: Display>(result: Result<T, E>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error}"),
    }
}

/// Runs the hook as Claude Code does before a Bash call in `cwd`, in a session
/// carrying only the `mark` given.
fn hook(mark: Option<(&str, &str)>, cwd: &Path, command: &str) -> Output {
    let input = json!({
        "tool_name": "Bash",
        "cwd": cwd,
        "tool_input": { "command": command },
    });
    hook_reading(mark, &input.to_string())
}

/// Runs the hook on `input` as it stands.
fn hook_reading(mark: Option<(&str, &str)>, input: &str) -> Output {
    let mut hook = Command::new(workspace::root().join(".claude/hooks/merge-guard.py"));
    hook.env_remove("PATCHBAY_HANDOFF")
        .env_remove(ship::stage_env(Stage::Build).0)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .envs(mark)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = or_panic(hook.spawn(), "the hook runs");
    if let Some(mut stdin) = child.stdin.take() {
        // A session with no mark exits without reading its input.
        let _ = stdin.write_all(input.as_bytes());
    }
    or_panic(child.wait_with_output(), "the hook finishes")
}

/// A repository with one commit, checked out on `branch`.
fn repo(branch: &str) -> TempDir {
    let dir = temp_dir();
    git(dir.path(), &["init", "-q", "-b", branch]);
    git(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "first"],
    );
    dir
}

fn temp_dir() -> TempDir {
    or_panic(tempfile::tempdir(), "temp dir")
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .status();
    let status = or_panic(status, "git runs");
    assert!(status.success(), "git {args:?}");
}

#[track_caller]
fn assert_refused(mark: (&str, &str), cwd: &Path, commands: &[&str]) {
    for command in commands {
        let output = hook(Some(mark), cwd, command);
        let reason = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{command}: {reason}");
        assert!(reason.contains("on its own"), "{command}: {reason}");
    }
}

#[track_caller]
fn assert_allowed(mark: Option<(&str, &str)>, cwd: &Path, commands: &[&str]) {
    for command in commands {
        let output = hook(mark, cwd, command);
        let reason = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{command}: {reason}");
    }
}

#[test]
fn a_step_run_is_refused_gh_pr_merge() {
    let dir = repo("pb/1-topic");

    assert_refused(
        STEP,
        dir.path(),
        &[
            "gh pr merge 12 --squash",
            "gh pr merge",
            "gh -R kcne/patchbay pr merge 12",
            "gh pr --repo kcne/patchbay merge 12",
            "just lint && gh pr merge 12 --auto",
            "echo done\ngh pr merge 12",
            "out=$(gh pr merge 12 2>&1)",
            "bash -c 'gh pr merge 12'",
            "GH_TOKEN=x /opt/homebrew/bin/gh pr merge 12",
        ],
    );
}

#[test]
fn a_step_run_is_refused_a_merge_through_gh_api() {
    let dir = repo("pb/1-topic");

    assert_refused(
        STEP,
        dir.path(),
        &[
            "gh api -X PUT repos/kcne/patchbay/pulls/12/merge",
            "gh api repos/{owner}/{repo}/pulls/12/merge --method=PUT",
            "gh api repos/kcne/patchbay/merges -f base=main -f head=pb/1-topic",
            "gh api -XPATCH repos/kcne/patchbay/git/refs/heads/main -f sha=abc",
            "gh api graphql -f query='mutation { mergePullRequest(input: {}) { clientMutationId } }'",
        ],
    );
}

#[test]
fn a_step_run_is_refused_a_push_to_main() {
    let dir = repo("pb/1-topic");

    assert_refused(
        STEP,
        dir.path(),
        &[
            "git push origin main",
            "git push -u origin HEAD:main",
            "git push origin pb/1-topic:refs/heads/main",
            "git push --force origin +main",
            "git push origin :main",
            "git push origin --delete main",
            "git push -o ci.skip origin main",
            "git -c push.default=current push origin main 2>&1 | tail -5",
            "git push --all origin",
            "git push --mirror",
        ],
    );
}

#[test]
fn a_step_run_is_refused_a_bare_push_from_main() {
    let main = repo("main");
    let topic = repo("pb/1-topic");
    let elsewhere = format!("git -C {} push", main.path().display());
    let moved = format!("cd {} && git push origin HEAD", main.path().display());

    assert_refused(
        STEP,
        main.path(),
        &["git push", "git push origin", "git push origin HEAD 2>&1"],
    );
    assert_refused(STEP, topic.path(), &[&elsewhere, &moved]);
}

#[test]
fn a_step_run_is_refused_a_bare_push_whose_upstream_is_main() {
    let origin = repo("main");
    let dir = temp_dir();
    let url = origin.path().display().to_string();
    git(dir.path(), &["clone", "-q", &url, "."]);
    git(
        dir.path(),
        &["switch", "-q", "-c", "topic", "--track", "origin/main"],
    );
    git(dir.path(), &["config", "push.default", "upstream"]);

    assert_refused(STEP, dir.path(), &["git push"]);
}

#[test]
fn a_step_run_may_push_its_own_branch() {
    let dir = repo("pb/1-topic");

    assert_allowed(
        Some(STEP),
        dir.path(),
        &[
            "git push",
            "git push -u origin pb/1-topic",
            "git push --force-with-lease origin HEAD 2>&1 | tail -3",
            "git push origin main:pb/1-copy",
            "git push origin maintenance",
            "git fetch origin main && git merge origin/main",
            "gh pr create --base main --title 'x' --body 'y'",
            "gh pr view 12 --json mergeable",
            "gh api repos/kcne/patchbay/pulls/12/merge",
            "gh api repos/kcne/patchbay/git/refs/heads/main",
            "git commit -m 'refuse gh pr merge; git push origin main'",
            "git commit -m \"$(cat <<'EOF'\ndon't\ngh pr merge 12\nEOF\n)\"",
            "# don't run: git push origin main\nls",
            "grep -rn 'gh pr merge' .claude",
        ],
    );
}

#[test]
fn a_step_run_is_refused_a_substitution_in_double_quotes() {
    let dir = repo("pb/1-topic");

    assert_refused(
        STEP,
        dir.path(),
        &[
            r#"echo "$(gh pr merge 1)""#,
            r#"echo "`gh pr merge 1`""#,
            r#"out="merged: $(git push origin main 2>&1)""#,
            r#"echo "$(echo "$(gh pr merge 1)")""#,
            r#"echo "$(echo ")"; gh pr merge 1)""#,
            r##"echo "$(echo "# one"; gh pr merge 1)""##,
            r##"echo "$(echo "# one")" && gh pr merge 1"##,
            "echo \"$(\n# don't\ngh pr merge 1\n)\"",
        ],
    );
}

#[test]
fn a_step_run_is_refused_a_substitution_in_an_unquoted_heredoc() {
    let dir = repo("pb/1-topic");

    assert_refused(
        STEP,
        dir.path(),
        &[
            "cat <<EOF\n$(gh pr merge 1)\nEOF",
            "cat <<-END > notes.md\n\tRun `gh pr merge 1`.\n\tEND",
            "cat <<EOF\ndon't \"$(git push origin main)\"\n# `ls`\nEOF",
            "gh pr create --body \"$(cat <<EOF\nThen `gh pr merge 1`.\nEOF\n)\"",
        ],
    );
}

#[test]
fn a_step_run_may_write_a_heredoc_that_runs_no_merge() {
    let dir = repo("pb/1-topic");
    let body = "Don't run `gh pr merge 1` or $(git push origin main).";
    let quoted = ["'EOF'", "\"EOF\"", "\\EOF"].map(|end| format!("cat <<{end}\n{body}\nEOF"));

    assert_allowed(
        Some(STEP),
        dir.path(),
        &quoted.each_ref().map(String::as_str),
    );
    assert_allowed(
        Some(STEP),
        dir.path(),
        &[
            "cat <<EOF\nA person runs gh pr merge; (git push origin main) too.\nEOF",
            "cat <<EOF\nEscaped: \\$(gh pr merge 1) \\`gh pr merge 1\\`, on $(date).\nEOF",
        ],
    );
}

#[test]
fn a_step_run_may_quote_a_merge_that_does_not_run() {
    let dir = repo("pb/1-topic");

    assert_allowed(
        Some(STEP),
        dir.path(),
        &[
            "echo '$(gh pr merge 1)'",
            "echo '`gh pr merge 1`'",
            r#"echo "\$(gh pr merge 1) \`gh pr merge 1\`""#,
            r#"echo "it's $(date), '(gh pr merge 1)'""#,
            "gh pr create --title t --body \"$(cat <<'EOF'\nDon't `gh pr merge 1`.\n$(gh pr merge 1)\nEOF\n)\"",
        ],
    );
}

#[test]
fn a_failing_guard_refuses_what_mentions_a_merge_or_a_push() {
    // A command that is not a string stands for any bug in the guard.
    let bug = |command: &str| json!({ "tool_input": { "command": [command] } }).to_string();

    for input in [
        "not json: gh pr merge 1".to_owned(),
        r#"{"tool_input": {"command": "git push"#.to_owned(),
        bug("gh pr merge 1"),
        bug("git push origin main"),
    ] {
        let output = hook_reading(Some(STEP), &input);
        let reason = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{input}: {reason}");
        assert!(reason.contains("guard failed"), "{input}: {reason}");
    }
}

#[test]
fn a_failing_guard_blocks_nothing_else() {
    let input = json!({
        "cwd": "/work/479-no-unattended-merge",
        "tool_input": { "command": ["ls"] },
    })
    .to_string();
    let inputs = [
        (Some(STEP), "not json: ls"),
        (Some(STEP), &input),
        (None, "gh pr merge 1"),
    ];

    for (mark, input) in inputs {
        let output = hook_reading(mark, input);
        assert_ne!(output.status.code(), Some(2), "{input}");
    }
}

#[test]
fn a_persons_session_may_merge() {
    let dir = repo("main");

    assert_allowed(
        None,
        dir.path(),
        &[
            "gh pr merge 12 --squash",
            "git push origin main",
            "git push",
        ],
    );
}

#[test]
fn a_headless_stage_is_refused_gh_pr_merge() {
    let dir = repo("pb/1-topic");

    assert_refused(
        ship::stage_env(Stage::Resolve),
        dir.path(),
        &["gh pr merge 12"],
    );
}

#[test]
fn project_settings_run_the_guard_before_bash() {
    let path = workspace::root().join(".claude/settings.json");

    let settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();

    let guard = &settings["hooks"]["PreToolUse"][0];
    assert_eq!(guard["matcher"], "Bash");
    assert_eq!(
        guard["hooks"][0]["command"],
        "\"$CLAUDE_PROJECT_DIR\"/.claude/hooks/merge-guard.py"
    );
}
