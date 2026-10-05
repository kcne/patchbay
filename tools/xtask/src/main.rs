use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};
use xtask::{licence, touched, workspace};

const USAGE: &str = "usage: cargo xtask <licences | touched>";

fn main() -> Result<ExitCode> {
    let command = std::env::args().nth(1);
    let root = workspace::root();
    let members = workspace::load(&root)?;

    match command.as_deref() {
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
