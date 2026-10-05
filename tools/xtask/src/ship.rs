//! Runs the later `/ship` stages of a planned issue, each as a fresh agent, so
//! nothing reviews its own work. The sequencing is pure; spawning the agent sits
//! behind [`StageRunner`].

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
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

/// A stage agent's structured result.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StageResult {
    pub status: Status,
    pub summary: String,
    pub pr_url: Option<String>,
}

/// JSON Schema the stage agent's final answer must match.
pub const RESULT_SCHEMA: &str = r#"{"type":"object","required":["status","summary"],"properties":{"status":{"type":"string","enum":["done","recheck","blocked"]},"summary":{"type":"string","description":"What happened, in a few plain sentences"},"pr_url":{"type":"string"}}}"#;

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
}

/// Rounds of `qa` → `inspect` → `resolve` before giving up on rechecks.
pub const RECHECK_ROUNDS: u32 = 2;

/// Runs the stages from `from` to `resolve`; reruns `qa`, `inspect` and
/// `resolve` when `resolve` reports `recheck`, at most [`RECHECK_ROUNDS`] rounds.
pub fn ship(runner: &mut impl StageRunner, from: Stage) -> Result<Outcome> {
    let mut pending: Vec<Stage> = Stage::ALL
        .into_iter()
        .skip_while(|&stage| stage != from)
        .collect();
    for round in 1..=RECHECK_ROUNDS {
        for &stage in &pending {
            let result = runner.run(stage, round)?;
            match (stage, result.status) {
                (_, Status::Blocked) => {
                    return Ok(Outcome::Blocked {
                        stage,
                        summary: result.summary,
                    });
                }
                (Stage::Resolve, Status::Done) => {
                    return Ok(Outcome::PrOpened {
                        pr_url: result.pr_url,
                        summary: result.summary,
                    });
                }
                // Only resolve's recheck sends the run back; other stages carry on.
                _ => {}
            }
        }
        pending = vec![Stage::Qa, Stage::Inspect, Stage::Resolve];
    }
    Ok(Outcome::RecheckLimit)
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
                })
                .collect();
            Scripted {
                results,
                ran: vec![],
            }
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

        let outcome = ship(&mut runner, Stage::Build).unwrap();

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

        ship(&mut runner, Stage::Inspect).unwrap();

        assert_eq!(runner.ran(), ["inspect", "resolve"]);
    }

    #[test]
    fn blocked_stage_stops_the_run() {
        let mut runner = Scripted::new(&[Done, Blocked]);

        let outcome = ship(&mut runner, Stage::Build).unwrap();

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

        let outcome = ship(&mut runner, Stage::Build).unwrap();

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
    fn stops_after_two_recheck_rounds() {
        let mut runner = Scripted::new(&[Recheck, Done, Done, Recheck]);

        let outcome = ship(&mut runner, Stage::Resolve).unwrap();

        assert_eq!(runner.ran(), ["resolve", "qa", "inspect", "resolve"]);
        assert_eq!(outcome, Outcome::RecheckLimit);
    }

    #[test]
    fn runner_error_stops_the_run() {
        let mut runner = Scripted::new(&[Done]);

        assert!(ship(&mut runner, Stage::Build).is_err());
        assert_eq!(runner.ran(), ["build", "qa"]);
    }

    /// A fresh directory under the system temp dir, unique to this test.
    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xtask-ship-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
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
    fn result_parses_from_structured_output() {
        let result: StageResult =
            serde_json::from_str(r#"{"status":"blocked","summary":"needs owner"}"#).unwrap();

        assert_eq!(result.status, Status::Blocked);
        assert_eq!(result.pr_url, None);
    }
}
