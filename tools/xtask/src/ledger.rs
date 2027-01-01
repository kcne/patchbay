//! `cargo xtask ledger`: one row per run of this repo's patches, so a change to
//! the meta-harness can be judged by what it did to time, rounds and tokens.
//!
//! Everything read is read-only: Patchbay's patch logs, Claude Code's
//! transcripts (a log holds no usage) and git. Only the fields needed are read
//! from a log, so an older shape of some other field doesn't lose a patch.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What the meta-harness is, as paths of this repo.
const META_HARNESS: [&str; 5] = [
    ".claude",
    ".patchbay",
    "CLAUDE.md",
    "justfile",
    "tools/xtask",
];

/// Where the ledger reads from and which repo it is for.
#[derive(Debug, Clone)]
pub struct Sources {
    /// Patchbay's `patches/` folder.
    pub patches: PathBuf,
    /// Claude Code's `projects/` folder, where the transcripts are.
    pub transcripts: PathBuf,
    /// The main checkout; the ledger is its `.ledger/runs.jsonl`.
    pub repo: PathBuf,
}

/// One run; a line of the ledger, keyed by `patch` and `run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub patch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<u32>,
    pub run: String,
    pub step: String,
    /// The workflow of the run's phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    pub started: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// The run's harness sessions; none for a shell step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
    /// Absent for a run with no session, and for one whose transcripts were
    /// not all there to read: part of its tokens would pass for all of them.
    #[serde(flatten)]
    pub usage: Option<Usage>,
    /// The meta-harness version at the commit the patch started from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// What a run's harness session used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// API messages, subagents' included: a `context: fork` skill runs in one.
    pub turns: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

impl Usage {
    /// Every token of the run, cached ones included.
    pub(crate) fn total(&self) -> u64 {
        self.input_tokens + self.output_tokens + self.cache_read_tokens + self.cache_write_tokens
    }
}

/// Brings the ledger up to date with the sources and returns every row.
///
/// A row is never dropped: one whose log is gone stays as it was, and one
/// whose transcript or commit is gone keeps the tokens or version it had.
pub fn update(sources: &Sources) -> Result<Vec<Row>> {
    let file = path(&sources.repo);
    let mut rows = read_ledger(&file)?;
    let transcripts = find_transcripts(&sources.transcripts)?;
    let repo = canonical(&sources.repo);
    let mut versions = HashMap::new();
    for patch in read_patches(&sources.patches)? {
        if canonical(&patch.repo) != repo {
            continue;
        }
        let used = patch_usage(&patch, &transcripts)?;
        let version = patch.base.as_ref().and_then(|base| {
            versions
                .entry(base.clone())
                .or_insert_with(|| version_at(&sources.repo, base))
                .clone()
        });
        for run in &patch.runs {
            let key = (patch.id.clone(), run.key.clone());
            let old = rows.remove(&key);
            // With a transcript gone, what was counted while it was there stays.
            let usage = used.get(run.key.as_str()).copied();
            let row = Row {
                patch: patch.id.clone(),
                issue: patch.issue,
                run: run.key.clone(),
                step: step_of(&run.key),
                workflow: phase_of(&run.key)
                    .and_then(|phase| patch.workflows.get(&phase).cloned())
                    .or_else(|| old.as_ref().and_then(|row| row.workflow.clone())),
                started: run.started.to_string(),
                finished: run.finished.map(|at| at.to_string()),
                outcome: run.outcome.clone(),
                sessions: run.sessions.iter().cloned().collect(),
                usage: usage.or_else(|| old.as_ref().and_then(|row| row.usage)),
                version: version.clone().or_else(|| old.and_then(|row| row.version)),
            };
            rows.insert(key, row);
        }
    }
    let mut rows: Vec<Row> = rows.into_values().collect();
    rows.sort_by(|a, b| (&a.started, &a.patch, &a.run).cmp(&(&b.started, &b.patch, &b.run)));
    write_ledger(&file, &rows)?;
    Ok(rows)
}

/// One line per issue: runs, extra rounds, minutes, tokens.
pub fn summary(rows: &[Row]) -> String {
    #[derive(Default)]
    struct Total {
        runs: u64,
        extra: u64,
        seconds: i64,
        /// None until a run of the issue has usage.
        tokens: Option<u64>,
        /// Runs with a session whose tokens nobody could read.
        unknown: u64,
    }
    let mut totals: BTreeMap<(bool, Option<u32>), Total> = BTreeMap::new();
    for row in rows {
        // Patches with no issue number come last.
        let total = totals.entry((row.issue.is_none(), row.issue)).or_default();
        total.runs += 1;
        total.extra += u64::from(run_number(&row.run) > 1);
        if let Some(finished) = &row.finished
            && let (Ok(from), Ok(to)) = (
                row.started.parse::<Timestamp>(),
                finished.parse::<Timestamp>(),
            )
        {
            total.seconds += to.as_second() - from.as_second();
        }
        if let Some(used) = row.usage {
            *total.tokens.get_or_insert(0) += used.total();
        } else if !row.sessions.is_empty() {
            total.unknown += 1;
        }
    }
    let plural = |n: u64| if n == 1 { "" } else { "s" };
    totals
        .iter()
        .map(|((_, issue), total)| {
            let issue = issue.map_or("no issue".to_string(), |n| format!("#{n}"));
            let tokens = match (total.tokens, total.unknown) {
                (None, _) => "no token data".to_string(),
                (Some(n), 0) => format!("{n} tokens"),
                (Some(n), unknown) => {
                    format!("{n} tokens, {unknown} run{} unknown", plural(unknown))
                }
            };
            format!(
                "{issue}: {} run{}, {} extra round{}, {} min, {tokens}\n",
                total.runs,
                plural(total.runs),
                total.extra,
                plural(total.extra),
                (total.seconds + 30) / 60,
            )
        })
        .collect()
}

/// The step of run `p1/build#2` or `p1/research#1/reader.2#1`: its last segment's.
fn step_of(key: &str) -> String {
    let segment = key.rsplit('/').next().unwrap_or(key);
    let step = segment.split('#').next().unwrap_or(segment);
    step.split('.').next().unwrap_or(step).to_string()
}

/// The phase of run `p1/build#2`.
fn phase_of(key: &str) -> Option<u64> {
    key.split('/').next()?.strip_prefix('p')?.parse().ok()
}

/// The `#n` a run key ends on.
pub(crate) fn run_number(key: &str) -> u32 {
    key.rsplit_once('#')
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(1)
}

pub(crate) fn read_ledger(file: &Path) -> Result<BTreeMap<(String, String), Row>> {
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).context(format!("reading {}", file.display())),
    };
    text.lines()
        .enumerate()
        .map(|(index, line)| {
            // Failing beats rewriting the file without the row.
            let row: Row = serde_json::from_str(line)
                .with_context(|| format!("{}: line {}", file.display(), index + 1))?;
            Ok(((row.patch.clone(), row.run.clone()), row))
        })
        .collect()
}

/// Where the ledger is, under the main checkout.
pub(crate) fn path(repo: &Path) -> PathBuf {
    repo.join(".ledger/runs.jsonl")
}

/// Writes beside the ledger and renames, so a stopped run leaves the old one.
fn write_ledger(file: &Path, rows: &[Row]) -> Result<()> {
    let mut text = String::new();
    for row in rows {
        text.push_str(&serde_json::to_string(row)?);
        text.push('\n');
    }
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let new = file.with_extension("jsonl.new");
    fs::write(&new, text).with_context(|| format!("writing {}", new.display()))?;
    fs::rename(&new, file).with_context(|| format!("replacing {}", file.display()))
}

/// What one patch's log says about it.
struct Patch {
    id: String,
    repo: PathBuf,
    issue: Option<u32>,
    /// The commit the patch started from; a `dir` workdir has none.
    base: Option<String>,
    /// The workflow id of each phase, by phase number.
    workflows: HashMap<u64, String>,
    runs: Vec<Run>,
}

struct Run {
    key: String,
    started: Timestamp,
    finished: Option<Timestamp>,
    outcome: Option<String>,
    sessions: BTreeSet<String>,
}

fn read_patches(dir: &Path) -> Result<Vec<Patch>> {
    let mut patches = Vec::new();
    for entry in entries(dir)? {
        let log = entry.join("log.jsonl");
        let Ok(text) = fs::read_to_string(&log) else {
            continue;
        };
        let id = entry
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        if let Some(patch) = id.and_then(|id| read_patch(id, &text)) {
            patches.push(patch);
        }
    }
    Ok(patches)
}

/// None for a log with no `PatchOpened` naming a repo. A line that doesn't
/// parse, such as a torn last one, is skipped.
fn read_patch(id: String, log: &str) -> Option<Patch> {
    let mut patch = Patch {
        id,
        repo: PathBuf::new(),
        issue: None,
        base: None,
        workflows: HashMap::new(),
        runs: Vec::new(),
    };
    for event in log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        let text = |field: &str| event[field].as_str().map(str::to_string);
        let at = event["at"]
            .as_str()
            .and_then(|at| at.parse::<Timestamp>().ok());
        let kind = event["type"].as_str().unwrap_or_default();
        match kind {
            "PatchOpened" => {
                patch.repo = event["workdir"]["repo"].as_str()?.into();
                patch.issue = text("branch").and_then(|branch| issue_of(&branch));
            }
            "PhaseStarted" => {
                if let (Some(phase), Some(workflow)) =
                    (event["phase"].as_u64(), event["workflow"]["id"].as_str())
                {
                    patch.workflows.insert(phase, workflow.to_string());
                }
            }
            "WorkdirReady" => patch.base = text("base").or(patch.base),
            "RunSpawned" => {
                if let (Some(key), Some(started)) = (text("key"), at) {
                    patch.runs.push(Run {
                        key,
                        started,
                        finished: None,
                        outcome: None,
                        sessions: text("session").into_iter().collect(),
                    });
                }
            }
            "SessionBound" | "RunDone" | "RunExited" | "RunContinued" => {
                let Some(key) = text("key") else {
                    continue;
                };
                let Some(run) = patch.runs.iter_mut().find(|run| run.key == key) else {
                    continue;
                };
                match kind {
                    "SessionBound" => run.sessions.extend(text("session")),
                    "RunDone" => {
                        run.finished = at;
                        run.outcome = text("outcome");
                    }
                    "RunExited" => {
                        run.finished = at;
                        run.outcome = Some("exited".into());
                    }
                    _ => {
                        run.finished = None;
                        run.outcome = None;
                    }
                }
            }
            _ => {}
        }
    }
    (!patch.repo.as_os_str().is_empty()).then_some(patch)
}

/// `477` of `pb/477-ledger`; `pb/2fa-login` has none.
fn issue_of(branch: &str) -> Option<u32> {
    let rest = branch.strip_prefix("pb/")?;
    rest.split('-').next()?.parse().ok()
}

/// A session's transcript and its subagents'.
#[derive(Default)]
struct Transcript {
    main: Option<PathBuf>,
    subagents: Vec<PathBuf>,
}

/// Every session's transcript under `projects/<cwd>/`, by session id.
fn find_transcripts(projects: &Path) -> Result<HashMap<String, Transcript>> {
    let mut found: HashMap<String, Transcript> = HashMap::new();
    for project in entries(projects)? {
        for path in entries(&project)? {
            let Some(session) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            if path.extension().is_some_and(|e| e == "jsonl") {
                found.entry(session).or_default().main = Some(path);
            } else if path.is_dir() {
                let subagents = entries(&path.join("subagents"))?
                    .into_iter()
                    .filter(|path| path.extension().is_some_and(|e| e == "jsonl"));
                found
                    .entry(session)
                    .or_default()
                    .subagents
                    .extend(subagents);
            }
        }
    }
    Ok(found)
}

/// The paths in `dir`; none when it isn't there or isn't a folder.
fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    let read = match fs::read_dir(dir) {
        Ok(read) => read,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(error).context(format!("reading {}", dir.display())),
    };
    let mut paths = read
        .map(|entry| Ok(entry?.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("reading {}", dir.display()))?;
    paths.sort();
    Ok(paths)
}

/// Each run's usage, by run key; a run with no session, or with one whose
/// transcript is gone, has no entry.
///
/// Runs can share a session (a `continue` edge), so each message counts for
/// the latest of them that had started when it was written.
fn patch_usage<'a>(
    patch: &'a Patch,
    transcripts: &HashMap<String, Transcript>,
) -> Result<HashMap<&'a str, Usage>> {
    let mut sessions: BTreeMap<&str, Vec<&Run>> = BTreeMap::new();
    for run in &patch.runs {
        for session in &run.sessions {
            sessions.entry(session).or_default().push(run);
        }
    }
    let mut counted: HashMap<&str, Usage> = HashMap::new();
    let mut missing: BTreeSet<&str> = BTreeSet::new();
    for (session, mut runs) in sessions {
        runs.sort_by_key(|run| run.started);
        let Some((transcript, main)) = transcripts
            .get(session)
            .and_then(|found| Some((found, found.main.as_ref()?)))
        else {
            missing.extend(runs.iter().map(|run| run.key.as_str()));
            continue;
        };
        for run in &runs {
            counted.entry(run.key.as_str()).or_default();
        }
        for path in std::iter::once(main).chain(&transcript.subagents) {
            for message in messages(path)? {
                let run = runs
                    .iter()
                    .rev()
                    .find(|run| message.at.is_none_or(|at| run.started <= at))
                    .or(runs.first());
                let Some(run) = run else {
                    continue;
                };
                let total = counted.entry(run.key.as_str()).or_default();
                total.turns += message.usage.turns;
                total.input_tokens += message.usage.input_tokens;
                total.output_tokens += message.usage.output_tokens;
                total.cache_read_tokens += message.usage.cache_read_tokens;
                total.cache_write_tokens += message.usage.cache_write_tokens;
            }
        }
    }
    counted.retain(|key, _| !missing.contains(key));
    Ok(counted)
}

/// One API message of a transcript.
struct Message {
    at: Option<Timestamp>,
    usage: Usage,
}

/// The transcript's API messages. Claude Code writes a line per content
/// block, each with the message's usage, so they are told apart by id.
fn messages(path: &Path) -> Result<Vec<Message>> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let mut by_id = BTreeMap::new();
    for line in String::from_utf8_lossy(&bytes).lines() {
        let Ok(line) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let (message, used) = (&line["message"], &line["message"]["usage"]);
        // `<synthetic>` messages are Claude Code's own, not the model's.
        if line["type"] != "assistant" || message["model"] == "<synthetic>" || !used.is_object() {
            continue;
        }
        let Some(id) = message["id"].as_str() else {
            continue;
        };
        let count = |field: &str| used[field].as_u64().unwrap_or(0);
        let at = line["timestamp"].as_str().and_then(|at| at.parse().ok());
        by_id.insert(
            id.to_string(),
            Message {
                at,
                usage: Usage {
                    turns: 1,
                    input_tokens: count("input_tokens"),
                    output_tokens: count("output_tokens"),
                    cache_read_tokens: count("cache_read_input_tokens"),
                    cache_write_tokens: count("cache_creation_input_tokens"),
                },
            },
        );
    }
    Ok(by_id.into_values().collect())
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// A short hash of the meta-harness at `commit`; None when git can't say,
/// such as for a commit that is gone.
fn version_at(repo: &Path, commit: &str) -> Option<String> {
    let mut args = vec!["ls-tree", commit, "--"];
    args.extend(META_HARNESS);
    let tree = git(repo, &args, "").ok()?;
    let hash = git(repo, &["hash-object", "--stdin"], &tree).ok()?;
    hash.get(..12).map(str::to_string)
}

/// Runs `git` in `repo` with `input` on stdin and returns its stdout.
fn git(repo: &Path, args: &[&str], input: &str) -> Result<String> {
    let mut child = Command::new("git")
        .current_dir(repo)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("running git")?;
    if let Some(mut stdin) = child.stdin.take()
        // `ls-tree` reads nothing and may be gone before an empty write.
        && !input.is_empty()
    {
        stdin.write_all(input.as_bytes())?;
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        bail!("git {} failed", args.join(" "));
    }
    Ok(String::from_utf8(output.stdout)?)
}
