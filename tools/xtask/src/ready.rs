//! An issue is ready for a patch when its contract is complete: behaviour,
//! acceptance tests, a size of at most M, files, risk and no open blocker.
//!
//! A field is a `### <label>` section, as the issue form renders it. The four
//! short ones may instead share one line under `### Contract`:
//! `Size: M · Files: … · Blocked by: nothing · Risk: low`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use anyhow::Result;

/// The fields a `### Contract` line may hold.
const CONTRACT_FIELDS: [&str; 4] = ["Size", "Files", "Blocked by", "Risk"];

/// What GitHub renders for a form field left empty.
const EMPTY: &str = "_No response_";

/// The test name the issue form starts with.
const PLACEHOLDER: &str = "test_name";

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

impl fmt::Display for Contract {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let blockers: Vec<String> = self.blocked_by.iter().map(|n| format!("#{n}")).collect();
        let blockers = match blockers.is_empty() {
            true => "nothing".to_string(),
            false => format!("{} (closed)", blockers.join(", ")),
        };
        writeln!(f, "Size: {}", self.size)?;
        writeln!(f, "Files: {}", self.files)?;
        writeln!(f, "Blocked by: {blockers}")?;
        writeln!(f, "Risk: {}", self.risk)?;
        writeln!(f, "Acceptance tests:")?;
        for test in &self.tests {
            writeln!(f, "- {test}")?;
        }
        Ok(())
    }
}

/// The contract of issue `number`, or one line per missing or wrong field,
/// each starting with the field's name. `fetch` reads an issue by number.
pub fn check(
    number: u32,
    fetch: impl FnMut(u32) -> Result<Issue>,
) -> Result<std::result::Result<Contract, Vec<String>>> {
    let mut issues = Issues {
        fetch,
        read: HashMap::new(),
    };
    let fields = fields(&issues.get(number)?.body);
    let value = |label: &str| fields.get(label).map(String::as_str);
    let mut problems = Vec::new();

    if value("Behaviour").is_none() {
        problems.push("Behaviour: missing".to_string());
    }
    let tests = value("Acceptance tests")
        .map(test_names)
        .unwrap_or_default();
    if tests.is_empty() {
        problems.push("Acceptance tests: none named; list each as - `test_name`".to_string());
    }
    let size = value("Size").unwrap_or_default();
    match size {
        "S" | "M" => {}
        "" => problems.push("Size: missing (S or M)".to_string()),
        "L" | "XL" => problems.push(format!(
            "Size: {size} is over M (1,000 added lines); split it"
        )),
        other => problems.push(format!("Size: want S or M, not {other:?}")),
    }
    let files = value("Files").unwrap_or_default();
    if files.is_empty() {
        problems.push("Files: missing (paths or crates)".to_string());
    }
    let blocked_by = match value("Blocked by").map(blockers) {
        None => {
            problems.push("Blocked by: missing (issue numbers or nothing)".to_string());
            Vec::new()
        }
        Some((numbers, wrong)) => {
            if !wrong.is_empty() {
                problems.push(format!(
                    "Blocked by: want issue numbers or nothing, not {:?}",
                    wrong.join(" ")
                ));
            }
            numbers
        }
    };
    let risk = value("Risk").unwrap_or_default();
    match risk.split_whitespace().next() {
        Some("low" | "normal" | "high") => {}
        None => problems.push("Risk: missing (low, normal or high)".to_string()),
        Some(_) => problems.push(format!("Risk: want low, normal or high, not {risk:?}")),
    }

    for &blocker in &blocked_by {
        if issues.get(blocker)?.open {
            problems.push(format!("Blocked by: #{blocker} is still open"));
        }
    }
    if let Some(cycle) = issues.cycle(&mut vec![number], &mut HashSet::new())? {
        let cycle: Vec<String> = cycle.iter().map(|n| format!("#{n}")).collect();
        problems.push(format!("Blocked by: cycle {}", cycle.join(" -> ")));
    }

    if !problems.is_empty() {
        return Ok(Err(problems));
    }
    Ok(Ok(Contract {
        size: size.to_string(),
        files: files.to_string(),
        blocked_by,
        risk: risk.to_string(),
        tests,
    }))
}

/// Each issue is read once.
struct Issues<F> {
    fetch: F,
    read: HashMap<u32, Issue>,
}

impl<F: FnMut(u32) -> Result<Issue>> Issues<F> {
    fn get(&mut self, number: u32) -> Result<Issue> {
        if let Some(issue) = self.read.get(&number) {
            return Ok(issue.clone());
        }
        let issue = (self.fetch)(number)?;
        self.read.insert(number, issue.clone());
        Ok(issue)
    }

    /// The first loop of blockers reachable from the end of `path`, as the
    /// numbers around it. A closed issue blocks nothing, so it ends a path.
    fn cycle(
        &mut self,
        path: &mut Vec<u32>,
        cleared: &mut HashSet<u32>,
    ) -> Result<Option<Vec<u32>>> {
        let Some(&last) = path.last() else {
            return Ok(None);
        };
        let body = self.get(last)?.body;
        let blocked_by = fields(&body)
            .get("Blocked by")
            .map(|value| blockers(value).0)
            .unwrap_or_default();
        for next in blocked_by {
            if let Some(start) = path.iter().position(|&n| n == next) {
                let mut cycle = path[start..].to_vec();
                cycle.push(next);
                return Ok(Some(cycle));
            }
            if cleared.contains(&next) || !self.get(next)?.open {
                continue;
            }
            path.push(next);
            let found = self.cycle(path, cleared)?;
            path.pop();
            if found.is_some() {
                return Ok(found);
            }
        }
        cleared.insert(last);
        Ok(None)
    }
}

/// The body's fields by label; an empty one is left out.
fn fields(body: &str) -> BTreeMap<String, String> {
    let mut sections: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut label = None;
    let mut fenced = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        match line.strip_prefix("### ").filter(|_| !fenced) {
            Some(heading) => label = Some(heading.trim().to_string()),
            None => {
                if let Some(label) = &label {
                    sections.entry(label.clone()).or_default().push(line);
                }
            }
        }
    }

    let mut fields: BTreeMap<String, String> = sections
        .into_iter()
        .map(|(label, lines)| (label, lines.join("\n").trim().to_string()))
        .filter(|(_, value)| !value.is_empty() && value != EMPTY)
        .collect();
    let contract = fields.get("Contract").cloned().unwrap_or_default();
    for part in contract.split(['·', '\n']) {
        let Some((key, value)) = part.split_once(':') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if CONTRACT_FIELDS.contains(&key) && !value.is_empty() {
            fields
                .entry(key.to_string())
                .or_insert_with(|| value.to_string());
        }
    }
    fields
}

/// The first `name` in backticks of each list item.
fn test_names(section: &str) -> Vec<String> {
    section
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with("- ") || line.starts_with("* "))
        .filter_map(|line| line.split('`').nth(1))
        .filter(|name| !name.is_empty() && *name != PLACEHOLDER)
        .map(str::to_string)
        .collect()
}

/// The issue numbers a `Blocked by` value names, and the words that are
/// neither a number nor `nothing`.
fn blockers(value: &str) -> (Vec<u32>, Vec<&str>) {
    if value.eq_ignore_ascii_case("nothing") {
        return (Vec::new(), Vec::new());
    }
    let mut numbers = Vec::new();
    let mut wrong = Vec::new();
    let words = value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|word| !word.is_empty());
    for word in words {
        match word.trim_start_matches('#').parse() {
            Ok(number) => numbers.push(number),
            // A list item's bullet, or the "and" before the last one.
            Err(_) if matches!(word, "-" | "*" | "and") => {}
            Err(_) => wrong.push(word),
        }
    }
    (numbers, wrong)
}
