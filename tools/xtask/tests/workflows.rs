//! The repo's own workflows, `.patchbay/workflows/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use pb_core::{EdgeSession, Outcome, ShellStep, Step, Workflow, WorkflowId};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &Path) -> Result<Workflow> {
    let name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .context("a workflow file's name")?;
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(Workflow::from_toml(WorkflowId::new(name)?, &text)?)
}

fn bouncer() -> Result<Workflow> {
    read(&root().join(".patchbay/workflows/bouncer.toml"))
}

fn skill(step: &Step) -> Option<String> {
    let skill = match step {
        Step::Agent(step) => step.skill.as_ref(),
        Step::Route(step) => step.skill.as_ref(),
        _ => None,
    };
    skill.map(ToString::to_string)
}

fn shell<'a>(workflow: &'a Workflow, id: &str) -> Result<&'a ShellStep> {
    workflow
        .steps
        .iter()
        .find_map(|step| match step {
            Step::Shell(step) if step.id.to_string() == id => Some(step),
            _ => None,
        })
        .with_context(|| format!("a shell step `{id}`"))
}

/// The model of the route step `id`, a reviewer.
fn model<'a>(workflow: &'a Workflow, id: &str) -> Result<&'a str> {
    workflow
        .steps
        .iter()
        .find_map(|step| match step {
            Step::Route(step) if step.id.to_string() == id => step.model.as_deref(),
            _ => None,
        })
        .with_context(|| format!("a route step `{id}` with a model"))
}

const ISSUE: &str = "Size: S · Files: `a/` · Blocked by: nothing · Risk: normal";

/// `git` and `gh` as the door sees them: the branch of issue 7, `files`
/// changed, and `issue` as its text and labels.
fn stubs(issue: &str, files: &str) -> String {
    format!(
        r#"git() {{ case "$1" in
  branch) echo pb/7-thing ;;
  diff) cat <<'FILES'
{files}
FILES
  ;;
esac; }}
gh() {{ cat <<'ISSUE'
{issue}
ISSUE
}}"#
    )
}

fn work_dir() -> Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join(".work"))?;
    Ok(dir)
}

/// The reviewer the door sends the patch to.
fn pick(dir: &Path, stubs: &str) -> Result<String> {
    let workflow = bouncer()?;
    let door = shell(&workflow, "door")?;
    let (passed, output) = run(&door.command, dir, stubs)?;
    let outcome = if passed {
        Outcome::Success
    } else {
        Outcome::Fail
    };
    let (to, _) = next(&workflow, "door", &outcome).with_context(|| output.clone())?;
    Ok(to)
}

fn door(issue: &str, files: &str) -> Result<String> {
    pick(work_dir()?.path(), &stubs(issue, files))
}

/// Where `from` goes when it ends with `outcome`, and how that run starts.
fn next(workflow: &Workflow, from: &str, outcome: &Outcome) -> Option<(String, EdgeSession)> {
    workflow
        .edges
        .iter()
        .find(|edge| {
            edge.from.to_string() == from && workflow.edge_outcome(edge).as_ref() == Some(outcome)
        })
        .map(|edge| (edge.to.to_string(), edge.session))
}

/// Runs a step's command under `sh`, with `stubs` as shell functions in place
/// of the programs it calls.
fn run(command: &str, dir: &Path, stubs: &str) -> Result<(bool, String)> {
    let output = Command::new("sh")
        .current_dir(dir)
        .env("HOME", dir)
        .args(["-c", &format!("{stubs}\n{command}")])
        .output()
        .context("running sh")?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok((output.status.success(), text))
}

#[test]
fn every_repo_workflow_is_valid() -> Result<()> {
    let mut names = Vec::new();
    for entry in fs::read_dir(root().join(".patchbay/workflows"))? {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "toml") {
            continue;
        }

        let workflow = read(&path).with_context(|| path.display().to_string())?;
        let valid = workflow
            .validate()
            .map_err(|errors| anyhow!("{}: {errors:?}", path.display()))?;

        for step in &valid.workflow().steps {
            let Some(skill) = skill(step) else { continue };
            if let Some(name) = skill.strip_prefix("project:") {
                let file = root().join(".claude/skills").join(name).join("SKILL.md");
                assert!(file.is_file(), "{}: no skill {skill}", path.display());
            }
        }
        names.push(valid.workflow().id.to_string());
    }

    names.sort();
    assert_eq!(names, ["bouncer", "ship", "ship-full", "ship-light"]);
    Ok(())
}

#[test]
fn a_red_gate_returns_to_the_builder() -> Result<()> {
    let workflow = bouncer()?;
    let gate = shell(&workflow, "gate")?;
    let dir = tempfile::tempdir()?;
    let clean = "git() { :; }";

    let red = format!("{clean}\njust() {{ echo \"$1: a test failed\"; return 1; }}");
    let (passed, output) = run(&gate.command, dir.path(), &red)?;
    assert!(!passed, "a red gate passed: {output}");
    assert!(output.contains("gate: a test failed"), "{output}");

    let green = format!("{clean}\njust() {{ :; }}");
    let (passed, output) = run(&gate.command, dir.path(), &green)?;
    assert!(passed, "a green gate failed: {output}");

    assert_eq!(
        next(&workflow, "gate", &Outcome::Fail),
        Some(("builder".to_string(), EdgeSession::Continue))
    );
    Ok(())
}

#[test]
fn the_reviewer_never_shares_the_builders_session() -> Result<()> {
    let workflow = bouncer()?;
    let mut verifiers = Vec::new();
    for step in &workflow.steps {
        match skill(step).as_deref() {
            Some("project:verify") => verifiers.push(step.id().clone()),
            Some("project:builder") => assert_eq!(step.id().to_string(), "builder"),
            Some(other) => bail!("an unexpected skill {other}"),
            None => {}
        }
    }

    // A step's sessions are its own, so only a `continue` edge could carry one
    // over, and none enters a verifier.
    let names: Vec<String> = verifiers.iter().map(ToString::to_string).collect();
    assert_eq!(names, ["verify_first", "glance", "patdown"]);
    for edge in &workflow.edges {
        if verifiers.contains(&edge.to) {
            assert_eq!(
                edge.session,
                EdgeSession::Fresh,
                "{} → {}",
                edge.from,
                edge.to
            );
        }
    }
    assert_eq!(model(&workflow, "glance")?, "sonnet");
    assert_eq!(model(&workflow, "patdown")?, "opus");
    for reviewer in ["glance", "patdown"] {
        assert_eq!(
            next(&workflow, reviewer, &Outcome::Custom("fix".parse()?)),
            Some(("builder".to_string(), EdgeSession::Continue))
        );
    }
    Ok(())
}

#[test]
fn a_change_to_stored_events_gets_the_patdown() -> Result<()> {
    for file in [
        "crates/pb-core/src/patch/json.rs",
        "crates/pb-store/src/lib.rs",
    ] {
        assert_eq!(door(ISSUE, file)?, "patdown", "{file}");
    }
    let labelled = format!("{ISSUE}\nlabel: stored-format");
    assert_eq!(door(&labelled, "crates/pb-ui/src/lib.rs")?, "patdown");
    Ok(())
}

#[test]
fn a_change_to_the_protocol_the_daemon_git_or_the_checks_gets_the_patdown() -> Result<()> {
    for file in [
        "crates/pb-proto/src/lib.rs",
        "schema/patch.json",
        "crates/pb-daemon/src/serve.rs",
        "crates/pb-git/src/lib.rs",
        ".claude/hooks/merge-guard.py",
        ".claude/settings.json",
        "tools/xtask/src/lock.rs",
        ".patchbay/workflows/bouncer.toml",
        "justfile",
        ".github/workflows/ci.yml",
        ".config/nextest.toml",
        ".claude/skills/verify/SKILL.md",
        ".claude/skills/inspect/SKILL.md",
        ".claude/skills/qa/SKILL.md",
    ] {
        let files = format!("crates/pb-ui/src/lib.rs\n{file}");
        assert_eq!(door(ISSUE, &files)?, "patdown", "{file}");
    }
    Ok(())
}

#[test]
fn a_risky_path_that_git_quotes_gets_the_patdown() -> Result<()> {
    let quoted = r#""crates/pb-core/src/\303\251.rs""#;

    assert_eq!(door(ISSUE, quoted)?, "patdown");
    Ok(())
}

#[test]
fn a_change_to_the_app_only_gets_the_glance() -> Result<()> {
    let files = "crates/pb-ui/src/lib.rs\ncrates/pb-term/src/lib.rs\ndesign/tokens.json";

    assert_eq!(door(ISSUE, files)?, "glance");
    Ok(())
}

#[test]
fn a_high_risk_issue_gets_the_patdown() -> Result<()> {
    for body in [
        "Size: S · Files: `a/` · Blocked by: nothing · Risk: high",
        "## Contract\n\n- Size: S\n- **Risk:** high (skips checks)",
        "### Risk\n\nhigh\n\n### Out of scope\n\nNothing.",
        "Size: S · Risk: `high`",
        "Size: S, Risk: high",
        "Size: S · Risk : high",
        "Size: S · Risk: normal\n\n### Risk\n\nhigh",
    ] {
        assert_eq!(door(body, "crates/pb-ui/src/lib.rs")?, "patdown", "{body}");
    }
    // Words about risk are no rating.
    let prose = "The door looks for `Risk: high`.\n\nSize: S · Risk: normal";
    assert_eq!(door(prose, "crates/pb-ui/src/lib.rs")?, "glance");
    Ok(())
}

#[test]
fn only_a_plain_low_or_normal_rating_gets_the_glance() -> Result<()> {
    let app = "crates/pb-ui/src/lib.rs";
    for body in [
        "Risk: low",
        "Size: S · Risk: `normal` · Files: `a/`",
        "- **Risk:** Normal (only the app)",
        "### Risk\n\nlow\n\n### Out of scope\n\nNothing.",
    ] {
        assert_eq!(door(body, app)?, "glance", "{body}");
    }
    for body in [
        "A thing, with no contract.",
        "Size: S · Risk:",
        "Size: S · Risk: medium",
        "Size: S · Risk: normal/high",
        "Size: S · Risk: not low",
        "### Risk\n\n_No response_",
        "### Risk\n\n### Out of scope\n\nNothing.",
    ] {
        assert_eq!(door(body, app)?, "patdown", "{body}");
    }
    Ok(())
}

#[test]
fn an_unreadable_issue_gets_the_patdown() -> Result<()> {
    let app = "crates/pb-ui/src/lib.rs";
    let branch =
        format!("git() {{ case \"$1\" in branch) echo pb/7-thing ;; diff) echo {app} ;; esac; }}");
    let no_issue = format!("{branch}\ngh() {{ return 1; }}");
    let no_diff = format!(
        "git() {{ case \"$1\" in branch) echo pb/7-thing ;; diff) return 1 ;; esac; }}\ngh() {{ echo '{ISSUE}'; }}"
    );
    let no_number =
        format!("git() {{ case \"$1\" in diff) echo {app} ;; esac; }}\ngh() {{ echo '{ISSUE}'; }}");

    for stubs in [no_issue, no_diff, no_number] {
        let dir = work_dir()?;
        assert_eq!(pick(dir.path(), &stubs)?, "patdown", "{stubs}");
    }
    Ok(())
}

#[test]
fn a_patdown_after_a_glance_reviews_the_whole_diff() -> Result<()> {
    let dir = work_dir()?;
    let report = dir.path().join(".work/verify.md");

    pick(dir.path(), &stubs(ISSUE, "crates/pb-ui/src/lib.rs"))?;
    fs::write(&report, "Reviewed: abc\n")?;
    pick(dir.path(), &stubs(ISSUE, "crates/pb-git/src/lib.rs"))?;

    // With no report to go on from, the patdown starts at origin/main.
    assert!(!report.exists());
    let kept = fs::read_to_string(dir.path().join(".work/verify-1.md"))?;
    assert_eq!(kept, "Reviewed: abc\n");

    fs::write(&report, "Reviewed: def\n")?;
    pick(dir.path(), &stubs(ISSUE, "crates/pb-git/src/lib.rs"))?;
    assert!(
        report.exists(),
        "a second patdown lost the first one's report"
    );
    Ok(())
}

#[test]
fn every_earlier_reviewers_report_is_kept() -> Result<()> {
    let dir = work_dir()?;
    let report = dir.path().join(".work/verify.md");
    let app = stubs(ISSUE, "crates/pb-ui/src/lib.rs");
    let git = stubs(ISSUE, "crates/pb-git/src/lib.rs");

    pick(dir.path(), &app)?;
    fs::write(&report, "Reviewed: abc\n")?;
    pick(dir.path(), &git)?;
    fs::write(&report, "Reviewed: def\n")?;
    pick(dir.path(), &app)?;
    fs::write(&report, "Reviewed: 123\n")?;
    pick(dir.path(), &git)?;

    assert!(!report.exists());
    let kept = fs::read_to_string(dir.path().join(".work/verify-1.md"))?;
    assert_eq!(kept, "Reviewed: abc\nReviewed: 123\n");

    // The patdown only learns of them from its skill.
    let skill = fs::read_to_string(root().join(".claude/skills/verify/SKILL.md"))?;
    assert!(skill.contains("`.work/verify-1.md`"));
    Ok(())
}

#[test]
fn the_pull_request_says_which_reviewer_looked() -> Result<()> {
    let workflow = bouncer()?;
    let pr = shell(&workflow, "pr")?;
    let dir = work_dir()?;
    fs::write(dir.path().join(".work/pr.md"), "xtask: a thing\n\nWhat.\n")?;
    pick(dir.path(), &stubs(ISSUE, "crates/pb-ui/src/lib.rs"))?;
    pick(dir.path(), &stubs(ISSUE, "crates/pb-git/src/lib.rs"))?;
    pick(dir.path(), &stubs(ISSUE, "crates/pb-git/src/lib.rs"))?;

    let stubs = r#"git() { case "$1" in branch) echo pb/7-thing ;; esac; }
cargo() { echo packet; }
gh() { case "$1 $2" in "pr view") echo OPEN ;; esac; }"#;
    let (passed, output) = run(&pr.command, dir.path(), stubs)?;

    assert!(passed, "{output}");
    let body = fs::read_to_string(dir.path().join(".work/pr-body.md"))?;
    assert!(
        body.contains("\nReviewed by: glance (Sonnet), patdown (Opus)\n"),
        "{body}"
    );
    Ok(())
}

#[test]
fn a_red_ci_run_returns_to_the_builder() -> Result<()> {
    let workflow = bouncer()?;
    let pr = shell(&workflow, "pr")?;
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join(".work"))?;
    fs::write(dir.path().join(".work/pr.md"), "xtask: a thing\n\nWhat.\n")?;
    let stubs = |checks: u8| {
        format!(
            r#"git() {{ case "$1" in branch) echo pb/7-thing ;; esac; }}
cargo() {{ echo packet; }}
gh() {{
  case "$1 $2" in
    "pr view") echo OPEN ;;
    "pr checks") return {checks} ;;
  esac
}}"#
        )
    };

    let (passed, output) = run(&pr.command, dir.path(), &stubs(1))?;
    assert!(!passed, "a red CI run passed: {output}");
    let (passed, output) = run(&pr.command, dir.path(), &stubs(0))?;
    assert!(passed, "a green CI run failed: {output}");

    let body = fs::read_to_string(dir.path().join(".work/pr-body.md"))?;
    assert!(body.starts_with("Closes #7\n"), "{body}");
    assert!(body.contains("What.") && body.contains("packet"), "{body}");
    assert_eq!(
        next(&workflow, "pr", &Outcome::Fail),
        Some(("builder".to_string(), EdgeSession::Continue))
    );
    Ok(())
}

#[test]
fn the_pull_request_takes_only_the_reviewers_tests() -> Result<()> {
    let workflow = bouncer()?;
    let pr = shell(&workflow, "pr")?;
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join(".work"))?;
    fs::write(dir.path().join(".work/pr.md"), "xtask: a thing\n\nWhat.\n")?;
    let stubs = |status: &str| {
        format!(
            r#"git() {{ case "$1" in
  branch) echo pb/7-thing ;;
  status) printf '%s\n' "{status}" ;;
  *) echo "git $1" >> calls ;;
esac; }}
cargo() {{ echo packet; }}
gh() {{ case "$1 $2" in "pr view") echo OPEN ;; esac; }}"#
        )
    };

    let fix = "?? tools/xtask/tests/edge.rs\n M crates/pb-git/src/lib.rs";
    let (passed, output) = run(&pr.command, dir.path(), &stubs(fix))?;
    assert!(!passed, "a change to source went in: {output}");
    assert!(!dir.path().join("calls").exists(), "git ran past it");

    let test = "?? tools/xtask/tests/edge.rs";
    let (passed, output) = run(&pr.command, dir.path(), &stubs(test))?;
    assert!(passed, "the reviewer's test stopped the step: {output}");
    let calls = fs::read_to_string(dir.path().join("calls"))?;
    assert_eq!(calls, "git add\ngit commit\ngit push\n");
    Ok(())
}

#[test]
fn no_eleventh_pull_request_is_opened() -> Result<()> {
    let workflow = bouncer()?;
    let pr = shell(&workflow, "pr")?;
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join(".work"))?;
    fs::write(dir.path().join(".work/pr.md"), "xtask: a thing\n\nWhat.\n")?;
    let stubs = |open: u8| {
        format!(
            r#"git() {{ case "$1" in branch) echo pb/7-thing ;; esac; }}
cargo() {{ echo packet; }}
gh() {{ case "$1 $2" in
  "pr list") echo {open} ;;
  "pr create") : > created ;;
esac; }}"#
        )
    };

    let (passed, output) = run(&pr.command, dir.path(), &stubs(10))?;
    assert!(!passed, "an eleventh pull request: {output}");
    assert!(!dir.path().join("created").exists(), "{output}");

    let (passed, output) = run(&pr.command, dir.path(), &stubs(9))?;
    assert!(passed, "{output}");
    assert!(dir.path().join("created").exists(), "{output}");
    Ok(())
}
