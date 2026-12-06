#![cfg(feature = "conversation-fake")]

use matou_native_runtime::conversation::dsh::protocol::{
    DshInbound, DshOutbound, RequestId, decode_inbound, encode_outbound,
};
use serde_json::json;

#[test]
fn decodes_requests_notifications_responses_and_reverse_requests() {
    assert_eq!(
        decode_inbound(r#"{"jsonrpc":"2.0","id":7,"method":"initialize","params":{"cwd":"/tmp"}}"#)
            .unwrap(),
        DshInbound::ServerRequest {
            id: RequestId::Number(7),
            method: "initialize".into(),
            params: json!({"cwd":"/tmp"}),
        }
    );
    assert_eq!(
        decode_inbound(r#"{"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"s1"}}"#)
            .unwrap(),
        DshInbound::Notification {
            method: "session.event".into(),
            params: json!({"sessionId":"s1"}),
        }
    );
    assert_eq!(
        decode_inbound(r#"{"jsonrpc":"2.0","id":"answer-1","result":{"serverInfo":{"name":"fixture"}}}"#)
            .unwrap(),
        DshInbound::Response {
            id: RequestId::Text("answer-1".into()),
            result: Some(json!({"serverInfo":{"name":"fixture"}})),
            error: None,
        }
    );
    assert_eq!(
        decode_inbound(r#"{"jsonrpc":"2.0","id":"approval-1","method":"approval/request","params":{"sessionId":"s1"}}"#)
            .unwrap(),
        DshInbound::ServerRequest {
            id: RequestId::Text("approval-1".into()),
            method: "approval/request".into(),
            params: json!({"sessionId":"s1"}),
        }
    );
}

#[test]
fn rejects_bad_frames_and_preserves_unknown_methods_for_diagnostics() {
    assert!(decode_inbound("").is_err());
    assert!(decode_inbound("not-json").is_err());
    assert!(decode_inbound("[]").is_err());
    assert!(decode_inbound(r#"{"jsonrpc":"2.0","id":1.5,"result":null}"#).is_err());
    assert!(decode_inbound(r#"{"jsonrpc":"2.0","id":1,"method":"x","result":null}"#).is_err());
    assert!(decode_inbound(r#"{"jsonrpc":"1.0","id":1,"result":null}"#).is_err());
    assert_eq!(
        decode_inbound(r#"{"jsonrpc":"2.0","id":99,"method":"future/method","params":{}}"#)
            .unwrap(),
        DshInbound::ServerRequest {
            id: RequestId::Number(99),
            method: "future/method".into(),
            params: json!({}),
        }
    );
}

#[test]
fn encodes_one_newline_delimited_frame() {
    let line = encode_outbound(&DshOutbound::Request {
        id: RequestId::Text("rpc-1".into()),
        method: "session/prompt".into(),
        params: json!({"sessionId":"s1","contentBlocks":[]}),
    })
    .unwrap();
    assert_eq!(
        line,
        r#"{"jsonrpc":"2.0","id":"rpc-1","method":"session/prompt","params":{"sessionId":"s1","contentBlocks":[]}}"#
            .to_owned()
            + "\n"
    );

    let response = encode_outbound(&DshOutbound::Response {
        id: RequestId::Number(2),
        result: json!({}),
    })
    .unwrap();
    assert_eq!(response, "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n");
}
