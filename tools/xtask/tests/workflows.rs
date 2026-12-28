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

fn owner() -> Result<Workflow> {
    read(&root().join(".patchbay/workflows/owner.toml"))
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
    assert_eq!(names, ["owner", "ship", "ship-full", "ship-light"]);
    Ok(())
}

#[test]
fn a_red_gate_returns_to_the_owner() -> Result<()> {
    let workflow = owner()?;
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
        Some(("owner".to_string(), EdgeSession::Continue))
    );
    Ok(())
}

#[test]
fn the_verifier_never_shares_the_owners_session() -> Result<()> {
    let workflow = owner()?;
    let mut verifiers = Vec::new();
    for step in &workflow.steps {
        match skill(step).as_deref() {
            Some("project:verify") => verifiers.push(step.id().clone()),
            Some("project:owner") => assert_eq!(step.id().to_string(), "owner"),
            Some(other) => bail!("an unexpected skill {other}"),
            None => {}
        }
    }

    // A step's sessions are its own, so only a `continue` edge could carry one
    // over, and none enters a verifier.
    assert_eq!(verifiers.len(), 2, "{verifiers:?}");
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
    Ok(())
}

#[test]
fn a_red_ci_run_returns_to_the_owner() -> Result<()> {
    let workflow = owner()?;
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
        Some(("owner".to_string(), EdgeSession::Continue))
    );
    Ok(())
}

#[test]
fn the_pull_request_takes_only_the_verifiers_tests() -> Result<()> {
    let workflow = owner()?;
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
    assert!(passed, "the verifier's test stopped the step: {output}");
    let calls = fs::read_to_string(dir.path().join("calls"))?;
    assert_eq!(calls, "git add\ngit commit\ngit push\n");
    Ok(())
}

#[test]
fn no_eleventh_pull_request_is_opened() -> Result<()> {
    let workflow = owner()?;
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
