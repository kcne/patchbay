use std::process::ExitCode;

use anyhow::{Result, bail};
use xtask::{licence, workspace};

const USAGE: &str = "usage: cargo xtask <licences>";

fn main() -> Result<ExitCode> {
    let command = std::env::args().nth(1);
    let members = workspace::load(&workspace::root())?;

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
        _ => bail!(USAGE),
    }
}
