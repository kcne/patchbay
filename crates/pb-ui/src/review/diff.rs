//! The unified text of a `patch.diff`, split per file. Plain header lines:
//! no diff crate, no highlighting.

/// One file's part of a unified diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileSection {
    /// As `DiffView.files` names it.
    pub path: String,
    /// Its lines, the `diff --git` header first. The last file of a cut diff may stop short.
    pub text: String,
}

/// The unified text as one section per file, in the order it has them.
pub(crate) fn file_sections(unified: &str) -> Vec<FileSection> {
    let mut files: Vec<FileSection> = Vec::new();
    for line in unified.split_inclusive('\n') {
        // Content lines start with a space, + or -, so this is always a header.
        if let Some(names) = line.strip_prefix("diff --git ") {
            let path = header_path(names.trim_end_matches('\n'));
            // A change of type is two sections for one path.
            if files.last().is_none_or(|file| file.path != path) {
                files.push(FileSection {
                    path,
                    text: String::new(),
                });
            }
        }
        if let Some(file) = files.last_mut() {
            file.text.push_str(line);
        }
    }
    files
}

/// The path of `a/<path> b/<path>`. The daemon diffs with no renames, so both
/// names are the same, which is how a path with spaces is read.
fn header_path(names: &str) -> String {
    if let Some(quoted) = names.strip_prefix('"') {
        let name = unquoted(quoted);
        return name.strip_prefix("a/").unwrap_or(&name).to_string();
    }
    let length = names.len().saturating_sub("a/ b/".len()) / 2;
    names.get(2..2 + length).unwrap_or(names).to_string()
}

/// A name git quoted, up to its closing quote: C escapes, and octal for the
/// bytes outside ASCII.
fn unquoted(quoted: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = quoted.bytes();
    while let Some(byte) = rest.next() {
        match byte {
            b'"' => break,
            b'\\' => match rest.next() {
                Some(b't') => bytes.push(b'\t'),
                Some(b'n') => bytes.push(b'\n'),
                Some(first @ b'0'..=b'7') => {
                    let digits = [Some(first), rest.next(), rest.next()];
                    let value = digits.into_iter().flatten().fold(0_u32, |sum, digit| {
                        sum * 8 + u32::from(digit.wrapping_sub(b'0'))
                    });
                    bytes.extend(u8::try_from(value));
                }
                Some(other) => bytes.push(other),
                None => break,
            },
            byte => bytes.push(byte),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// How a file changed, from its section's header lines.
pub(crate) fn change_kind(text: &str) -> &'static str {
    let header = text.lines().take_while(|line| !line.starts_with("@@"));
    let (mut new, mut deleted) = (false, false);
    for line in header {
        new |= line.starts_with("new file mode");
        deleted |= line.starts_with("deleted file mode");
    }
    match (new, deleted) {
        (true, false) => "added",
        (false, true) => "deleted",
        _ => "modified",
    }
}

/// What a line of a file's section is, for its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineKind {
    Meta,
    Hunk,
    Context,
    Added,
    Removed,
}

/// Each line of a section with its kind.
pub(crate) fn lines(text: &str) -> Vec<(LineKind, &str)> {
    let mut in_hunk = false;
    text.lines()
        .map(|line| {
            let kind = if line.starts_with("@@") {
                in_hunk = true;
                LineKind::Hunk
            } else if line.starts_with("diff --git ") {
                in_hunk = false;
                LineKind::Meta
            } else if !in_hunk {
                // `---` and `+++` name the file; they are no change.
                LineKind::Meta
            } else if line.starts_with('+') {
                LineKind::Added
            } else if line.starts_with('-') {
                LineKind::Removed
            } else {
                LineKind::Context
            };
            (kind, line)
        })
        .collect()
}

/// The side of a diff a line number counts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Side {
    /// The file before: a removed line.
    Old,
    New,
}

/// The side and number of each line of a section; none for a header.
pub(crate) fn numbers(text: &str) -> Vec<Option<(Side, u32)>> {
    // The number the next line has on each side.
    let (mut old, mut new) = (0, 0);
    lines(text)
        .into_iter()
        .map(|(kind, line)| match kind {
            LineKind::Meta => None,
            LineKind::Hunk => {
                (old, new) = hunk_starts(line);
                None
            }
            LineKind::Removed => {
                old += 1;
                Some((Side::Old, old - 1))
            }
            LineKind::Added => {
                new += 1;
                Some((Side::New, new - 1))
            }
            // `\ No newline at end of file` is no line of either side.
            LineKind::Context if line.starts_with('\\') => None,
            LineKind::Context => {
                old += 1;
                new += 1;
                Some((Side::New, new - 1))
            }
        })
        .collect()
}

/// The first line of each side of `@@ -4,2 +9,2 @@`.
fn hunk_starts(header: &str) -> (u32, u32) {
    let start = |sign: char| {
        header
            .split(' ')
            .find_map(|word| word.strip_prefix(sign))
            .and_then(|range| range.split(',').next())
            .and_then(|number| number.parse().ok())
            .unwrap_or(0)
    };
    (start('-'), start('+'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitting_a_unified_diff_gives_each_file_its_own_hunks() {
        let unified = "diff --git a/a.rs b/a.rs\nindex 1..2 100644\n--- a/a.rs\n+++ b/a.rs\n\
                       @@ -1 +1 @@\n-one\n+two\n\
                       diff --git a/dir/with space.rs b/dir/with space.rs\nnew file mode 100644\n\
                       --- /dev/null\n+++ b/dir/with space.rs\n@@ -0,0 +1,2 @@\n+x\n\
                       +diff --git a/not-a-header b/not-a-header\n\
                       diff --git \"a/caf\\303\\251.txt\" \"b/caf\\303\\251.txt\"\n@@ -1 +1 @@\n-par";

        let sections = file_sections(unified);

        let paths: Vec<&str> = sections.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["a.rs", "dir/with space.rs", "café.txt"]);
        assert!(sections[0].text.ends_with("-one\n+two\n"));
        assert!(sections[1].text.contains("+x\n+diff --git a/not-a-header"));
        assert!(!sections[1].text.contains("-one"));
        assert!(sections[2].text.ends_with("-par"), "a cut file is kept");
    }

    #[test]
    fn a_file_that_changed_type_keeps_both_halves_in_one_section() {
        let unified = "diff --git a/l b/l\ndeleted file mode 100644\n@@ -1 +0,0 @@\n-a\n\
                       diff --git a/l b/l\nnew file mode 120000\n@@ -0,0 +1 @@\n+b\n";

        let sections = file_sections(unified);

        assert_eq!(sections.len(), 1);
        assert!(sections[0].text.contains("-a\n"));
        assert!(sections[0].text.contains("+b\n"));
    }

    #[test]
    fn lines_are_numbered_from_their_hunk_headers() {
        let text = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -4,2 +9,2 @@ fn f()\n same\n-gone\n\
                    +new\n\\ No newline at end of file\n@@ -20 +30 @@\n-x\n+y\n";

        let numbered = numbers(text);

        use Side::{New, Old};
        assert_eq!(
            numbered,
            [
                None,
                None,
                None,
                None,
                Some((New, 9)),
                Some((Old, 5)),
                Some((New, 10)),
                None,
                None,
                Some((Old, 20)),
                Some((New, 30)),
            ]
        );
    }

    #[test]
    fn only_lines_inside_a_hunk_are_added_or_removed() {
        let text =
            "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1,3 +1,3 @@\n same\n--- gone\n+++ new\n";

        let kinds: Vec<LineKind> = lines(text).into_iter().map(|(kind, _)| kind).collect();

        use LineKind::{Added, Context, Hunk, Meta, Removed};
        assert_eq!(kinds, [Meta, Meta, Meta, Hunk, Context, Removed, Added]);
    }
}
