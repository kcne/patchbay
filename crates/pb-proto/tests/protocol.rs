//! The wire protocol: lines, methods, errors, versions and the schema.
#![allow(clippy::unwrap_used)] // helpers outside #[test] fns unwrap too

use std::collections::BTreeMap;

use pb_core::{
    AskId, AskKind, Autonomy, EdgeId, HarnessId, Outcome, PatchId, PatchStatus, StepId, StepKind,
    TerminalId,
};
use pb_proto::{
    AnswerAction, AskAnswer, AskList, AskView, Cleanup, EdgeView, Empty, ErrorData, ErrorResponse,
    Event, EventBody, Frame, FrameKind, GraphView, InitializeParams, InitializeResult, Line,
    Method, Notification, PROTOCOL_VERSION, PatchClose, PatchContinue, PatchDiff, PatchFollowUp,
    PatchInterrupt, PatchList, PatchStart, PatchStarted, PatchSummary, PatchView, ProtocolVersion,
    Request, RequestId, Resolution, Response, ReviewAnswer, RpcError, RunDoneSummary,
    RunHookParams, RunHookResult, RunState, RunView, StepView, Stuck, Subscribe, TakenEdge,
    TerminalClose, TerminalInput, TerminalKind, TerminalOpen, TerminalOpenedResult, TerminalResize,
    Topic, Unsubscribe, WorkflowEntry, WorkflowList, WorkflowSource, check_version, code,
    error_codes, from_line, protocol_schema, to_line,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

fn uuid(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn patch_id() -> PatchId {
    PatchId::from_uuid(uuid(1))
}

fn ask_id() -> AskId {
    AskId::from_uuid(uuid(2))
}

fn version(text: &str) -> ProtocolVersion {
    text.parse().unwrap()
}

fn step(id: &str) -> StepId {
    StepId::new(id).unwrap()
}

fn workflow() -> WorkflowSource {
    WorkflowSource {
        text: "[[step]]\nid = \"plan\"\n".into(),
        path: ".patchbay/workflows/feature.toml".into(),
    }
}

fn summary() -> PatchSummary {
    PatchSummary {
        id: patch_id(),
        name: "fix-login".into(),
        brief: "Fix the login redirect".into(),
        repo: "/Users/me/dev/app".into(),
        workdir: "/work/fix-login".into(),
        branch: "pb/fix-login".into(),
        title: Some("Fix the login".into()),
        step: Some(step("impl")),
        run_state: Some(RunState::Live),
        open_asks: 1,
        status: PatchStatus::NeedsYou,
        status_since: "2026-11-02T10:00:00Z".parse().unwrap(),
        stuck: Some(Stuck {
            error: "workdir: permission denied".into(),
        }),
        remote_url: Some("https://github.com/me/app.git".into()),
    }
}

fn view() -> PatchView {
    PatchView {
        summary: summary(),
        steps: vec![StepView {
            id: step("impl"),
            kind: StepKind::Agent,
            max_runs: 3,
            runs: vec![RunView {
                key: "p1/impl#1".parse().unwrap(),
                state: RunState::Done,
                outcome: Some(Outcome::Success),
                runs_used: 1,
                terminal: Some(TerminalId::from_uuid(uuid(4))),
                handoff: true,
                started: Some("2026-11-02T10:00:00Z".parse().unwrap()),
                ended: Some("2026-11-02T10:06:00Z".parse().unwrap()),
            }],
        }],
        edges_taken: vec![TakenEdge {
            id: EdgeId::new(0),
            from: step("impl"),
            to: step("ship"),
            label: Some("pass".into()),
        }],
        graph: Some(GraphView {
            edges: vec![EdgeView {
                id: EdgeId::new(0),
                from: step("impl"),
                to: step("ship"),
                on: Some(Outcome::Success),
                label: Some("pass".into()),
            }],
            layout: BTreeMap::from([(step("impl"), [0, 40])]),
        }),
        asks: vec![ask_view()],
        terminals: Vec::new(),
    }
}

fn ask_view() -> AskView {
    AskView {
        id: ask_id(),
        patch: patch_id(),
        kind: AskKind::Next,
        why: Some("failed(workdir)".into()),
        run: Some("p1/impl#1".parse().unwrap()),
        text: Some("What next?".into()),
        steps: vec![step("plan"), step("impl")],
        choices: vec!["retry".into(), "skip".into()],
        scope: None,
        revision: 0,
        opened: "2026-11-18T10:00:00Z".parse().unwrap(),
    }
}

fn answer(action: AnswerAction, confirm: bool) -> AskAnswer {
    AskAnswer {
        ask: ask_id(),
        choice: None,
        text: Some("done here".into()),
        action: Some(action),
        review: None,
        confirm,
    }
}

fn through_line(line: Line) -> Line {
    let text = to_line(&line).unwrap();
    from_line(&text).unwrap()
}

fn request(id: i64, method: Method) -> Request {
    Request {
        id: RequestId::Number(id),
        method,
    }
}

/// A method's result goes into a response line and comes back out equal.
fn result_round_trips<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: T) {
    let response = Response::new(RequestId::Number(1), &value).unwrap();

    let Line::Response(back) = through_line(Line::Response(response)) else {
        panic!("not a response");
    };

    assert_eq!(back.result_as::<T>().unwrap(), value);
}

#[test]
fn messages_round_trip_one_per_line() {
    let lines = vec![
        Line::Request(request(1, Method::PatchList)),
        Line::Response(Response::new(RequestId::Text("a".into()), &Empty {}).unwrap()),
        Line::Error(ErrorResponse {
            id: Some(RequestId::Number(2)),
            error: RpcError {
                code: code::ASK_CLOSED,
                message: "ask was answered\nalready".into(),
                data: Some(ErrorData::AskClosed { ask: ask_id() }),
            },
        }),
        Line::Notification(Notification::Event(Event {
            topic: Topic::Patches,
            body: EventBody::Patches(vec![summary()]),
        })),
    ];

    for line in lines {
        let text = to_line(&line).unwrap();

        assert!(!text.contains('\n'), "{text}");
        assert_eq!(from_line(&text).unwrap(), line);
    }
}

#[test]
fn initialize_rejects_another_major_version() {
    for client in ["0.1.0", "1.0.0"] {
        let error = check_version(&version(client)).unwrap_err();

        assert_eq!(error.code, code::VERSION_MISMATCH);
        assert_eq!(
            error.data,
            Some(ErrorData::VersionMismatch {
                daemon: PROTOCOL_VERSION,
                client: version(client),
            })
        );
    }
    assert_eq!(PROTOCOL_VERSION, version("0.14.0"));
    assert!(check_version(&version("0.14.7")).is_ok());
}

#[test]
fn a_daemon_serves_a_client_of_its_major_and_no_later_minor() {
    let serves = |daemon: &str, client: &str| version(daemon).serves(&version(client));

    assert!(serves("0.5.0", "0.5.0"));
    assert!(serves("0.5.0", "0.5.1"), "a patch behind");
    assert!(serves("1.3.0", "1.2.0"), "a later minor");
    assert!(!serves("0.4.0", "0.5.0"));
    assert!(!serves("1.2.0", "1.3.0"));
    assert!(!serves("1.0.0", "2.0.0"));
    assert!(!serves("2.0.0", "1.0.0"), "another major");
}

#[test]
fn every_method_round_trips() {
    let methods = vec![
        (
            "initialize",
            Method::Initialize(InitializeParams {
                client: "patchbay-cli".into(),
                protocol_version: PROTOCOL_VERSION,
                token: Some("t".into()),
            }),
        ),
        (
            "patch.start",
            Method::PatchStart(PatchStart {
                repo: "/Users/me/dev/app".into(),
                workflow: Some(workflow()),
                brief: "Fix it".into(),
                name: Some("fix-it".into()),
                branch: None,
                reuse_branch: false,
                autonomy: Some(Autonomy::Auto),
            }),
        ),
        ("patch.list", Method::PatchList),
        ("patch.get", Method::PatchGet { patch: patch_id() }),
        (
            "patch.handoff",
            Method::PatchHandoff {
                patch: patch_id(),
                run: "p1/work#1".parse().unwrap(),
            },
        ),
        (
            "patch.diff",
            Method::PatchDiff(PatchDiff::new(
                patch_id(),
                Some("p1/work#1".parse().unwrap()),
            )),
        ),
        (
            "patch.diff",
            Method::PatchDiff(PatchDiff::final_diff(patch_id())),
        ),
        (
            "workflow.list",
            Method::WorkflowList {
                repo: "/Users/me/dev/app".into(),
            },
        ),
        ("patch.pause", Method::PatchPause { patch: patch_id() }),
        (
            "patch.interrupt",
            Method::PatchInterrupt(PatchInterrupt::new(patch_id(), None)),
        ),
        (
            "patch.rename",
            Method::PatchRename(pb_proto::PatchRename {
                patch: patch_id(),
                title: "Fix the login".into(),
            }),
        ),
        ("patch.resume", Method::PatchResume { patch: patch_id() }),
        (
            "patch.close",
            Method::PatchClose(PatchClose {
                patch: patch_id(),
                resolution: Resolution::Dropped,
                cleanup: Cleanup::Delete,
                confirm: true,
            }),
        ),
        ("patch.reopen", Method::PatchReopen { patch: patch_id() }),
        ("patch.forget", Method::PatchForget { patch: patch_id() }),
        (
            "patch.continue",
            Method::PatchContinue(PatchContinue {
                patch: patch_id(),
                text: "And the docs".into(),
            }),
        ),
        (
            "patch.follow_up",
            Method::PatchFollowUp(PatchFollowUp {
                patch: patch_id(),
                workflow: Some(workflow()),
                text: "Ship it".into(),
            }),
        ),
        ("ask.list", Method::AskList),
        (
            "ask.answer",
            Method::AskAnswer(AskAnswer {
                ask: ask_id(),
                choice: Some("yes".into()),
                text: None,
                action: None,
                review: Some(ReviewAnswer::Changes { fresh: true }),
                confirm: false,
            }),
        ),
        (
            "subscribe",
            Method::Subscribe(Subscribe {
                topics: vec![
                    Topic::Patches,
                    Topic::Terminal(TerminalId::from_uuid(uuid(4))),
                ],
                since: Some(7),
            }),
        ),
        (
            "unsubscribe",
            Method::Unsubscribe(Unsubscribe {
                topics: vec![Topic::Terminal(TerminalId::from_uuid(uuid(4)))],
            }),
        ),
        (
            "terminal.input",
            Method::TerminalInput(TerminalInput::new(
                TerminalId::from_uuid(uuid(4)),
                "bHMNCg==",
            )),
        ),
        (
            "terminal.resize",
            Method::TerminalResize(TerminalResize::new(TerminalId::from_uuid(uuid(4)), 40, 120)),
        ),
        (
            "terminal.open",
            Method::TerminalOpen(TerminalOpen::new(patch_id(), TerminalKind::Shell)),
        ),
        (
            "terminal.close",
            Method::TerminalClose(TerminalClose::new(TerminalId::from_uuid(uuid(4)))),
        ),
        ("conductor.open", Method::ConductorOpen),
        ("conductor.close", Method::ConductorClose),
    ];

    for (name, method) in methods {
        let line = Line::Request(request(1, method));
        let text = to_line(&line).unwrap();

        assert!(text.contains(&format!("\"method\":\"{name}\"")), "{text}");
        assert_eq!(through_line(line.clone()), line);
    }

    result_round_trips(InitializeResult {
        daemon_version: "0.0.1".into(),
        protocol_version: PROTOCOL_VERSION,
    });
    result_round_trips(PatchStarted { patch: patch_id() });
    result_round_trips(PatchList {
        patches: vec![summary()],
    });
    result_round_trips(view());
    result_round_trips(summary());
    result_round_trips(AskList {
        asks: vec![ask_view()],
    });
    result_round_trips(TerminalOpenedResult {
        terminal: TerminalId::from_uuid(uuid(4)),
    });
    result_round_trips(Empty {});
}

#[test]
fn events_round_trip_for_every_body() {
    let frame = Frame {
        seq: 3,
        t: 1500,
        bytes_b64: "aGk=".into(),
        kind: None,
        live: false,
    };
    let done = Frame {
        seq: 4,
        t: 1600,
        bytes_b64: "ZG9uZQ==".into(),
        kind: Some(FrameKind::Done(RunDoneSummary {
            duration_ms: 372_000,
            cost_usd: Some(0.84),
            turns: Some(41),
            ..RunDoneSummary::default()
        })),
        live: false,
    };
    let events = vec![
        Event {
            topic: Topic::Asks,
            body: EventBody::Asks(Vec::new()),
        },
        Event {
            topic: Topic::Patch(patch_id()),
            body: EventBody::Patch(Box::new(view())),
        },
        Event {
            topic: Topic::Terminal(TerminalId::from_uuid(uuid(4))),
            body: EventBody::Terminal(frame),
        },
        Event {
            topic: Topic::Terminal(TerminalId::from_uuid(uuid(4))),
            body: EventBody::Terminal(done),
        },
    ];

    for event in events {
        let line = Line::Notification(Notification::Event(event));

        assert_eq!(through_line(line.clone()), line);
    }
}

#[test]
fn close_with_unfinished_work_round_trips_its_error() {
    let close = AnswerAction::Close {
        resolution: Resolution::Dropped,
        cleanup: Cleanup::Delete,
    };
    let refused = Line::Error(ErrorResponse {
        id: Some(RequestId::Number(5)),
        error: RpcError {
            code: code::UNFINISHED_WORK,
            message: "closing would lose work".into(),
            data: Some(ErrorData::UnfinishedWork {
                changed: vec!["src/lib.rs".into()],
                commits: 2,
                tip: Some("abc123".into()),
                locked: None,
            }),
        },
    });

    assert_eq!(code::UNFINISHED_WORK, -32002);
    assert_eq!(through_line(refused.clone()), refused);
    for confirm in [false, true] {
        let resend = Line::Request(request(
            6,
            Method::AskAnswer(answer(close.clone(), confirm)),
        ));
        assert_eq!(through_line(resend.clone()), resend);
    }
}

#[test]
fn compatible_within_zero_minor() {
    let cases = [
        ("0.1.0", "0.1.3", true),
        ("0.1.0", "0.2.0", false),
        ("1.2.0", "1.9.4", true),
        ("1.0.0", "2.0.0", false),
        ("0.1.0", "1.1.0", false),
    ];

    for (a, b, expected) in cases {
        assert_eq!(version(a).is_compatible(&version(b)), expected, "{a} {b}");
        assert_eq!(version(b).is_compatible(&version(a)), expected, "{b} {a}");
    }
}

#[test]
fn versions_parse_only_three_numbers() {
    for text in ["0.1", "1.2.3.4", "a.b.c", "", "-1.0.0"] {
        assert!(text.parse::<ProtocolVersion>().is_err(), "{text}");
    }
    assert_eq!(version("0.1.0").to_string(), "0.1.0");
}

#[test]
fn topics_parse_from_strings() {
    let patch = patch_id();
    let terminal = TerminalId::from_uuid(uuid(4));
    let cases = [
        ("patches".to_string(), Topic::Patches),
        ("asks".to_string(), Topic::Asks),
        (format!("patch:{patch}"), Topic::Patch(patch)),
        (format!("terminal:{terminal}"), Topic::Terminal(terminal)),
    ];

    for (text, topic) in cases {
        assert_eq!(text.parse::<Topic>().unwrap(), topic);
        assert_eq!(topic.to_string(), text);
    }
    assert!("patch:nope".parse::<Topic>().is_err());
    assert!("ask".parse::<Topic>().is_err());
}

#[test]
fn unknown_method_is_an_error() {
    let text = r#"{"jsonrpc":"2.0","id":1,"method":"patch.explode"}"#;

    let error = from_line(text).unwrap_err();

    assert_eq!(error.rpc_error().code, code::METHOD_NOT_FOUND);
}

#[test]
fn wrong_params_and_bad_json_have_their_standard_codes() {
    let params = r#"{"jsonrpc":"2.0","id":1,"method":"patch.get","params":{"patch":"nope"}}"#;
    let json = "{not json";
    let old = r#"{"jsonrpc":"1.0","id":1,"method":"patch.list"}"#;

    assert_eq!(
        from_line(params).unwrap_err().rpc_error().code,
        code::INVALID_PARAMS
    );
    assert_eq!(
        from_line(json).unwrap_err().rpc_error().code,
        code::PARSE_ERROR
    );
    assert_eq!(
        from_line(old).unwrap_err().rpc_error().code,
        code::INVALID_REQUEST
    );
}

#[test]
fn schema_snapshot() {
    insta::assert_json_snapshot!(protocol_schema());
}

#[test]
fn a_patch_start_without_name_or_autonomy_leaves_them_to_the_daemon() {
    let text = r#"{"jsonrpc":"2.0","id":1,"method":"patch.start","params":{"repo":"/Users/me/dev/app","workflow":{"text":"","path":"feature.toml"},"brief":"Fix it"}}"#;

    let Line::Request(request) = from_line(text).unwrap() else {
        panic!("not a request");
    };

    let Method::PatchStart(start) = request.method else {
        panic!("not patch.start");
    };
    assert_eq!(start.repo, "/Users/me/dev/app");
    assert_eq!(start.name, None);
    assert_eq!(start.autonomy, None);
}

#[test]
fn a_summary_that_is_not_stuck_and_an_ask_without_choices_omit_them() {
    let mut summary = summary();
    summary.stuck = None;
    let mut ask = ask_view();
    ask.choices = vec![];

    let summary_json = serde_json::to_value(&summary).unwrap();
    let ask_json = serde_json::to_value(&ask).unwrap();

    assert!(summary_json.get("stuck").is_none(), "{summary_json}");
    assert!(ask_json.get("choices").is_none(), "{ask_json}");
    assert_eq!(serde_json::from_value::<AskView>(ask_json).unwrap(), ask);
}

#[test]
fn a_method_without_params_takes_empty_or_null_params() {
    for params in [r#","params":{}"#, r#","params":null"#, ""] {
        for (name, method) in [
            ("patch.list", Method::PatchList),
            ("ask.list", Method::AskList),
        ] {
            let text = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{name}"{params}}}"#);

            let line = from_line(&text).unwrap();

            assert_eq!(
                line,
                Line::Request(Request {
                    id: RequestId::Number(1),
                    method: method.clone(),
                }),
                "{text}"
            );
        }
    }
}

#[test]
fn a_method_without_params_still_refuses_params_with_fields() {
    let text = r#"{"jsonrpc":"2.0","id":1,"method":"patch.list","params":{"all":true}}"#;

    assert_eq!(
        from_line(text).unwrap_err().rpc_error().code,
        code::INVALID_PARAMS
    );
}

#[test]
fn a_request_without_an_id_is_invalid_not_an_unknown_method() {
    let text = r#"{"jsonrpc":"2.0","method":"patch.list"}"#;

    let error = from_line(text).unwrap_err().rpc_error();

    assert_eq!(error.code, code::INVALID_REQUEST);
    assert!(error.message.contains("`id`"), "{}", error.message);
}

#[test]
fn an_asks_event_is_a_kind_and_a_list() {
    let event = Event {
        topic: Topic::Asks,
        body: EventBody::Asks(Vec::new()),
    };

    let json = serde_json::to_value(&event).unwrap();

    assert_eq!(
        json,
        serde_json::json!({"topic": "asks", "body": {"kind": "asks", "data": []}})
    );
}

#[test]
fn patch_close_confirm_defaults_to_false() {
    let text = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"patch.close","params":{{"patch":"{}","resolution":"done","cleanup":"keep"}}}}"#,
        patch_id()
    );

    let line = from_line(&text).unwrap();

    let Line::Request(request) = line else {
        panic!("expected a request, got {line:?}")
    };
    assert_eq!(
        request.method,
        Method::PatchClose(PatchClose {
            patch: patch_id(),
            resolution: Resolution::Done,
            cleanup: Cleanup::Keep,
            confirm: false,
        })
    );
}

#[test]
fn a_run_a_close_stopped_ends_closed_in_protocol_0_3_1() {
    let ended: pb_proto::RunEnded = serde_json::from_str("\"closed\"").unwrap();

    assert_eq!(serde_json::to_string(&ended).unwrap(), "\"closed\"");
    assert_eq!(PROTOCOL_VERSION.to_string(), "0.14.0");
}

#[test]
fn a_workflow_list_round_trips() {
    let source = WorkflowSource {
        text: "name = \"Ship\"\n".into(),
        path: "/Users/me/dev/app/.patchbay/workflows/ship.toml".into(),
    };
    let mut listed = WorkflowEntry::new("ship", source.clone());
    listed.name = Some("Ship".into());
    listed.warnings = vec!["warning Unreachable (a): no path".into()];
    let mut broken = WorkflowEntry::new("bad", source);
    broken.error = Some("bad.toml: expected `=`".into());
    let list = WorkflowList::new(vec![broken, listed]);

    let json = serde_json::to_value(&list).unwrap();
    let back: WorkflowList = serde_json::from_value(json.clone()).unwrap();

    assert_eq!(back, list);
    assert_eq!(json["workflows"][0].get("name"), None);
    assert_eq!(json["workflows"][1].get("error"), None);
}

#[test]
fn build_is_the_crate_version_and_the_commit_or_dev() {
    let commit = option_env!("PATCHBAY_BUILD").unwrap_or("dev");

    assert_eq!(
        pb_proto::build(),
        format!("{} ({commit})", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn a_patch_start_without_a_workflow_starts_a_session() {
    let text = r#"{"jsonrpc":"2.0","id":1,"method":"patch.start","params":{"repo":"/Users/me/dev/app","brief":"Fix it"}}"#;
    let Line::Request(parsed) = from_line(text).unwrap() else {
        panic!("not a request");
    };
    let Method::PatchStart(start) = parsed.method else {
        panic!("not patch.start");
    };

    assert_eq!(start.workflow, None);
    assert!(start.workflow.is_none());
    let text = to_line(&Line::Request(request(1, Method::PatchStart(start)))).unwrap();
    assert!(!text.contains("workflow"), "{text}");
}

#[test]
fn a_follow_up_without_a_workflow_omits_it() {
    let follow_up = PatchFollowUp {
        patch: patch_id(),
        workflow: None,
        text: "Next".into(),
    };

    let text = to_line(&Line::Request(request(
        1,
        Method::PatchFollowUp(follow_up.clone()),
    )))
    .unwrap();

    assert!(!text.contains("workflow"), "{text}");
    assert_eq!(
        through_line(Line::Request(request(
            1,
            Method::PatchFollowUp(follow_up.clone())
        ))),
        Line::Request(request(1, Method::PatchFollowUp(follow_up)))
    );
}

#[test]
fn patch_forget_is_a_method() {
    let text = r#"{"jsonrpc":"2.0","id":1,"method":"patch.forget","params":{"patch":"00000000-0000-0000-0000-000000000001"}}"#;

    let line = from_line(text);

    assert!(line.is_ok(), "{line:?}");
}

#[test]
fn a_graph_finds_its_edge_by_id() {
    let graph = view().graph.unwrap();

    assert_eq!(graph.edge(EdgeId::new(0)), Some(&graph.edges[0]));
    assert_eq!(graph.edge(EdgeId::new(9)), None);
}

#[test]
fn run_hook_round_trips() {
    let payload = serde_json::json!({"hook_event_name": "Stop", "stop_hook_active": false, "nested": [1, {"a": null}]});
    let params = RunHookParams::new(HarnessId::ClaudeCode, "stop", payload.clone());
    let line = Line::Request(request(1, Method::RunHook(params.clone())));

    let text = to_line(&line).unwrap();

    assert!(text.contains("\"method\":\"run.hook\""), "{text}");
    assert!(text.contains("\"harness\":\"claude-code\""), "{text}");
    assert_eq!(through_line(line.clone()), line);
    assert_eq!(params.payload, payload);

    let reply = serde_json::json!({"decision": "block", "reason": "no handoff"});
    result_round_trips(RunHookResult::new(Some(reply)));
    result_round_trips(RunHookResult::new(None));
    let silent = serde_json::to_value(RunHookResult::new(None)).unwrap();
    assert_eq!(silent, serde_json::json!({}));
}

#[test]
fn unknown_run_is_an_error_name_with_its_own_code() {
    let text = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32005,"message":"no such run","data":{"name":"unknown_run"}}}"#;

    let line = from_line(text).unwrap();

    let Line::Error(error) = line else {
        panic!("not an error: {line:?}");
    };
    assert!(error_codes().contains(&("unknown_run", -32005)));
    assert_eq!(format!("{:?}", error.error.data), "Some(UnknownRun)");
}

#[test]
fn a_run_carries_its_start_and_end_in_protocol_0_6_1() {
    let run: RunView = serde_json::from_value(serde_json::json!({
        "key": "p1/impl#1",
        "state": "done",
        "outcome": "success",
        "runs_used": 1,
        "terminal": null,
        "handoff": false,
        "started": "2026-11-02T10:00:00Z",
        "ended": "2026-11-02T10:06:00Z",
    }))
    .unwrap();

    let wire = serde_json::to_value(&run).unwrap();

    assert_eq!(wire["started"], "2026-11-02T10:00:00Z");
    assert_eq!(wire["ended"], "2026-11-02T10:06:00Z");
}

#[test]
fn a_run_without_times_leaves_them_off_the_wire() {
    let run: RunView = serde_json::from_value(serde_json::json!({
        "key": "p1/impl#1",
        "state": "pending",
        "outcome": null,
        "runs_used": 1,
        "terminal": null,
        "handoff": false,
    }))
    .unwrap();

    let wire = serde_json::to_value(&run).unwrap();

    assert!(wire.get("started").is_none() && wire.get("ended").is_none());
}

#[test]
fn a_frame_says_live_only_when_it_was_sent_live() {
    let live: Frame = serde_json::from_value(
        serde_json::json!({"seq": 1, "t": 0, "bytes_b64": "", "live": true}),
    )
    .unwrap();
    let replayed: Frame =
        serde_json::from_value(serde_json::json!({"seq": 1, "t": 0, "bytes_b64": ""})).unwrap();

    let live = serde_json::to_value(&live).unwrap();
    let replayed = serde_json::to_value(&replayed).unwrap();

    assert_eq!(live["live"], serde_json::json!(true));
    assert!(replayed.get("live").is_none(), "{replayed}");
}

#[test]
fn the_main_conductors_methods_are_read_off_the_wire() {
    for method in ["conductor.open", "conductor.close"] {
        let text = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}"}}"#);

        let line = pb_proto::from_line(&text).unwrap();

        assert!(to_line(&line).unwrap().contains(method));
    }
}
