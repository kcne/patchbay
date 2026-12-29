//! An issue is ready for a patch when its contract is complete: behaviour,
//! acceptance tests, a size of at most M, files, risk and no open blocker.
//!
//! A field is a `### <label>` section, as the issue form renders it, or a
//! `## <label>` one, as issues written by hand have it. The four
//! short ones may instead share one line under `### Contract`:
//! `Size: M · Files: … · Blocked by: nothing · Risk: low`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use anyhow::{Context, Error, Result};

/// The sections an issue is made of.
const SECTIONS: [&str; 10] = [
    "Behaviour",
    "Spec",
    "Acceptance tests",
    "Size",
    "Files",
    "Blocked by",
    "Risk",
    "Out of scope",
    "Contract",
    "Reference",
];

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

impl Issue {
    /// Reads what `gh issue view --json title,body,state` prints.
    pub fn from_gh(json: &[u8]) -> Result<Self> {
        let json: serde_json::Value = serde_json::from_slice(json)?;
        let text = |key: &str| {
            json[key]
                .as_str()
                .map(str::to_string)
                .with_context(|| format!("no {key}"))
        };
        Ok(Self {
            title: text("title")?,
            body: text("body")?,
            // A pull request named as a blocker is MERGED or CLOSED.
            open: text("state")? == "OPEN",
        })
    }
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
/// each starting with the field's name. `fetch` reads an issue by number; only
/// failing to read issue `number` itself is an error.
pub fn check(
    number: u32,
    fetch: impl FnMut(u32) -> Result<Issue>,
) -> Result<std::result::Result<Contract, Vec<String>>> {
    let mut issues = Issues {
        fetch,
        read: HashMap::new(),
    };
    let issue = issues.get(number).map_err(Error::msg)?;
    let fields = fields(&issue.body);
    let value = |label: &str| fields.get(label).map(String::as_str);
    let mut problems = Vec::new();

    if !issue.open {
        problems.push("State: closed".to_string());
    }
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
        match issues.get(blocker) {
            Ok(issue) if issue.open => {
                problems.push(format!("Blocked by: #{blocker} is still open"));
            }
            Ok(_) => {}
            Err(why) => problems.push(format!("Blocked by: can't read #{blocker}: {why}")),
        }
    }
    if let Some(cycle) = issues.cycle(&mut vec![number], &mut HashSet::new()) {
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

/// Each issue is read once; one that can't be read keeps the reason.
struct Issues<F> {
    fetch: F,
    read: HashMap<u32, std::result::Result<Issue, String>>,
}

impl<F: FnMut(u32) -> Result<Issue>> Issues<F> {
    fn get(&mut self, number: u32) -> std::result::Result<Issue, String> {
        if let Some(issue) = self.read.get(&number) {
            return issue.clone();
        }
        let issue = (self.fetch)(number).map_err(|why| format!("{why:#}"));
        self.read.insert(number, issue.clone());
        issue
    }

    /// The first loop of blockers reachable from the end of `path`, as the
    /// numbers around it. A closed issue blocks nothing, so it ends a path; so
    /// does one that can't be read.
    fn cycle(&mut self, path: &mut Vec<u32>, cleared: &mut HashSet<u32>) -> Option<Vec<u32>> {
        let last = *path.last()?;
        let body = self.get(last).ok()?.body;
        let blocked_by = fields(&body)
            .get("Blocked by")
            .map(|value| blockers(value).0)
            .unwrap_or_default();
        for next in blocked_by {
            if let Some(start) = path.iter().position(|&n| n == next) {
                let mut cycle = path[start..].to_vec();
                cycle.push(next);
                return Some(cycle);
            }
            if cleared.contains(&next) || !self.get(next).is_ok_and(|issue| issue.open) {
                continue;
            }
            path.push(next);
            let found = self.cycle(path, cleared);
            path.pop();
            if found.is_some() {
                return found;
            }
        }
        cleared.insert(last);
        None
    }
}

/// The level and label of a second- or third-level heading; a note in brackets
/// after the label isn't part of it.
fn heading(line: &str) -> Option<(usize, &str)> {
    let (level, text) = match line.strip_prefix("## ") {
        Some(text) => (2, text),
        None => (3, line.strip_prefix("### ")?),
    };
    let label = text.split(" (").next().unwrap_or(text);
    Some((level, label.trim()))
}

/// The body's fields by label; an empty one is left out. A heading below a
/// field's own, such as `### In the app` under `## Behaviour`, is part of that
/// field unless it names a section itself.
pub(crate) fn fields(body: &str) -> BTreeMap<String, String> {
    let mut sections: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut section: Option<(usize, &str)> = None;
    let mut fenced = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        let starts = heading(line).filter(|(level, label)| {
            !fenced
                && (SECTIONS.contains(label)
                    || section.is_none_or(|(current, _)| *level <= current))
        });
        if starts.is_some() {
            section = starts;
        } else if let Some((_, label)) = section {
            sections.entry(label.to_string()).or_default().push(line);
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
        // The fields may also be a list, one item each.
        let key = key.trim_start();
        let key = key
            .strip_prefix("- ")
            .or_else(|| key.strip_prefix("* "))
            .unwrap_or(key);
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
pub(crate) fn test_names(section: &str) -> Vec<String> {
    section
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with("- ") || line.starts_with("* "))
        .filter_map(|line| line.split('`').nth(1))
        .filter(|name| !name.is_empty() && *name != PLACEHOLDER)
        .map(str::to_string)
        .collect()
}

/// The issue numbers a `Blocked by` value names, each once, and what is wrong
/// in it: the words that are neither a number nor `nothing`, or the whole value
/// when it names neither or both.
fn blockers(value: &str) -> (Vec<u32>, Vec<&str>) {
    let mut numbers = Vec::new();
    let mut nothing = false;
    let mut wrong = Vec::new();
    let words = value
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(|word| word.trim_end_matches('.'))
        .filter(|word| !word.is_empty());
    for word in words {
        match word.trim_start_matches('#').parse() {
            Ok(number) if numbers.contains(&number) => {}
            Ok(number) => numbers.push(number),
            Err(_) if word.eq_ignore_ascii_case("nothing") => nothing = true,
            // A list item's bullet, or the "and" before the last one.
            Err(_) if matches!(word, "-" | "*" | "and") => {}
            Err(_) => wrong.push(word),
        }
    }
    if wrong.is_empty() && nothing != numbers.is_empty() {
        wrong.push(value);
    }
    (numbers, wrong)
}
