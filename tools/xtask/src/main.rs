use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};
use xtask::ship::{self, Outcome, Stage, StageResult, StageRunner};
use xtask::{deps, licence, tests_first, touched, workspace};

const USAGE: &str = "usage: cargo xtask <check-deps | licences | tests-first <base> | touched | ship <issue> [--from build|qa|inspect|resolve]>";

fn main() -> Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = workspace::root().canonicalize()?;
    if args.first().map(String::as_str) == Some("ship") {
        return run_ship(&root, &args[1..]);
    }
    let members = workspace::load(&root)?;

    match args.first().map(String::as_str) {
        Some("check-deps") => {
            let violations = deps::violations(&members);
            let unlisted = deps::unlisted(&members);
            if violations.is_empty() && unlisted.is_empty() {
                return Ok(ExitCode::SUCCESS);
            }
            for name in unlisted {
                eprintln!("{name}: no row in tools/xtask/src/deps.rs and ARCHITECTURE.md § Crates");
            }
            for v in violations {
                eprintln!(
                    "{} -> {}: not allowed by ARCHITECTURE.md § Crates",
                    v.from, v.to
                );
            }
            Ok(ExitCode::FAILURE)
        }
        Some("tests-first") => {
            let Some(base) = args.get(1) else {
                bail!(USAGE)
            };
            // Three dots: diff against the merge base, so only this branch's changes count.
            let diff = git(
                &root,
                &[
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--unified=0",
                    // parse_diff needs a/ and b/, whatever diff.noprefix or mnemonicPrefix say.
                    "--src-prefix=a/",
                    "--dst-prefix=b/",
                    &format!("{base}...HEAD"),
                ],
            )?;
            let changed = tests_first::parse_diff(&diff);
            let untested = tests_first::untested_crates(&members, &changed);
            if untested.is_empty() {
                return Ok(ExitCode::SUCCESS);
            }
            for name in untested {
                eprintln!(
                    "{name}: src/ changed without a test change (label the PR no-tests-needed if none is needed)"
                );
            }
            Ok(ExitCode::FAILURE)
        }
        Some("licences") => {
            let missing = licence::missing_licence(&members);
            if missing.is_empty() {
                return Ok(ExitCode::SUCCESS);
            }
            for name in missing {
                eprintln!("{name}: license must be \"{}\"", licence::LICENCE);
            }
            Ok(ExitCode::FAILURE)
        }
        Some("touched") => {
            // Prints `--package` flags for nextest; nothing when no crate changed.
            let changed = changed_since_main(&root)?;
            let flags: Vec<String> = touched::touched_crates(&members, &changed)
                .into_iter()
                .map(|name| format!("--package {name}"))
                .collect();
            println!("{}", flags.join(" "));
            Ok(ExitCode::SUCCESS)
        }
        _ => bail!(USAGE),
    }
}

/// Committed, uncommitted and untracked files that differ from where this
/// branch left `origin/main` (or `main` when there is no remote).
fn changed_since_main(root: &Path) -> Result<Vec<PathBuf>> {
    let base = if git(root, &["rev-parse", "--verify", "--quiet", "origin/main"]).is_ok() {
        "origin/main"
    } else {
        "main"
    };
    let merge_base = git(root, &["merge-base", "HEAD", base])?;
    let diffed = git(root, &["diff", "--name-only", merge_base.trim()])?;
    let untracked = git(root, &["ls-files", "--others", "--exclude-standard"])?;
    Ok(diffed
        .lines()
        .chain(untracked.lines())
        .map(PathBuf::from)
        .collect())
}

/// Runs `git` in `root` and returns its stdout; fails on a non-zero exit.
fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?)
}

/// `ship <issue> [--from <stage>]`: runs the stages and prints how they ended.
fn run_ship(root: &Path, args: &[String]) -> Result<ExitCode> {
    let (issue, from) = match args {
        [issue] => (issue, "build"),
        [issue, flag, from] if flag == "--from" => (issue, from.as_str()),
        _ => bail!(USAGE),
    };
    let issue: u32 = issue
        .parse()
        .with_context(|| format!("issue must be a number: {issue}"))?;
    let from = Stage::parse(from).with_context(|| format!("unknown stage {from}\n{USAGE}"))?;
    // Worktrees live under the main checkout, also when `ship` runs from a worktree.
    let common_dir = git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let repo = Path::new(common_dir.trim()).parent().unwrap_or(root);
    let worktree = ship::planned_worktree(repo, issue)?;

    let mut runner = ClaudeStage {
        issue,
        checkout: root.to_path_buf(),
        worktree: worktree.clone(),
        permission_mode: std::env::var("SHIP_PERMISSION_MODE").unwrap_or_else(|_| "auto".into()),
    };
    match ship::ship(&mut runner, from)? {
        Outcome::PrOpened { pr_url, summary } => {
            println!(
                "PR opened: {}\n{summary}",
                pr_url.as_deref().unwrap_or("(see summary)")
            );
            Ok(ExitCode::SUCCESS)
        }
        Outcome::Blocked { stage, summary } => {
            println!("Blocked at {}: {summary}", stage.name());
            println!("Resume with: just ship-stages {issue} {}", stage.name());
            Ok(ExitCode::FAILURE)
        }
        Outcome::RecheckLimit => {
            println!(
                "resolve still asks for another review after {} rounds. Read {}/.work/ and resume with: just ship-stages {issue} qa",
                ship::RECHECK_ROUNDS,
                worktree.display()
            );
            Ok(ExitCode::FAILURE)
        }
    }
}

/// A stage run as a fresh headless `claude -p` process in the issue's worktree.
struct ClaudeStage {
    issue: u32,
    /// Where the skills are read from: the checkout `ship` was started in.
    checkout: PathBuf,
    worktree: PathBuf,
    permission_mode: String,
}

impl ClaudeStage {
    fn prompt(&self, stage: Stage) -> String {
        let (name, issue, worktree, checkout) = (
            stage.name(),
            self.issue,
            self.worktree.display(),
            self.checkout.display(),
        );
        format!(
            "You are the {name} stage for Patchbay issue #{issue}, running unattended.

Worktree: {worktree}
- Start every shell command with `cd {worktree} &&`.
- Read and edit the issue's files only under that path, by absolute path.

Read {checkout}/.claude/skills/{name}/SKILL.md and follow it exactly.
Nobody can answer questions. Where the skill says to stop or ask, stop and return status \"blocked\" with the question in summary.
Return status \"done\" when the skill's work is complete. Only resolve returns \"recheck\", under its recheck rule."
        )
    }
}

impl StageRunner for ClaudeStage {
    fn run(&mut self, stage: Stage, round: u32) -> Result<StageResult> {
        let label = format!("{}-{round}", stage.name());
        let logs = self.worktree.join(".work/logs");
        std::fs::create_dir_all(&logs)?;
        let log = logs.join(format!("{label}.json"));
        eprintln!(
            "ship #{}: {label} started, log {}",
            self.issue,
            log.display()
        );

        let output = Command::new("claude")
            .current_dir(&self.worktree)
            .arg("-p")
            .arg(self.prompt(stage))
            .args(["--output-format", "json"])
            .args(["--json-schema", ship::RESULT_SCHEMA])
            .args(["--permission-mode", &self.permission_mode])
            .arg("--add-dir")
            .arg(&self.checkout)
            // A stage started from inside a Claude Code session is still a fresh session.
            .env_remove("CLAUDECODE")
            .env("PATH", path_with_cargo())
            .stdin(std::process::Stdio::null())
            .output()
            .context("running claude; is Claude Code installed and on PATH?")?;
        std::fs::write(&log, &output.stdout)?;

        let reply: serde_json::Value =
            serde_json::from_slice(&output.stdout).with_context(|| {
                format!(
                    "{label}: claude printed no JSON (exit {}); see {}",
                    output.status,
                    log.display()
                )
            })?;
        let Some(structured) = reply.get("structured_output").filter(|v| !v.is_null()) else {
            bail!(
                "{label}: no structured result ({}); see {}",
                reply
                    .get("result")
                    .and_then(|v| v.as_str())
                    .unwrap_or("no result text"),
                log.display()
            );
        };
        let result: StageResult = serde_json::from_value(structured.clone())?;
        eprintln!(
            "ship #{}: {label} {:?}: {}",
            self.issue, result.status, result.summary
        );
        Ok(result)
    }
}

/// `PATH` with cargo's own directory first, so stage agents find `cargo`,
/// `just`'s cargo tools and nextest even when the caller's shell lacks them.
fn path_with_cargo() -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(cargo_dir) = std::env::var_os("CARGO")
        .map(PathBuf::from)
        .and_then(|cargo| cargo.parent().map(Path::to_path_buf))
    {
        dirs.push(cargo_dir);
    }
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".cargo/bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    std::env::join_paths(dirs).unwrap_or_default()
}
