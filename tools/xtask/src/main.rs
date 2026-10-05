use std::process::{Command, ExitCode};

use anyhow::{Context, Result, bail};
use xtask::{deps, licence, tests_first, workspace};

const USAGE: &str = "usage: cargo xtask <licences | check-deps | tests-first <base>>";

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
