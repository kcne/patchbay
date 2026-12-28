//! `cargo xtask ready <n>`: an issue's contract, checked against fixtures.

use std::collections::HashMap;

use anyhow::{Context, Result, anyhow};
use xtask::ready::{self, Contract, Issue};

/// The body the issue form renders, with one `### <label>` section per field.
fn body(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(label, value)| format!("### {label}\n\n{value}\n\n"))
        .collect()
}

const COMPLETE: [(&str, &str); 7] = [
    ("Behaviour", "An issue that isn't ready says so."),
    ("Spec", "`tools/xtask`."),
    ("Acceptance tests", "- `it_works`\n- `it_fails_loudly`"),
    ("Size", "M"),
    ("Files", "`tools/xtask/`"),
    ("Blocked by", "nothing"),
    ("Risk", "low"),
];

/// The complete body with one field replaced.
fn with(label: &str, value: &str) -> String {
    let fields: Vec<_> = COMPLETE
        .iter()
        .map(|&(name, old)| (name, if name == label { value } else { old }))
        .collect();
    body(&fields)
}

fn open(body: String) -> Issue {
    Issue {
        title: "xtask: a thing".into(),
        body,
        open: true,
    }
}

fn closed() -> Issue {
    Issue {
        open: false,
        ..open(String::new())
    }
}

/// Checks issue 1 among `issues`.
fn check(issues: &[(u32, Issue)]) -> Result<std::result::Result<Contract, Vec<String>>> {
    let issues: HashMap<u32, Issue> = issues.iter().cloned().collect();
    ready::check(1, |number| {
        issues
            .get(&number)
            .cloned()
            .with_context(|| format!("no issue #{number}"))
    })
}

fn problems(issues: &[(u32, Issue)]) -> Result<Vec<String>> {
    Ok(check(issues)?.err().unwrap_or_default())
}

#[test]
fn a_complete_issue_is_ready() -> Result<()> {
    let contract = check(&[(1, open(body(&COMPLETE)))])?.ok();

    let contract = contract.context("not ready")?;
    assert_eq!(contract.size, "M");
    assert_eq!(contract.files, "`tools/xtask/`");
    assert_eq!(contract.blocked_by, Vec::<u32>::new());
    assert_eq!(contract.risk, "low");
    assert_eq!(contract.tests, ["it_works", "it_fails_loudly"]);
    Ok(())
}

#[test]
fn a_contract_line_stands_for_the_four_fields() -> Result<()> {
    let text = body(&COMPLETE[..3])
        + "### Contract\r\n\r\nSize: S · Files: `a/`, `b/` · Blocked by: #2 · Risk: high (skips checks)\r\n";
    let contract = check(&[(1, open(text)), (2, closed())])?.ok();

    let contract = contract.context("not ready")?;
    assert_eq!(contract.size, "S");
    assert_eq!(contract.files, "`a/`, `b/`");
    assert_eq!(contract.blocked_by, [2]);
    assert_eq!(contract.risk, "high (skips checks)");
    Ok(())
}

#[test]
fn a_contract_may_be_a_list() -> Result<()> {
    for bullet in ["-", "*"] {
        let text = body(&COMPLETE[..3])
            + &format!(
                "### Contract\n\n{bullet} Size: S\n{bullet} Files: `a/`\n{bullet} Blocked by: nothing\n{bullet} Risk: low\n"
            );
        let contract = check(&[(1, open(text))])?.map_err(|found| anyhow!("{found:?}"))?;

        assert_eq!(contract.size, "S");
        assert_eq!(contract.files, "`a/`");
        assert_eq!(contract.blocked_by, Vec::<u32>::new());
        assert_eq!(contract.risk, "low");
    }
    Ok(())
}

#[test]
fn each_missing_field_is_named() -> Result<()> {
    let found = problems(&[(1, open(String::new()))])?;

    let named: Vec<&str> = found
        .iter()
        .filter_map(|problem| problem.split_once(':'))
        .map(|(field, _)| field)
        .collect();
    assert_eq!(
        named,
        [
            "Behaviour",
            "Acceptance tests",
            "Size",
            "Files",
            "Blocked by",
            "Risk"
        ]
    );
    Ok(())
}

#[test]
fn a_wrong_value_is_named() -> Result<()> {
    let wrong = [
        ("Behaviour", "_No response_"),
        (
            "Acceptance tests",
            "Write these first, red.\n\n- `test_name`",
        ),
        ("Size", "tiny"),
        ("Files", "_No response_"),
        ("Blocked by", "the other one"),
        ("Blocked by", "-"),
        ("Blocked by", "and"),
        ("Blocked by", "nothing, #2"),
        ("Risk", "some"),
    ];

    for (label, value) in wrong {
        let found = problems(&[(1, open(with(label, value))), (2, closed())])?;

        assert_eq!(found.len(), 1, "{label} {value:?}: {found:?}");
        assert!(found[0].starts_with(&format!("{label}:")), "{found:?}");
    }
    Ok(())
}

#[test]
fn an_issue_over_size_m_is_not_ready() -> Result<()> {
    let found = problems(&[(1, open(with("Size", "L")))])?;

    assert_eq!(found, ["Size: L is over M (1,000 added lines); split it"]);
    Ok(())
}

#[test]
fn an_open_blocker_is_named() -> Result<()> {
    let found = problems(&[
        (1, open(with("Blocked by", "#2, #3"))),
        (2, closed()),
        (3, open(body(&COMPLETE))),
    ])?;

    assert_eq!(found, ["Blocked by: #3 is still open"]);
    Ok(())
}

#[test]
fn a_blocker_named_twice_counts_once() -> Result<()> {
    let text = with("Blocked by", "#2, #3, #2");
    let contract = check(&[(1, open(text.clone())), (2, closed()), (3, closed())])?.ok();
    assert_eq!(contract.context("not ready")?.blocked_by, [2, 3]);

    let found = problems(&[(1, open(text)), (2, open(body(&COMPLETE))), (3, closed())])?;
    assert_eq!(found, ["Blocked by: #2 is still open"]);
    Ok(())
}

#[test]
fn a_blocker_cycle_is_named() -> Result<()> {
    let found = problems(&[
        (1, open(with("Blocked by", "#2"))),
        (2, open(with("Blocked by", "#3"))),
        (3, open(with("Blocked by", "#1"))),
    ])?;

    assert_eq!(
        found,
        [
            "Blocked by: #2 is still open",
            "Blocked by: cycle #1 -> #2 -> #3 -> #1"
        ]
    );
    Ok(())
}

#[test]
fn a_cycle_further_down_the_blockers_is_named() -> Result<()> {
    let found = problems(&[
        (1, open(with("Blocked by", "#2"))),
        (2, open(with("Blocked by", "#3"))),
        (3, open(with("Blocked by", "#2"))),
    ])?;

    assert!(
        found.contains(&"Blocked by: cycle #2 -> #3 -> #2".to_string()),
        "{found:?}"
    );
    Ok(())
}

#[test]
fn a_field_under_a_second_level_heading_counts() -> Result<()> {
    let text = body(&COMPLETE).replace("### ", "## ");

    let contract = check(&[(1, open(text))])?.ok();

    let contract = contract.context("not ready")?;
    assert_eq!(contract.size, "M");
    assert_eq!(contract.tests, ["it_works", "it_fails_loudly"]);
    Ok(())
}

#[test]
fn a_second_level_heading_ends_the_field_before_it() -> Result<()> {
    let text = body(&COMPLETE) + "## Notes\n\nNot part of the risk.\n";

    let contract = check(&[(1, open(text))])?.ok();

    assert_eq!(contract.context("not ready")?.risk, "low");
    Ok(())
}

#[test]
fn a_heading_inside_a_field_belongs_to_it() -> Result<()> {
    let text = body(&COMPLETE)
        .replace("### ", "## ")
        .replace("## Behaviour\n", "## Behaviour\n\n### In the app\n");

    assert_eq!(problems(&[(1, open(text))])?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_note_in_brackets_after_a_label_is_not_part_of_it() -> Result<()> {
    let text = body(&COMPLETE).replace("### Acceptance tests", "## Acceptance tests (pb-daemon)");

    assert_eq!(problems(&[(1, open(text))])?, Vec::<String>::new());
    Ok(())
}

#[test]
fn nothing_may_be_a_list_item_or_a_sentence() -> Result<()> {
    for value in ["- nothing", "nothing.", "Nothing"] {
        let found = problems(&[(1, open(with("Blocked by", value)))])?;

        assert_eq!(found, Vec::<String>::new(), "{value:?}");
    }
    Ok(())
}

#[test]
fn a_blocker_that_cannot_be_read_is_named_with_the_other_problems() -> Result<()> {
    let text = with("Blocked by", "#999, #2").replace("### Size\n\nM", "### Size\n\nL");
    // Further down, an unreadable blocker doesn't stop the cycle search.
    let second = with("Blocked by", "#998, #1");

    let found = problems(&[(1, open(text)), (2, open(second))])?;

    assert_eq!(
        found,
        [
            "Size: L is over M (1,000 added lines); split it",
            "Blocked by: can't read #999: no issue #999",
            "Blocked by: #2 is still open",
            "Blocked by: cycle #1 -> #2 -> #1",
        ]
    );
    Ok(())
}

#[test]
fn an_issue_that_cannot_be_read_is_an_error() {
    assert!(check(&[]).is_err());
}

#[test]
fn a_closed_issue_is_not_ready() -> Result<()> {
    let issue = Issue {
        open: false,
        ..open(body(&COMPLETE))
    };

    assert_eq!(problems(&[(1, issue)])?, ["State: closed"]);
    Ok(())
}

#[test]
fn an_issue_is_read_from_what_gh_prints() -> Result<()> {
    for (state, open) in [("OPEN", true), ("CLOSED", false), ("MERGED", false)] {
        let json = format!(r#"{{"title": "a thing", "body": "text", "state": "{state}"}}"#);

        let issue = Issue::from_gh(json.as_bytes())?;

        assert_eq!(
            (issue.title.as_str(), issue.body.as_str()),
            ("a thing", "text")
        );
        assert_eq!(issue.open, open, "{state}");
    }
    assert!(Issue::from_gh(br#"{"title": "a thing"}"#).is_err());
    Ok(())
}
