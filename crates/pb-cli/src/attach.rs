//! `patchbay attach`: picks the run whose terminal to open.

use pb_client::Client;

use crate::Failure;

/// Attaches to `patch`'s run `word`, else its only live interactive run.
pub(crate) fn run(_client: &mut Client, _patch: &str, _word: Option<&str>) -> Result<(), Failure> {
    todo!("pick the run and attach to its terminal")
}
