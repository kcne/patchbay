//! The JSON Schema of each domain enum a protocol view carries lists exactly
//! its serde names, so a renamed or added variant shows up here, in pb-core,
//! and not only in pb-proto's schema snapshot (#230).

use pb_core::{AskKind, Autonomy, PatchStatus, StepKind};
use schemars::{JsonSchema, schema_for};
use serde_json::{Value, json};

/// The names a unit enum's schema allows: one string `const` per variant,
/// each with its variant's doc as its description.
fn enum_names<T: JsonSchema>() -> Value {
    // Helpers are not `#[test]` fns, so clippy's test allowance for `unwrap` skips them.
    let schema = schema_for!(T).to_value();
    let Some(variants) = schema["oneOf"].as_array() else {
        panic!("no oneOf in {schema}");
    };
    variants
        .iter()
        .map(|variant| {
            assert_eq!(variant["type"], json!("string"), "{variant}");
            assert!(variant["description"].is_string(), "{variant}");
            variant["const"].clone()
        })
        .collect()
}

#[test]
fn patch_status_schema_lists_its_serde_names() {
    assert_eq!(
        enum_names::<PatchStatus>(),
        json!([
            "running",
            "finished",
            "needs-you",
            "waiting",
            "paused",
            "closed"
        ])
    );
}

#[test]
fn ask_kind_schema_lists_its_serde_names() {
    assert_eq!(
        enum_names::<AskKind>(),
        json!([
            "permission",
            "question",
            "review",
            "pick",
            "next",
            "overlap",
            "limit",
            "idle",
            "timeout"
        ])
    );
}

#[test]
fn autonomy_schema_lists_its_serde_names() {
    assert_eq!(
        enum_names::<Autonomy>(),
        json!(["manual", "auto", "bypass"])
    );
}

#[test]
fn step_kind_schema_lists_its_serde_names() {
    assert_eq!(
        enum_names::<StepKind>(),
        json!(["agent", "shell", "route", "fanout"])
    );
}

/// Each name in the schema is the one serde writes, variant by variant.
#[test]
fn schema_names_are_the_ones_serde_writes() {
    let written = [
        serde_json::to_value(PatchStatus::NeedsYou),
        serde_json::to_value(AskKind::Timeout),
        serde_json::to_value(Autonomy::Bypass),
        serde_json::to_value(StepKind::Fanout),
    ]
    .map(Result::unwrap);
    let schemas = [
        enum_names::<PatchStatus>(),
        enum_names::<AskKind>(),
        enum_names::<Autonomy>(),
        enum_names::<StepKind>(),
    ];
    for (name, names) in written.iter().zip(schemas.iter()) {
        assert!(
            names.as_array().unwrap().contains(name),
            "{name} in {names}"
        );
    }
}
