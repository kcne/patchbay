use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};
use xtask::{deps, licence, tests_first, touched, workspace};

const USAGE: &str = "usage: cargo xtask <licences | check-deps | tests-first <base> | touched>";

fn main() -> Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = workspace::root();
    let members = workspace::load(&root)?;

    let problems: Vec<String> = match args.first().map(String::as_str) {
        Some("licences") => licence::missing_licence(&members)
            .into_iter()
            .map(|name| format!("{name}: license must be \"{}\"", licence::LICENCE))
            .collect(),
        Some("check-deps") => deps::violations(&members)
            .iter()
            .map(ToString::to_string)
            .collect(),
        Some("tests-first") => {
            let base = args.get(1).context(USAGE)?;
            let diff = git(
                &root,
                &[
                    "diff",
                    "--unified=0",
                    "--no-color",
                    "--no-ext-diff",
                    &format!("{base}...HEAD"),
                ],
            )?;
            let changes = tests_first::parse_diff(&diff);
            tests_first::crates_missing_tests(&members, &changes)
                .into_iter()
                .map(|name| {
                    format!("{name}: src/ changed but no test did (add tests, or label the PR no-tests-needed)")
                })
                .collect()
        }
        Some("touched") => {
            // Prints `--package` flags for nextest; nothing when no crate changed.
            let changed = changed_since_main(&root)?;
            let flags: Vec<String> = touched::touched_crates(&members, &changed)
                .into_iter()
                .map(|name| format!("--package {name}"))
                .collect();
            println!("{}", flags.join(" "));
            Vec::new()
        }
        _ => bail!(USAGE),
    };

    for problem in &problems {
        eprintln!("{problem}");
    }
    Ok(if problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn git(root: &std::path::Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").current_dir(root).args(args).output()?;
    if !output.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8(output.stdout)?)
}

/// Committed, uncommitted and untracked files that differ from where this
/// branch left `origin/main` (or `main` when there is no remote).
fn changed_since_main(root: &std::path::Path) -> Result<Vec<std::path::PathBuf>> {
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
        .map(std::path::PathBuf::from)
        .collect())
}
