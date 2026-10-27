//! Answering a carried patch's asks from lines of text (D34): the loop `start`
//! and `resume` share.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use pb_core::{
    Action, Cleanup, Driver, PatchCommand, PatchStatus, Resolution, ReviewAnswer, ValidWorkflow,
    Via,
};
use pb_git::UnfinishedWork;
use pb_proto::{AnswerAction, LineAction, read_answer};

use crate::answer::Answers;
use crate::answer_command::{Answer, command, deletes};
use crate::carry::{AskView, Carried, CarriedPatch, World};
use crate::foreground::{ask_text, say};
use crate::log::PatchLog;
use crate::skills::skills_present;
use crate::stop::resume_text;
use crate::workflow_file::{load, warn};

/// Carries the patch, printing each ask it waits on and answering it with a
/// line from `answers`, until it closes or the answers end.
pub(crate) fn carry_answering(
    carried: &mut CarriedPatch,
    log: &mut PatchLog,
    world: &mut World<'_>,
    answers: &mut dyn Answers,
) -> anyhow::Result<()> {
    let patch = carried.patch()?;
    world.ending.carrying(patch);
    loop {
        let asks = match carried.carry(log, world)? {
            Carried::Waits(asks) => asks,
            Carried::Stopped => {
                world.ending.say_last(|| {
                    // Ctrl-C leaves the cursor after `^C`, as `stop` does with no step.
                    say("");
                    say(&resume_text(patch));
                });
                return Ok(());
            }
        };
        // A closed patch, or one whose phase finished, waits on nothing (D43).
        let Some(ask) = asks.into_iter().next() else {
            let line = if carried.state().status() == Some(PatchStatus::Finished) {
                format!("patch {patch} finished.")
            } else {
                format!("patch {patch} is closed.")
            };
            world.ending.say_last(|| say(&line));
            return Ok(());
        };
        say(&ask_text(&ask));
        if !answer(carried, log, world, answers, &ask)? {
            world.ending.say_last(|| {
                say(&format!(
                    "patch {patch} still needs you; its ask stays open."
                ))
            });
            return Ok(());
        }
    }
}

/// Reads lines from `answers` until one answers `ask`, saying why each
/// other line doesn't; false once the answers end.
fn answer(
    carried: &mut CarriedPatch,
    log: &mut PatchLog,
    world: &mut World<'_>,
    answers: &mut dyn Answers,
    ask: &AskView,
) -> anyhow::Result<bool> {
    let repo = carried.repo()?;
    let workdir = carried.workdir();
    while let Some(line) = answers
        .line()
        .context("couldn't read an answer from stdin")?
    {
        let cmd = match answer_command(world, ask, &line, &repo, workdir.as_deref()) {
            Ok(cmd) => cmd,
            Err(reason) => {
                say(&format!("not an answer: {reason}"));
                continue;
            }
        };
        match carried.decide(&cmd) {
            Ok(events) => {
                if deletes(&cmd) {
                    match confirmed(carried, world, answers)? {
                        Some(true) => {}
                        Some(false) => {
                            say("not deleted; the ask is still open");
                            continue;
                        }
                        None => return Ok(false),
                    }
                }
                if let PatchCommand::Answer {
                    action:
                        Some(Action::FollowUp {
                            driver: Driver::Workflow(workflow),
                        }),
                    ..
                } = &cmd
                {
                    warn(workflow);
                }
                carried.append(log, world, &events)?;
                return Ok(true);
            }
            Err(reason) => say(&format!("can't answer that: {reason}")),
        }
    }
    Ok(false)
}

/// Asks before a delete loses work: none to lose, or a `y`, is a yes. `None` once the
/// answers end, with nothing recorded. Not stored: the `y` only stands for the flag an RPC
/// client will pass (D47).
fn confirmed(
    carried: &CarriedPatch,
    world: &World<'_>,
    answers: &mut dyn Answers,
) -> anyhow::Result<Option<bool>> {
    let Some(work) = carried.unfinished_work(world)? else {
        return Ok(Some(true));
    };
    say(&format!("{}\ndelete anyway? [y/N]", unfinished_text(&work)));
    let line = answers
        .line()
        .context("couldn't read an answer from stdin")?;
    Ok(line.map(|line| matches!(line.trim().to_lowercase().as_str(), "y" | "yes")))
}

/// What a delete would lose, in one line: `2 uncommitted files (a, b), 1 commit no other
/// branch has (tip 1a2b3c4), locked: <reason>`.
fn unfinished_text(work: &UnfinishedWork) -> String {
    let mut parts = Vec::new();
    if !work.changed.is_empty() {
        let shown: Vec<String> = work
            .changed
            .iter()
            .take(5)
            .map(|path| path.display().to_string())
            .collect();
        let more = work.changed.len() - shown.len();
        let more = if more > 0 {
            format!(", and {more} more")
        } else {
            String::new()
        };
        parts.push(format!(
            "{} uncommitted {} ({}{more})",
            work.changed.len(),
            plural(work.changed.len(), "file"),
            shown.join(", ")
        ));
    }
    if work.commits > 0 {
        let tip = work
            .tip
            .as_ref()
            .map(|tip| {
                format!(
                    " (tip {})",
                    tip.as_str().chars().take(7).collect::<String>()
                )
            })
            .unwrap_or_default();
        parts.push(format!(
            "{} {} no other branch has{tip}",
            work.commits,
            plural(work.commits as usize, "commit")
        ));
    }
    if let Some(reason) = &work.locked {
        parts.push(format!("locked: {reason}"));
    }
    parts.join(", ")
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        noun.to_owned()
    } else {
        format!("{noun}s")
    }
}

/// The command a person's `line` makes of an answer to `ask`.
fn answer_command(
    world: &mut World<'_>,
    ask: &AskView,
    line: &str,
    repo: &Path,
    workdir: Option<&Path>,
) -> Result<PatchCommand, String> {
    let read = read_answer(ask.kind, line).map_err(|error| error.to_string())?;
    let action = match read.action {
        Some(LineAction::Action(action)) => Some(core_action(action)?),
        Some(LineAction::FollowUp { workflow }) => Some(Action::FollowUp {
            driver: Driver::Workflow(Box::new(follow_up_workflow(
                repo, workdir, world.home, &workflow,
            )?)),
        }),
        Some(_) => return Err("an action this daemon doesn't know".to_string()),
        None => None,
    };
    let review = read.review.map(core_review).transpose()?;
    Ok(command(
        world,
        Answer {
            ask: ask.ask,
            choice: None,
            text: read.text,
            action,
            review,
            via: Via::Cli,
        },
    ))
}

/// The core action of one the reader gave; a Follow up has its own path.
fn core_action(action: AnswerAction) -> Result<Action, String> {
    Ok(match action {
        AnswerAction::Continue => Action::Continue,
        AnswerAction::Rerun { from_start } => Action::Rerun { from_start },
        AnswerAction::GoToStep { step } => Action::GoToStep { step },
        AnswerAction::Close {
            resolution,
            cleanup,
        } => Action::Close {
            resolution: match resolution {
                pb_proto::Resolution::Done => Resolution::Done,
                pb_proto::Resolution::Dropped => Resolution::Dropped,
                _ => return Err("a resolution this daemon doesn't know".to_string()),
            },
            cleanup: match cleanup {
                pb_proto::Cleanup::Keep => Cleanup::Keep,
                pb_proto::Cleanup::Delete => Cleanup::Delete,
                _ => return Err("a cleanup this daemon doesn't know".to_string()),
            },
        },
        _ => return Err("an action this daemon doesn't know".to_string()),
    })
}

fn core_review(review: pb_proto::ReviewAnswer) -> Result<ReviewAnswer, String> {
    match review {
        pb_proto::ReviewAnswer::Approve => Ok(ReviewAnswer::Approve),
        pb_proto::ReviewAnswer::Changes { fresh } => Ok(ReviewAnswer::Changes { fresh }),
        _ => Err("a review answer this daemon doesn't know".to_string()),
    }
}

/// The workflow a Follow up names: a path when it has a `/` or ends in
/// `.toml`, else `<repo>/.patchbay/workflows/<name>.toml`. Checked as
/// `start` checks its own; its warnings wait until the answer is taken.
fn follow_up_workflow(
    repo: &Path,
    workdir: Option<&Path>,
    home: Option<&Path>,
    named: &str,
) -> Result<ValidWorkflow, String> {
    let path = if named.contains('/') || named.ends_with(".toml") {
        PathBuf::from(named)
    } else {
        let dir = repo.join(".patchbay").join("workflows");
        let path = dir.join(format!("{named}.toml"));
        if !path.is_file() {
            return Err(format!(
                "no workflow `{named}` in {}; it has: {}",
                dir.display(),
                workflow_names(&dir)
            ));
        }
        path
    };
    let workflow = load(&path).map_err(|error| error.to_string())?;
    skills_present(&workflow, workdir, repo, home).map_err(|error| error.to_string())?;
    Ok(workflow)
}

/// The workflows in `dir` by name, or `none`.
fn workflow_names(dir: &Path) -> String {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
                .filter_map(|path| Some(path.file_stem()?.to_string_lossy().into_owned()))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    if names.is_empty() {
        return "none".to_string();
    }
    names.join(", ")
}
