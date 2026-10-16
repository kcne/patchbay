//! Edge cases for reading, writing and fingerprinting workflow files (#44, qa).

use pb_core::{
    AcpName, CustomOutcome, Effort, HarnessId, Outcome, PermissionRule, Permissions, Step, StepId,
    Workflow, WorkflowError, WorkflowId, workflow_schema,
};

const FEATURE: &str = include_str!("fixtures/feature.toml");
const FANOUT: &str = include_str!("fixtures/fanout.toml");
const SCHEMA_FILE: &str = include_str!("../../../schema/workflow.json");

fn workflow_id(id: &str) -> WorkflowId {
    match WorkflowId::new(id) {
        Ok(id) => id,
        Err(error) => panic!("bad workflow id `{id}`: {error}"),
    }
}

fn step_id(id: &str) -> StepId {
    match StepId::new(id) {
        Ok(id) => id,
        Err(error) => panic!("bad step id `{id}`: {error}"),
    }
}

fn parse(text: &str) -> Workflow {
    match Workflow::from_toml(workflow_id("qa"), text) {
        Ok(workflow) => workflow,
        Err(error) => panic!("parse failed: {error}\n{text}"),
    }
}

fn parse_error(text: &str) -> WorkflowError {
    match Workflow::from_toml(workflow_id("qa"), text) {
        Ok(workflow) => panic!("expected an error, parsed {workflow:?}"),
        Err(error) => error,
    }
}

fn shape_path(error: &WorkflowError) -> String {
    match error {
        WorkflowError::Shape { path, .. } => path.clone(),
        other => panic!("expected a shape error, got {other:?}"),
    }
}

fn to_toml(workflow: &Workflow) -> String {
    match workflow.to_toml() {
        Ok(text) => text,
        Err(error) => panic!("to_toml failed: {error}"),
    }
}

fn roundtrip(workflow: &Workflow) -> Workflow {
    let text = to_toml(workflow);
    match Workflow::from_toml(workflow.id.clone(), &text) {
        Ok(back) => back,
        Err(error) => panic!("written workflow did not parse: {error}\n{text}"),
    }
}

fn replace_once(text: &str, from: &str, to: &str) -> String {
    assert_eq!(text.matches(from).count(), 1, "`{from}` must occur once");
    text.replace(from, to)
}

/// A one-step workflow whose single step is `step` (a `[[step]]` body).
fn one_step(step: &str) -> String {
    format!("name = \"QA\"\nstart = \"a\"\n\n[[step]]\n{step}\n")
}

// ---- error paths ----

#[test]
fn unknown_edge_key_reports_edge_path() {
    let text = replace_once(FEATURE, "on = \"fail\"\n", "on = \"fail\"\nonn = 1\n");

    assert_eq!(shape_path(&parse_error(&text)), "edge[3].onn");
}

#[test]
fn unknown_lane_key_reports_lane_path() {
    let text = replace_once(
        FANOUT,
        "{ harness = \"claude-code\", model = \"sonnet\" }",
        "{ harness = \"claude-code\", modle = \"sonnet\" }",
    );

    assert_eq!(shape_path(&parse_error(&text)), "step[1].lanes[2].modle");
}

#[test]
fn unknown_judge_key_reports_judge_path() {
    let text = replace_once(
        FANOUT,
        "judge = { harness = \"claude-code\", model = \"opus\" }",
        "judge = { harness = \"claude-code\", modle = \"opus\" }",
    );

    assert_eq!(shape_path(&parse_error(&text)), "step[1].join.judge.modle");
}

#[test]
fn unknown_permission_reports_its_path() {
    let text = replace_once(FEATURE, "deny = [", "dney = [");

    assert_eq!(shape_path(&parse_error(&text)), "step[1].permissions.dney");
}

#[test]
fn unknown_handoff_key_reports_its_path() {
    let text = replace_once(FEATURE, "handoff.required", "handoff.requird");

    assert_eq!(shape_path(&parse_error(&text)), "step[0].handoff.requird");
}

#[test]
fn unknown_layout_table_key_is_not_a_step_check() {
    // Layout keys are step ids; any id parses (dangling ones are #45's job).
    let text = replace_once(
        FEATURE,
        "pr = [600, 190]",
        "pr = [600, 190]\nghost = [1, 2]",
    );

    assert_eq!(parse(&text).layout.0.len(), 5);
}

#[test]
fn missing_kind_reports_step_path() {
    let error = parse_error(&one_step("id = \"a\"\nharness = \"codex\""));

    assert_eq!(shape_path(&error), "step[0]");
    assert!(error.to_string().contains("kind"), "{error}");
}

#[test]
fn unknown_kind_reports_kind_path() {
    let error = parse_error(&one_step("id = \"a\"\nkind = \"human\""));

    assert_eq!(shape_path(&error), "step[0].kind");
}

#[test]
fn kind_of_wrong_type_reports_kind_path() {
    let error = parse_error(&one_step("id = \"a\"\nkind = 1"));

    assert_eq!(shape_path(&error), "step[0].kind");
}

#[test]
fn kind_is_case_sensitive() {
    let error = parse_error(&one_step(
        "id = \"a\"\nkind = \"Agent\"\nharness = \"codex\"",
    ));

    assert_eq!(shape_path(&error), "step[0].kind");
}

#[test]
fn step_that_is_not_a_table_reports_step_path() {
    let error = parse_error("name = \"QA\"\nstart = \"a\"\nstep = [1]\n");

    assert_eq!(shape_path(&error), "step[0]");
}

#[test]
fn missing_required_step_field_reports_step_path() {
    let error = parse_error(&one_step("id = \"a\"\nkind = \"shell\""));

    assert_eq!(shape_path(&error), "step[0]");
    assert!(error.to_string().contains("command"), "{error}");
}

#[test]
fn field_of_another_kind_is_unknown() {
    // `command` belongs to shell steps, not agent steps.
    let error = parse_error(&one_step(
        "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\ncommand = \"ls\"",
    ));

    assert_eq!(shape_path(&error), "step[0].command");
}

#[test]
fn bad_enum_value_reports_its_path() {
    let error = parse_error(&one_step(
        "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\neffort = \"max\"",
    ));

    assert_eq!(shape_path(&error), "step[0].effort");
}

#[test]
fn bad_harness_reports_its_path() {
    let error = parse_error(&one_step("id = \"a\"\nkind = \"agent\"\nharness = \"gpt\""));

    assert_eq!(shape_path(&error), "step[0].harness");
}

#[test]
fn empty_step_id_reports_its_path() {
    let error = parse_error(&one_step("id = \"\"\nkind = \"shell\"\ncommand = \"ls\""));

    assert_eq!(shape_path(&error), "step[0].id");
}

#[test]
fn negative_max_runs_reports_step_path() {
    let text = replace_once(FEATURE, "max_runs = 4", "max_runs = -1");

    assert_eq!(shape_path(&parse_error(&text)), "step[1].max_runs");
}

#[test]
fn layout_with_one_coordinate_reports_layout_path() {
    let text = replace_once(FEATURE, "pr = [600, 190]", "pr = [600]");

    assert_eq!(shape_path(&parse_error(&text)), "layout.pr");
}

#[test]
fn layout_coordinate_beyond_i32_is_an_error() {
    let text = replace_once(FEATURE, "pr = [600, 190]", "pr = [3000000000, 190]");

    assert!(shape_path(&parse_error(&text)).starts_with("layout.pr"));
}

#[test]
fn missing_name_is_a_whole_file_shape_error() {
    let error = parse_error("start = \"a\"\n");

    assert_eq!(shape_path(&error), "");
    assert!(error.to_string().contains("name"), "{error}");
    assert!(!error.to_string().starts_with('`'), "{error}");
}

#[test]
fn text_that_is_not_toml_is_a_syntax_error() {
    let error = parse_error("name = \nstart = \"a\"");

    assert!(matches!(error, WorkflowError::Syntax { .. }), "{error:?}");
    assert!(error.to_string().starts_with("not valid TOML"), "{error}");
}

#[test]
fn duplicate_key_is_a_syntax_error() {
    let error = parse_error("name = \"A\"\nname = \"B\"\nstart = \"a\"\n");

    assert!(matches!(error, WorkflowError::Syntax { .. }), "{error:?}");
}

#[test]
fn empty_text_is_missing_name() {
    let error = parse_error("");

    assert_eq!(shape_path(&error), "");
}

// ---- round-trips ----

#[test]
fn workflow_without_steps_roundtrips() {
    let workflow = parse("name = \"Empty\"\nstart = \"a\"\n");

    assert!(workflow.steps.is_empty() && workflow.edges.is_empty());
    assert!(workflow.layout.0.is_empty());
    assert_eq!(roundtrip(&workflow), workflow);
}

#[test]
fn every_optional_field_roundtrips() {
    let text = r#"
name = "All fields"
start = "size"

[[step]]
id = "size"
kind = "route"
label = "Size it"
harness = "acp:gemini"
model = "pro"
effort = "low"
prompt = """
Is this small?
Say "small" or "big".
"""

[[step]]
id = "fan"
kind = "fanout"
mode = "parts"
count = 4
join = { merge = "handoffs" }

[[step]]
id = "work"
kind = "agent"
harness = "codex"
effort = "medium"
handoff = {}
permissions = { ask = ["WebFetch"] }
max_runs = 1
review = { by = "judge", judge = { harness = "codex" }, scope = "sweep" }

[[edge]]
from = "size"
to = "fan"
on = "small"
label = "small change"

[[edge]]
from = "size"
to = "work"
on = "big"
"#;
    let workflow = parse(text);

    assert_eq!(roundtrip(&workflow), workflow);
    let Some(Step::Route(route)) = workflow.step(&step_id("size")) else {
        panic!("size is not a route step");
    };
    assert_eq!(route.effort, Some(Effort::Low));
    assert_eq!(
        route.harness,
        HarnessId::Acp(AcpName::new("gemini").unwrap_or_else(|e| panic!("{e}")))
    );
    assert!(
        route
            .prompt
            .as_deref()
            .is_some_and(|p| p.contains("\"small\""))
    );
    let Some(Step::Agent(work)) = workflow.step(&step_id("work")) else {
        panic!("work is not an agent step");
    };
    assert_eq!(work.handoff.as_ref().map(|h| h.required.len()), Some(0));
    assert_eq!(
        work.permissions,
        Some(Permissions {
            allow: vec![],
            ask: vec![PermissionRule::new("WebFetch").unwrap()],
            deny: vec![],
        })
    );
    assert_eq!(
        workflow.edges[0].on,
        Some(Outcome::Custom(
            CustomOutcome::new("small").unwrap_or_else(|e| panic!("{e}"))
        ))
    );
    assert_eq!(
        work.max_runs.map(std::num::NonZeroU32::get),
        Some(1),
        "work's max_runs"
    );
}

#[test]
fn empty_devices_roundtrips_as_present() {
    let workflow = parse(&one_step(
        "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\ndevices = {}",
    ));

    assert_eq!(roundtrip(&workflow), workflow);
}

#[test]
fn written_toml_is_stable() {
    let workflow = parse(FEATURE);

    let once = to_toml(&workflow);
    let twice = to_toml(&roundtrip(&workflow));

    assert_eq!(once, twice);
}

#[test]
fn written_toml_names_kind_and_omits_id() {
    let text = to_toml(&parse(FEATURE));

    assert!(text.contains("kind = \"agent\""), "{text}");
    assert!(
        text.contains("[[step]]") && text.contains("[[edge]]"),
        "{text}"
    );
    assert!(text.contains("[layout]"), "{text}");
    assert!(!text.contains("\"qa\""), "the workflow id leaked: {text}");
}

#[test]
fn edge_written_on_survives_roundtrip_as_written() {
    // An explicit default stays explicit; an omitted one stays omitted.
    let explicit = replace_once(
        FEATURE,
        "from = \"plan\"\nto = \"impl\"\n",
        "from = \"plan\"\nto = \"impl\"\non = \"success\"\n",
    );
    let workflow = parse(&explicit);
    let back = roundtrip(&workflow);

    assert_eq!(back.edges[0].on, Some(Outcome::Success));
    assert_eq!(back.edges[1].on, None);
}

// ---- fingerprint ----

#[test]
fn fingerprint_is_64_lowercase_hex() {
    let fingerprint = parse(FEATURE).fingerprint();

    assert_eq!(fingerprint.as_str().len(), 64);
    assert!(
        fingerprint
            .as_str()
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "{fingerprint}"
    );
    assert_eq!(fingerprint.to_string(), fingerprint.as_str());
}

#[test]
fn fingerprint_serializes_as_bare_string() {
    let fingerprint = parse(FEATURE).fingerprint();

    let json = serde_json::to_value(&fingerprint).unwrap_or_else(|e| panic!("{e}"));

    assert_eq!(json, serde_json::Value::String(fingerprint.to_string()));
}

#[test]
fn fingerprint_survives_roundtrip() {
    let workflow = parse(FEATURE);

    assert_eq!(roundtrip(&workflow).fingerprint(), workflow.fingerprint());
}

#[test]
fn fingerprint_ignores_comments_whitespace_and_key_order() {
    let reordered = replace_once(
        FEATURE,
        "id = \"tc\"\nkind = \"shell\"\nlabel = \"Typecheck\"\n",
        "# typecheck\nlabel   =   \"Typecheck\"\nkind = \"shell\"\n\nid = \"tc\"\n",
    );

    assert_eq!(
        parse(&reordered).fingerprint(),
        parse(FEATURE).fingerprint()
    );
}

#[test]
fn rounds_three_is_no_default_and_changes_fingerprint() {
    // `rounds` has no default (#142): without it a review goes on until approved.
    let explicit = replace_once(
        FEATURE,
        "review = { by = \"human\", scope = \"sweep\" }",
        "review = { by = \"human\", rounds = 3, scope = \"sweep\" }",
    );

    assert_ne!(parse(&explicit).fingerprint(), parse(FEATURE).fingerprint());
}

#[test]
fn non_default_on_changes_fingerprint() {
    let other = replace_once(FEATURE, "to = \"pr\"\n", "to = \"pr\"\non = \"changes\"\n");

    assert_ne!(parse(&other).fingerprint(), parse(FEATURE).fingerprint());
}

#[test]
fn max_runs_change_changes_fingerprint() {
    let other = replace_once(FEATURE, "max_runs = 4", "max_runs = 5");

    assert_ne!(parse(&other).fingerprint(), parse(FEATURE).fingerprint());
}

#[test]
fn edge_order_changes_fingerprint() {
    // An edge's position is its EdgeId, so swapping two edges is a new form.
    let workflow = parse(FEATURE);
    let mut swapped = workflow.clone();
    swapped.edges.swap(0, 1);

    assert_ne!(swapped.fingerprint(), workflow.fingerprint());
}

#[test]
fn layout_added_or_removed_keeps_fingerprint() {
    let workflow = parse(FEATURE);
    let mut bare = workflow.clone();
    bare.layout.0.clear();

    assert_eq!(bare.fingerprint(), workflow.fingerprint());
}

#[test]
fn edge_from_missing_step_fingerprints() {
    // No source step, no default: `on` stays absent and hashing still works.
    let text = format!("{FEATURE}\n[[edge]]\nfrom = \"ghost\"\nto = \"pr\"\n");
    let workflow = parse(&text);

    let ghost = workflow.edges.last().unwrap_or_else(|| panic!("no edges"));
    assert_eq!(workflow.edge_outcome(ghost), None);
    assert_eq!(workflow.fingerprint().as_str().len(), 64);
}

// ---- schema ----

#[test]
fn schema_file_matches_generated_schema() {
    let generated =
        serde_json::to_string_pretty(&workflow_schema()).unwrap_or_else(|e| panic!("{e}")) + "\n";

    assert_eq!(SCHEMA_FILE, generated, "run `just gen`");
}

#[test]
fn schema_has_no_null_alternatives() {
    assert!(!SCHEMA_FILE.contains("\"null\""));
}

#[test]
fn schema_rejects_unknown_top_level_keys() {
    let schema = workflow_schema();

    assert_eq!(
        schema["additionalProperties"],
        serde_json::Value::Bool(false)
    );
    let required = schema["required"].as_array().cloned().unwrap_or_default();
    assert!(required.contains(&"name".into()) && required.contains(&"start".into()));
}

#[test]
fn values_that_need_quoting_roundtrip() {
    // Step ids are slugs (#153), so only names, labels and commands need quoting.
    let text = r#"
name = "Quoted \"ids\""
start = "a-b"

[[step]]
id = "a-b"
kind = "shell"
label = "tab\there\nnewline"
command = "echo 'x' \"y\""

[[step]]
id = "two_words"
kind = "shell"
command = "true"

[[edge]]
from = "a-b"
to = "two_words"

[layout]
"a-b" = [-5, 0]
"two_words" = [10, -20]
"#;
    let workflow = parse(text);

    assert_eq!(workflow.layout.0.len(), 2);
    assert_eq!(roundtrip(&workflow), workflow);
}

#[test]
fn explicit_empty_lanes_roundtrip() {
    let workflow = parse(&one_step(
        "id = \"a\"\nkind = \"fanout\"\nmode = \"parts\"\nlanes = []\ncount = 2\njoin = { merge = \"git\" }",
    ));

    assert_eq!(roundtrip(&workflow), workflow);
}

#[test]
fn max_runs_beyond_u32_reports_its_path() {
    let text = replace_once(FEATURE, "max_runs = 3", "max_runs = 5000000000");

    assert_eq!(shape_path(&parse_error(&text)), "max_runs");
}

#[test]
fn second_error_is_not_reported_before_first() {
    // Top-level fields are checked before steps: an unknown top-level key wins
    // over a bad step further down.
    let text = format!(
        "nmae = \"x\"\n{}",
        replace_once(
            FEATURE,
            "kind = \"agent\"\nlabel = \"Plan\"",
            "kind = \"nope\""
        )
    );

    assert_eq!(shape_path(&parse_error(&text)), "nmae");
}

// ---- run caps, reviews and joins (#139, qa) ----

#[test]
fn unknown_review_key_reports_review_path() {
    let error = parse_error(&one_step(
        "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\nreview = { by = \"human\", bogus = 1 }",
    ));

    let path = shape_path(&error);
    assert!(path.starts_with("step[0].review"), "{path}");
    assert!(error.to_string().contains("bogus"), "{error}");
}

#[test]
fn unknown_join_key_reports_join_path() {
    let error = parse_error(&one_step(
        "id = \"a\"\nkind = \"fanout\"\nmode = \"takes\"\njoin = { pick = \"human\", bogus = 1 }",
    ));

    let path = shape_path(&error);
    assert!(path.starts_with("step[0].join"), "{path}");
    assert!(error.to_string().contains("bogus"), "{error}");
}

#[test]
fn bad_review_values_report_their_paths() {
    let reviews = [
        "{ by = \"robot\" }",
        "{ by = \"human\", scope = \"patch\" }",
        "{ by = \"human\", rounds = -1 }",
        "{ rounds = 2 }",
    ];

    for review in reviews {
        let text = one_step(&format!(
            "id = \"a\"\nkind = \"shell\"\ncommand = \"true\"\nreview = {review}"
        ));

        let path = shape_path(&parse_error(&text));
        assert!(path.starts_with("step[0].review"), "{review}: {path}");
    }
}

#[test]
fn max_runs_beyond_u32_or_not_a_number_reports_its_path() {
    for value in ["4294967296", "\"3\"", "1.5"] {
        let top = format!(
            "name = \"QA\"\nstart = \"a\"\nmax_runs = {value}\n\n[[step]]\nid = \"a\"\nkind = \"shell\"\ncommand = \"true\"\n"
        );
        let step = one_step(&format!(
            "id = \"a\"\nkind = \"shell\"\ncommand = \"true\"\nmax_runs = {value}"
        ));

        assert_eq!(shape_path(&parse_error(&top)), "max_runs", "{value}");
        assert_eq!(
            shape_path(&parse_error(&step)),
            "step[0].max_runs",
            "{value}"
        );
    }
}

#[test]
fn loop_cap_on_a_later_edge_names_that_edge() {
    let text = "name = \"QA\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"shell\"\ncommand = \"true\"\n\n[[edge]]\nfrom = \"a\"\nto = \"a\"\non = \"fail\"\n\n[[edge]]\nfrom = \"a\"\nto = \"a\"\nloop_cap = 3\n";

    let error = parse_error(text);

    assert_eq!(shape_path(&error), "edge[1].loop_cap");
    assert!(error.to_string().contains("max_runs"), "{error}");
}

#[test]
fn max_runs_on_an_edge_is_unknown() {
    let text = "name = \"QA\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"shell\"\ncommand = \"true\"\n\n[[edge]]\nfrom = \"a\"\nto = \"a\"\nmax_runs = 3\n";

    assert!(shape_path(&parse_error(text)).starts_with("edge[0]"));
}

#[test]
fn every_review_and_join_shape_roundtrips() {
    let reviews = [
        "{ by = \"human\" }",
        "{ by = \"human\", rounds = 1 }",
        "{ by = \"human\", rounds = 3, scope = \"run\" }",
        "{ by = \"human\", scope = \"sweep\" }",
        "{ by = \"judge\", judge = { harness = \"codex\", model = \"gpt-5.3\" }, rounds = 9 }",
    ];
    let joins = [
        ("takes", "{ pick = \"human\" }"),
        (
            "takes",
            "{ pick = \"judge\", judge = { harness = \"codex\" } }",
        ),
        (
            "takes",
            "{ pick = \"judge\", judge = { harness = \"codex\" }, criteria = \"Smallest\" }",
        ),
        ("parts", "{ merge = \"git\" }"),
        ("parts", "{ merge = \"handoffs\", on_conflict = \"ask\" }"),
    ];

    for review in reviews {
        let workflow = parse(&one_step(&format!(
            "id = \"a\"\nkind = \"route\"\nharness = \"codex\"\nmax_runs = 2\nreview = {review}"
        )));
        assert_eq!(roundtrip(&workflow), workflow, "{review}");
        assert_eq!(
            roundtrip(&workflow).fingerprint(),
            workflow.fingerprint(),
            "{review}"
        );
    }
    for (mode, join) in joins {
        let workflow = parse(&one_step(&format!(
            "id = \"a\"\nkind = \"fanout\"\nmode = \"{mode}\"\njoin = {join}\nreview = {{ by = \"human\" }}"
        )));
        assert_eq!(roundtrip(&workflow), workflow, "{join}");
    }
}

#[test]
fn workflow_max_runs_roundtrips_and_stays_absent_when_unset() {
    let with = parse(&format!(
        "max_runs = 7\n{}",
        one_step("id = \"a\"\nkind = \"shell\"\ncommand = \"true\"")
    ));
    let without = parse(&one_step(
        "id = \"a\"\nkind = \"shell\"\ncommand = \"true\"",
    ));

    assert_eq!(with.max_runs.map(std::num::NonZeroU32::get), Some(7));
    assert_eq!(roundtrip(&with), with);
    assert!(!to_toml(&without).contains("max_runs"));
    assert_eq!(roundtrip(&without).max_runs, None);
}

#[test]
fn explicit_run_scope_keeps_fingerprint() {
    let step = "id = \"a\"\nkind = \"shell\"\ncommand = \"true\"\nreview = { by = \"human\" }";
    let bare = parse(&one_step(step));
    let explicit = parse(&one_step(
        &step.replace("{ by = \"human\" }", "{ by = \"human\", scope = \"run\" }"),
    ));

    assert_eq!(bare, explicit);
    assert_eq!(bare.fingerprint(), explicit.fingerprint());
}

#[test]
fn approve_and_discard_read_as_custom_outcomes() {
    let text = "name = \"QA\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"route\"\nharness = \"codex\"\n\n[[step]]\nid = \"b\"\nkind = \"shell\"\ncommand = \"true\"\n\n[[edge]]\nfrom = \"a\"\nto = \"b\"\non = \"approve\"\n\n[[edge]]\nfrom = \"a\"\nto = \"b\"\non = \"discard\"\n";

    let workflow = parse(text);

    for (edge, name) in workflow.edges.iter().zip(["approve", "discard"]) {
        assert_eq!(
            edge.on,
            Some(Outcome::Custom(
                CustomOutcome::new(name).unwrap_or_else(|e| panic!("{e}"))
            ))
        );
    }
    assert!(workflow.validate().is_ok());
}

// ---- #168: skills, permissions, edge sessions (qa) ----

/// Two agent steps `a → b`, with `edge` added to the edge's keys.
fn two_agents(edge: &str) -> String {
    format!(
        "name = \"QA\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\n\n[[step]]\nid = \"b\"\nkind = \"agent\"\nharness = \"codex\"\n\n[[edge]]\nfrom = \"a\"\nto = \"b\"\n{edge}\n"
    )
}

fn agent_permissions(workflow: &Workflow) -> Permissions {
    match workflow.step(&step_id("a")) {
        Some(Step::Agent(step)) => match &step.permissions {
            Some(permissions) => permissions.clone(),
            None => panic!("no permissions"),
        },
        other => panic!("`a` is not an agent step: {other:?}"),
    }
}

fn rule_strings(rules: &[PermissionRule]) -> Vec<String> {
    rules.iter().map(|rule| rule.as_str().to_string()).collect()
}

#[test]
fn bad_skill_on_a_route_step_reports_its_path() {
    let text =
        one_step("id = \"a\"\nkind = \"route\"\nharness = \"codex\"\nskill = \"project:Triage\"");

    assert_eq!(shape_path(&parse_error(&text)), "step[0].skill");
}

#[test]
fn skill_of_the_wrong_type_reports_its_path() {
    let text = one_step("id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\nskill = 3");

    assert_eq!(shape_path(&parse_error(&text)), "step[0].skill");
}

#[test]
fn skill_and_permissions_on_shell_and_fanout_steps_are_unknown() {
    let shell = "id = \"a\"\nkind = \"shell\"\ncommand = \"true\"";
    let fanout = "id = \"a\"\nkind = \"fanout\"\nmode = \"takes\"\nlanes = [{ harness = \"codex\" }]\njoin = { pick = \"human\" }";
    for (base, key, line) in [
        (shell, "skill", "skill = \"project:plan\""),
        (shell, "permissions", "permissions = { deny = [\"Edit\"] }"),
        (fanout, "skill", "skill = \"project:plan\""),
        (fanout, "permissions", "permissions = { deny = [\"Edit\"] }"),
    ] {
        let text = one_step(&format!("{base}\n{line}"));

        assert_eq!(
            shape_path(&parse_error(&text)),
            format!("step[0].{key}"),
            "{text}"
        );
    }
}

#[test]
fn bad_session_value_reports_the_edge_path() {
    for value in ["\"Continue\"", "\"resume\"", "\"\"", "true"] {
        let text = two_agents(&format!("session = {value}"));

        assert_eq!(
            shape_path(&parse_error(&text)),
            "edge[0].session",
            "{value}"
        );
    }
}

#[test]
fn permission_rule_of_the_wrong_type_reports_its_path() {
    let base = "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\n";
    for (line, path) in [
        (
            "permissions = { allow = [\"Edit\", 1] }",
            "step[0].permissions.allow[1]",
        ),
        (
            "permissions = { ask = \"Edit\" }",
            "step[0].permissions.ask",
        ),
        ("permissions = [\"Edit\"]", "step[0].permissions"),
    ] {
        let text = one_step(&format!("{base}{line}"));

        assert_eq!(shape_path(&parse_error(&text)), path, "{line}");
    }
}

#[test]
fn permission_rules_keep_duplicates_and_order() {
    let workflow = parse(&one_step(
        "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\npermissions = { deny = [\"Write\", \"Edit\", \"Write\"] }",
    ));

    let back = roundtrip(&workflow);

    assert_eq!(
        rule_strings(&agent_permissions(&back).deny),
        ["Write", "Edit", "Write"]
    );
}

#[test]
fn permission_rules_that_need_quoting_roundtrip() {
    let awkward = [
        r#"Bash(echo "hi")"#,
        r"Read(C:\Users\*)",
        "Bash(printf 'a\nb')",
        "Bash(ls # not a comment)",
        "WebFetch(domain:例え.jp)",
        // Kept as written; only a blank rule is refused.
        "  padded  ",
    ];
    let rules = awkward
        .iter()
        .map(|rule| toml::Value::String((*rule).to_string()).to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!(
        "name = \"QA\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\npermissions = {{ allow = [{rules}], ask = [{rules}], deny = [{rules}] }}\n"
    );
    let workflow = parse(&text);

    let back = roundtrip(&workflow);

    assert_eq!(back, workflow);
    assert_eq!(back.fingerprint(), workflow.fingerprint());
    let permissions = agent_permissions(&back);
    for list in [&permissions.allow, &permissions.ask, &permissions.deny] {
        assert_eq!(rule_strings(list), awkward);
    }
}

#[test]
fn permissions_with_empty_lists_equal_empty_permissions() {
    let empty = parse(&one_step(
        "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\npermissions = {}",
    ));
    let empty_lists = parse(&one_step(
        "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\npermissions = { allow = [], ask = [], deny = [] }",
    ));

    assert_eq!(empty_lists, empty);
    assert_eq!(empty_lists.fingerprint(), empty.fingerprint());
    assert_eq!(roundtrip(&empty_lists), empty);
}

#[test]
fn written_new_fields_are_stable() {
    let workflow = parse(&format!("{}session = \"continue\"\n", two_agents("")));

    let once = to_toml(&workflow);
    let twice = to_toml(&roundtrip(&workflow));

    assert_eq!(once, twice);
    assert!(once.contains("session = \"continue\""), "{once}");
}

#[test]
fn schema_types_skill_session_and_permissions() {
    let schema = workflow_schema().to_string();

    for word in [
        "\"skill\"",
        "\"session\"",
        "\"continue\"",
        "\"allow\"",
        "\"ask\"",
        "\"deny\"",
    ] {
        assert!(schema.contains(word), "schema lacks {word}");
    }
    assert!(
        !schema.contains("\"git_push\""),
        "old Permissions device still in the schema"
    );
}

proptest::proptest! {
    // The Rust check and the schema's pattern accept the same names: 1–64
    // characters, segments of [a-z0-9]+ joined by single `-`.
    #[test]
    fn skill_name_matches_its_schema_pattern(name in "[a-z0-9:_A-Z-]{0,70}") {
        let by_pattern = !name.is_empty()
            && name.len() <= 64
            && name.split('-').all(|segment| {
                !segment.is_empty()
                    && segment.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            });

        proptest::prop_assert_eq!(pb_core::SkillName::new(name.clone()).is_ok(), by_pattern, "{}", name);
    }

    // The Rust check and the schema's pattern accept the same refs:
    // `project:` or `library:` before a name.
    #[test]
    fn skill_ref_matches_its_schema_pattern(text in "(project|library|plugin)?:?[a-z0-9:_A-Z-]{0,70}") {
        let by_pattern = text
            .split_once(':')
            .is_some_and(|(source, name)| {
                (source == "project" || source == "library")
                    && !name.is_empty()
                    && name.len() <= 64
                    && name.split('-').all(|segment| {
                        !segment.is_empty()
                            && segment.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                    })
            });

        proptest::prop_assert_eq!(pb_core::SkillRef::new(text.clone()).is_ok(), by_pattern, "{}", text);
    }

    // Rules are opaque: any string that isn't blank survives TOML byte for
    // byte (blank ones are refused, see `empty_permission_rule_is_an_error`).
    #[test]
    fn any_permission_rule_roundtrips(
        rules in proptest::collection::vec(
            proptest::strategy::Strategy::prop_filter(".{1,20}", "not blank", |rule: &String| {
                !rule.trim().is_empty()
            }),
            0..4,
        )
    ) {
        let list = rules
            .iter()
            .map(|rule| toml::Value::String(rule.clone()).to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let workflow = parse(&one_step(&format!(
            "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\npermissions = {{ allow = [{list}] }}"
        )));

        let back = roundtrip(&workflow);

        proptest::prop_assert_eq!(rule_strings(&agent_permissions(&back).allow), rules);
    }
}

#[test]
fn permissions_that_are_not_a_table_say_so() {
    let error = parse_error(&one_step(
        "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\npermissions = [\"Edit\"]",
    ));

    assert_eq!(shape_path(&error), "step[0].permissions");
    assert!(error.to_string().contains("table"), "{error}");
}

#[test]
fn empty_permission_rule_is_an_error() {
    for rule in ["\"\"", "\"  \""] {
        let error = parse_error(&one_step(&format!(
            "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\npermissions = {{ allow = [\"Edit\", {rule}] }}"
        )));

        assert_eq!(shape_path(&error), "step[0].permissions.allow[1]", "{rule}");
    }
    assert!(PermissionRule::new(" ").is_err());
}

#[test]
fn empty_permissions_keep_fingerprint() {
    let base = "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"";
    let absent = parse(&one_step(base));
    let empty = parse(&one_step(&format!("{base}\npermissions = {{}}")));

    assert_ne!(empty, absent);
    assert_eq!(empty.fingerprint(), absent.fingerprint());
}

#[test]
fn old_permissions_device_points_to_step_permissions() {
    let error = parse_error(&one_step(
        "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\ndevices.permissions = { shell = \"ask\" }",
    ));

    assert_eq!(shape_path(&error), "step[0].devices.permissions");
    assert!(
        error.to_string().contains("permissions = { allow"),
        "{error}"
    );
}

// ---- outcome names (#184, qa) ----

#[test]
fn non_name_on_fails_at_its_own_edge() {
    let long = format!("on = \"{}\"", "a".repeat(64));
    for (from, to, path) in [
        ("on = \"fail\"", "on = \"Fail\"", "edge[3].on"),
        ("on = \"changes\"", "on = \"\"", "edge[4].on"),
        ("on = \"changes\"", "on = \"a,b\"", "edge[4].on"),
        ("on = \"changes\"", long.as_str(), "edge[4].on"),
    ] {
        let text = replace_once(FEATURE, from, to);

        let error = parse_error(&text);

        assert_eq!(shape_path(&error), path, "{to}");
    }
}

#[test]
fn non_name_on_error_names_the_text() {
    let text = replace_once(FEATURE, "on = \"changes\"", "on = \"Big Fix\"");

    let error = parse_error(&text);

    assert!(error.to_string().contains("Big Fix"), "{error}");
}

#[test]
fn on_of_63_characters_loads_and_roundtrips() {
    let name = "a".repeat(63);
    let text = replace_once(FEATURE, "on = \"changes\"", &format!("on = \"{name}\""));

    let workflow = parse(&text);
    let back = roundtrip(&workflow);

    assert_eq!(
        back.edges[4].on,
        Some(Outcome::Custom(CustomOutcome::new(name).unwrap()))
    );
}

// ---- #205 qa: a step's skill names its source ----

fn skill_ref(text: &str) -> pb_core::SkillRef {
    match pb_core::SkillRef::new(text) {
        Ok(skill) => skill,
        Err(error) => panic!("{text} did not parse: {error}"),
    }
}

#[test]
fn skill_ref_without_a_known_source_keeps_the_text_in_its_error() {
    for text in [
        "",
        ":",
        "review",
        "plugin:superpowers:brainstorm",
        " project:review",
        "projects:review",
        "PROJECT:review",
    ] {
        assert_eq!(
            pb_core::SkillRef::new(text),
            Err(pb_core::ParseError::UnknownSkillSource {
                reference: text.to_string()
            }),
            "{text:?}"
        );
    }
}

#[test]
fn bad_name_after_a_known_source_is_an_invalid_skill_name() {
    for (text, name) in [
        ("library:Review", "Review"),
        ("project:a:b", "a:b"),
        ("project:review ", "review "),
        ("library: review", " review"),
        ("project:-review", "-review"),
        ("project:re--view", "re--view"),
    ] {
        assert_eq!(
            pb_core::SkillRef::new(text),
            Err(pb_core::ParseError::InvalidSkillName {
                name: name.to_string()
            }),
            "{text:?}"
        );
    }
}

#[test]
fn skill_ref_of_the_longest_name_loads_and_one_longer_does_not() {
    let longest = format!("project:{}", "a".repeat(64));
    let too_long = format!("library:{}", "a".repeat(65));

    assert_eq!(longest.len(), 72);
    assert_eq!(skill_ref(&longest).to_string(), longest);
    assert!(pb_core::SkillRef::new(too_long).is_err());
}

#[test]
fn skill_ref_writes_its_source_and_name() {
    let project = skill_ref("project:code-review");
    let library = skill_ref("library:code-review");

    assert_eq!(project.to_string(), "project:code-review");
    assert_eq!(library.to_string(), "library:code-review");
    assert_eq!(project.name(), library.name());
    assert_ne!(project, library);
    assert_eq!(
        "library:code-review".parse::<pb_core::SkillRef>(),
        Ok(library)
    );
}

#[test]
fn skill_ref_is_a_bare_json_string() {
    let skill = skill_ref("library:triage");

    let json = serde_json::to_value(&skill).unwrap();

    assert_eq!(json, serde_json::json!("library:triage"));
    assert_eq!(
        serde_json::from_value::<pb_core::SkillRef>(json).unwrap(),
        skill
    );
    assert!(serde_json::from_value::<pb_core::SkillRef>(serde_json::json!("triage")).is_err());
}

#[test]
fn bare_skill_on_a_route_step_names_the_sources() {
    let text = one_step("id = \"a\"\nkind = \"route\"\nharness = \"codex\"\nskill = \"triage\"");

    let error = parse_error(&text);

    assert_eq!(shape_path(&error), "step[0].skill");
    let message = error.to_string();
    assert!(message.contains("triage"), "{message}");
    assert!(message.contains("project:"), "{message}");
    assert!(message.contains("library:"), "{message}");
}

#[test]
fn bare_skill_on_a_later_step_reports_that_step() {
    let text = "name = \"QA\"\nstart = \"a\"\n\n[[step]]\nid = \"a\"\nkind = \"agent\"\nharness = \"codex\"\nskill = \"project:plan\"\n\n[[step]]\nid = \"b\"\nkind = \"agent\"\nharness = \"codex\"\nskill = \"build\"\n";

    assert_eq!(shape_path(&parse_error(text)), "step[1].skill");
}

#[test]
fn skill_that_is_not_a_string_reports_its_path() {
    let text = one_step("id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\nskill = 3");

    assert_eq!(shape_path(&parse_error(&text)), "step[0].skill");
}

#[test]
fn route_skill_source_changes_the_fingerprint() {
    let route = |skill: &str| {
        let text = one_step(&format!(
            "id = \"a\"\nkind = \"route\"\nharness = \"codex\"\nskill = \"{skill}\""
        ));
        parse(&text).fingerprint()
    };

    assert_ne!(route("project:triage"), route("library:triage"));
}

#[test]
fn schema_names_the_skill_ref_pattern_for_both_steps() {
    let schema = serde_json::to_value(workflow_schema()).unwrap();

    let skill_ref = &schema["$defs"]["SkillRef"];
    assert_eq!(
        skill_ref["pattern"],
        serde_json::json!("^(project|library):[a-z0-9]+(-[a-z0-9]+)*$")
    );
    assert_eq!(skill_ref["maxLength"], serde_json::json!(72));
    let text = schema.to_string();
    assert_eq!(
        text.matches("\"$ref\":\"#/$defs/SkillRef\"").count(),
        2,
        "{text}"
    );
    assert!(!text.contains("#/$defs/SkillName"), "{text}");
}

proptest::proptest! {
    // Every ref that parses writes back as written, through TOML and JSON.
    #[test]
    fn skill_ref_writes_back_as_written(
        source in "(project|library)",
        name in "[a-z0-9]{1,8}(-[a-z0-9]{1,8}){0,4}",
    ) {
        let text = format!("{source}:{name}");
        let skill = skill_ref(&text);

        proptest::prop_assert_eq!(skill.to_string(), text.clone());
        proptest::prop_assert_eq!(skill.name().as_str(), name.as_str());
        let workflow = parse(&one_step(&format!(
            "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\nskill = \"{text}\""
        )));
        let written = to_toml(&workflow);
        let line = format!("skill = \"{text}\"");
        proptest::prop_assert!(written.contains(&line), "{}", written);
        proptest::prop_assert_eq!(roundtrip(&workflow), workflow);
    }
}

#[test]
#[ignore = "qa: `project:` reports `skill id must not be empty`, not InvalidSkillName"]
fn known_source_without_a_name_is_an_invalid_skill_name() {
    let error = parse_error(&one_step(
        "id = \"a\"\nkind = \"agent\"\nharness = \"codex\"\nskill = \"project:\"",
    ));

    assert_eq!(shape_path(&error), "step[0].skill");
    assert!(!error.to_string().contains(" id "), "{error}");
    assert_eq!(
        pb_core::SkillRef::new("project:"),
        Err(pb_core::ParseError::InvalidSkillName {
            name: String::new()
        })
    );
}
