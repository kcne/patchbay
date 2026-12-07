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
pub(crate) fn file_sections(_unified: &str) -> Vec<FileSection> {
    todo!()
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
pub(crate) fn lines(_text: &str) -> Vec<(LineKind, &str)> {
    todo!()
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
    fn only_lines_inside_a_hunk_are_added_or_removed() {
        let text =
            "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1,3 +1,3 @@\n same\n--- gone\n+++ new\n";

        let kinds: Vec<LineKind> = lines(text).into_iter().map(|(kind, _)| kind).collect();

        use LineKind::{Added, Context, Hunk, Meta, Removed};
        assert_eq!(kinds, [Meta, Meta, Meta, Hunk, Context, Removed, Added]);
    }
}
