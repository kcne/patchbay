//! Edge cases for the domain types and newtype IDs (#43, qa).

use std::collections::BTreeSet;
use std::fmt::{Debug, Display};
use std::str::FromStr;

use pb_core::{
    AcpName, AskId, AskKind, Autonomy, CustomOutcome, EdgeId, HarnessId, LaneId, Outcome,
    ParseError, PatchId, PatchStatus, RepoId, RunNumber, StepId, StepKind, TerminalId, WorkflowId,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

const FIXED_UUID: &str = "67e55044-10b1-426f-9247-bb680e5fe0c8";

fn to_json<T: Serialize>(value: &T) -> Value {
    match serde_json::to_value(value) {
        Ok(json) => json,
        Err(error) => panic!("serialize failed: {error}"),
    }
}

fn from_json<T: DeserializeOwned>(json: Value) -> T {
    match serde_json::from_value(json.clone()) {
        Ok(value) => value,
        Err(error) => panic!("deserialize {json} failed: {error}"),
    }
}

/// Display and the serde wire name are the same string, and it parses back.
fn assert_display_is_wire_name<T>(value: T)
where
    T: Serialize + DeserializeOwned + Display + PartialEq + Debug,
{
    let json = to_json(&value);

    assert_eq!(json, json!(value.to_string()), "{value:?}");
    assert_eq!(from_json::<T>(json), value);
}

#[test]
fn every_step_kind_displays_its_wire_name() {
    let kinds = [
        (StepKind::Agent, "agent"),
        (StepKind::Shell, "shell"),
        (StepKind::Review, "review"),
        (StepKind::Route, "route"),
        (StepKind::Fanout, "fanout"),
        (StepKind::Pick, "pick"),
        (StepKind::Merge, "merge"),
    ];

    for (kind, name) in kinds {
        assert_eq!(kind.to_string(), name);
        assert_display_is_wire_name(kind);
    }
}

#[test]
fn every_patch_status_displays_its_wire_name() {
    let statuses = [
        (PatchStatus::Queued, "queued"),
        (PatchStatus::Running, "running"),
        (PatchStatus::NeedsYou, "needs-you"),
        (PatchStatus::Paused, "paused"),
        (PatchStatus::Failed, "failed"),
        (PatchStatus::Done, "done"),
    ];

    for (status, name) in statuses {
        assert_eq!(status.to_string(), name);
        assert_display_is_wire_name(status);
    }
}

#[test]
fn every_ask_kind_displays_its_wire_name() {
    let kinds = [
        (AskKind::Permission, "permission"),
        (AskKind::Question, "question"),
        (AskKind::Review, "review"),
        (AskKind::Pick, "pick"),
        (AskKind::Halted, "halted"),
        (AskKind::Overlap, "overlap"),
        (AskKind::Limit, "limit"),
        (AskKind::Idle, "idle"),
        (AskKind::Timeout, "timeout"),
    ];

    for (kind, name) in kinds {
        assert_eq!(kind.to_string(), name);
        assert_display_is_wire_name(kind);
    }
}

#[test]
fn every_autonomy_displays_its_wire_name() {
    let levels = [
        (Autonomy::Manual, "manual"),
        (Autonomy::Auto, "auto"),
        (Autonomy::Bypass, "bypass"),
    ];

    for (level, name) in levels {
        assert_eq!(level.to_string(), name);
        assert_display_is_wire_name(level);
    }
}

#[test]
fn enums_reject_other_spellings_of_their_wire_names() {
    assert!(serde_json::from_value::<PatchStatus>(json!("NeedsYou")).is_err());
    assert!(serde_json::from_value::<PatchStatus>(json!("needs_you")).is_err());
    assert!(serde_json::from_value::<PatchStatus>(json!("needsyou")).is_err());
    assert!(serde_json::from_value::<StepKind>(json!("Agent")).is_err());
    assert!(serde_json::from_value::<StepKind>(json!("fan-out")).is_err());
    assert!(serde_json::from_value::<AskKind>(json!("HALTED")).is_err());
    assert!(serde_json::from_value::<Autonomy>(json!("")).is_err());
}

#[test]
fn uuid_ids_display_as_hyphenated_uuid_and_reject_bad_text() {
    let uuid = Uuid::parse_str(FIXED_UUID).unwrap();
    let patch = PatchId::from_uuid(uuid);

    assert_eq!(patch.to_string(), FIXED_UUID);
    assert_eq!(patch.as_uuid(), uuid);
    assert_eq!(TerminalId::from_uuid(uuid).to_string(), FIXED_UUID);
    assert_eq!(AskId::from_uuid(uuid).as_uuid(), uuid);
    assert_eq!(RepoId::from_uuid(uuid).as_uuid(), uuid);

    assert!(serde_json::from_value::<PatchId>(json!("not-a-uuid")).is_err());
    assert!(serde_json::from_value::<PatchId>(json!("")).is_err());
    assert!(serde_json::from_value::<AskId>(json!(7)).is_err());
}

#[test]
fn text_ids_keep_their_text_and_reject_non_strings() {
    let step = StepId::new("plan").unwrap();

    assert_eq!(step.as_str(), "plan");
    assert_eq!(step.to_string(), "plan");
    assert_eq!(String::from(step), "plan");
    assert_eq!(StepId::try_from(String::new()), StepId::new(""));

    assert!(serde_json::from_value::<StepId>(json!(1)).is_err());
    assert!(serde_json::from_value::<WorkflowId>(json!(null)).is_err());
}

#[test]
fn empty_id_errors_name_which_id() {
    assert_eq!(StepId::new(""), Err(ParseError::EmptyId { kind: "step" }));
    assert_eq!(
        WorkflowId::new(""),
        Err(ParseError::EmptyId { kind: "workflow" })
    );
    assert_eq!(
        ParseError::EmptyId { kind: "step" }.to_string(),
        "step id must not be empty"
    );
}

#[test]
fn run_number_rejects_json_it_cannot_hold() {
    assert!(serde_json::from_value::<RunNumber>(json!(-1)).is_err());
    assert!(serde_json::from_value::<RunNumber>(json!(1.5)).is_err());
    assert!(serde_json::from_value::<RunNumber>(json!(u64::from(u32::MAX) + 1)).is_err());
    assert!(serde_json::from_value::<RunNumber>(json!("1")).is_err());
    assert_eq!(RunNumber::new(0), Err(ParseError::ZeroRunNumber));
    assert_eq!(RunNumber::try_from(0), Err(ParseError::ZeroRunNumber));

    assert_eq!(from_json::<RunNumber>(json!(u32::MAX)).get(), u32::MAX);
}

#[test]
fn run_number_next_saturates_at_the_top() {
    let last = RunNumber::new(u32::MAX).unwrap();

    assert_eq!(last.next(), last);
    assert_eq!(RunNumber::new(41).unwrap().next().get(), 42);
    assert_eq!(RunNumber::FIRST.to_string(), "1");
    assert_eq!(u32::from(RunNumber::FIRST), 1);
}

#[test]
fn numeric_ids_order_by_their_number() {
    let runs: BTreeSet<RunNumber> = [3, 1, 2].map(|n| RunNumber::new(n).unwrap()).into();
    let runs: Vec<u32> = runs.into_iter().map(RunNumber::get).collect();
    assert_eq!(runs, [1, 2, 3]);

    assert!(EdgeId::new(0) < EdgeId::new(1));
    assert!(LaneId::new(9) > LaneId::new(2));
    assert_eq!(EdgeId::new(7).get(), 7);
    assert_eq!(LaneId::new(7).to_string(), "7");
    assert!(serde_json::from_value::<EdgeId>(json!(-1)).is_err());
    assert!(serde_json::from_value::<LaneId>(json!("0")).is_err());
}

#[test]
fn outcome_is_case_sensitive_and_keeps_any_text() {
    assert_eq!(
        Outcome::from_str("Success").unwrap(),
        Outcome::Custom(CustomOutcome::new("Success").unwrap())
    );
    assert_eq!(
        Outcome::from_str("").unwrap(),
        Outcome::Custom(CustomOutcome::new("").unwrap())
    );
    assert_eq!(
        from_json::<Outcome>(json!("")),
        Outcome::Custom(CustomOutcome::new("").unwrap())
    );
    assert_eq!(
        from_json::<Outcome>(json!(" success")),
        Outcome::Custom(CustomOutcome::new(" success").unwrap())
    );
    assert!(serde_json::from_value::<Outcome>(json!(1)).is_err());
}

#[test]
fn custom_outcome_with_a_built_in_name_roundtrips() {
    for on in ["success", "fail", "approve", "changes", "discard"] {
        assert_eq!(
            CustomOutcome::new(on),
            Err(ParseError::BuiltInOutcome(on.to_string()))
        );
        assert!(serde_json::from_value::<CustomOutcome>(json!(on)).is_err());

        let outcome = Outcome::from_str(on).unwrap();
        let back: Outcome = from_json(to_json(&outcome));

        assert_eq!(back, outcome);
    }

    let outcome = Outcome::Custom(CustomOutcome::new("small").unwrap());
    let back: Outcome = from_json(to_json(&outcome));

    assert_eq!(back, outcome);
}

#[test]
fn harness_id_rejects_near_misses() {
    for text in [
        "acp",
        "ACP:gemini",
        " codex",
        "codex ",
        "Claude-Code",
        "claude_code",
        "",
    ] {
        assert_eq!(
            HarnessId::from_str(text),
            Err(ParseError::UnknownHarness(text.to_string())),
            "{text:?}"
        );
    }
}

#[test]
fn harness_id_keeps_colons_in_the_acp_name() {
    let harness = HarnessId::from_str("acp:a:b").unwrap();

    assert_eq!(harness, HarnessId::Acp(AcpName::new("a:b").unwrap()));
    assert_eq!(harness.to_string(), "acp:a:b");
    assert_eq!(from_json::<HarnessId>(to_json(&harness)), harness);
}

#[test]
fn every_harness_id_that_serializes_deserializes() {
    assert_eq!(AcpName::new(""), Err(ParseError::EmptyAcpName));
    assert!(serde_json::from_value::<AcpName>(json!("")).is_err());

    for harness in [
        HarnessId::ClaudeCode,
        HarnessId::Codex,
        HarnessId::Acp(AcpName::new("gemini").unwrap()),
    ] {
        let back = serde_json::from_value::<HarnessId>(to_json(&harness));

        assert_eq!(back.ok(), Some(harness));
    }
}

#[test]
fn unknown_harness_error_names_the_text() {
    let error = HarnessId::from_str("gemini").unwrap_err();

    assert_eq!(
        error.to_string(),
        "unknown harness `gemini`: expected `claude-code`, `codex` or `acp:<name>`"
    );
}

#[test]
fn every_custom_outcome_roundtrips_through_outcome() {
    for on in [
        "small",
        "",
        " ",
        "Success",
        "success ",
        "FAIL",
        "needs-you",
        "acp:gemini",
        "größer",
        "a\"b\\c",
    ] {
        let outcome = Outcome::Custom(CustomOutcome::new(on).unwrap());

        assert_eq!(to_json(&outcome), json!(on), "{on:?}");
        assert_eq!(from_json::<Outcome>(to_json(&outcome)), outcome, "{on:?}");
        assert_eq!(
            Outcome::from_str(&outcome.to_string()),
            Ok(outcome),
            "{on:?}"
        );
    }
}

#[test]
fn custom_outcome_constructors_agree() {
    for on in ["small", "", "Success", "success", "discard"] {
        let new = CustomOutcome::new(on);

        assert_eq!(CustomOutcome::from_str(on), new, "{on:?}");
        assert_eq!(CustomOutcome::try_from(on.to_string()), new, "{on:?}");
        assert_eq!(
            serde_json::from_value::<CustomOutcome>(json!(on)).ok(),
            new.clone().ok(),
            "{on:?}"
        );
    }

    let small = CustomOutcome::new("small").unwrap();

    assert_eq!(small.as_str(), "small");
    assert_eq!(small.to_string(), "small");
    assert_eq!(to_json(&small), json!("small"));
    assert_eq!(String::from(small), "small");
}

#[test]
fn custom_outcome_rejects_non_strings() {
    for json in [json!(1), json!(null), json!(true), json!(["small"])] {
        assert!(
            serde_json::from_value::<CustomOutcome>(json.clone()).is_err(),
            "{json}"
        );
    }
}

#[test]
fn built_in_outcome_error_names_the_text() {
    let error = CustomOutcome::new("approve").unwrap_err();

    assert_eq!(
        error.to_string(),
        "`approve` is a built-in outcome, not a custom one"
    );
}

#[test]
fn acp_name_keeps_any_non_empty_text() {
    for name in [
        "gemini",
        " ",
        "a:b",
        "claude-code",
        "codex",
        "acp:x",
        "größe",
    ] {
        let acp = AcpName::new(name).unwrap();

        assert_eq!(acp.as_str(), name);
        assert_eq!(acp.to_string(), name);
        assert_eq!(AcpName::try_from(name.to_string()), Ok(acp.clone()));
        assert_eq!(to_json(&acp), json!(name));
        assert_eq!(from_json::<AcpName>(json!(name)), acp);
        assert_eq!(String::from(acp), name);
    }
}

#[test]
fn every_acp_harness_id_roundtrips() {
    for name in [" ", "a:b", "claude-code", "codex", "acp:x", "größe", ":"] {
        let harness = HarnessId::Acp(AcpName::new(name).unwrap());

        assert_eq!(to_json(&harness), json!(format!("acp:{name}")), "{name:?}");
        assert_eq!(
            from_json::<HarnessId>(to_json(&harness)),
            harness,
            "{name:?}"
        );
        assert_eq!(
            HarnessId::from_str(&harness.to_string()),
            Ok(harness),
            "{name:?}"
        );
    }
}

#[test]
fn acp_name_rejects_non_strings_and_names_its_error() {
    for json in [json!(1), json!(null), json!(false)] {
        assert!(
            serde_json::from_value::<AcpName>(json.clone()).is_err(),
            "{json}"
        );
    }
    assert!(serde_json::from_value::<HarnessId>(json!("acp:")).is_err());
    assert_eq!(
        AcpName::new("").unwrap_err().to_string(),
        "acp name must not be empty"
    );
}
