//! Second round of attacks on `cargo xtask check-draft` (#546): the skills that
//! open a pull request, and the shape `/pick` names first.

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};

fn bouncer() -> Result<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.patchbay/workflows/bouncer.toml");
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

/// Every skill that leads to `gh pr create` is refused by name, and a skill
/// that only builds is not.
#[test]
fn qa_each_skill_that_opens_a_pull_request_is_refused_by_name() -> Result<()> {
    let bouncer = bouncer()?;
    let with = |skill: &str| {
        bouncer.replace(
            "skill = \"project:builder\"",
            &format!("skill = \"{skill}\""),
        )
    };

    for skill in ["project:resolve", "project:ship", "project:autoship"] {
        let (passed, said) = check(&with(skill))?;
        assert!(!passed && said.contains(skill), "{skill}: {said}");
    }
    let (passed, said) = check(&with("project:build"))?;
    assert!(passed, "{said}");
    Ok(())
}

/// Work with no code to test: bouncer without `verify_first`.
#[test]
fn qa_a_draft_without_verify_first_is_accepted() -> Result<()> {
    let bouncer = bouncer()?;
    let blocks: Vec<&str> = bouncer.split("\n[[").collect();
    let kept: Vec<String> = blocks
        .iter()
        .filter(|block| {
            !block.contains("id = \"verify_first\"") && !block.contains("from = \"verify_first\"")
        })
        .map(|block| block.replace("to = \"verify_first\"", "to = \"builder\""))
        .collect();
    ensure!(kept.len() < blocks.len(), "nothing was cut");

    let (passed, said) = check(&kept.join("\n[["))?;

    assert!(passed, "{said}");
    Ok(())
}
