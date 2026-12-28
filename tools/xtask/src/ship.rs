//! Runs the later `/ship` stages of a planned issue, each as a fresh agent, so
//! nothing reviews its own work. The sequencing is pure; spawning the agent sits
//! behind [`StageRunner`].

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

/// A stage after `plan`, in the order they run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Build,
    Qa,
    Inspect,
    Resolve,
}

impl Stage {
    pub const ALL: [Stage; 4] = [Stage::Build, Stage::Qa, Stage::Inspect, Stage::Resolve];

    /// The stage's skill name under `.claude/skills/`.
    pub fn name(self) -> &'static str {
        match self {
            Stage::Build => "build",
            Stage::Qa => "qa",
            Stage::Inspect => "inspect",
            Stage::Resolve => "resolve",
        }
    }

    pub fn parse(name: &str) -> Option<Stage> {
        Stage::ALL.into_iter().find(|stage| stage.name() == name)
    }
}

/// What a stage agent reports back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Done,
    /// Only from `resolve`: it changed code nobody has reviewed yet.
    Recheck,
    Blocked,
}

/// How much review `resolve`'s fix needs before the PR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecheckScope {
    /// Rerun `qa`, `inspect` and `resolve`.
    Full,
    /// A small fix that qa's own failing tests cover: rerun only `inspect`
    /// and `resolve`.
    Inspect,
}

/// A stage agent's structured result.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StageResult {
    pub status: Status,
    pub summary: String,
    pub pr_url: Option<String>,
    /// With `recheck`; missing means [`RecheckScope::Full`].
    #[serde(default)]
    pub recheck: Option<RecheckScope>,
}

/// Token counts for one stage, from the `result` event's `usage`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

impl Tokens {
    /// Reads a `usage` object; a missing count is 0.
    fn from_usage(usage: &serde_json::Value) -> Tokens {
        let count = |key: &str| usage[key].as_u64().unwrap_or(0);
        Tokens {
            input: count("input_tokens"),
            cache_read: count("cache_read_input_tokens"),
            cache_write: count("cache_creation_input_tokens"),
            output: count("output_tokens"),
        }
    }

    fn add(self, other: Tokens) -> Tokens {
        Tokens {
            input: self.input + other.input,
            cache_read: self.cache_read + other.cache_read,
            cache_write: self.cache_write + other.cache_write,
            output: self.output + other.output,
        }
    }
}

/// A finished stage: its result plus what it cost.
#[derive(Debug, Clone, PartialEq)]
pub struct Finished {
    pub result: StageResult,
    pub cost_usd: f64,
    pub duration_ms: u64,
    pub tokens: Tokens,
}

/// One line of the run summary.
#[derive(Debug, Clone, PartialEq)]
pub struct StageReport {
    /// `<stage>-<round>`, as in the log file name.
    pub label: String,
    pub status: Status,
    pub cost_usd: f64,
    pub duration_ms: u64,
    pub tokens: Tokens,
}

/// JSON Schema the stage agent's final answer must match.
pub const RESULT_SCHEMA: &str = r#"{"type":"object","required":["status","summary"],"properties":{"status":{"type":"string","enum":["done","recheck","blocked"]},"summary":{"type":"string","description":"What happened, in a few plain sentences"},"pr_url":{"type":"string"},"recheck":{"type":"string","enum":["full","inspect"],"description":"With status recheck: inspect when the production change is up to about 30 lines and covered by qa's own failing tests, now passing; full when larger or changing behaviour no qa test covers"}}}"#;

/// Runs one stage as a fresh agent and returns its result.
pub trait StageRunner {
    fn run(&mut self, stage: Stage, round: u32) -> Result<StageResult>;
}

/// How a run of the stages ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    PrOpened {
        pr_url: Option<String>,
        summary: String,
    },
    Blocked {
        stage: Stage,
        summary: String,
    },
    /// `resolve` still asked for review after the last round.
    RecheckLimit,
    /// All [`RECHECK_ROUNDS`] rounds were spent before this run started.
    RoundsSpent,
}

/// Where the rounds spent on review are kept: `<worktree>/.work/rounds`.
pub struct Rounds {
    path: PathBuf,
}

impl Rounds {
    pub fn new(path: PathBuf) -> Rounds {
        Rounds { path }
    }

    /// Rounds spent so far; a missing file is 0.
    pub fn spent(&self) -> Result<u32> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(err) => {
                return Err(err).with_context(|| format!("reading {}", self.path.display()));
            }
        };
        text.trim().parse().with_context(|| {
            format!(
                "{} must hold a number of rounds, not {text:?}",
                self.path.display()
            )
        })
    }

    pub fn set(&self, spent: u32) -> Result<()> {
        std::fs::write(&self.path, spent.to_string())
            .with_context(|| format!("writing {}", self.path.display()))
    }
}

/// Review rounds before giving up on rechecks.
pub const RECHECK_ROUNDS: u32 = 3;

/// Runs the stages from `from` to `resolve`; reruns `qa`, `inspect` and
/// `resolve` (or only `inspect` and `resolve`, see [`RecheckScope`]) when
/// `resolve` reports `recheck`, at most [`RECHECK_ROUNDS`] rounds.
///
/// The rounds count across resumes in `rounds`; starting from `build` is new
/// work and starts the count again. A round counts once its `resolve` has
/// returned, so a resume after a crash or a block reruns the same round. With
/// the rounds spent, a resume from `resolve` still reruns the last round's
/// `resolve`: it asks for no more review, only for the PR.
pub fn ship(runner: &mut impl StageRunner, from: Stage, rounds: &Rounds) -> Result<Outcome> {
    if from == Stage::Build {
        rounds.set(0)?;
    }
    let spent = rounds.spent()?;
    let first = match spent {
        RECHECK_ROUNDS if from == Stage::Resolve => RECHECK_ROUNDS,
        spent if spent >= RECHECK_ROUNDS => return Ok(Outcome::RoundsSpent),
        spent => spent + 1,
    };
    let mut pending: Vec<Stage> = Stage::ALL
        .into_iter()
        .skip_while(|&stage| stage != from)
        .collect();
    for round in first..=RECHECK_ROUNDS {
        for stage in pending.clone() {
            let result = runner.run(stage, round)?;
            match (stage, result.status) {
                (_, Status::Blocked) => {
                    return Ok(Outcome::Blocked {
                        stage,
                        summary: result.summary,
                    });
                }
                (Stage::Resolve, Status::Done) => {
                    rounds.set(round)?;
                    return Ok(Outcome::PrOpened {
                        pr_url: result.pr_url,
                        summary: result.summary,
                    });
                }
                (Stage::Resolve, Status::Recheck) => {
                    rounds.set(round)?;
                    pending = match result.recheck {
                        Some(RecheckScope::Inspect) => vec![Stage::Inspect, Stage::Resolve],
                        Some(RecheckScope::Full) | None => {
                            vec![Stage::Qa, Stage::Inspect, Stage::Resolve]
                        }
                    };
                    break;
                }
                // Only resolve's recheck sends the run back; other stages carry on.
                _ => {}
            }
        }
    }
    Ok(Outcome::RecheckLimit)
}

/// The stage result from a `claude -p --output-format stream-json` transcript:
/// the `structured_output` of its final `result` event.
pub fn finished_stage(stream: &str) -> Result<Finished> {
    let Some(event) = stream
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| event["type"] == "result")
    else {
        bail!("the stage ended without a result event");
    };
    let structured = &event["structured_output"];
    if structured.is_null() {
        bail!(
            "no structured result: {}",
            event["result"].as_str().unwrap_or("no result text")
        );
    }
    Ok(Finished {
        result: serde_json::from_value(structured.clone())?,
        cost_usd: event["total_cost_usd"].as_f64().unwrap_or(0.0),
        duration_ms: event["duration_ms"].as_u64().unwrap_or(0),
        tokens: Tokens::from_usage(&event["usage"]),
    })
}

/// The arguments for one stage's `claude -p`, besides the prompt and paths.
/// `setting` looks up `SHIP_<STAGE>_MODEL` / `SHIP_<STAGE>_EFFORT`.
///
/// A stage loads only the project's settings: no user MCP servers, plugins or
/// skills, which cost tokens on every turn. The user's model and effort are not
/// loaded either, so they are set here, [`DEFAULT_MODEL`] ([`BUILD_MODEL`] for
/// build) / [`DEFAULT_EFFORT`]
/// unless overridden. Not `--bare`: that needs an API key.
pub fn stage_args(stage: Stage, setting: impl Fn(&str) -> Option<String>) -> Vec<String> {
    // A blank value is a shell slip, not a model named "".
    let env = |what: &str| {
        setting(&format!("SHIP_{}_{what}", stage.name().to_uppercase()))
            .filter(|value| !value.trim().is_empty())
    };
    let model = env("MODEL").unwrap_or_else(|| default_model(stage).into());
    let effort = env("EFFORT").unwrap_or_else(|| DEFAULT_EFFORT.into());
    [
        // --mcp-config takes several values; the next flag ends them.
        "--mcp-config",
        r#"{"mcpServers":{}}"#,
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--setting-sources",
        "project,local",
        "--model",
        &model,
        "--effort",
        &effort,
    ]
    .map(String::from)
    .to_vec()
}

/// The variable that marks `stage`'s process as working on its own.
pub fn stage_env(stage: Stage) -> (&'static str, &'static str) {
    ("SHIP_STAGE", stage.name())
}

/// A stage's model when `SHIP_<STAGE>_MODEL` is unset, except build's.
pub const DEFAULT_MODEL: &str = "opus";
/// Build's model when `SHIP_BUILD_MODEL` is unset: it follows a plan the owner
/// approved, and costs the most turns, so it runs on the cheaper model.
pub const BUILD_MODEL: &str = "sonnet";

/// The model `stage` runs on when nothing overrides it.
fn default_model(stage: Stage) -> &'static str {
    match stage {
        Stage::Build => BUILD_MODEL,
        _ => DEFAULT_MODEL,
    }
}
/// A stage's effort when `SHIP_<STAGE>_EFFORT` is unset.
pub const DEFAULT_EFFORT: &str = "medium";

/// `<logs>/run-<k>` for the next free `k`, so a resume never overwrites an
/// earlier run's logs.
pub fn next_run_dir(logs: &Path) -> PathBuf {
    let last = std::fs::read_dir(logs)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            name.to_str()?.strip_prefix("run-")?.parse::<u32>().ok()
        })
        .max()
        .unwrap_or(0);
    logs.join(format!("run-{}", last + 1))
}

/// A header, one line per stage with status, cost, minutes and tokens, then
/// the totals.
pub fn summary(reports: &[StageReport]) -> String {
    let row = |cells: [&str; 8]| {
        let [
            label,
            status,
            cost,
            minutes,
            input,
            cache_read,
            cache_write,
            output,
        ] = cells;
        format!(
            "{label:<12} {status:<8} {cost:>8} {minutes:>10} {input:>8} {cache_read:>10} {cache_write:>11} {output:>8}\n"
        )
    };
    let line = |label: &str, status: &str, cost: f64, ms: u64, tokens: Tokens| {
        row([
            label,
            status,
            &format!("${cost:.2}"),
            &format!("{:.1} min", ms as f64 / 60_000.0),
            &kilo(tokens.input),
            &kilo(tokens.cache_read),
            &kilo(tokens.cache_write),
            &kilo(tokens.output),
        ])
    };
    let mut text = row([
        "stage",
        "status",
        "cost",
        "time",
        "input",
        "cache read",
        "cache write",
        "output",
    ]);
    for report in reports {
        let status = format!("{:?}", report.status).to_lowercase();
        text += &line(
            &report.label,
            &status,
            report.cost_usd,
            report.duration_ms,
            report.tokens,
        );
    }
    let cost = reports.iter().map(|r| r.cost_usd).sum();
    let ms = reports.iter().map(|r| r.duration_ms).sum();
    let tokens = reports
        .iter()
        .fold(Tokens::default(), |sum, r| sum.add(r.tokens));
    text += &line("total", "", cost, ms, tokens);
    text
}

/// A token count in thousands, one decimal: `12.3k`.
fn kilo(count: u64) -> String {
    format!("{:.1}k", count as f64 / 1000.0)
}

/// The issue's worktree under `<root>/.worktrees/<issue>-*`; it must hold `.work/plan.md`.
pub fn planned_worktree(root: &Path, issue: u32) -> Result<PathBuf> {
    let prefix = format!("{issue}-");
    let mut found: Vec<PathBuf> = std::fs::read_dir(root.join(".worktrees"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    found.sort();
    let Some(worktree) = found.into_iter().next() else {
        bail!("no worktree .worktrees/{prefix}*: plan the issue first with /ship {issue}");
    };
    if !worktree.join(".work/plan.md").is_file() {
        bail!(
            "{} has no .work/plan.md: plan the issue first with /ship {issue}",
            worktree.display()
        );
    }
    Ok(worktree)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replays scripted results and records which stages ran.
    struct Scripted {
        results: Vec<StageResult>,
        ran: Vec<(Stage, u32)>,
    }

    impl Scripted {
        fn new(statuses: &[Status]) -> Self {
            let results = statuses
                .iter()
                .map(|&status| StageResult {
                    status,
                    summary: format!("{status:?}"),
                    pr_url: (status == Status::Done).then(|| "https://pr/1".into()),
                    recheck: None,
                })
                .collect();
            Scripted {
                results,
                ran: vec![],
            }
        }

        /// Like [`Scripted::new`], with `resolve`'s rechecks scoped as given, in order.
        fn with_scopes(statuses: &[Status], scopes: &[RecheckScope]) -> Self {
            let mut scripted = Scripted::new(statuses);
            let rechecks = scripted
                .results
                .iter_mut()
                .filter(|r| r.status == Status::Recheck);
            for (result, &scope) in rechecks.zip(scopes) {
                result.recheck = Some(scope);
            }
            scripted
        }

        fn ran(&self) -> Vec<&str> {
            self.ran.iter().map(|(stage, _)| stage.name()).collect()
        }
    }

    impl StageRunner for Scripted {
        fn run(&mut self, stage: Stage, round: u32) -> Result<StageResult> {
            self.ran.push((stage, round));
            if self.results.is_empty() {
                bail!("no scripted result for {}", stage.name());
            }
            Ok(self.results.remove(0))
        }
    }

    use Status::{Blocked, Done, Recheck};

    #[test]
    fn runs_stages_in_order_from_build() {
        let mut runner = Scripted::new(&[Done, Done, Done, Done]);

        let outcome = ship(&mut runner, Stage::Build, &fresh_rounds()).unwrap();

        assert_eq!(runner.ran(), ["build", "qa", "inspect", "resolve"]);
        assert_eq!(
            outcome,
            Outcome::PrOpened {
                pr_url: Some("https://pr/1".into()),
                summary: "Done".into(),
            }
        );
    }

    #[test]
    fn from_stage_skips_earlier_stages() {
        let mut runner = Scripted::new(&[Done, Done]);

        ship(&mut runner, Stage::Inspect, &fresh_rounds()).unwrap();

        assert_eq!(runner.ran(), ["inspect", "resolve"]);
    }

    #[test]
    fn blocked_stage_stops_the_run() {
        let mut runner = Scripted::new(&[Done, Blocked]);

        let outcome = ship(&mut runner, Stage::Build, &fresh_rounds()).unwrap();

        assert_eq!(runner.ran(), ["build", "qa"]);
        assert_eq!(
            outcome,
            Outcome::Blocked {
                stage: Stage::Qa,
                summary: "Blocked".into(),
            }
        );
    }

    #[test]
    fn resolve_recheck_reruns_qa_inspect_resolve() {
        let mut runner = Scripted::new(&[Done, Done, Done, Recheck, Done, Done, Done]);

        let outcome = ship(&mut runner, Stage::Build, &fresh_rounds()).unwrap();

        assert_eq!(
            runner.ran(),
            [
                "build", "qa", "inspect", "resolve", "qa", "inspect", "resolve"
            ]
        );
        assert_eq!(runner.ran.last(), Some(&(Stage::Resolve, 2)));
        assert!(matches!(outcome, Outcome::PrOpened { .. }));
    }

    #[test]
    fn inspect_recheck_reruns_only_inspect_and_resolve() {
        let mut runner =
            Scripted::with_scopes(&[Done, Recheck, Done, Done], &[RecheckScope::Inspect]);

        let outcome = ship(&mut runner, Stage::Inspect, &fresh_rounds()).unwrap();

        assert_eq!(runner.ran(), ["inspect", "resolve", "inspect", "resolve"]);
        assert!(matches!(outcome, Outcome::PrOpened { .. }));
    }

    #[test]
    fn full_recheck_reruns_qa_inspect_resolve() {
        let mut runner = Scripted::with_scopes(&[Recheck, Done, Done, Done], &[RecheckScope::Full]);

        ship(&mut runner, Stage::Resolve, &fresh_rounds()).unwrap();

        assert_eq!(runner.ran(), ["resolve", "qa", "inspect", "resolve"]);
    }

    #[test]
    fn stops_after_three_recheck_rounds() {
        let mut runner = Scripted::with_scopes(
            &[Recheck, Done, Recheck, Done, Done, Recheck],
            &[
                RecheckScope::Inspect,
                RecheckScope::Full,
                RecheckScope::Inspect,
            ],
        );

        let outcome = ship(&mut runner, Stage::Resolve, &fresh_rounds()).unwrap();

        assert_eq!(
            runner.ran(),
            ["resolve", "inspect", "resolve", "qa", "inspect", "resolve"]
        );
        assert_eq!(runner.ran.last(), Some(&(Stage::Resolve, 3)));
        assert_eq!(outcome, Outcome::RecheckLimit);
    }

    #[test]
    fn runner_error_stops_the_run() {
        let mut runner = Scripted::new(&[Done]);

        assert!(ship(&mut runner, Stage::Build, &fresh_rounds()).is_err());
        assert_eq!(runner.ran(), ["build", "qa"]);
    }

    /// A fresh directory under the system temp dir, unique to this test.
    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xtask-ship-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A rounds store in a fresh directory, with no rounds spent.
    fn fresh_rounds() -> Rounds {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Rounds::new(temp_root(&format!("rounds-{n}")).join("rounds"))
    }

    /// A rounds store in a fresh directory named `name`, holding `spent`.
    fn rounds_holding(name: &str, spent: u32) -> Rounds {
        let path = temp_root(name).join("rounds");
        std::fs::write(&path, spent.to_string()).unwrap();
        Rounds::new(path)
    }

    #[test]
    fn rounds_carry_over_when_resumed_from_qa() {
        let rounds = rounds_holding("carry-over", 2);
        let mut runner = Scripted::new(&[Done, Done, Recheck, Done, Done, Recheck]);

        let outcome = ship(&mut runner, Stage::Qa, &rounds).unwrap();

        assert_eq!(
            runner.ran,
            [(Stage::Qa, 3), (Stage::Inspect, 3), (Stage::Resolve, 3)]
        );
        assert_eq!(outcome, Outcome::RecheckLimit);
        assert_eq!(rounds.spent().unwrap(), 3);
    }

    #[test]
    fn refuses_to_start_when_rounds_are_spent() {
        let rounds = rounds_holding("spent", 3);
        let mut runner = Scripted::new(&[Done, Done, Done]);

        let outcome = ship(&mut runner, Stage::Qa, &rounds).unwrap();

        assert!(runner.ran.is_empty(), "{:?}", runner.ran);
        assert_eq!(outcome, Outcome::RoundsSpent);
    }

    #[test]
    fn starting_from_build_resets_rounds() {
        let rounds = rounds_holding("reset", 3);
        let mut runner = Scripted::new(&[Done, Done, Done, Done]);

        let outcome = ship(&mut runner, Stage::Build, &rounds).unwrap();

        assert_eq!(
            runner.ran,
            [
                (Stage::Build, 1),
                (Stage::Qa, 1),
                (Stage::Inspect, 1),
                (Stage::Resolve, 1)
            ]
        );
        assert!(matches!(outcome, Outcome::PrOpened { .. }));
        assert_eq!(rounds.spent().unwrap(), 1);
    }

    #[test]
    fn stage_args_load_only_project_config() {
        let args = stage_args(Stage::Build, |_| None);

        let has_pair =
            |flag: &str, value: &str| args.windows(2).any(|w| w[0] == flag && w[1] == value);
        assert!(args.iter().any(|a| a == "--strict-mcp-config"), "{args:?}");
        assert!(has_pair("--mcp-config", r#"{"mcpServers":{}}"#), "{args:?}");
        assert!(
            args.iter().any(|a| a == "--disable-slash-commands"),
            "{args:?}"
        );
        assert!(has_pair("--setting-sources", "project,local"), "{args:?}");
        assert!(!args.iter().any(|a| a == "--bare"), "{args:?}");
    }

    #[test]
    fn stage_args_carry_model_and_effort_per_stage() {
        let overrides = |key: &str| match key {
            "SHIP_QA_MODEL" => Some("sonnet".to_string()),
            "SHIP_QA_EFFORT" => Some("high".to_string()),
            _ => None,
        };
        let pair = |args: &[String], flag: &str| {
            args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
        };

        for stage in Stage::ALL {
            let args = stage_args(stage, |_| None);
            // Build follows a reviewed plan, so it runs on the cheaper model.
            let model = if stage == Stage::Build {
                "sonnet"
            } else {
                "opus"
            };
            assert_eq!(pair(&args, "--model").as_deref(), Some(model), "{args:?}");
            assert_eq!(
                pair(&args, "--effort").as_deref(),
                Some("medium"),
                "{args:?}"
            );
        }
        let qa = stage_args(Stage::Qa, overrides);
        // Inspect, not build: build's own default is sonnet, which would hide a leak.
        let inspect = stage_args(Stage::Inspect, overrides);

        assert_eq!(pair(&qa, "--model").as_deref(), Some("sonnet"), "{qa:?}");
        assert_eq!(pair(&qa, "--effort").as_deref(), Some("high"), "{qa:?}");
        assert_eq!(
            pair(&inspect, "--model").as_deref(),
            Some("opus"),
            "{inspect:?}"
        );
        assert_eq!(
            pair(&inspect, "--effort").as_deref(),
            Some("medium"),
            "{inspect:?}"
        );
    }

    #[test]
    fn missing_plan_is_an_error() {
        let root = temp_root("missing-plan");
        std::fs::create_dir_all(root.join(".worktrees/7-thing/.work")).unwrap();

        let err = planned_worktree(&root, 7).unwrap_err();

        assert!(err.to_string().contains("plan.md"), "{err}");
    }

    #[test]
    fn missing_worktree_is_an_error() {
        let root = temp_root("missing-worktree");
        std::fs::create_dir_all(root.join(".worktrees/70-other/.work")).unwrap();

        assert!(planned_worktree(&root, 7).is_err());
    }

    #[test]
    fn finds_the_planned_worktree() {
        let root = temp_root("found");
        let worktree = root.join(".worktrees/7-thing");
        std::fs::create_dir_all(worktree.join(".work")).unwrap();
        std::fs::write(worktree.join(".work/plan.md"), "Issue: #7").unwrap();

        assert_eq!(planned_worktree(&root, 7).unwrap(), worktree);
    }

    #[test]
    fn resume_writes_logs_to_a_new_run_dir() {
        let logs = temp_root("runs");
        assert_eq!(next_run_dir(&logs), logs.join("run-1"));

        std::fs::create_dir_all(logs.join("run-1")).unwrap();
        std::fs::create_dir_all(logs.join("run-2")).unwrap();
        std::fs::write(logs.join("build-1.json"), "{}").unwrap();

        assert_eq!(next_run_dir(&logs), logs.join("run-3"));
    }

    #[test]
    fn missing_logs_dir_starts_at_run_one() {
        let logs = temp_root("no-logs").join("logs");

        assert_eq!(next_run_dir(&logs), logs.join("run-1"));
    }

    #[test]
    fn result_comes_from_the_final_stream_event() {
        let stream = [
            r#"{"type":"system","subtype":"init"}"#,
            r#"{"type":"assistant","message":{}}"#,
            r#"{"type":"result","subtype":"success","total_cost_usd":0.42,"duration_ms":90000,"structured_output":{"status":"recheck","summary":"fixed","recheck":"inspect"}}"#,
        ]
        .join("\n");

        let finished = finished_stage(&stream).unwrap();

        assert_eq!(finished.result.status, Status::Recheck);
        assert_eq!(finished.result.recheck, Some(RecheckScope::Inspect));
        assert_eq!(finished.cost_usd, 0.42);
        assert_eq!(finished.duration_ms, 90000);
    }

    #[test]
    fn stream_without_structured_result_is_an_error() {
        let stream = r#"{"type":"result","subtype":"error_max_turns","result":"ran out of turns"}"#;

        let err = finished_stage(stream).unwrap_err();

        assert!(err.to_string().contains("ran out of turns"), "{err}");
    }

    #[test]
    fn summary_totals_cost_and_minutes() {
        let report = |label: &str, status, cost_usd, minutes: u64| StageReport {
            label: label.into(),
            status,
            cost_usd,
            duration_ms: minutes * 60_000,
            tokens: Tokens::default(),
        };
        let reports = [
            report("build-1", Done, 1.25, 3),
            report("qa-1", Done, 0.5, 1),
            report("resolve-1", Recheck, 0.25, 2),
        ];

        let text = summary(&reports);

        assert!(text.contains("build-1"), "{text}");
        assert!(text.contains("recheck"), "{text}");
        assert!(text.contains("$2.00"), "{text}");
        assert!(text.contains("6.0 min"), "{text}");
    }

    #[test]
    fn finished_stage_reads_token_usage() {
        let with_usage = r#"{"type":"result","structured_output":{"status":"done","summary":"ok"},"usage":{"input_tokens":12,"cache_read_input_tokens":3400,"cache_creation_input_tokens":560,"output_tokens":78}}"#;
        let without_usage =
            r#"{"type":"result","structured_output":{"status":"done","summary":"ok"}}"#;

        let tokens = finished_stage(with_usage).unwrap().tokens;
        let missing = finished_stage(without_usage).unwrap().tokens;

        assert_eq!(
            tokens,
            Tokens {
                input: 12,
                cache_read: 3400,
                cache_write: 560,
                output: 78,
            }
        );
        assert_eq!(missing, Tokens::default());
    }

    #[test]
    fn summary_shows_tokens_per_stage() {
        let report = |label: &str, input, cache_read, cache_write, output| StageReport {
            label: label.into(),
            status: Done,
            cost_usd: 1.0,
            duration_ms: 60_000,
            tokens: Tokens {
                input,
                cache_read,
                cache_write,
                output,
            },
        };
        let reports = [
            report("build-1", 1_200, 340_000, 25_000, 8_000),
            report("qa-1", 800, 160_000, 15_000, 4_000),
        ];

        let text = summary(&reports);

        let lines: Vec<&str> = text.lines().collect();
        let build = lines.iter().find(|l| l.starts_with("build-1")).unwrap();
        let total = lines.iter().find(|l| l.starts_with("total")).unwrap();
        for value in ["1.2k", "340.0k", "25.0k", "8.0k"] {
            assert!(build.contains(value), "{value} missing from: {build}");
        }
        for value in ["2.0k", "500.0k", "40.0k", "12.0k"] {
            assert!(total.contains(value), "{value} missing from: {total}");
        }
        assert!(text.contains("cache read"), "{text}");
    }

    #[test]
    fn result_parses_from_structured_output() {
        let result: StageResult =
            serde_json::from_str(r#"{"status":"blocked","summary":"needs owner"}"#).unwrap();

        assert_eq!(result.status, Status::Blocked);
        assert_eq!(result.pr_url, None);
    }

    // qa: rounds across resumes, stage args per stage, tokens.

    #[test]
    fn a_recheck_within_one_run_advances_the_rounds_file() {
        let rounds = fresh_rounds();
        let mut runner = Scripted::new(&[Done, Done, Done, Recheck, Done, Done, Done]);

        ship(&mut runner, Stage::Build, &rounds).unwrap();

        assert_eq!(rounds.spent().unwrap(), 2);
        assert_eq!(runner.ran.last(), Some(&(Stage::Resolve, 2)));
    }

    #[test]
    fn three_rechecks_in_one_run_end_at_the_limit_with_three_spent() {
        let rounds = fresh_rounds();
        let mut runner = Scripted::new(&[
            Done, Done, Done, Recheck, Done, Done, Recheck, Done, Done, Recheck,
        ]);

        let outcome = ship(&mut runner, Stage::Build, &rounds).unwrap();

        assert_eq!(outcome, Outcome::RecheckLimit);
        assert_eq!(rounds.spent().unwrap(), RECHECK_ROUNDS);
        assert_eq!(runner.ran.len(), 10, "{:?}", runner.ran);
    }

    #[test]
    fn a_run_that_hits_the_limit_is_refused_on_resume() {
        let rounds = fresh_rounds();
        let mut first = Scripted::new(&[
            Done, Done, Done, Recheck, Done, Done, Recheck, Done, Done, Recheck,
        ]);
        ship(&mut first, Stage::Build, &rounds).unwrap();
        let mut resumed = Scripted::new(&[Done, Done, Done]);

        let outcome = ship(&mut resumed, Stage::Qa, &rounds).unwrap();

        assert_eq!(outcome, Outcome::RoundsSpent);
        assert!(resumed.ran.is_empty(), "{:?}", resumed.ran);
        assert_eq!(rounds.spent().unwrap(), RECHECK_ROUNDS);
    }

    #[test]
    fn resuming_with_no_rounds_file_starts_at_round_one() {
        for from in [Stage::Qa, Stage::Inspect, Stage::Resolve] {
            let rounds = fresh_rounds();
            let mut runner = Scripted::new(&[Done, Done, Done]);

            ship(&mut runner, from, &rounds).unwrap();

            assert_eq!(runner.ran[0], (from, 1));
            assert_eq!(rounds.spent().unwrap(), 1);
        }
    }

    #[test]
    fn a_runner_error_leaves_the_round_uncounted() {
        let rounds = rounds_holding("error-uncounted", 1);
        let mut runner = Scripted::new(&[Done]);

        assert!(ship(&mut runner, Stage::Qa, &rounds).is_err());

        assert_eq!(runner.ran, [(Stage::Qa, 2), (Stage::Inspect, 2)]);
        assert_eq!(rounds.spent().unwrap(), 1);
    }

    #[test]
    fn a_blocked_stage_leaves_its_round_uncounted() {
        let rounds = fresh_rounds();
        let mut runner = Scripted::new(&[Done, Blocked]);

        ship(&mut runner, Stage::Build, &rounds).unwrap();

        assert_eq!(rounds.spent().unwrap(), 0);
    }

    #[test]
    fn a_resume_after_a_block_in_the_last_round_reruns_that_round() {
        let rounds = rounds_holding("last-round-rerun", RECHECK_ROUNDS - 1);
        let mut first = Scripted::new(&[Done, Done, Blocked]);
        ship(&mut first, Stage::Qa, &rounds).unwrap();
        let mut resumed = Scripted::new(&[Done]);

        let outcome = ship(&mut resumed, Stage::Resolve, &rounds).unwrap();

        assert!(matches!(outcome, Outcome::PrOpened { .. }), "{outcome:?}");
        assert_eq!(resumed.ran, [(Stage::Resolve, RECHECK_ROUNDS)]);
        assert_eq!(rounds.spent().unwrap(), RECHECK_ROUNDS);
    }

    #[test]
    fn a_resumed_last_resolve_that_asks_for_recheck_ends_at_the_limit() {
        let rounds = rounds_holding("last-resolve-recheck", RECHECK_ROUNDS);
        let mut runner = Scripted::new(&[Recheck]);

        let outcome = ship(&mut runner, Stage::Resolve, &rounds).unwrap();

        assert_eq!(outcome, Outcome::RecheckLimit);
        assert_eq!(runner.ran, [(Stage::Resolve, RECHECK_ROUNDS)]);
    }

    #[test]
    fn rounds_above_the_limit_are_refused() {
        let rounds = rounds_holding("above-limit", RECHECK_ROUNDS + 4);
        let mut runner = Scripted::new(&[Done]);

        let outcome = ship(&mut runner, Stage::Resolve, &rounds).unwrap();

        assert_eq!(outcome, Outcome::RoundsSpent);
        assert!(runner.ran.is_empty());
    }

    #[test]
    fn rounds_file_with_a_trailing_newline_reads() {
        let path = temp_root("newline").join("rounds");
        std::fs::write(&path, "2\n").unwrap();

        assert_eq!(Rounds::new(path).spent().unwrap(), 2);
    }

    #[test]
    fn a_junk_rounds_file_is_an_error_and_runs_nothing() {
        let path = temp_root("junk").join("rounds");
        std::fs::write(&path, "two").unwrap();
        let rounds = Rounds::new(path.clone());
        let mut runner = Scripted::new(&[Done, Done, Done]);

        let err = ship(&mut runner, Stage::Qa, &rounds).unwrap_err();

        assert!(runner.ran.is_empty());
        assert!(
            format!("{err:#}").contains(&path.display().to_string()),
            "{err:#}"
        );
    }

    #[test]
    fn starting_from_build_overwrites_a_junk_rounds_file() {
        let path = temp_root("junk-build").join("rounds");
        std::fs::write(&path, "garbage").unwrap();
        let rounds = Rounds::new(path);
        let mut runner = Scripted::new(&[Done, Done, Done, Done]);

        let outcome = ship(&mut runner, Stage::Build, &rounds).unwrap();

        assert!(matches!(outcome, Outcome::PrOpened { .. }));
        assert_eq!(rounds.spent().unwrap(), 1);
    }

    #[test]
    fn rounds_set_then_spent_round_trips() {
        let rounds = fresh_rounds();
        for n in [0, 1, RECHECK_ROUNDS, u32::MAX] {
            rounds.set(n).unwrap();
            assert_eq!(rounds.spent().unwrap(), n);
        }
    }

    #[test]
    fn resolve_blocked_in_the_last_round_can_be_resumed() {
        // Round 3's resolve fixed everything but another PR was open (one PR at
        // a time), so it pushed and reported blocked. Once that PR merges, the
        // owner resumes from resolve: no review is asked for, only the PR.
        let rounds = rounds_holding("last-round-blocked", RECHECK_ROUNDS);
        let mut runner = Scripted::new(&[Done]);

        let outcome = ship(&mut runner, Stage::Resolve, &rounds).unwrap();

        assert!(
            matches!(outcome, Outcome::PrOpened { .. }),
            "{outcome:?}, ran {:?}",
            runner.ran
        );
    }

    #[test]
    fn stage_args_key_overrides_by_each_stage_name() {
        for stage in Stage::ALL {
            let upper = stage.name().to_uppercase();
            let model_key = format!("SHIP_{upper}_MODEL");
            let effort_key = format!("SHIP_{upper}_EFFORT");
            let setting = |key: &str| {
                if key == model_key {
                    Some(format!("model-{}", stage.name()))
                } else if key == effort_key {
                    Some("low".to_string())
                } else {
                    None
                }
            };

            let args = stage_args(stage, setting);

            let value = |flag: &str| args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone());
            assert_eq!(
                value("--model"),
                Some(format!("model-{}", stage.name())),
                "{args:?}"
            );
            assert_eq!(value("--effort").as_deref(), Some("low"), "{args:?}");
        }
    }

    #[test]
    fn build_model_override_beats_its_sonnet_default() {
        let opus = |key: &str| (key == "SHIP_BUILD_MODEL").then(|| "opus".to_string());

        let args = stage_args(Stage::Build, opus);

        let value = |flag: &str| args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone());
        assert_eq!(value("--model").as_deref(), Some("opus"), "{args:?}");
        assert_eq!(
            stage_args(Stage::Build, |_| None)
                .windows(2)
                .find(|w| w[0] == "--model")
                .map(|w| w[1].clone())
                .as_deref(),
            Some(BUILD_MODEL)
        );
    }

    #[test]
    fn stage_args_treat_a_blank_override_as_unset() {
        let args = stage_args(Stage::Qa, |_| Some(" ".into()));

        let value = |flag: &str| args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone());
        assert_eq!(value("--model").as_deref(), Some(DEFAULT_MODEL), "{args:?}");
        assert_eq!(
            value("--effort").as_deref(),
            Some(DEFAULT_EFFORT),
            "{args:?}"
        );
    }

    #[test]
    fn stage_args_name_each_flag_once() {
        for stage in Stage::ALL {
            let args = stage_args(stage, |_| Some("x".into()));
            let flags: Vec<&String> = args.iter().filter(|a| a.starts_with("--")).collect();
            let mut unique = flags.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(flags.len(), unique.len(), "{args:?}");
        }
    }

    #[test]
    fn stage_args_end_the_variadic_mcp_config_with_a_flag() {
        // `--mcp-config` takes several values: what follows its JSON must be a
        // flag, or the next argument would be read as another config.
        let args = stage_args(Stage::Qa, |_| None);
        let at = args.iter().position(|a| a == "--mcp-config").unwrap();

        assert!(
            args.get(at + 2).is_some_and(|a| a.starts_with("--")),
            "{args:?}"
        );
        let config: serde_json::Value = serde_json::from_str(&args[at + 1]).unwrap();
        assert_eq!(config, serde_json::json!({"mcpServers": {}}));
    }

    #[test]
    fn finished_stage_takes_tokens_from_the_last_result_event() {
        let stream = [
            r#"{"type":"assistant","message":{"usage":{"input_tokens":999,"output_tokens":999}}}"#,
            r#"{"type":"result","structured_output":{"status":"done","summary":"ok"},"usage":{"input_tokens":5,"output_tokens":7}}"#,
        ]
        .join("\n");

        let tokens = finished_stage(&stream).unwrap().tokens;

        assert_eq!(
            tokens,
            Tokens {
                input: 5,
                cache_read: 0,
                cache_write: 0,
                output: 7,
            }
        );
    }

    #[test]
    fn summary_with_no_reports_has_a_zero_total() {
        let text = summary(&[]);

        let total = text.lines().find(|l| l.starts_with("total")).unwrap();
        assert!(total.contains("0.0k"), "{total}");
        assert_eq!(text.lines().count(), 2, "{text}");
    }

    #[test]
    fn summary_keeps_columns_aligned_with_millions_of_tokens() {
        let report = |label: &str, cache_read| StageReport {
            label: label.into(),
            status: Done,
            cost_usd: 12.5,
            duration_ms: 45 * 60_000,
            tokens: Tokens {
                input: 1_234,
                cache_read,
                cache_write: 250_000,
                output: 60_000,
            },
        };
        let reports = [report("build-1", 2_700_000), report("qa-1", 9_900_000)];

        let text = summary(&reports);

        let widths: Vec<usize> = text.lines().map(str::len).collect();
        assert!(widths.iter().all(|&w| w == widths[0]), "{text}");
        assert!(text.contains("12600.0k"), "{text}");
    }

    // qa round 2: counting once resolve returns.

    #[test]
    fn a_crash_in_resolve_reruns_the_same_round_on_resume() {
        let rounds = rounds_holding("crash-in-resolve", 1);
        let mut first = Scripted::new(&[Done, Done]);
        assert!(ship(&mut first, Stage::Qa, &rounds).is_err());
        let mut resumed = Scripted::new(&[Done]);

        let outcome = ship(&mut resumed, Stage::Resolve, &rounds).unwrap();

        assert!(matches!(outcome, Outcome::PrOpened { .. }), "{outcome:?}");
        assert_eq!(resumed.ran, [(Stage::Resolve, 2)]);
        assert_eq!(rounds.spent().unwrap(), 2);
    }

    #[test]
    fn a_crash_after_a_recheck_resumes_in_the_next_round() {
        let rounds = fresh_rounds();
        let mut first = Scripted::new(&[Done, Done, Done, Recheck]);
        assert!(ship(&mut first, Stage::Build, &rounds).is_err());
        assert_eq!(first.ran.last(), Some(&(Stage::Qa, 2)));
        assert_eq!(rounds.spent().unwrap(), 1);
        let mut resumed = Scripted::new(&[Done, Done, Done]);

        ship(&mut resumed, Stage::Qa, &rounds).unwrap();

        assert_eq!(resumed.ran[0], (Stage::Qa, 2));
        assert_eq!(rounds.spent().unwrap(), 2);
    }

    #[test]
    fn only_resolve_may_resume_with_the_rounds_spent() {
        for from in [Stage::Qa, Stage::Inspect] {
            let rounds = rounds_holding(&format!("spent-from-{}", from.name()), RECHECK_ROUNDS);
            let mut runner = Scripted::new(&[Done, Done, Done]);

            let outcome = ship(&mut runner, from, &rounds).unwrap();

            assert_eq!(outcome, Outcome::RoundsSpent, "from {}", from.name());
            assert!(runner.ran.is_empty(), "{:?}", runner.ran);
        }
    }

    #[test]
    fn rerunning_the_last_resolve_never_counts_a_fourth_round() {
        for status in [Done, Recheck, Blocked] {
            let rounds = rounds_holding(&format!("no-fourth-{status:?}"), RECHECK_ROUNDS);
            let mut runner = Scripted::new(&[status]);

            ship(&mut runner, Stage::Resolve, &rounds).unwrap();

            assert_eq!(runner.ran, [(Stage::Resolve, RECHECK_ROUNDS)]);
            assert_eq!(rounds.spent().unwrap(), RECHECK_ROUNDS, "{status:?}");
        }
    }

    #[test]
    fn a_blocked_last_resolve_can_be_resumed_again() {
        let rounds = rounds_holding("blocked-twice", RECHECK_ROUNDS);
        let mut first = Scripted::new(&[Blocked]);
        ship(&mut first, Stage::Resolve, &rounds).unwrap();
        let mut again = Scripted::new(&[Done]);

        let outcome = ship(&mut again, Stage::Resolve, &rounds).unwrap();

        assert!(matches!(outcome, Outcome::PrOpened { .. }), "{outcome:?}");
    }

    #[test]
    fn a_recheck_from_round_one_reaches_round_two_with_one_spent() {
        // The qa and inspect skills treat `.work/rounds` >= 1 as a recheck: the
        // first round must see 0, the second 1.
        let rounds = fresh_rounds();
        let seen = std::cell::RefCell::new(Vec::new());
        struct Peek<'a> {
            inner: Scripted,
            rounds: &'a Rounds,
            seen: &'a std::cell::RefCell<Vec<(Stage, u32, u32)>>,
        }
        impl StageRunner for Peek<'_> {
            fn run(&mut self, stage: Stage, round: u32) -> Result<StageResult> {
                self.seen
                    .borrow_mut()
                    .push((stage, round, self.rounds.spent()?));
                self.inner.run(stage, round)
            }
        }
        let mut runner = Peek {
            inner: Scripted::new(&[Done, Done, Done, Recheck, Done, Done, Done]),
            rounds: &rounds,
            seen: &seen,
        };

        ship(&mut runner, Stage::Build, &rounds).unwrap();

        let seen = seen.into_inner();
        assert!(
            seen.iter().all(|&(_, round, spent)| spent == round - 1),
            "{seen:?}"
        );
    }
}
