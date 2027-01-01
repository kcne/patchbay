use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use anyhow::{Context, Result, bail};
use xtask::ship::{self, Outcome, Stage, StageReport, StageResult, StageRunner};
use xtask::{
    check_draft, deps, gate, green, ledger, licence, lock, packet, ready, schema, test_programs,
    tests_first, touched, vt, workspace,
};

const USAGE: &str = "usage: cargo xtask <check-deps | licences | test-programs | schema | tests-first <base> | touched [--since-green] | tree | green <tree> | gate | lock <test name>... | ready <issue> | ship <issue> [--from build|qa|inspect|resolve] | ledger | packet <issue> | check-draft <path> | vt>";

fn main() -> Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = workspace::root().canonicalize()?;
    if args.first().map(String::as_str) == Some("ship") {
        return run_ship(&root, &args[1..]);
    }
    if args.first().map(String::as_str) == Some("ready") {
        return run_ready(&root, &args[1..]);
    }
    if args.first().map(String::as_str) == Some("ledger") {
        return run_ledger(&root);
    }
    if args.first().map(String::as_str) == Some("packet") {
        return run_packet(&root, &args[1..]);
    }
    if args.first().map(String::as_str) == Some("check-draft") {
        return run_check_draft(&root, &args[1..]);
    }
    if args.first().map(String::as_str) == Some("vt") {
        vt::run(&root)?;
        return Ok(ExitCode::SUCCESS);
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
            Ok(exit(run_tests_first(&root, &members, base)?))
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
        Some("test-programs") => {
            let found = test_programs::check(&root)?;
            if found.is_empty() {
                return Ok(ExitCode::SUCCESS);
            }
            for place in found {
                eprintln!(
                    "{place}: makes its own program; use script() or program::write (macOS scans each new one)"
                );
            }
            Ok(ExitCode::FAILURE)
        }
        Some("schema") => {
            schema::write(&root)?;
            Ok(ExitCode::SUCCESS)
        }
        Some("touched") => {
            // Prints nextest arguments; nothing when there is nothing to run.
            let changed = if args.get(1).map(String::as_str) == Some("--since-green") {
                changed_since_green(&root)?
            } else {
                green::changed_since_main(&root)?
            };
            let selection = touched::select(&members, &changed);
            println!("{}", touched::nextest_args(&selection).join(" "));
            Ok(ExitCode::SUCCESS)
        }
        Some("tree") => {
            println!("{}", green::tree_id(&root)?);
            Ok(ExitCode::SUCCESS)
        }
        Some("green") => {
            let tree = args.get(1).context(USAGE)?;
            green::write_mark(&root, tree)?;
            Ok(ExitCode::SUCCESS)
        }
        Some("gate") => run_gate(&root, &members),
        Some("lock") => {
            if args.len() < 2 {
                bail!(USAGE)
            }
            lock::lock(&root, &args[1..])?;
            Ok(ExitCode::SUCCESS)
        }
        _ => bail!(USAGE),
    }
}

/// `tests-first <base>`: whether the branch's commits since `base` change tests
/// with, and not after, the code they test.
fn run_tests_first(root: &Path, members: &[workspace::Member], base: &str) -> Result<bool> {
    // Three dots: diff against the merge base, so only this branch's changes count.
    let diff = git(
        root,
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
    let untested = tests_first::untested_crates(members, &changed);
    let commits = tests_first::commits_since(root, base)?;
    let misordered = tests_first::src_before_tests(members, &commits);
    if untested.is_empty() && misordered.is_empty() {
        return Ok(true);
    }
    for name in untested {
        eprintln!(
            "{name}: src/ changed without a test change (label the PR no-tests-needed if none is needed)"
        );
    }
    for wrong in misordered {
        eprintln!(
            "{}: src/ changed in {} before any commit changed its tests (commit the red tests first)",
            wrong.member,
            &wrong.commit[..wrong.commit.len().min(7)]
        );
    }
    Ok(false)
}

fn exit(passed: bool) -> ExitCode {
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `gate`: `just lint`, then the tests changed since the last pass.
fn run_gate(root: &Path, members: &[workspace::Member]) -> Result<ExitCode> {
    let outcome = gate::run(
        root,
        || run_tests_first(root, members, &green::merge_base(root)?),
        || Ok(just(root, "lint")? && just(root, "test-since-green")?),
    )?;
    match outcome {
        gate::Outcome::Passed => Ok(ExitCode::SUCCESS),
        gate::Outcome::AlreadyPassed => {
            println!("gate: this tree already passed; nothing to run");
            Ok(ExitCode::SUCCESS)
        }
        gate::Outcome::LocksBroken(lines) => {
            eprintln!("gate: locked tests must stay as written (.work/locks.json):");
            for line in lines {
                eprintln!("  {line}");
            }
            Ok(ExitCode::FAILURE)
        }
        _ => Ok(ExitCode::FAILURE),
    }
}

/// Runs a `just` recipe in `root`; true when it passed.
fn just(root: &Path, recipe: &str) -> Result<bool> {
    let mut just = Command::new("just");
    just.current_dir(root).arg(recipe);
    for (key, _) in std::env::vars_os() {
        if set_by_cargo_run(&key.to_string_lossy()) {
            just.env_remove(&key);
        }
    }
    let status = just
        .status()
        .with_context(|| format!("running just {recipe}"))?;
    Ok(status.success())
}

/// `check-draft <path>`: prints how a drafted workflow is below the floor.
fn run_check_draft(root: &Path, args: &[String]) -> Result<ExitCode> {
    let [path] = args else { bail!(USAGE) };
    let problems = check_draft::check(root, Path::new(path))?;
    for problem in &problems {
        eprintln!("{path}: {problem}");
    }
    if problems.is_empty() {
        println!("{path}: keeps the floor");
    }
    Ok(exit(problems.is_empty()))
}

/// `ready <issue>`: prints the issue's contract, or what it lacks.
fn run_ready(root: &Path, args: &[String]) -> Result<ExitCode> {
    let [issue] = args else { bail!(USAGE) };
    let number = issue_number(issue)?;
    let mut title = String::new();
    let checked = ready::check(number, |wanted| {
        let issue = gh_issue(root, wanted)?;
        if wanted == number {
            title.clone_from(&issue.title);
        }
        Ok(issue)
    })?;
    match checked {
        Ok(contract) => {
            print!("#{number} {title} is ready\n{contract}");
            Ok(ExitCode::SUCCESS)
        }
        Err(problems) => {
            eprintln!("#{number} {title} is not ready:");
            for problem in problems {
                eprintln!("{problem}");
            }
            Ok(ExitCode::FAILURE)
        }
    }
}

fn issue_number(issue: &str) -> Result<u32> {
    issue
        .trim_start_matches('#')
        .parse()
        .with_context(|| format!("issue must be a number: {issue}"))
}

/// Reads an issue of this repo with `gh`.
fn gh_issue(root: &Path, number: u32) -> Result<ready::Issue> {
    let output = Command::new("gh")
        .current_dir(root)
        .args(["issue", "view", &number.to_string()])
        .args(["--json", "title,body,state"])
        .output()
        .context("running gh; is the GitHub CLI installed and on PATH?")?;
    if !output.status.success() {
        bail!(
            "gh issue view {number} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    ready::Issue::from_gh(&output.stdout).with_context(|| format!("gh issue view {number}"))
}

/// The main checkout, also when run from a worktree.
fn main_checkout(root: &Path) -> Result<PathBuf> {
    let common_dir = git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common_dir = Path::new(common_dir.trim());
    Ok(common_dir.parent().unwrap_or(root).to_path_buf())
}

/// `ledger`: updates `.ledger/runs.jsonl` and prints a line per issue.
/// `PATCHBAY_HOME` and `CLAUDE_CONFIG_DIR` point the sources elsewhere.
fn run_ledger(root: &Path) -> Result<ExitCode> {
    print!("{}", ledger::summary(&update_ledger(root)?));
    Ok(ExitCode::SUCCESS)
}

/// `packet <issue>`: prints the review packet of this worktree's branch. A
/// source that can't be read is warned about and reads "unknown".
fn run_packet(root: &Path, args: &[String]) -> Result<ExitCode> {
    let [issue] = args else { bail!(USAGE) };
    let issue = issue_number(issue)?;
    let repo = main_checkout(root)?;
    if let Err(why) = update_ledger(root) {
        eprintln!("packet: the ledger is not up to date: {why:#}");
    }
    let body = match gh_issue(root, issue) {
        Ok(found) => Some(found.body),
        Err(why) => {
            eprintln!("packet: {why:#}");
            None
        }
    };
    let sources = packet::Sources {
        issue,
        body,
        worktree: root.to_path_buf(),
        repo,
    };
    print!("{}", packet::packet(&sources));
    Ok(ExitCode::SUCCESS)
}

fn update_ledger(root: &Path) -> Result<Vec<ledger::Row>> {
    let folder = |variable: &str, default: &str| -> Result<PathBuf> {
        if let Some(dir) = std::env::var_os(variable) {
            return Ok(dir.into());
        }
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(PathBuf::from(home).join(default))
    };
    let sources = ledger::Sources {
        patches: folder("PATCHBAY_HOME", "Library/Application Support/Patchbay")?.join("patches"),
        transcripts: folder("CLAUDE_CONFIG_DIR", ".claude")?.join("projects"),
        repo: main_checkout(root)?,
    };
    ledger::update(&sources)
}

/// Files that differ from the last green run in this worktree; without a
/// usable mark, the same files as `green::changed_since_main`.
fn changed_since_green(root: &Path) -> Result<Vec<PathBuf>> {
    if let Some(mark) = green::read_mark(root)?
        && let Some(changed) = green::changed_since(root, &mark)?
    {
        return Ok(changed);
    }
    green::changed_since_main(root)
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
    let worktree = ship::planned_worktree(&main_checkout(root)?, issue)?;
    if from == Stage::Build {
        fast_forward_fresh_branch(&worktree)?;
    }

    let run_dir = ship::next_run_dir(&worktree.join(".work/logs"));
    std::fs::create_dir_all(&run_dir)?;
    eprintln!(
        "ship #{issue}: logs in {} (tail -f to follow)",
        run_dir.display()
    );
    let mut runner = ClaudeStage {
        issue,
        checkout: root.to_path_buf(),
        worktree: worktree.clone(),
        run_dir,
        permission_mode: std::env::var("SHIP_PERMISSION_MODE").unwrap_or_else(|_| "auto".into()),
        reports: Vec::new(),
    };
    let rounds = ship::Rounds::new(worktree.join(".work/rounds"));
    let outcome = ship::ship(&mut runner, from, &rounds);
    print!("{}", ship::summary(&runner.reports));
    match outcome? {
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
                "resolve still asks for another review after {} rounds. {}",
                ship::RECHECK_ROUNDS,
                rounds_advice(issue, &worktree)
            );
            Ok(ExitCode::FAILURE)
        }
        Outcome::RoundsSpent => {
            println!(
                "All {} review rounds are spent. {}",
                ship::RECHECK_ROUNDS,
                rounds_advice(issue, &worktree)
            );
            Ok(ExitCode::FAILURE)
        }
    }
}

/// What to do when the review rounds run out: a person takes over and resumes
/// the last resolve, or grants more rounds.
fn rounds_advice(issue: u32, worktree: &Path) -> String {
    let work = worktree.join(".work");
    format!(
        "Read {}/, then fix it by hand and run `just ship-stages {issue} resolve` to open the PR, \
         or delete {} for {} more rounds.",
        work.display(),
        work.join("rounds").display(),
        ship::RECHECK_ROUNDS
    )
}

/// Moves a branch that has no commits of its own and no upstream up to
/// `origin/main`, so `build` starts from the latest main instead of meeting
/// conflicts in review. Anything else is left alone.
fn fast_forward_fresh_branch(worktree: &Path) -> Result<()> {
    if git(worktree, &["rev-parse", "--abbrev-ref", "@{upstream}"]).is_ok() {
        return Ok(());
    }
    git(worktree, &["fetch", "--quiet", "origin", "main"])?;
    let own = git(worktree, &["rev-list", "--count", "origin/main..HEAD"])?;
    if own.trim() != "0" {
        return Ok(());
    }
    git(worktree, &["merge", "--quiet", "--ff-only", "origin/main"])?;
    eprintln!("ship: {} is now at origin/main", worktree.display());
    Ok(())
}

/// A stage run as a fresh headless `claude -p` process in the issue's worktree.
struct ClaudeStage {
    issue: u32,
    /// Where the skills are read from: the checkout `ship` was started in.
    checkout: PathBuf,
    worktree: PathBuf,
    /// This run's log directory, `.work/logs/run-<k>`.
    run_dir: PathBuf,
    permission_mode: String,
    /// One per finished stage, for the summary.
    reports: Vec<StageReport>,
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
Return status \"done\" when the skill's work is complete. Only resolve returns \"recheck\", under its recheck rule, with \"recheck\" set to the scope the rule names."
        )
    }
}

impl StageRunner for ClaudeStage {
    fn run(&mut self, stage: Stage, round: u32) -> Result<StageResult> {
        let label = format!("{}-{round}", stage.name());
        let log = self.run_dir.join(format!("{label}.jsonl"));
        eprintln!(
            "ship #{}: {label} started, log {}",
            self.issue,
            log.display()
        );

        let mut child = Command::new("claude")
            .current_dir(&self.worktree)
            .arg("-p")
            .arg(self.prompt(stage))
            // stream-json needs --verbose in print mode.
            .args(["--output-format", "stream-json", "--verbose"])
            .args(["--json-schema", ship::RESULT_SCHEMA])
            .args(["--permission-mode", &self.permission_mode])
            .args(ship::stage_args(stage, |key| std::env::var(key).ok()))
            .arg("--add-dir")
            .arg(&self.checkout)
            // A stage started from inside a Claude Code session is still a fresh session.
            .env_remove("CLAUDECODE")
            .env("PATH", path_with_cargo())
            // `.claude/hooks/merge-guard.py` refuses it a merge.
            .envs([ship::stage_env(stage)])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .context("running claude; is Claude Code installed and on PATH?")?;

        // Append each event as it arrives, so `tail -f` follows the stage.
        let mut file = std::fs::File::create(&log)?;
        let mut stream = String::new();
        if let Some(stdout) = child.stdout.take() {
            for line in BufReader::new(stdout).lines() {
                let line = line?;
                writeln!(file, "{line}")?;
                file.flush()?;
                stream.push_str(&line);
                stream.push('\n');
            }
        }
        let status = child.wait()?;

        let finished = ship::finished_stage(&stream)
            .with_context(|| format!("{label} (claude exit {status}); see {}", log.display()))?;
        eprintln!(
            "ship #{}: {label} {:?}: {}",
            self.issue, finished.result.status, finished.result.summary
        );
        self.reports.push(StageReport {
            label,
            status: finished.result.status,
            cost_usd: finished.cost_usd,
            duration_ms: finished.duration_ms,
            tokens: finished.tokens,
        });
        Ok(finished.result)
    }
}

/// Whether `cargo run` set this variable to describe xtask. A recipe must not
/// inherit them: a build script that watches one rebuilds under the recipe and
/// again outside it, and `cargo-machete` takes `CARGO` without `CARGO_PKG_NAME`
/// to mean it runs as `cargo machete`.
fn set_by_cargo_run(name: &str) -> bool {
    name == "CARGO"
        || [
            "CARGO_PKG_",
            "CARGO_MANIFEST_",
            "CARGO_BIN_",
            "CARGO_CRATE_",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recipe_sees_the_users_cargo_settings_but_not_xtasks() {
        for name in ["CARGO", "CARGO_PKG_NAME", "CARGO_MANIFEST_DIR"] {
            assert!(set_by_cargo_run(name), "{name}");
        }
        for name in ["CARGO_HOME", "CARGO_TARGET_DIR", "CARGO_TERM_QUIET"] {
            assert!(!set_by_cargo_run(name), "{name}");
        }
    }

    #[test]
    fn rounds_advice_names_the_resolve_resume() {
        let advice = rounds_advice(136, Path::new("/wt"));

        assert!(advice.contains("just ship-stages 136 resolve"), "{advice}");
        assert!(advice.contains("/wt/.work/rounds"), "{advice}");
    }
}
