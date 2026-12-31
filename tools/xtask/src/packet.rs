//! `cargo xtask packet`: the lower half of a pull request's description. What
//! a person must check before merging and how to try it, then the details for
//! reviewers, folded.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::{gate, green, ledger, lock, ready};

/// Where the packet reads from, for one issue.
#[derive(Debug, Clone)]
pub struct Sources {
    pub issue: u32,
    /// The issue's body; none when it couldn't be read.
    pub body: Option<String>,
    /// The issue's worktree: its branch, gate record and `.work/` reports.
    pub worktree: PathBuf,
    /// The main checkout, where the ledger is.
    pub repo: PathBuf,
}

/// The packet: `## Check before merging`, `## Try it` when `.work/resolve.md`
/// has one, and the folded details. A field whose source is missing or
/// unreadable says "unknown", and no absolute path gets through: the repo is
/// public.
pub fn packet(sources: &Sources) -> String {
    let contract = sources
        .body
        .as_deref()
        .map(ready::fields)
        .unwrap_or_default();
    let tests = contract
        .get("Acceptance tests")
        .map(|section| ready::test_names(section))
        .unwrap_or_default();
    let runs = issue_rows(sources);

    let report = fs::read_to_string(sources.worktree.join(".work/resolve.md")).unwrap_or_default();
    let ledger = list(&report, "## Findings ledger");
    let reviewed = reviewed(&sources.worktree);
    let size = size(&sources.worktree, contract.get("Size"));
    let acceptance = acceptance(&sources.worktree, &tests);
    let gate = gate_result(&sources.worktree);

    let mut check = Vec::new();
    if !reviewed {
        check.push("No review ran.".to_string());
    }
    match &ledger {
        Some(items) => check.extend(
            items
                .iter()
                .filter(|item| !fixed(item))
                .map(|item| format!("Open finding: {item}")),
        ),
        None => check.push("The review findings are unknown.".to_string()),
    }
    check.extend(list(&report, "## Check before merging").unwrap_or_default());
    check.extend(size.unmet);
    check.extend(older_tests(&sources.worktree));
    check.extend(acceptance.unmet);
    check.extend(gate.unmet);

    let mut text = String::from("## Check before merging\n\n");
    if check.is_empty() {
        text.push_str("Nothing\n");
    }
    for item in check {
        text.push_str(&format!("- {item}\n"));
    }
    if let Some(steps) = section(&report, "## Try it") {
        text.push_str(&format!("\n## Try it\n\n{steps}\n"));
    }

    text.push_str("\n<details>\n<summary>For reviewers</summary>\n\n");
    text.push_str(&findings(ledger.as_deref(), reviewed));
    let lines = [
        ("Size", size.value),
        ("Files", files(&sources.worktree, contract.get("Files"))),
        ("Acceptance tests", acceptance.value),
        ("Gate", gate.value),
        ("Runs", run_count(&runs)),
        ("Tokens", tokens(&runs)),
    ];
    let lines = lines.map(|(field, value)| format!("**{field}:** {value}"));
    // A trailing backslash keeps each field on its own line in Markdown.
    text.push_str(&lines.join("\\\n"));
    text.push_str("\n\n</details>\n");

    redact(&text, &[&sources.worktree, &sources.repo])
}

/// A field of the details, and what of it the person must check, if anything.
struct Field {
    value: String,
    unmet: Option<String>,
}

/// The findings line, then the ledger's items, open ones first. Without a
/// review report the line says so, as no findings there isn't a clean review.
fn findings(items: Option<&[String]>, reviewed: bool) -> String {
    let Some(items) = items else {
        return "**Findings:** unknown\n\n".to_string();
    };
    // Anything not plainly fixed is shown as open.
    let (fixed, open): (Vec<&String>, Vec<&String>) = items.iter().partition(|item| fixed(item));
    if items.is_empty() {
        let none = if reviewed { "none" } else { "no review ran" };
        return format!("**Findings:** {none}\n\n");
    }
    let note = if reviewed { "" } else { "no review ran; " };
    let mut text = format!(
        "**Findings:** {note}{} left open, {} fixed\n\n",
        open.len(),
        fixed.len()
    );
    for item in open.into_iter().chain(fixed) {
        text.push_str(&format!("- {item}\n"));
    }
    text.push('\n');
    text
}

/// Whether qa, inspect or verify left a report in `.work/`, where resolve
/// renames the first two `qa-<n>.md` and `inspect-<n>.md`.
fn reviewed(worktree: &Path) -> bool {
    let Ok(entries) = fs::read_dir(worktree.join(".work")) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".md")) else {
            return false;
        };
        let stage = match stem.rsplit_once('-') {
            Some((stage, round)) if round.parse::<u32>().is_ok() => stage,
            _ => stem,
        };
        matches!(stage, "qa" | "inspect" | "verify")
    })
}

/// The text under `heading`, up to the next `## ` heading outside a code block;
/// none when there is no such section or nothing is written in it.
fn section(report: &str, heading: &str) -> Option<String> {
    let mut lines = report.lines().skip_while(|line| line.trim() != heading);
    lines.next()?;
    let mut fenced = false;
    let text: Vec<&str> = lines
        .take_while(|line| {
            fenced ^= line.trim_start().starts_with("```");
            fenced || !line.starts_with("## ")
        })
        .collect();
    let text = text.join("\n").trim_matches('\n').to_string();
    (!text.is_empty()).then_some(text)
}

/// The list items under `heading`, a wrapped one joined into one line; none when
/// there is no such section or nothing is written in it.
fn list(report: &str, heading: &str) -> Option<Vec<String>> {
    let section = section(report, heading)?;
    let mut items: Vec<String> = Vec::new();
    let mut written = false;
    for line in section.lines() {
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        written = true;
        let word = text
            .trim_start_matches(['-', '*', ' '])
            .trim_end_matches('.');
        if word.eq_ignore_ascii_case("none") {
            continue;
        }
        let bullet = text.strip_prefix("- ").or_else(|| text.strip_prefix("* "));
        match (bullet, items.last_mut()) {
            (None, Some(last)) if line.starts_with(char::is_whitespace) => {
                last.push(' ');
                last.push_str(text);
            }
            _ => items.push(bullet.unwrap_or(text).to_string()),
        }
    }
    written.then_some(items)
}

fn fixed(item: &str) -> bool {
    item.rsplit_once('→')
        .or_else(|| item.rsplit_once("->"))
        .is_some_and(|(_, state)| state.trim_start().starts_with("fixed"))
}

/// The branch's files since it left main, each with its added and removed
/// lines; a binary file has none.
fn changes(worktree: &Path) -> Result<Vec<(u64, u64, String)>> {
    let base = green::merge_base(worktree)?;
    let numstat = green::git(
        worktree,
        &[],
        &["diff", "--numstat", "--no-renames", "-z", &base, "HEAD"],
    )?;
    Ok(numstat
        .split_terminator('\0')
        .filter_map(|entry| {
            let mut columns = entry.splitn(3, '\t');
            let added = columns.next()?.parse().unwrap_or(0);
            let removed = columns.next()?.parse().unwrap_or(0);
            Some((added, removed, columns.next()?.to_string()))
        })
        .collect())
}

/// The diff against the size the issue estimated.
fn size(worktree: &Path, estimate: Option<&String>) -> Field {
    let estimate = estimate.map(String::as_str);
    // The added lines the issue form allows each size.
    let limit = match estimate {
        Some("S") => Some(400),
        Some("M") => Some(1000),
        _ => None,
    };
    let estimated = format!("estimated {}", estimate.unwrap_or("unknown"));
    let Ok(changes) = changes(worktree) else {
        return Field {
            value: format!("{estimated}; diff unknown"),
            unmet: None,
        };
    };
    let added: u64 = changes.iter().map(|change| change.0).sum();
    let removed: u64 = changes.iter().map(|change| change.1).sum();
    let mut unmet = None;
    let verdict = match limit {
        Some(limit) if added > limit => {
            unmet = Some(format!(
                "Over size: {added} added lines, where the budget is {limit}."
            ));
            format!(", over its {limit} added lines")
        }
        Some(limit) => format!(", within its {limit} added lines"),
        None => String::new(),
    };
    Field {
        value: format!("{estimated}; +{added} −{removed}{verdict}"),
        unmet,
    }
}

/// The line naming the tests `main` had that the branch changed or removed. A
/// test that only moved is neither: its code is still there.
fn older_tests(worktree: &Path) -> Option<String> {
    let Ok(edited) = edited_tests(worktree) else {
        return Some("Whether older tests were edited is unknown.".to_string());
    };
    let names: Vec<String> = edited.iter().map(|name| format!("`{name}`")).collect();
    (!names.is_empty())
        .then(|| format!("Older tests were edited or removed: {}.", names.join(", ")))
}

fn edited_tests(worktree: &Path) -> Result<BTreeSet<String>> {
    let base = green::merge_base(worktree)?;
    let mut before = Vec::new();
    // Counted, as two files can hold the same test and only one be edited.
    let mut after = BTreeMap::<String, usize>::new();
    for (_, _, path) in changes(worktree)? {
        if !path.ends_with(".rs") {
            continue;
        }
        // A new file has nothing at the base, and a removed one nothing now.
        if let Ok(text) = green::git(worktree, &[], &["show", &format!("{base}:{path}")]) {
            before.extend(lock::tests(Path::new(&path), &text)?);
        }
        if let Ok(text) = green::git(worktree, &[], &["show", &format!("HEAD:{path}")]) {
            let tests = lock::tests(Path::new(&path), &text)?;
            for (_, code) in tests {
                *after.entry(code).or_default() += 1;
            }
        }
    }
    Ok(before
        .into_iter()
        .filter(|(_, code)| match after.get_mut(code) {
            Some(left) if *left > 0 => {
                *left -= 1;
                false
            }
            _ => true,
        })
        .map(|(name, _)| name)
        .collect())
}

/// The changed files the issue didn't declare.
fn files(worktree: &Path, declared: Option<&String>) -> String {
    let declared = declared
        .map(|value| declared_entries(value))
        .unwrap_or_default();
    let Ok(changes) = changes(worktree) else {
        return "changed files unknown".to_string();
    };
    let changed = format!("{} changed", changes.len());
    if declared.is_empty() {
        return format!("{changed}; declared unknown");
    }
    // A declared entry is a path, or the name of a crate or tool.
    let inside = |path: &str| {
        declared.iter().any(|entry| {
            [
                entry.to_string(),
                format!("crates/{entry}"),
                format!("tools/{entry}"),
            ]
            .iter()
            .any(|folder| Path::new(path).starts_with(folder))
        })
    };
    let outside: Vec<String> = changes
        .iter()
        .filter(|(_, _, path)| !inside(path))
        .map(|(_, _, path)| format!("`{path}`"))
        .collect();
    if outside.is_empty() {
        return format!("{changed}, all declared");
    }
    format!(
        "{changed}, {} outside the declared: {}",
        outside.len(),
        outside.join(", ")
    )
}

/// The paths and names a `Files` value declares. `cargo xtask ready` takes any
/// text there, so prose declares nothing: an item is its backticked words, or
/// else the one word it is, and one saying what stays unchanged is neither. Reading too little only lists a file as outside;
/// reading a stray "crates" would hide one.
fn declared_entries(value: &str) -> Vec<String> {
    let mut entries = Vec::new();
    for item in items(value).iter().filter(|item| !negated(item)) {
        let quoted: Vec<&str> = item.split('`').skip(1).step_by(2).collect();
        let words = if quoted.is_empty() {
            // A list item's bullet, and a note in brackets, aren't the entry.
            let item = item.trim().trim_start_matches(['-', '*', ' ']);
            let item = item.split(" (").next().unwrap_or_default().trim();
            match item.contains(char::is_whitespace) {
                true => Vec::new(),
                false => vec![item],
            }
        } else {
            quoted
        };
        for word in words.into_iter().flat_map(expand_braces) {
            // `dir/**` is the folder; a leading dot, as of `.claude/`, stays.
            let entry = word
                .trim_start_matches("./")
                .trim_end_matches(['/', '.', '*']);
            if !entry.is_empty() {
                entries.push(entry.to_string());
            }
        }
    }
    entries
}

/// Whether an item says what stays as it is, as "no `pb-git` changes" does.
fn negated(item: &str) -> bool {
    // Only the words outside backticks: a name there isn't the sentence's.
    item.split('`').step_by(2).any(|prose| {
        prose.split(|c: char| !c.is_alphabetic()).any(|word| {
            [
                "no",
                "not",
                "without",
                "except",
                "never",
                "unchanged",
                "untouched",
            ]
            .contains(&word.to_ascii_lowercase().as_str())
        })
    })
}

/// A `Files` value cut at commas, semicolons, new lines, sentences and "and",
/// but not inside `{…}`.
fn items(value: &str) -> Vec<String> {
    let value = value.replace(". ", "\n").replace(" and ", "\n");
    let mut items = vec![String::new()];
    let mut depth = 0_u32;
    for c in value.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' | ';' | '\n' if depth == 0 => {
                items.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(item) = items.last_mut() {
            item.push(c);
        }
    }
    items
}

/// `a/{b,c}/d` as `a/b/d` and `a/c/d`.
fn expand_braces(word: &str) -> Vec<String> {
    let parts = word.split_once('{').and_then(|(head, rest)| {
        let (names, tail) = rest.split_once('}')?;
        Some((head, names, tail))
    });
    let Some((head, names, tail)) = parts else {
        return vec![word.to_string()];
    };
    names
        .split(',')
        .flat_map(|name| expand_braces(&format!("{head}{}{tail}", name.trim())))
        .collect()
}

/// How many of the contract's tests are in the code. Whether they pass is the
/// gate's and CI's to say.
fn acceptance(worktree: &Path, tests: &[String]) -> Field {
    let unknown = || Field {
        value: "unknown".to_string(),
        unmet: Some("Whether the acceptance tests are written is unknown.".to_string()),
    };
    if tests.is_empty() {
        return unknown();
    }
    let Ok(rust) = green::rust_files(worktree) else {
        return unknown();
    };
    let sources: Vec<String> = rust
        .iter()
        .filter_map(|file| fs::read_to_string(worktree.join(file)).ok())
        .collect();
    let written = |name: &str| {
        let function = format!("fn {name}(");
        sources.iter().any(|source| source.contains(&function))
    };
    let missing: Vec<String> = tests
        .iter()
        .filter(|name| !written(name))
        .map(|name| format!("`{name}`"))
        .collect();
    let count = format!("{} of {} written", tests.len() - missing.len(), tests.len());
    if missing.is_empty() {
        return Field {
            value: count,
            unmet: None,
        };
    }
    let missing = missing.join(", ");
    Field {
        value: format!("{count}; missing {missing}"),
        unmet: Some(format!("Acceptance tests not written: {missing}.")),
    }
}

fn gate_result(worktree: &Path) -> Field {
    let field = |value: &str, unmet: Option<&str>| Field {
        value: value.to_string(),
        unmet: unmet.map(str::to_string),
    };
    if lock::broken(worktree).is_ok_and(|lines| !lines.is_empty()) {
        return field(
            "failed: a locked test changed",
            Some("A locked test was changed."),
        );
    }
    match gate::passed(worktree) {
        Ok(Some(true)) => field("passed on this tree", None),
        Ok(Some(false)) => field(
            "not passed on this tree (it last passed another)",
            Some("The local checks have not passed on this code."),
        ),
        Ok(None) | Err(_) => field(
            "unknown",
            Some("Whether the local checks passed is unknown."),
        ),
    }
}

/// The ledger's rows of this issue.
fn issue_rows(sources: &Sources) -> Vec<ledger::Row> {
    ledger::read_ledger(&ledger::path(&sources.repo))
        .unwrap_or_default()
        .into_values()
        .filter(|row| row.issue == Some(sources.issue))
        .collect()
}

fn run_count(rows: &[ledger::Row]) -> String {
    if rows.is_empty() {
        return "unknown".to_string();
    }
    let extra = rows
        .iter()
        .filter(|row| ledger::run_number(&row.run) > 1)
        .count();
    let s = if extra == 1 { "" } else { "s" };
    format!("{} ({extra} extra round{s})", rows.len())
}

fn tokens(rows: &[ledger::Row]) -> String {
    let known: Vec<u64> = rows
        .iter()
        .filter_map(|row| row.usage.map(|usage| usage.total()))
        .collect();
    if known.is_empty() {
        return "unknown".to_string();
    }
    let total: u64 = known.iter().sum();
    // A shell step has no session and so no tokens to miss.
    let unknown = rows
        .iter()
        .filter(|row| row.usage.is_none() && !row.sessions.is_empty())
        .count();
    match unknown {
        0 => total.to_string(),
        1 => format!("{total}, 1 run unknown"),
        n => format!("{total}, {n} runs unknown"),
    }
}

/// Paths under one of `roots` become relative to it; every other absolute path
/// becomes `[path]`.
fn redact(text: &str, roots: &[&Path]) -> String {
    let mut roots: Vec<String> = roots
        .iter()
        .flat_map(|root| [Some(root.to_path_buf()), root.canonicalize().ok()])
        .flatten()
        .map(|root| format!("{}/", root.display()))
        .collect();
    // The worktree may be under the main checkout.
    roots.sort_by_key(|root| std::cmp::Reverse(root.len()));
    let mut text = text.to_string();
    for root in roots {
        text = text.replace(&root, "");
    }
    text.split('\n')
        .map(redact_line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn redact_line(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    let mut before = None;
    while let Some(next) = rest.chars().next() {
        if starts_absolute(before, rest) {
            let quote = before.filter(|c| matches!(c, '`' | '"' | '\''));
            out.push_str("[path]");
            rest = &rest[path_length(quote, rest)..];
            before = Some(']');
            continue;
        }
        out.push(next);
        before = Some(next);
        rest = &rest[next.len_utf8()..];
    }
    out
}

fn starts_absolute(before: Option<char>, rest: &str) -> bool {
    // A home folder names a person, whatever stands before it.
    if rest.starts_with("/Users/") || rest.starts_with("/home/") {
        return true;
    }
    let opens = before.is_none_or(|c| c.is_whitespace() || "([{<\"'`=:,|*".contains(c));
    if !opens {
        return false;
    }
    if rest.starts_with("~/") {
        return true;
    }
    // Two segments, so that a command such as `/ship` stays.
    let Some(path) = rest.strip_prefix('/') else {
        return false;
    };
    let word = path.split_whitespace().next().unwrap_or_default();
    path.starts_with(|c: char| c.is_alphanumeric() || c == '.' || c == '_') && word.contains('/')
}

/// How many bytes of `rest` the path at its start takes. A quoted one ends at
/// its quote. Where another ends can't be told, as a folder's name may hold
/// spaces, so it takes the rest of the line, up to a ledger item's arrow: too
/// much rather than too little, as the repo is public.
fn path_length(quote: Option<char>, rest: &str) -> usize {
    let closing = quote.and_then(|quote| {
        rest.match_indices(quote)
            // The apostrophe in `Jane's` closes nothing.
            .find(|(at, _)| !rest[at + 1..].starts_with(char::is_alphanumeric))
    });
    if let Some((end, _)) = closing {
        return end;
    }
    let end = [" →", " ->"]
        .iter()
        .filter_map(|arrow| rest.find(arrow))
        .min()
        .unwrap_or(rest.len());
    // Punctuation after the path is the sentence's, and a trailing backslash is
    // Markdown's line break.
    rest[..end]
        .trim_end_matches(['.', ',', ';', ':', ')', '\\', ' '])
        .len()
}
