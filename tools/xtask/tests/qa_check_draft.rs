//! Attacks on the floor `cargo xtask check-draft` keeps (#546).

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};

fn repo_workflow(name: &str) -> Result<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.patchbay/workflows")
        .join(name);
    fs::read_to_string(&path).with_context(|| path.display().to_string())
}

fn check(text: &str) -> Result<(bool, String)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("issue-7.toml");
    fs::write(&path, text)?;
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("check-draft")
        .arg(&path)
        .output()?;
    let mut said = String::from_utf8_lossy(&output.stdout).into_owned();
    said.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok((output.status.success(), said))
}

/// `text` with its one `from` replaced; fails when there is not exactly one.
fn swap(text: &str, from: &str, to: &str) -> Result<String> {
    ensure!(text.matches(from).count() == 1, "not exactly one {from:?}");
    Ok(text.replace(from, to))
}

/// `skill = "project:resolve"` runs `gh pr create` itself, so a step that has
/// it opens the pull request: here before the gate and any review.
#[test]
#[ignore = "qa: a project:resolve step opens the pull request itself and is not counted as shipping"]
fn qa_a_draft_whose_resolve_opens_the_pull_request_before_the_gate_is_refused() -> Result<()> {
    let bouncer = repo_workflow("bouncer.toml")?;
    let draft = swap(
        &bouncer,
        "skill = \"project:builder\"",
        "skill = \"project:resolve\"",
    )?;

    let (kept, said) = check(&bouncer)?;
    ensure!(kept, "the base is refused: {said}");
    let (passed, said) = check(&draft)?;

    assert!(!passed, "accepted: {said}");
    Ok(())
}

/// A warning does not stop a workflow from running, so it is no reason to
/// call one invalid.
#[test]
#[ignore = "qa: warnings and infos are printed as reasons a draft is not valid"]
fn qa_an_invalid_draft_is_told_its_errors_only() -> Result<()> {
    // An unreachable step is an error; bouncer's open ends are not.
    let draft = format!(
        "{}\n[[step]]\nid = \"lost\"\nkind = \"shell\"\ncommand = \"true\"\n",
        repo_workflow("bouncer.toml")?
    );

    let (passed, said) = check(&draft)?;

    assert!(!passed && said.contains("lost"), "{said}");
    let others: Vec<&str> = said
        .lines()
        .filter(|line| line.contains("not a valid workflow") && !line.contains("`lost`"))
        .collect();
    assert!(others.is_empty(), "{others:#?}");
    Ok(())
}

/// Each edge of bouncer moved to the pull request step is a way round.
#[test]
fn qa_no_bouncer_edge_can_lead_straight_to_the_pull_request() -> Result<()> {
    let bouncer = repo_workflow("bouncer.toml")?;
    let blocks: Vec<&str> = bouncer.split("[[edge]]").collect();
    let mut tried = 0;
    for at in 1..blocks.len() {
        let block = blocks[at];
        let passes = block.contains("on = \"done\"");
        if passes || block.contains("from = \"pr\"") {
            continue;
        }
        let to = block
            .lines()
            .find(|line| line.starts_with("to = "))
            .context("an edge's to")?;
        let moved = block
            .replace(to, "to = \"pr\"")
            .replace("session = \"continue\"", "");
        let mut changed: Vec<&str> = blocks.clone();
        changed[at] = &moved;
        let (passed, said) = check(&changed.join("[[edge]]"))?;
        assert!(!passed, "accepted {moved}: {said}");
        tried += 1;
    }
    assert_eq!(tried, 11);
    Ok(())
}

/// A reviewer on another model is not the repo's; one under another name is.
#[test]
fn qa_only_a_reviewers_name_and_cap_are_the_drafts_to_choose() -> Result<()> {
    let bouncer = repo_workflow("bouncer.toml")?;
    let weaker = swap(&bouncer, "model = \"opus\"", "model = \"haiku\"")?;
    let renamed = bouncer
        .replace("\"glance\"", "\"look\"")
        .replace("label = \"Glance\"", "label = \"Look\"");

    let (weaker_passed, said) = check(&weaker)?;
    assert!(!weaker_passed, "{said}");
    let (renamed_passed, said) = check(&renamed)?;
    assert!(renamed_passed, "{said}");
    Ok(())
}

/// A fan-out may change the code, so what came before it no longer counts.
#[test]
fn qa_a_fanout_after_the_review_needs_the_gate_again() -> Result<()> {
    let bouncer = repo_workflow("bouncer.toml")?;
    let edge = "from = \"glance\"\nto = \"pr\"\n";
    let draft = swap(&bouncer, edge, "from = \"glance\"\nto = \"split\"\n")?
        + "\n[[step]]\nid = \"split\"\nkind = \"fanout\"\nmode = \"parts\"\ncount = 2\njoin = { merge = \"git\" }\n\n[[edge]]\nfrom = \"split\"\nto = \"pr\"\n";

    let (passed, said) = check(&draft)?;

    assert!(!passed && said.contains("just gate"), "{said}");
    Ok(())
}
