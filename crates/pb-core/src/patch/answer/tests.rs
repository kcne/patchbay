//! Acceptance tests for the suggestion rule table and the options it picks
//! from (#141).

use jiff::Timestamp;
use proptest::prelude::*;

use super::*;
use crate::patch::{StopCause, WantKind};
use crate::{CustomOutcome, Outcome, RunNumber, StepId, SweepNumber};

fn key(id: &str, n: u32) -> RunKey {
    RunKey::graph(
        SweepNumber::FIRST,
        StepId::new(id).unwrap(),
        RunNumber::new(n).unwrap(),
    )
}

fn agent(resumable: bool) -> SuggestContext {
    SuggestContext {
        kind: StepKind::Agent,
        resumable,
        command: None,
        note_from: Some(key("impl", 2)),
    }
}

fn shell() -> SuggestContext {
    SuggestContext {
        kind: StepKind::Shell,
        resumable: false,
        command: Some("cargo test".to_string()),
        note_from: None,
    }
}

fn route() -> SuggestContext {
    SuggestContext {
        kind: StepKind::Route,
        resumable: false,
        command: None,
        note_from: Some(key("triage", 1)),
    }
}

fn limit() -> StopCause {
    StopCause::Limit {
        resets_at: Timestamp::from_second(1_800_003_600).unwrap(),
    }
}

/// The suggestion as one line: the option, then its prefill if any.
fn shown(suggestion: &Suggestion) -> String {
    let prefill = match &suggestion.prefill {
        None => String::new(),
        Some(Prefill::Prompt(prompt)) => format!(" with prompt {prompt:?}"),
        Some(Prefill::Note { from, key }) => format!(" with note from `{key}`'s {from:?}"),
        Some(Prefill::Instruct { input: None }) => " with instruct".to_string(),
        Some(Prefill::Instruct { input: Some(input) }) => {
            format!(" with instruct {input:?}")
        }
        Some(Prefill::Close {
            resolution,
            cleanup,
        }) => format!(" {resolution:?}, {cleanup:?}"),
    };
    format!("{:?}{prefill}", suggestion.option)
}

#[test]
fn rules_table_snapshot() {
    let custom = Outcome::Custom(CustomOutcome::new("small").unwrap());
    let rules = [
        (
            "stopped · limit, resumable",
            Why::Stopped(limit()),
            agent(true),
        ),
        (
            "stopped · person, resumable",
            Why::Stopped(StopCause::Person),
            agent(true),
        ),
        (
            "stopped · handoff invalid, resumable",
            Why::Stopped(StopCause::HandoffInvalid),
            agent(true),
        ),
        (
            "stopped · deadlock, resumable",
            Why::Stopped(StopCause::Deadlock),
            agent(true),
        ),
        ("changes", Why::Changes, agent(false)),
        (
            "stopped · stuck, resumable",
            Why::Stopped(StopCause::Stuck),
            agent(true),
        ),
        (
            "stopped · person, not resumable",
            Why::Stopped(StopCause::Person),
            agent(false),
        ),
        ("cap", Why::Cap, agent(false)),
        ("failed · run", Why::Failed(WantKind::Run), agent(false)),
        ("handed off", Why::HandedOff, agent(false)),
        (
            "ended · success",
            Why::Ended(Outcome::Success),
            agent(false),
        ),
        (
            "ended · fail, shell step",
            Why::Ended(Outcome::Fail),
            shell(),
        ),
        (
            "ended · fail, agent step",
            Why::Ended(Outcome::Fail),
            agent(false),
        ),
        ("ended · custom outcome", Why::Ended(custom), route()),
    ];

    let table: Vec<String> = rules
        .iter()
        .enumerate()
        .map(|(i, (when, why, context))| {
            format!("{:>2} | {when} → {}", i + 1, shown(&suggest(why, context)))
        })
        .collect();

    insta::assert_snapshot!(table.join("\n"));
}

#[test]
fn cap_without_a_run_to_note_suggests_plain_retry() {
    let suggestion = suggest(&Why::Cap, &shell());

    assert_eq!(suggestion, plain(AnswerOption::Retry));
}

/// A why and the context of a run that can carry it: an ended, capped,
/// changed or handed-off run is done, so it can't be resumed.
fn why_and_context() -> impl Strategy<Value = (Why, SuggestContext)> {
    let cause = prop_oneof![
        Just(StopCause::Person),
        Just(limit()),
        Just(StopCause::Lost),
        Just(StopCause::HandoffInvalid),
        Just(StopCause::Stuck),
        Just(StopCause::Refusal),
        Just(StopCause::Deadlock),
    ];
    let want = prop_oneof![
        Just(WantKind::Workdir),
        Just(WantKind::Run),
        Just(WantKind::Stop),
        Just(WantKind::Ask),
    ];
    let outcome = prop_oneof![
        Just(Outcome::Success),
        Just(Outcome::Fail),
        Just(Outcome::Changes),
        Just(Outcome::Custom(CustomOutcome::new("small").unwrap())),
    ];
    let why = prop_oneof![
        cause.prop_map(Why::Stopped),
        want.prop_map(Why::Failed),
        outcome.prop_map(Why::Ended),
        Just(Why::Cap),
        Just(Why::Changes),
        Just(Why::HandedOff),
    ];
    let kind = prop_oneof![
        Just(StepKind::Agent),
        Just(StepKind::Shell),
        Just(StepKind::Route),
    ];
    (why, kind, any::<bool>()).prop_map(|(why, kind, resumable)| {
        let done = matches!(
            why,
            Why::Ended(_) | Why::Cap | Why::Changes | Why::HandedOff
        );
        let context = SuggestContext {
            kind,
            resumable: resumable && !done,
            command: (kind == StepKind::Shell).then(|| "cargo test".to_string()),
            note_from: (kind != StepKind::Shell).then(|| key("impl", 1)),
        };
        (why, context)
    })
}

proptest! {
    #[test]
    fn every_suggestion_is_offered((why, context) in why_and_context()) {
        let suggestion = suggest(&why, &context);

        prop_assert!(
            options(context.resumable).contains(&suggestion.option),
            "{why:?} with {context:?} suggests {suggestion:?}"
        );
    }
}
