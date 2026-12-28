//! `cargo xtask ready <n>`: an issue's contract, checked against fixtures.

use std::collections::HashMap;

use anyhow::{Context, Result};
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
    let closed = Issue {
        open: false,
        ..open(String::new())
    };

    let contract = check(&[(1, open(text)), (2, closed)])?.ok();

    let contract = contract.context("not ready")?;
    assert_eq!(contract.size, "S");
    assert_eq!(contract.files, "`a/`, `b/`");
    assert_eq!(contract.blocked_by, [2]);
    assert_eq!(contract.risk, "high (skips checks)");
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
        ("Risk", "some"),
    ];

    for (label, value) in wrong {
        let found = problems(&[(1, open(with(label, value)))])?;

        assert_eq!(found.len(), 1, "{label}: {found:?}");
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
    let closed = Issue {
        open: false,
        ..open(String::new())
    };

    let found = problems(&[
        (1, open(with("Blocked by", "#2, #3"))),
        (2, closed),
        (3, open(body(&COMPLETE))),
    ])?;

    assert_eq!(found, ["Blocked by: #3 is still open"]);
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
