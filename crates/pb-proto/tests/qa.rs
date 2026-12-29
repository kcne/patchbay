//! qa: edge cases of lines, topics, versions and run keys on the wire.
#![allow(clippy::unwrap_used)] // helpers outside #[test] fns unwrap too

use pb_core::{AskId, Autonomy, PatchId, RunKey, TerminalId};
use pb_proto::{
    AskAnswer, ErrorData, ErrorResponse, InitializeParams, Line, Method, PROTOCOL_VERSION,
    PatchList, PatchStart, ProtocolVersion, Request, RequestId, Response, RpcError, Subscribe,
    Topic, WorkflowSource, check_version, code, from_line, protocol_schema, to_line,
};
use proptest::prelude::*;
use uuid::Uuid;

const PATCH: &str = "00000000-0000-0000-0000-000000000001";

fn version(text: &str) -> ProtocolVersion {
    text.parse().unwrap()
}

fn through_line(line: Line) -> Line {
    let text = to_line(&line).unwrap();
    assert!(!text.contains('\n'), "more than one line: {text}");
    from_line(&text).unwrap()
}

#[test]
fn a_request_reads_with_its_trailing_newline() {
    let text = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"patch.list\"}\n";

    let line = from_line(text).unwrap();

    assert!(matches!(
        line,
        Line::Request(Request {
            method: Method::PatchList,
            ..
        })
    ));
}

#[test]
fn two_messages_on_one_line_are_a_parse_error() {
    let text = r#"{"jsonrpc":"2.0","id":1,"method":"patch.list"} {"jsonrpc":"2.0","id":2,"method":"ask.list"}"#;

    let error = from_line(text).unwrap_err();

    assert_eq!(error.rpc_error().code, code::PARSE_ERROR);
}

#[test]
fn an_empty_line_is_a_parse_error() {
    assert_eq!(
        from_line("").unwrap_err().rpc_error().code,
        code::PARSE_ERROR
    );
}

#[test]
fn a_string_id_round_trips() {
    let request = Request {
        id: RequestId::Text("app-7".into()),
        method: Method::AskList,
    };

    let back = through_line(Line::Request(request.clone()));

    assert_eq!(back, Line::Request(request));
}

#[test]
fn a_null_or_missing_method_type_is_invalid_not_a_panic() {
    for text in [
        r#"{"jsonrpc":"2.0","id":1,"method":5}"#,
        r#"{"jsonrpc":"2.0","id":{"a":1},"method":"patch.list"}"#,
        r#"{"jsonrpc":"2.0","id":1}"#,
        r#"{"jsonrpc":"2.0"}"#,
        r#"[1,2]"#,
        r#""text""#,
    ] {
        let error = from_line(text).unwrap_err();
        assert_eq!(error.rpc_error().code, code::INVALID_REQUEST, "{text}");
    }
}

#[test]
fn an_error_without_an_id_round_trips_as_null() {
    let error = ErrorResponse {
        id: None,
        error: RpcError {
            code: code::PARSE_ERROR,
            message: "not JSON".into(),
            data: None,
        },
    };

    let text = to_line(&Line::Error(error.clone())).unwrap();

    assert!(text.contains(r#""id":null"#), "{text}");
    assert_eq!(from_line(&text).unwrap(), Line::Error(error));
}

#[test]
fn an_error_with_unknown_data_still_reads_its_code() {
    // A 0.1.1 daemon may name an error a 0.1.0 client has never heard of;
    // the versions are compatible, so the client must still see the error.
    let text = r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32005,"message":"quota","data":{"name":"over_quota","left":0}}}"#;

    let line = from_line(text).unwrap();

    let Line::Error(error) = line else {
        panic!("not an error: {line:?}");
    };
    assert_eq!(error.id, Some(RequestId::Number(4)));
    assert_eq!(error.error.code, -32005);
}

#[test]
fn a_null_result_is_a_response() {
    let text = r#"{"jsonrpc":"2.0","id":1,"result":null}"#;

    let Line::Response(response) = from_line(text).unwrap() else {
        panic!("not a response");
    };

    assert!(response.result.is_null());
}

#[test]
fn a_result_of_the_wrong_type_is_an_error_not_a_panic() {
    let response = Response::new(RequestId::Number(1), &PROTOCOL_VERSION).unwrap();

    assert!(response.result_as::<PatchList>().is_err());
}

#[test]
fn an_answer_without_confirm_is_unconfirmed() {
    let text = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"ask.answer","params":{{"ask":"{PATCH}","choice":"yes"}}}}"#
    );

    let Line::Request(Request {
        method: Method::AskAnswer(answer),
        ..
    }) = from_line(&text).unwrap()
    else {
        panic!("not an answer");
    };

    assert_eq!(
        answer,
        AskAnswer {
            ask: AskId::from_uuid(Uuid::parse_str(PATCH).unwrap()),
            choice: Some("yes".into()),
            text: None,
            action: None,
            review: None,
            confirm: false,
        }
    );
}

#[test]
fn a_bad_topic_in_subscribe_is_invalid_params() {
    for topic in ["Asks", "patch:nope", "patch:", "Patches"] {
        let text = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"subscribe","params":{{"topics":["{topic}"]}}}}"#
        );

        let error = from_line(&text).unwrap_err();

        assert_eq!(error.rpc_error().code, code::INVALID_PARAMS, "{topic}");
    }
}

#[test]
fn a_subscribe_without_since_round_trips() {
    let request = Request {
        id: RequestId::Number(3),
        method: Method::Subscribe(Subscribe {
            topics: vec![
                Topic::Patches,
                Topic::Terminal(TerminalId::from_uuid(Uuid::from_u128(9))),
            ],
            since: None,
        }),
    };

    let text = to_line(&Line::Request(request.clone())).unwrap();

    assert!(!text.contains("since"), "{text}");
    assert_eq!(from_line(&text).unwrap(), Line::Request(request));
}

#[test]
fn topics_take_only_the_hyphenated_lowercase_id() {
    for text in [
        "patch:00000000-0000-0000-0000-00000000000A",
        "patch:{00000000-0000-0000-0000-000000000001}",
        "patch:00000000000000000000000000000001",
        "terminal:urn:uuid:00000000-0000-0000-0000-000000000001",
        "terminal:00000000-0000-0000-0000-000000000001x",
        "patches:",
        "patches:00000000-0000-0000-0000-000000000001",
        "run:00000000-0000-0000-0000-000000000001",
        "",
    ] {
        assert!(text.parse::<Topic>().is_err(), "{text} parsed");
    }
}

#[test]
fn version_mismatch_names_both_versions_on_the_wire() {
    let error = check_version(&version("1.0.0")).unwrap_err();

    let json = serde_json::to_value(&error).unwrap();

    assert_eq!(json["code"], code::VERSION_MISMATCH);
    assert_eq!(
        json["data"],
        serde_json::json!({"name": "version_mismatch", "daemon": "0.14.0", "client": "1.0.0"})
    );
}

#[test]
fn check_version_takes_any_patch_of_its_minor_only() {
    assert!(check_version(&version("0.14.0")).is_ok());
    assert!(check_version(&version("0.14.42")).is_ok());
    for client in [
        "0.0.1", "0.0.0", "0.1.0", "0.2.0", "0.3.0", "0.4.0", "0.5.0", "0.7.0", "0.8.0", "0.9.0",
        "0.10.0", "0.11.0", "0.12.0", "0.13.0", "1.1.0",
    ] {
        assert!(check_version(&version(client)).is_err(), "{client}");
    }
}

#[test]
fn below_zero_one_only_the_same_version_is_compatible() {
    assert!(version("0.0.3").is_compatible(&version("0.0.3")));
    assert!(!version("0.0.3").is_compatible(&version("0.0.4")));
}

#[test]
fn an_initialize_with_a_bad_version_is_invalid_params() {
    for bad in ["1", "0.1", "v0.1.0", "0.1.0-beta", "+1.0.0", "0.1.0.0", ""] {
        let text = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"client":"cli","protocol_version":"{bad}"}}}}"#
        );

        let error = from_line(&text).unwrap_err();

        assert_eq!(error.rpc_error().code, code::INVALID_PARAMS, "{bad}");
    }
}

#[test]
fn an_initialize_with_a_token_round_trips() {
    let request = Request {
        id: RequestId::Number(0),
        method: Method::Initialize(InitializeParams {
            client: "patchbay-cli".into(),
            protocol_version: PROTOCOL_VERSION,
            token: Some("s3cret".into()),
        }),
    };

    assert_eq!(
        through_line(Line::Request(request.clone())),
        Line::Request(request)
    );
}

#[test]
fn error_data_round_trips_for_every_name() {
    let datas = [
        ErrorData::AskClosed {
            ask: AskId::from_uuid(Uuid::from_u128(5)),
        },
        ErrorData::Resubscribe {
            topic: Topic::Patch(PatchId::from_uuid(Uuid::from_u128(1))),
        },
        ErrorData::UnfinishedWork {
            changed: vec![],
            commits: 0,
            tip: None,
            locked: None,
        },
        ErrorData::VersionMismatch {
            daemon: PROTOCOL_VERSION,
            client: version("2.0.0"),
        },
    ];
    for data in datas {
        let error = ErrorResponse {
            id: Some(RequestId::Number(1)),
            error: RpcError {
                code: code::INTERNAL_ERROR,
                message: "x".into(),
                data: Some(data),
            },
        };

        assert_eq!(through_line(Line::Error(error.clone())), Line::Error(error));
    }
}

#[test]
fn run_keys_cross_the_wire_as_their_text() {
    for text in ["p1/impl#1", "p12/research#3/reader.0#2", "p1/a_b-c.7#10"] {
        let key: RunKey = text.parse().unwrap();

        let json = serde_json::to_value(&key).unwrap();

        assert_eq!(json, serde_json::Value::from(text));
        assert_eq!(serde_json::from_value::<RunKey>(json).unwrap(), key);
    }
}

#[test]
fn run_keys_in_other_forms_are_rejected() {
    for text in [
        "s1",
        "p0/impl#1",
        "p01/impl#1",
        "p1/impl#0",
        "p1/Impl#1",
        "p1/impl",
        "1/impl#1",
        "",
    ] {
        assert!(
            serde_json::from_value::<RunKey>(serde_json::Value::from(text)).is_err(),
            "{text}"
        );
    }
}

#[test]
fn the_schema_defines_every_params_and_data_type() {
    let schema = protocol_schema();
    let defs = schema["$defs"].as_object().unwrap();

    for name in [
        "InitializeParams",
        "PatchStart",
        "AskAnswer",
        "AnswerAction",
        "ReviewAnswer",
        "Subscribe",
        "Topic",
        "Event",
        "EventBody",
        "Frame",
        "ErrorData",
        "RunKey",
        "ProtocolVersion",
    ] {
        assert!(defs.contains_key(name), "no {name} in the schema");
    }
}

fn start(brief: String, path: String) -> Line {
    Line::Request(Request {
        id: RequestId::Number(1),
        method: Method::PatchStart(PatchStart {
            repo: "/repo".into(),
            workflow: Some(WorkflowSource {
                text: "[[step]]\r\nid = \"a\"\u{2028}\n".into(),
                path,
            }),
            brief,
            name: None,
            branch: None,
            reuse_branch: false,
            autonomy: Some(Autonomy::Manual),
        }),
    })
}

proptest! {
    #[test]
    fn any_text_stays_on_one_line_and_round_trips(brief in any::<String>(), path in any::<String>()) {
        let line = start(brief, path);

        let text = to_line(&line).unwrap();

        prop_assert!(!text.contains('\n'));
        prop_assert_eq!(from_line(&text).unwrap(), line);
    }

    #[test]
    fn any_topic_reads_back_as_itself(n in any::<u128>(), terminal in any::<bool>()) {
        let id = Uuid::from_u128(n);
        let topic = if terminal {
            Topic::Terminal(TerminalId::from_uuid(id))
        } else {
            Topic::Patch(PatchId::from_uuid(id))
        };

        let text = topic.to_string();

        prop_assert_eq!(text.parse::<Topic>().unwrap(), topic.clone());
        let json = serde_json::to_string(&topic).unwrap();
        prop_assert_eq!(serde_json::from_str::<Topic>(&json).unwrap(), topic);
    }

    #[test]
    fn any_version_reads_back_as_itself(a in 0u64..1000, b in 0u64..1000, c in 0u64..1000) {
        let v = ProtocolVersion::new(a, b, c);

        prop_assert_eq!(v.to_string().parse::<ProtocolVersion>().unwrap(), v);
    }

    #[test]
    fn compatibility_is_symmetric_and_follows_cargo(
        a in 0u64..3, b in 0u64..3, c in 0u64..3,
        x in 0u64..3, y in 0u64..3, z in 0u64..3,
    ) {
        let left = ProtocolVersion::new(a, b, c);
        let right = ProtocolVersion::new(x, y, z);
        let cargo = if a > 0 { a == x } else if b > 0 { x == 0 && b == y } else { x == 0 && y == 0 && c == z };

        prop_assert_eq!(left.is_compatible(&right), right.is_compatible(&left));
        prop_assert_eq!(left.is_compatible(&right), cargo);
        prop_assert!(left.is_compatible(&left));
    }
}

// qa round 2

#[test]
fn every_request_method_without_an_id_is_invalid_request() {
    for method in [
        "initialize",
        "patch.start",
        "patch.list",
        "patch.get",
        "patch.pause",
        "patch.resume",
        "ask.list",
        "ask.answer",
        "subscribe",
    ] {
        let text = format!(r#"{{"jsonrpc":"2.0","method":"{method}","params":{{}}}}"#);

        let error = from_line(&text).unwrap_err();

        assert_eq!(
            error.rpc_error().code,
            code::INVALID_REQUEST,
            "{method}: {error}"
        );
        assert!(error.to_string().contains(method), "{method}: {error}");
    }
}

#[test]
fn an_event_notification_still_reads_after_the_request_check() {
    let text = r#"{"jsonrpc":"2.0","method":"event","params":{"topic":"patches","body":{"kind":"patches","data":[]}}}"#;

    let line = from_line(text).unwrap();

    assert!(matches!(line, Line::Notification(_)), "{line:?}");
}

#[test]
fn empty_params_on_a_method_that_takes_params_is_still_invalid_params() {
    for method in [
        "patch.get",
        "patch.start",
        "ask.answer",
        "subscribe",
        "initialize",
    ] {
        let text = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{{}}}}"#);

        let error = from_line(&text).unwrap_err();

        assert_eq!(
            error.rpc_error().code,
            code::INVALID_PARAMS,
            "{method}: {error}"
        );
    }
}

#[test]
fn empty_params_on_ask_list_reads_as_ask_list() {
    let text = r#"{"jsonrpc":"2.0","id":2,"method":"ask.list","params":{}}"#;

    let line = from_line(text).unwrap();

    assert!(matches!(
        line,
        Line::Request(Request {
            method: Method::AskList,
            ..
        })
    ));
}

#[test]
fn an_unknown_error_name_with_fields_keeps_id_code_and_message() {
    let text = r#"{"jsonrpc":"2.0","id":"a","error":{"code":-32099,"message":"later","data":{"name":"new_thing","list":[1,2],"nested":{"x":null}}}}"#;

    let Line::Error(ErrorResponse { id, error }) = from_line(text).unwrap() else {
        panic!("not an error line");
    };

    assert_eq!(id, Some(RequestId::Text("a".into())));
    assert_eq!(error.code, -32099);
    assert_eq!(error.message, "later");
    assert_eq!(error.data, Some(ErrorData::Unknown));
}

#[test]
fn a_known_error_name_with_a_new_field_still_reads() {
    let text = format!(
        r#"{{"jsonrpc":"2.0","id":1,"error":{{"code":{},"message":"closed","data":{{"name":"ask_closed","ask":"{PATCH}","by":"someone"}}}}}}"#,
        code::ASK_CLOSED
    );

    let Line::Error(ErrorResponse { error, .. }) = from_line(&text).unwrap() else {
        panic!("not an error line");
    };

    assert!(
        matches!(error.data, Some(ErrorData::AskClosed { .. })),
        "{error:?}"
    );
}

#[test]
fn an_unknown_error_data_round_trips_as_unknown() {
    let line = Line::Error(ErrorResponse {
        id: Some(RequestId::Number(9)),
        error: RpcError {
            code: -32099,
            message: "later".into(),
            data: Some(ErrorData::Unknown),
        },
    });

    assert_eq!(through_line(line.clone()), line);
}

#[test]
fn error_data_without_a_name_still_reads_its_code() {
    for data in [
        r#""text""#,
        "42",
        "[1,2]",
        "null",
        r#"{"detail":"no name"}"#,
        r#"{"name":7}"#,
    ] {
        let text = format!(
            r#"{{"jsonrpc":"2.0","id":3,"error":{{"code":-32000,"message":"foreign","data":{data}}}}}"#
        );

        let Line::Error(ErrorResponse { id, error }) = from_line(&text).unwrap() else {
            panic!("not an error line for data {data}");
        };

        assert_eq!(id, Some(RequestId::Number(3)), "data {data}");
        assert_eq!(error.code, -32000, "data {data}");
        assert_eq!(error.message, "foreign", "data {data}");
        assert!(
            matches!(error.data, None | Some(ErrorData::Unknown)),
            "data {data}: {:?}",
            error.data
        );
    }
}

// qa (#235): patch.close and patch.reopen params.

#[test]
fn qa_patch_close_without_its_resolution_or_cleanup_is_invalid_params() {
    for params in [
        format!(r#"{{"patch":"{PATCH}","cleanup":"keep"}}"#),
        format!(r#"{{"patch":"{PATCH}","resolution":"done"}}"#),
        format!(r#"{{"patch":"{PATCH}","resolution":"shipped","cleanup":"keep"}}"#),
        format!(r#"{{"patch":"{PATCH}","resolution":"done","cleanup":"keep","confirm":"yes"}}"#),
        r#"{"resolution":"done","cleanup":"keep"}"#.to_string(),
    ] {
        let text =
            format!(r#"{{"jsonrpc":"2.0","id":1,"method":"patch.close","params":{params}}}"#);
        let error = from_line(&text).unwrap_err().rpc_error();
        assert_eq!(error.code, code::INVALID_PARAMS, "{params}: {error:?}");
    }
}

#[test]
fn qa_patch_reopen_without_a_patch_is_invalid_params() {
    for params in ["{}", "null", r#"{"patch":"nope"}"#] {
        let text =
            format!(r#"{{"jsonrpc":"2.0","id":1,"method":"patch.reopen","params":{params}}}"#);
        let error = from_line(&text).unwrap_err().rpc_error();
        assert_eq!(error.code, code::INVALID_PARAMS, "{params}: {error:?}");
    }
}

#[test]
fn qa_patch_close_and_reopen_without_an_id_are_refused() {
    for (method, params) in [
        (
            "patch.close",
            format!(r#"{{"patch":"{PATCH}","resolution":"done","cleanup":"keep"}}"#),
        ),
        ("patch.reopen", format!(r#"{{"patch":"{PATCH}"}}"#)),
    ] {
        let text = format!(r#"{{"jsonrpc":"2.0","method":"{method}","params":{params}}}"#);
        assert!(from_line(&text).is_err(), "{method}");
    }
}

#[test]
fn qa_patch_reopen_writes_its_patch_and_reads_back() {
    let request = Line::Request(Request {
        id: RequestId::Number(7),
        method: Method::PatchReopen {
            patch: PatchId::from_uuid(Uuid::parse_str(PATCH).unwrap()),
        },
    });

    let text = to_line(&request).unwrap();

    assert!(text.contains(r#""method":"patch.reopen""#), "{text}");
    assert!(
        text.contains(&format!(r#""params":{{"patch":"{PATCH}"}}"#)),
        "{text}"
    );
    assert_eq!(from_line(&text).unwrap(), request);
}
