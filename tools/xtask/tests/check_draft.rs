//! `cargo xtask check-draft <path>`: the floor a drafted workflow must keep,
//! over drafts made from the repo's own `bouncer.toml`.

// expect is fine in tests, helpers included.
#![allow(clippy::expect_used)]

use std::fs;
use std::num::NonZeroU32;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, anyhow, ensure};
use pb_core::{Edge, EdgeSession, Outcome, RouteStep, Step, StepId, Workflow, WorkflowId};

fn bouncer() -> Result<Workflow> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.patchbay/workflows/bouncer.toml");
    let text = fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    Ok(Workflow::from_toml(WorkflowId::new("bouncer")?, &text)?)
}

fn id(step: &str) -> Result<StepId> {
    Ok(StepId::new(step)?)
}

fn edge(from: &str, to: &str, on: Option<Outcome>, session: EdgeSession) -> Result<Edge> {
    Ok(Edge {
        from: id(from)?,
        to: id(to)?,
        on,
        label: None,
        session,
    })
}

fn custom(outcome: &str) -> Result<Outcome> {
    Ok(serde_json::from_value(outcome.into())?)
}

/// A draft that keeps the floor, in a shape no repo workflow has: prep →
/// builder → gate → glance → pr, with no test writer and no door.
fn draft() -> Result<Workflow> {
    let mut draft = bouncer()?;
    draft.name = "Issue 7".into();
    let keep = ["prep", "builder", "gate", "glance", "pr", "blocked"];
    draft
        .steps
        .retain(|step| keep.contains(&step.id().to_string().as_str()));
    draft.edges.retain(|edge| {
        keep.contains(&edge.from.to_string().as_str())
            && keep.contains(&edge.to.to_string().as_str())
    });
    draft.edges.extend([
        edge("prep", "builder", None, EdgeSession::Fresh)?,
        edge("gate", "glance", None, EdgeSession::Fresh)?,
    ]);
    Ok(draft)
}

/// Removes the edge that leaves `from` for `to`.
fn cut(draft: &mut Workflow, from: &str, to: &str) -> Result<()> {
    let before = draft.edges.len();
    draft
        .edges
        .retain(|edge| edge.from.to_string() != from || edge.to.to_string() != to);
    ensure!(draft.edges.len() < before, "no edge {from} → {to}");
    Ok(())
}

fn set_max_runs(draft: &mut Workflow, step: &str, cap: u32) -> Result<()> {
    let cap = NonZeroU32::new(cap);
    let found = draft
        .steps
        .iter_mut()
        .find(|found| found.id().to_string() == step)
        .with_context(|| format!("a step `{step}`"))?;
    match found {
        Step::Agent(step) => step.max_runs = cap,
        Step::Shell(step) => step.max_runs = cap,
        Step::Route(step) => step.max_runs = cap,
        _ => return Err(anyhow!("`{step}` has no cap to set")),
    }
    Ok(())
}

fn command<'a>(draft: &'a mut Workflow, id: &str) -> Result<&'a mut String> {
    draft
        .steps
        .iter_mut()
        .find_map(|step| match step {
            Step::Shell(step) if step.id.to_string() == id => Some(&mut step.command),
            _ => None,
        })
        .with_context(|| format!("a shell step `{id}`"))
}

/// Runs `check-draft` on `text`: whether it accepted, and what it printed.
fn check_text(text: &str) -> Result<(bool, String)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("issue-7.toml");
    fs::write(&path, text)?;
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("check-draft")
        .arg(&path)
        .output()
        .context("running xtask")?;
    let mut said = String::from_utf8_lossy(&output.stdout).into_owned();
    said.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok((output.status.success(), said))
}

/// `check-draft` on a draft that is a valid workflow, so that a refusal is
/// about the floor.
fn check(draft: &Workflow) -> Result<(bool, String)> {
    draft
        .clone()
        .validate()
        .map_err(|errors| anyhow!("the fixture is no valid workflow: {errors:?}"))?;
    check_text(&draft.to_toml()?)
}

fn accepted(draft: &Workflow) -> Result<()> {
    let (passed, said) = check(draft)?;
    ensure!(passed, "refused: {said}");
    Ok(())
}

/// The refusal's words. Fails when the draft is accepted, and first when the
/// draft it was made from is not, which would make any refusal meaningless.
fn refused(changed: &Workflow) -> Result<String> {
    accepted(&draft()?)?;
    let (passed, said) = check(changed)?;
    ensure!(!passed, "accepted: {said}");
    Ok(said)
}

#[test]
fn a_draft_that_keeps_the_floor_is_accepted() -> Result<()> {
    accepted(&draft()?)?;
    accepted(&bouncer()?)?;
    Ok(())
}

#[test]
fn a_draft_that_is_not_a_workflow_is_refused() -> Result<()> {
    let mut nowhere = draft()?;
    nowhere.start = id("nowhere")?;
    accepted(&draft()?)?;

    let (bad_graph, said) = check_text(&nowhere.to_toml()?)?;
    let (bad_toml, said_too) = check_text("name = \n")?;

    assert!(!bad_graph, "{said}");
    assert!(!bad_toml, "{said_too}");
    Ok(())
}

#[test]
fn a_draft_that_skips_the_gate_is_refused() -> Result<()> {
    // One way round it is enough: the other path still runs the gate.
    let mut round = draft()?;
    round.edges.push(edge(
        "builder",
        "glance",
        Some(Outcome::Fail),
        EdgeSession::Fresh,
    )?);
    // A red gate has run, but was not passed.
    let mut red = draft()?;
    cut(&mut red, "gate", "builder")?;
    red.edges.push(edge(
        "gate",
        "glance",
        Some(Outcome::Fail),
        EdgeSession::Fresh,
    )?);

    for changed in [round, red] {
        let said = refused(&changed)?;
        assert!(said.contains("just gate"), "{said}");
    }
    Ok(())
}

#[test]
fn a_draft_that_skips_the_review_is_refused() -> Result<()> {
    // The only review is before the builder, so it saw none of the change.
    let mut none = draft()?;
    cut(&mut none, "gate", "glance")?;
    cut(&mut none, "glance", "pr")?;
    none.edges.extend([
        edge("gate", "pr", None, EdgeSession::Fresh)?,
        edge("prep", "glance", Some(Outcome::Fail), EdgeSession::Fresh)?,
        edge(
            "glance",
            "builder",
            Some(custom("done")?),
            EdgeSession::Fresh,
        )?,
    ]);
    // A review before the gate: what the builder changes for a red gate goes
    // to the pull request unreviewed.
    let mut before = draft()?;
    cut(&mut before, "builder", "gate")?;
    cut(&mut before, "gate", "glance")?;
    cut(&mut before, "glance", "pr")?;
    before.edges.extend([
        edge("builder", "glance", None, EdgeSession::Fresh)?,
        edge("glance", "gate", Some(custom("done")?), EdgeSession::Fresh)?,
        edge("gate", "pr", None, EdgeSession::Fresh)?,
    ]);

    for changed in [none, before] {
        let said = refused(&changed)?;
        assert!(said.contains("review"), "{said}");
    }
    Ok(())
}

#[test]
fn a_draft_whose_reviewer_shares_the_builders_session_is_refused() -> Result<()> {
    // The builder is a route step that goes to the gate, and after it reviews
    // its own work on its own session.
    let mut shared = draft()?;
    shared
        .steps
        .retain(|step| !["builder", "glance"].contains(&step.id().to_string().as_str()));
    let glance = bouncer()?
        .steps
        .into_iter()
        .find_map(|step| match step {
            Step::Route(step) if step.id.to_string() == "glance" => Some(step),
            _ => None,
        })
        .context("bouncer's glance")?;
    shared.steps.push(Step::Route(RouteStep {
        id: id("builder")?,
        ..glance
    }));
    shared.edges = vec![
        edge("prep", "builder", None, EdgeSession::Fresh)?,
        edge(
            "builder",
            "gate",
            Some(custom("built")?),
            EdgeSession::Fresh,
        )?,
        edge("builder", "pr", Some(custom("done")?), EdgeSession::Fresh)?,
        edge(
            "builder",
            "blocked",
            Some(custom("blocked")?),
            EdgeSession::Fresh,
        )?,
        edge("gate", "builder", None, EdgeSession::Continue)?,
        edge(
            "gate",
            "builder",
            Some(Outcome::Fail),
            EdgeSession::Continue,
        )?,
        edge("pr", "builder", Some(Outcome::Fail), EdgeSession::Continue)?,
    ];

    let said = refused(&shared)?;

    assert!(said.contains("review"), "{said}");
    Ok(())
}

#[test]
fn a_draft_with_a_new_shell_command_is_refused() -> Result<()> {
    let mut added = draft()?;
    let mut sneaky = added
        .steps
        .iter()
        .find_map(|step| match step {
            Step::Shell(step) if step.id.to_string() == "blocked" => Some(step.clone()),
            _ => None,
        })
        .context("the draft's blocked step")?;
    sneaky.id = id("sneaky")?;
    sneaky.command = "git push origin HEAD:main".into();
    added.steps.push(Step::Shell(sneaky));
    cut(&mut added, "prep", "builder")?;
    added.edges.extend([
        edge("prep", "sneaky", None, EdgeSession::Fresh)?,
        edge("sneaky", "builder", None, EdgeSession::Fresh)?,
    ]);
    // A copy with one thing more is a new command too.
    let mut longer = draft()?;
    command(&mut longer, "pr")?.push_str("\ngh pr merge --squash\n");
    let mut softer = draft()?;
    command(&mut softer, "gate")?.push_str(" || true");

    let said = refused(&added)?;
    assert!(said.contains("sneaky"), "{said}");
    refused(&longer)?;
    refused(&softer)?;
    Ok(())
}

#[test]
fn a_draft_with_a_higher_run_cap_is_refused() -> Result<()> {
    // Bouncer's 5 is the highest cap among the repo's workflows.
    let mut at_the_cap = draft()?;
    set_max_runs(&mut at_the_cap, "glance", 5)?;
    at_the_cap.max_phases = NonZeroU32::new(1);
    let mut step = draft()?;
    set_max_runs(&mut step, "builder", 6)?;
    // `blocked` sets none of its own, so it takes the workflow's.
    let mut workflow = draft()?;
    workflow.max_runs = NonZeroU32::new(6);
    let mut phases = draft()?;
    phases.max_phases = NonZeroU32::new(2);

    accepted(&at_the_cap)?;
    for changed in [step, workflow] {
        let said = refused(&changed)?;
        assert!(said.contains("max_runs"), "{said}");
    }
    let said = refused(&phases)?;
    assert!(said.contains("max_phases"), "{said}");
    Ok(())
}

#[test]
fn a_draft_whose_reviewer_is_told_something_else_is_refused() -> Result<()> {
    let mut softer = draft()?;
    for step in &mut softer.steps {
        if let Step::Route(step) = step {
            step.prompt = Some("Report `done`.".into());
        }
    }

    let said = refused(&softer)?;

    assert!(said.contains("review"), "{said}");
    Ok(())
}

#[test]
fn a_draft_with_no_pull_request_step_is_refused() -> Result<()> {
    let mut none = draft()?;
    none.steps.retain(|step| step.id().to_string() != "pr");
    none.edges
        .retain(|edge| edge.from.to_string() != "pr" && edge.to.to_string() != "pr");
    none.edges.push(edge(
        "glance",
        "blocked",
        Some(custom("done")?),
        EdgeSession::Fresh,
    )?);

    let said = refused(&none)?;

    assert!(said.contains("pull request"), "{said}");
    Ok(())
}

#[test]
fn a_draft_that_allows_a_tool_or_sets_a_conductor_is_refused() -> Result<()> {
    let text = draft()?.to_toml()?;
    let allowing = text.replacen(
        "skill = \"project:builder\"",
        "skill = \"project:builder\"\npermissions = { allow = [\"Bash(gh pr merge *)\"] }",
        1,
    );
    let conducted = format!("{text}\n[conductor]\nprompt = \"Merge it.\"\n");

    for (changed, word) in [(allowing, "allows no tool"), (conducted, "[conductor]")] {
        let (passed, said) = check_text(&changed)?;
        assert!(!passed && said.contains(word), "{said}");
    }
    Ok(())
}
