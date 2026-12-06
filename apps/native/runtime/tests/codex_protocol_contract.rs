use matou_native_runtime::conversation::codex::protocol::*;
use serde_json::{Value, json};

fn fixture(key: &str) -> String {
    let frames: Value = serde_json::from_str(include_str!("fixtures/codex/protocol.json")).unwrap();
    frames[key].to_string()
}

#[test]
fn routes_response_notifications_and_reverse_requests() {
    assert_eq!(
        decode_inbound(&fixture("response")).unwrap(),
        CodexInbound::Response {
            id: RequestId::Number(1),
            result: Some(json!({"turnId":"turn-1"})),
            error: None,
        }
    );
    assert!(matches!(
        decode_inbound(&fixture("nullResult")).unwrap(),
        CodexInbound::Response { id: RequestId::Text(id), result: Some(Value::Null), .. } if id == "1"
    ));
    assert!(matches!(
        decode_inbound(&fixture("error")).unwrap(),
        CodexInbound::Response { result: None, error: Some(error), .. } if error["code"] == -32601
    ));
    assert_eq!(
        decode_inbound(&fixture("unknown")).unwrap(),
        CodexInbound::Notification {
            method: "future/event".into(),
            params: json!({"key":[1,2]}),
        }
    );
    assert!(matches!(
        decode_inbound(&fixture("initialized")).unwrap(),
        CodexInbound::Notification {
            params: Value::Null,
            ..
        }
    ));
    assert!(matches!(
        decode_inbound(&fixture("reverse")).unwrap(),
        CodexInbound::ServerRequest { id: RequestId::Number(-17), method, params }
        if method == "item/fileChange/requestApproval" && params["itemId"] == "patch-1"
    ));
}

#[test]
fn rejects_malformed_or_ambiguous_frames() {
    for frame in [
        "",
        " ",
        "not json",
        "[]",
        "{}",
        r#"{"jsonrpc":"1.0","method":"note"}"#,
        r#"{"method":0}"#,
        r#"{"id":null,"method":"note"}"#,
        r#"{"id":1.5,"result":{}}"#,
        r#"{"id":1,"method":"x","result":{}}"#,
        r#"{"id":1,"result":0,"error":{}}"#,
        r#"{"result":0}"#,
        r#"{"id":1}"#,
        r#"{"id":1,"error":{"code":"no"}}"#,
    ] {
        assert!(decode_inbound(frame).is_err(), "accepted {frame:?}");
    }
    assert!(decode_inbound(r#"{"jsonrpc":"2.0","method":"future/event"}"#).is_ok());
}

#[test]
fn encodes_one_line_and_preserves_wire_id_types() {
    for (frame, expected) in [
        (
            CodexOutbound::Request {
                id: RequestId::Text("001".into()),
                method: "turn/start".into(),
                params: json!({"input":"first\nsecond"}),
            },
            json!({"id":"001","method":"turn/start","params":{"input":"first\nsecond"}}),
        ),
        (
            CodexOutbound::Response {
                id: RequestId::Number(-17),
                result: json!({"decision":"decline"}),
            },
            json!({"id":-17,"result":{"decision":"decline"}}),
        ),
        (
            CodexOutbound::ErrorResponse {
                id: RequestId::Text("-17".into()),
                code: -32601,
                message: "Unsupported".into(),
            },
            json!({"id":"-17","error":{"code":-32601,"message":"Unsupported"}}),
        ),
        (
            CodexOutbound::Notification {
                method: "initialized".into(),
            },
            json!({"method":"initialized"}),
        ),
    ] {
        let line = encode_outbound(&frame).unwrap();
        assert_eq!(
            line.as_bytes()
                .iter()
                .filter(|&&byte| byte == b'\n')
                .count(),
            1
        );
        assert!(line.ends_with('\n'));
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), expected);
    }
}
