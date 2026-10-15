//! Acceptance tests for the domain types every other crate names (#43).

use std::fmt::Debug;
use std::str::FromStr;

use pb_core::{
    AcpName, AskId, AskKind, Autonomy, CustomOutcome, EdgeId, HarnessId, LaneId, Outcome, PatchId,
    PatchStatus, RepoId, RunNumber, StepId, StepKind, TerminalId, Workflow, WorkflowError,
    WorkflowId,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

const FIXED_UUID: &str = "67e55044-10b1-426f-9247-bb680e5fe0c8";

fn roundtrip<T>(value: &T) -> (Value, T)
where
    T: Serialize + DeserializeOwned,
{
    // Helpers are not `#[test]` fns, so clippy's test allowance for `unwrap` skips them.
    let json = match serde_json::to_value(value) {
        Ok(json) => json,
        Err(error) => panic!("serialize failed: {error}"),
    };
    match serde_json::from_value(json.clone()) {
        Ok(back) => (json, back),
        Err(error) => panic!("deserialize {json} failed: {error}"),
    }
}

fn assert_roundtrips_as<T>(value: T, expected: Value)
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    let (json, back) = roundtrip(&value);

    assert_eq!(json, expected);
    assert_eq!(back, value);
}

#[test]
fn ids_roundtrip_through_serde() {
    let uuid = Uuid::parse_str(FIXED_UUID).unwrap();

    assert_roundtrips_as(PatchId::from_uuid(uuid), json!(FIXED_UUID));
    assert_roundtrips_as(TerminalId::from_uuid(uuid), json!(FIXED_UUID));
    assert_roundtrips_as(AskId::from_uuid(uuid), json!(FIXED_UUID));
    assert_roundtrips_as(RepoId::from_uuid(uuid), json!(FIXED_UUID));
    assert_roundtrips_as(StepId::new("plan").unwrap(), json!("plan"));
    assert_roundtrips_as(WorkflowId::new("feature").unwrap(), json!("feature"));
    assert_roundtrips_as(RunNumber::new(3).unwrap(), json!(3));
    assert_roundtrips_as(EdgeId::new(0), json!(0));
    assert_roundtrips_as(LaneId::new(2), json!(2));

    assert!(serde_json::from_value::<RunNumber>(json!(0)).is_err());
    assert!(serde_json::from_value::<StepId>(json!("")).is_err());
    assert!(serde_json::from_value::<WorkflowId>(json!("")).is_err());
    assert!(StepId::new("").is_err());
    assert!(WorkflowId::new("").is_err());
}

#[test]
fn outcome_parses_from_edge_on_strings() {
    let cases = [
        ("success", Outcome::Success),
        ("fail", Outcome::Fail),
        ("changes", Outcome::Changes),
        (
            "approve",
            Outcome::Custom(CustomOutcome::new("approve").unwrap()),
        ),
        (
            "discard",
            Outcome::Custom(CustomOutcome::new("discard").unwrap()),
        ),
        (
            "small",
            Outcome::Custom(CustomOutcome::new("small").unwrap()),
        ),
    ];

    for (on, expected) in cases {
        let parsed = Outcome::from_str(on).unwrap();

        assert_eq!(parsed, expected);
        assert_eq!(parsed.to_string(), on);
        assert_roundtrips_as(parsed, json!(on));
    }
}

#[test]
fn default_outcome_per_step_kind() {
    let cases = [
        (StepKind::Agent, Some(Outcome::Success)),
        (StepKind::Shell, Some(Outcome::Success)),
        (StepKind::Fanout, Some(Outcome::Success)),
        (StepKind::Route, None),
    ];

    for (kind, expected) in cases {
        let outcome = kind.default_outcome();

        assert_eq!(outcome, expected, "{kind:?}");
    }
}

#[test]
fn harness_id_parses_and_displays() {
    let cases = [
        ("claude-code", HarnessId::ClaudeCode),
        ("codex", HarnessId::Codex),
        (
            "acp:gemini",
            HarnessId::Acp(AcpName::new("gemini").unwrap()),
        ),
    ];

    for (text, expected) in cases {
        let parsed = HarnessId::from_str(text).unwrap();

        assert_eq!(parsed, expected);
        assert_eq!(parsed.to_string(), text);
        assert_roundtrips_as(parsed, json!(text));
    }

    assert!(HarnessId::from_str("acp:").is_err());
    assert!(HarnessId::from_str("unknown").is_err());
    assert!(serde_json::from_value::<HarnessId>(json!("unknown")).is_err());
}

#[test]
fn enums_use_lowercase_wire_names() {
    assert_roundtrips_as(PatchStatus::NeedsYou, json!("needs-you"));
    assert_roundtrips_as(StepKind::Fanout, json!("fanout"));
    assert_roundtrips_as(AskKind::Next, json!("next"));
    assert_roundtrips_as(Autonomy::Bypass, json!("bypass"));

    assert_eq!(PatchStatus::NeedsYou.to_string(), "needs-you");
    assert_eq!(StepKind::Fanout.to_string(), "fanout");
    assert_eq!(AskKind::Next.to_string(), "next");
    assert_eq!(Autonomy::Bypass.to_string(), "bypass");
}

#[test]
fn run_number_starts_at_one() {
    let first = RunNumber::FIRST;

    assert_eq!(first.get(), 1);
    assert_eq!(first.next().get(), 2);
    assert!(RunNumber::new(0).is_err());
}

#[test]
fn step_id_must_be_a_slug() {
    let rejected = ["", "Plan", "a/b", "fix#2", "v1.2", "fix it"];
    let accepted = ["impl", "code-review", "step_2"];
    let file = "name = \"Bad\"\nstart = \"plan\"\n\n[[step]]\nid = \"Plan\"\nkind = \"shell\"\ncommand = \"true\"\n";

    let parsed = Workflow::from_toml(WorkflowId::new("bad").unwrap(), file);

    for id in rejected {
        assert!(StepId::new(id).is_err(), "`{id}` was accepted");
    }
    for id in accepted {
        assert!(StepId::new(id).is_ok(), "`{id}` was rejected");
    }
    match parsed {
        Err(WorkflowError::Shape { path, .. }) => assert_eq!(path, "step[0].id"),
        other => panic!("expected a shape error at `step[0].id`, got {other:?}"),
    }
}

#[test]
fn custom_outcome_must_be_a_slug() {
    for bad in ["Small", "needs work", "-x", "_x", "a,b", "", "naïve"] {
        assert!(CustomOutcome::new(bad).is_err(), "{bad:?}");
        assert!(bad.parse::<Outcome>().is_err(), "{bad:?}");
    }

    for good in ["small", "needs-work", "big_fix", "2x"] {
        assert!(CustomOutcome::new(good).is_ok(), "{good:?}");
        assert!(good.parse::<Outcome>().is_ok(), "{good:?}");
    }
}

#[test]
fn custom_outcome_longer_than_63_is_rejected() {
    assert!(CustomOutcome::new("a".repeat(63)).is_ok());
    assert!(CustomOutcome::new("a".repeat(64)).is_err());
}

#[test]
fn outcome_name_error_states_the_length_in_characters() {
    let message = Outcome::from_str("Big").unwrap_err().to_string();

    assert!(message.contains("at most 63 characters"), "{message}");
}
