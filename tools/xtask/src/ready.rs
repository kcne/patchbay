//! An issue is ready for a patch when its contract is complete: behaviour,
//! acceptance tests, a size of at most M, files, risk and no open blocker.

use anyhow::Result;

/// What `ready` reads of a GitHub issue.
#[derive(Debug, Clone)]
pub struct Issue {
    pub title: String,
    pub body: String,
    pub open: bool,
}

/// The contract of a ready issue.
#[derive(Debug, Clone)]
pub struct Contract {
    pub size: String,
    pub files: String,
    pub blocked_by: Vec<u32>,
    pub risk: String,
    pub tests: Vec<String>,
}

/// The contract of issue `number`, or one line per missing or wrong field,
/// each starting with the field's name. `fetch` reads an issue by number.
pub fn check(
    _number: u32,
    _fetch: impl FnMut(u32) -> Result<Issue>,
) -> Result<std::result::Result<Contract, Vec<String>>> {
    todo!()
}
