//! `cargo xtask packet`, over a fixture worktree.

// expect is fine in tests, helpers included.
#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;
use xtask::gate;
use xtask::packet::{Sources, packet};

const BODY: &str = "### Behaviour

A thing.

### Acceptance tests

- `the_thing_works`
- `the_thing_fails_loudly`

### Contract

Size: S · Files: `tools/xtask/`, `pb-git` · Blocked by: nothing · Risk: low
";

/// A checkout on a branch off `main`, with nothing to report yet.
struct Fixture {
    dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let fixture = Self { dir };
        git(&fixture.root(), &["init", "-q", "-b", "main"]);
        fixture.write(".gitignore", ".work/\n.ledger/\n");
        fixture.commit();
        git(&fixture.root(), &["switch", "-q", "-c", "pb/481-thing"]);
        fixture
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().expect("canonical tempdir")
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.root().join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("folders");
        fs::write(path, text).expect("write");
    }

    fn commit(&self) {
        let root = self.root();
        git(&root, &["add", "-A"]);
        git(
            &root,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "c",
            ],
        );
    }

    fn ledger(&self, findings: &str) {
        self.write(
            ".work/resolve.md",
            &format!(
                "## What I did\n\nx\n\n## Findings ledger\n\n{findings}\n\n## Known gaps\n\ny\n"
            ),
        );
    }

    fn sources(&self, body: Option<&str>) -> Sources {
        Sources {
            issue: 481,
            body: body.map(str::to_string),
            worktree: self.root(),
            repo: self.root(),
        }
    }

    fn packet(&self) -> String {
        packet(&self.sources(Some(BODY)))
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .args(args)
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

/// The line of the packet that starts with `**<field>:**`.
fn field<'a>(packet: &'a str, field: &str) -> &'a str {
    let start = format!("**{field}:**");
    packet
        .lines()
        .find(|line| line.starts_with(&start))
        .unwrap_or_else(|| panic!("no {field} in:\n{packet}"))
}

fn row(run: &str, issue: u32, tokens: u64) -> String {
    format!(
        r#"{{"patch":"p","issue":{issue},"run":"{run}","step":"build","started":"2026-12-28T11:00:00Z","sessions":["s"],"turns":1,"input_tokens":{tokens},"output_tokens":1,"cache_read_tokens":0,"cache_write_tokens":0}}"#
    )
}

#[test]
fn the_packet_compares_size_and_files_with_the_contract() {
    let fixture = Fixture::new();
    fixture.write("tools/xtask/src/a.rs", &"// line\n".repeat(401));
    fixture.write("crates/pb-git/src/b.rs", "// b\n");
    fixture.write("crates/pb-ui/src/c.rs", "// c\n");
    fixture.commit();

    let packet = fixture.packet();

    let size = field(&packet, "Size");
    assert!(size.contains("estimated S"), "{size}");
    assert!(size.contains("+403 −0"), "{size}");
    assert!(size.contains("over"), "{size}");
    let files = field(&packet, "Files");
    assert!(files.contains("3 changed"), "{files}");
    assert!(files.contains("1 outside"), "{files}");
    assert!(files.contains("`crates/pb-ui/src/c.rs`"), "{files}");
    assert!(!files.contains("b.rs"), "{files}");
}

#[test]
fn a_missing_source_reads_unknown() {
    let fixture = Fixture::new();

    let packet = packet(&fixture.sources(None));

    for name in ["Findings", "Acceptance tests", "Gate", "Runs", "Tokens"] {
        assert!(field(&packet, name).contains("unknown"), "{packet}");
    }
    assert!(
        field(&packet, "Size").contains("estimated unknown"),
        "{packet}"
    );
    assert!(
        field(&packet, "Files").contains("declared unknown"),
        "{packet}"
    );
}

#[test]
fn an_absolute_path_never_reaches_the_packet() {
    let fixture = Fixture::new();
    let inside = fixture.root().join("tools/xtask/src/a.rs");
    fixture.ledger(&format!(
        "- qa gap 1: panics in {} → fixed (abc1234)\n\
         - qa gap 2: reads `/Users/someone/Library/Application Support/x/log` → unfixed: #12\n\
         - qa gap 3: writes /private/tmp/secret/file, and ~/notes/a too → unfixed: #12\n\
         - qa gap 4: path=/var/folders/zz/T/x (file:///Users/someone/b) → unfixed: #12\n\
         - qa gap 5: see https://example.com/a/b and /ship → unfixed: #12",
        inside.display()
    ));

    let packet = fixture.packet();

    for leak in ["someone", "secret", "notes", "folders", "Support"] {
        assert!(!packet.contains(leak), "{leak}:\n{packet}");
    }
    assert!(
        !packet.contains(&fixture.root().display().to_string()),
        "{packet}"
    );
    assert!(
        packet.contains("panics in tools/xtask/src/a.rs → fixed"),
        "{packet}"
    );
    assert!(
        packet.contains("https://example.com/a/b and /ship"),
        "{packet}"
    );
}

#[test]
fn findings_left_open_are_listed_first() {
    let fixture = Fixture::new();
    fixture.ledger(
        "- qa gap 1: one → fixed (abc1234)\n\
         - inspect 1: two → unfixed: changes a stored event (D25), #189\n\
         - inspect 2: three → fixed (def5678)\n\
         - inspect 3: four →\n  unfixed: owner's decision",
    );

    let packet = fixture.packet();

    let findings = field(&packet, "Findings");
    assert!(findings.contains("2 left open, 2 fixed"), "{findings}");
    let at = |text: &str| {
        packet
            .find(text)
            .unwrap_or_else(|| panic!("no {text}:\n{packet}"))
    };
    assert!(at("inspect 1: two") < at("qa gap 1: one"), "{packet}");
    assert!(at("inspect 3: four") < at("qa gap 1: one"), "{packet}");
    assert!(at("**Findings:**") < at("**Size:**"), "{packet}");
}

#[test]
fn acceptance_tests_are_looked_up_in_the_code() {
    let fixture = Fixture::new();
    fixture.write(
        "tools/xtask/tests/t.rs",
        "#[test]\nfn the_thing_works() {}\n",
    );
    fixture.commit();

    let packet = fixture.packet();

    let tests = field(&packet, "Acceptance tests");
    assert!(tests.contains("1 of 2 written"), "{tests}");
    assert!(
        tests.contains("missing `the_thing_fails_loudly`"),
        "{tests}"
    );
}

#[test]
fn the_gate_counts_only_for_the_tree_it_passed() {
    let fixture = Fixture::new();
    gate::run(&fixture.root(), || Ok(true), || Ok(true)).expect("gate");
    let passed = fixture.packet();

    fixture.write("new.rs", "// new\n");
    let stale = fixture.packet();

    assert!(field(&passed, "Gate").contains("passed"), "{passed}");
    assert!(field(&stale, "Gate").contains("not passed"), "{stale}");
}

#[test]
fn runs_and_tokens_are_the_issues_own() {
    let fixture = Fixture::new();
    fixture.write(
        ".ledger/runs.jsonl",
        &format!(
            "{}\n{}\n{}\n",
            row("p1/build#1", 481, 10),
            row("p1/build#2", 481, 20),
            row("p1/other#1", 7, 999),
        ),
    );

    let packet = fixture.packet();

    assert!(
        field(&packet, "Runs").contains("2 (1 extra round)"),
        "{packet}"
    );
    assert!(field(&packet, "Tokens").ends_with(" 32"), "{packet}");
}

#[test]
fn an_unquoted_path_with_spaces_is_redacted_whole() {
    let fixture = Fixture::new();
    fixture.ledger(
        "- qa gap 1: reads /tmp/a/My Secret Folder → unfixed: #12\n\
         - qa gap 2: /Users/someone/Jane Doe Notes -> fixed (abc1234)\n\
         - qa gap 3: opens '/Users/someone/Jane's Diary/x' → unfixed: #12\n\
         - qa gap 4: writes ~/a/Old Drafts, then stops",
    );

    let packet = fixture.packet();

    for leak in [
        "Secret", "Folder", "Jane", "Doe", "Notes", "Diary", "Drafts",
    ] {
        assert!(!packet.contains(leak), "{leak}:\n{packet}");
    }
    assert!(packet.contains("reads [path] → unfixed: #12"), "{packet}");
    assert!(packet.contains("[path] -> fixed (abc1234)"), "{packet}");
    assert!(packet.contains("opens '[path]' → unfixed: #12"), "{packet}");
}

#[test]
fn findings_read_as_not_reviewed_without_a_review() {
    let fixture = Fixture::new();
    fixture.ledger("none");
    let light = fixture.packet();
    fixture.ledger("- CI: clippy → fixed (abc1234)");
    let fixed_in_ci = fixture.packet();

    // Resolve moves the reports aside before it makes the packet.
    fixture.write(".work/inspect-1.md", "Reviewed: abc\n");
    fixture.ledger("none");
    let reviewed = fixture.packet();

    assert_eq!(field(&light, "Findings"), "**Findings:** no review ran");
    let findings = field(&fixed_in_ci, "Findings");
    assert!(findings.contains("no review ran"), "{findings}");
    assert!(findings.contains("0 left open, 1 fixed"), "{findings}");
    assert_eq!(field(&reviewed, "Findings"), "**Findings:** none");
}

#[test]
fn declared_files_are_read_as_issues_write_them() {
    let fixture = Fixture::new();
    fixture.write(".claude/skills/owner/SKILL.md", "x\n");
    fixture.write(".claude/skills/verify/SKILL.md", "x\n");
    fixture.write("crates/pb-git/src/a.rs", "// a\n");
    fixture.write("design/tokens.json", "{}\n");
    fixture.write("crates/pb-ui/src/c.rs", "// c\n");
    fixture.commit();
    let body = "### Files\n\n`.claude/skills/{owner,verify}/`, pb-git; design/**. \
                No `crates/pb-git` API changes, and nothing in crates or tools.\n";

    let packet = packet(&fixture.sources(Some(body)));

    let files = field(&packet, "Files");
    assert!(files.contains("1 outside"), "{files}");
    assert!(files.contains("`crates/pb-ui/src/c.rs`"), "{files}");
}

#[test]
fn a_negated_files_entry_declares_nothing() {
    let fixture = Fixture::new();
    fixture.write("crates/pb-git/src/a.rs", "// a\n");
    fixture.write("crates/pb-ui/src/c.rs", "// c\n");
    fixture.write("tools/xtask/src/d.rs", "// d\n");
    fixture.commit();
    let body = "### Files\n\n`tools/xtask/`. No `pb-git` changes, and not `pb-ui`.\n";

    let packet = packet(&fixture.sources(Some(body)));

    let files = field(&packet, "Files");
    assert!(files.contains("2 outside"), "{files}");
}

/// What stands before the folded block, where a person reads first.
fn outside_the_fold(packet: &str) -> &str {
    let fold = packet
        .find("<details>")
        .unwrap_or_else(|| panic!("no fold in:\n{packet}"));
    &packet[..fold]
}

#[test]
fn a_verify_report_counts_as_a_review() {
    let fixture = Fixture::new();
    fixture.ledger("none");
    fixture.write(".work/verify.md", "Reviewed: abc\n");

    let packet = fixture.packet();

    assert_eq!(field(&packet, "Findings"), "**Findings:** none");
}

#[test]
fn the_packet_folds_its_details_for_reviewers() {
    let fixture = Fixture::new();
    fixture.ledger("- one → fixed (abc1234)");

    let packet = fixture.packet();

    let fold = &packet[outside_the_fold(&packet).len()..];
    assert!(
        fold.contains("<summary>For reviewers</summary>"),
        "{packet}"
    );
    assert!(fold.trim_end().ends_with("</details>"), "{packet}");
    for name in [
        "Findings",
        "Size",
        "Files",
        "Acceptance tests",
        "Gate",
        "Runs",
        "Tokens",
    ] {
        field(fold, name);
    }
    assert!(fold.contains("one → fixed"), "{packet}");
    assert!(
        !outside_the_fold(&packet).contains("one → fixed"),
        "{packet}"
    );
}

#[test]
fn the_packet_lists_what_needs_checking_outside_the_fold() {
    let fixture = Fixture::new();
    fixture.write("tools/xtask/src/a.rs", &"// line\n".repeat(401));
    fixture.commit();
    fixture.write(
        ".work/resolve.md",
        "## Findings ledger\n\n- the list jumps → unfixed: your call\n- a typo → fixed (abc1234)\n\n\
         ## Check before merging\n\n- Nobody tried it with a screen reader.\n\n## Known gaps\n\ny\n",
    );

    let packet = fixture.packet();

    let check = outside_the_fold(&packet);
    assert!(check.starts_with("## Check before merging\n"), "{packet}");
    for needed in [
        "No review ran",
        "the list jumps → unfixed: your call",
        "Over size: 401 added lines",
        "Nobody tried it with a screen reader.",
        "`the_thing_works`",
    ] {
        assert!(check.contains(needed), "{needed}:\n{packet}");
    }
    assert!(!check.contains("a typo"), "{packet}");
}

#[test]
fn nothing_to_check_says_nothing() {
    let fixture = Fixture::new();
    fixture.write(
        "tools/xtask/tests/t.rs",
        "#[test]\nfn the_thing_works() {}\n#[test]\nfn the_thing_fails_loudly() {}\n",
    );
    fixture.commit();
    fixture.ledger("none");
    fixture.write(".work/verify.md", "Reviewed: abc\n");
    gate::run(&fixture.root(), || Ok(true), || Ok(true)).expect("gate");

    let packet = fixture.packet();

    assert!(
        outside_the_fold(&packet).starts_with("## Check before merging\n\nNothing\n"),
        "{packet}"
    );
}

#[test]
fn an_older_test_that_changed_needs_checking() {
    let fixture = Fixture::new();
    git(&fixture.root(), &["switch", "-q", "main"]);
    fixture.write(
        "tools/xtask/tests/t.rs",
        "#[test]\nfn kept() {}\n#[test]\nfn weakened() {\n    assert_eq!(1, 1);\n}\n\
         #[test]\nfn dropped() {}\n#[test]\nfn reworded() {}\nfn helper() {}\n",
    );
    fixture.write("tools/xtask/tests/moved.rs", "#[test]\nfn moved() {}\n");
    fixture.commit();
    git(&fixture.root(), &["switch", "-q", "-C", "pb/481-thing"]);
    fixture.write(
        "tools/xtask/tests/t.rs",
        "#[test]\nfn kept() {}\n#[test]\nfn weakened() {}\n\
         // Another comment.\n#[test]\nfn reworded() {}\n#[test]\nfn added() {}\n",
    );
    fs::remove_file(fixture.root().join("tools/xtask/tests/moved.rs")).expect("remove");
    fixture.write("tools/xtask/tests/there.rs", "#[test]\nfn moved() {}\n");
    fixture.commit();

    let packet = fixture.packet();

    let line = outside_the_fold(&packet)
        .lines()
        .find(|line| line.contains("Older tests"))
        .unwrap_or_else(|| panic!("no older tests in:\n{packet}"));
    assert!(line.contains("`weakened`"), "{line}");
    assert!(line.contains("`dropped`"), "{line}");
    for name in ["kept", "reworded", "helper", "added", "moved"] {
        assert!(!line.contains(&format!("`{name}`")), "{name}: {line}");
    }
}

#[test]
fn an_edit_is_not_hidden_by_an_identical_test_elsewhere() {
    let original = "#[test]\nfn same() {\n    assert_eq!(1, 1);\n}\n";
    let fixture = Fixture::new();
    git(&fixture.root(), &["switch", "-q", "main"]);
    fixture.write("tools/xtask/tests/a.rs", original);
    fixture.write("tools/xtask/tests/b.rs", original);
    fixture.commit();
    git(&fixture.root(), &["switch", "-q", "-C", "pb/481-thing"]);
    fixture.write("tools/xtask/tests/a.rs", "#[test]\nfn same() {}\n");
    fixture.write(
        "tools/xtask/tests/b.rs",
        &format!("// A comment.\n{original}"),
    );
    fixture.commit();

    let packet = fixture.packet();

    assert!(
        outside_the_fold(&packet).contains("Older tests were edited or removed: `same`."),
        "{packet}"
    );
}

#[test]
fn try_it_sits_between_the_check_and_the_fold() {
    let fixture = Fixture::new();
    fixture.write(
        ".work/resolve.md",
        "## Findings ledger\n\nnone\n\n## Try it\n\n1. Run `just ui`.\n\n```sh\njust shots patches\n```\n\n## Known gaps\n\ny\n",
    );

    let packet = fixture.packet();

    let before = outside_the_fold(&packet);
    let at = before
        .find("## Try it\n")
        .unwrap_or_else(|| panic!("no Try it in:\n{packet}"));
    assert!(
        at > before.find("## Check before merging").unwrap_or(at),
        "{packet}"
    );
    assert!(
        before[at..].contains("1. Run `just ui`.\n\n```sh\njust shots patches\n```"),
        "{packet}"
    );
    assert!(!before.contains("Known gaps"), "{packet}");
}
