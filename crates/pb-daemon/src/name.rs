//! A patch's name: given with `--name`, else a slug of its brief; the first
//! free one of `name`, `name-2`, `name-3`… (§ Workdirs).

use anyhow::bail;
use pb_core::PatchName;

/// How many words of the brief a slug takes.
const SLUG_WORDS: usize = 5;

/// How long a slug gets, in characters.
const SLUG_LENGTH: usize = 40;

/// How many suffixes are tried before giving up.
const MAX_SUFFIX: u32 = 1000;

/// The brief's first few words, lowercase ASCII joined by `-`; `patch` when
/// it has none.
pub(crate) fn slug(brief: &str) -> PatchName {
    let lower = brief.to_ascii_lowercase();
    let words = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .take(SLUG_WORDS);
    let mut slug = String::new();
    for word in words {
        let separator = usize::from(!slug.is_empty());
        if slug.len() + separator + word.len() > SLUG_LENGTH {
            break;
        }
        if separator == 1 {
            slug.push('-');
        }
        slug.push_str(word);
    }
    if slug.is_empty() {
        // A first word longer than the cap still names the patch.
        slug = lower
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(SLUG_LENGTH)
            .collect();
    }
    PatchName::new(slug).unwrap_or_else(|_| fallback())
}

fn fallback() -> PatchName {
    PatchName::new("patch").unwrap_or_else(|_| unreachable!("`patch` is a valid name"))
}

/// The first of `wanted`, `wanted-2`, `wanted-3`… that `taken` says is free.
pub(crate) fn first_free(
    wanted: &PatchName,
    mut taken: impl FnMut(&PatchName) -> anyhow::Result<bool>,
) -> anyhow::Result<PatchName> {
    if !taken(wanted)? {
        return Ok(wanted.clone());
    }
    for n in 2..=MAX_SUFFIX {
        let candidate = PatchName::new(format!("{wanted}-{n}"))?;
        if !taken(&candidate)? {
            return Ok(candidate);
        }
    }
    bail!("`{wanted}` and its first {MAX_SUFFIX} suffixes are all taken")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_takes_the_briefs_first_words() {
        let names = [
            slug("Add rate limiting to the API, please!"),
            slug("  ¿¡!  "),
            slug("Fix #42"),
        ];

        let names: Vec<&str> = names.iter().map(PatchName::as_str).collect();
        assert_eq!(names, ["add-rate-limiting-to-the", "patch", "fix-42"]);
    }

    #[test]
    fn first_free_skips_taken_names() {
        let wanted = PatchName::new("x").unwrap();
        let taken = ["x", "x-2"];

        let free = first_free(&wanted, |name| Ok(taken.contains(&name.as_str()))).unwrap();

        assert_eq!(free.as_str(), "x-3");
    }

    // qa (#127): briefs at the slug's edges.

    #[test]
    fn slug_of_a_long_first_word_is_capped() {
        let word = "a".repeat(60);

        let name = slug(&format!("{word} tail"));

        assert_eq!(name.as_str(), "a".repeat(40));
    }

    #[test]
    fn slug_of_any_brief_is_a_valid_name() {
        for brief in [
            "",
            "   ",
            "Ünïcode café fix",
            "--x--",
            "日本語",
            "a-b_c.d",
            "ABC",
        ] {
            let name = slug(brief);

            assert!(PatchName::new(name.as_str()).is_ok(), "{brief}: {name}");
            assert!(name.as_str().len() <= 40, "{brief}: {name}");
            assert!(!name.as_str().ends_with('-'), "{brief}: {name}");
        }
    }

    #[test]
    fn first_free_passes_errors_through() {
        let wanted = PatchName::new("x").unwrap();

        let free = first_free(&wanted, |_| anyhow::bail!("git is gone"));

        assert!(free.is_err());
    }
}
