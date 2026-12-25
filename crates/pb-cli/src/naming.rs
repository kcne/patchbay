//! How a person names a patch or an ask: a patch by its name or a unique id
//! prefix, an ask by its patch's name (when it has one open ask) or a unique
//! id prefix, git-like.

use pb_proto::{AskView, PatchSummary};

/// A name that picked nothing, or too much; the message lists the candidates.
pub(crate) struct NotOne(pub(crate) String);

/// The patch `word` names: its name, else a unique prefix of its id.
pub(crate) fn patch<'a>(
    patches: &'a [PatchSummary],
    word: &str,
) -> Result<&'a PatchSummary, NotOne> {
    if let Some(named) = patches.iter().find(|patch| patch.name == word) {
        return Ok(named);
    }
    let matches: Vec<&PatchSummary> = patches
        .iter()
        .filter(|patch| !word.is_empty() && patch.id.to_string().starts_with(word))
        .collect();
    match matches.as_slice() {
        [one] => Ok(one),
        [] => Err(NotOne(format!(
            "no patch `{word}`; patches: {}",
            list(patches.iter().map(|patch| patch.name.clone()).collect())
        ))),
        many => Err(NotOne(format!(
            "`{word}` names several patches:\n{}",
            many.iter()
                .map(|patch| format!("  {}  {}", patch.id, patch.name))
                .collect::<Vec<_>>()
                .join("\n")
        ))),
    }
}

/// The open ask `word` names: the only open ask of the patch called `word`,
/// else the ask whose id starts with `word`.
pub(crate) fn ask<'a>(
    asks: &'a [AskView],
    patches: &[PatchSummary],
    word: &str,
) -> Result<&'a AskView, NotOne> {
    let name_of = |ask: &AskView| {
        patches
            .iter()
            .find(|patch| patch.id == ask.patch)
            .map_or_else(|| ask.patch.to_string(), |patch| patch.name.clone())
    };
    // A patch goes by its name or its whole id, as `patch` reads it.
    let of_patch: Vec<&AskView> = asks
        .iter()
        .filter(|ask| name_of(ask) == word || ask.patch.to_string() == word)
        .collect();
    let matches = if of_patch.is_empty() {
        asks.iter()
            .filter(|ask| !word.is_empty() && ask.id.to_string().starts_with(word))
            .collect()
    } else {
        of_patch
    };
    match matches.as_slice() {
        [one] => Ok(one),
        [] if patches.iter().any(|patch| patch.name == word) => {
            Err(NotOne(format!("patch `{word}` has no open ask")))
        }
        [] => Err(NotOne(format!("no open ask or patch `{word}`"))),
        many => Err(NotOne(format!(
            "`{word}` names several asks:\n{}",
            many.iter()
                .map(|ask| format!("  {}  {}", ask.id, name_of(ask)))
                .collect::<Vec<_>>()
                .join("\n")
        ))),
    }
}

fn list(names: Vec<String>) -> String {
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    }
}
