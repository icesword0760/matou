use matou_native_runtime::conversation::claude::protocol::{
    ClaudeInbound, ClaudeOutbound, ControlRequest, decode_line, encode_line,
};
use serde_json::{Value, json};

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/claude/protocol.json")).unwrap()
}

#[test]
fn decodes_control_requests_by_nested_subtype_and_tool_name() {
    let frames = fixtures();
    for (key, subtype) in [
        ("initialize", "initialize"),
        ("permission", "can_use_tool"),
        ("question", "can_use_tool"),
    ] {
        let frame = &frames[key];
        assert_eq!(
            decode_line(frame.to_string().as_bytes()).unwrap(),
            Some(ClaudeInbound::ControlRequest(ControlRequest {
                request_id: frame["request_id"].as_str().unwrap().into(),
                subtype: subtype.into(),
                payload: frame["request"].clone(),
            }))
        );
    }
    assert_eq!(frames["permission"]["request"]["tool_name"], "Bash");
    assert_eq!(
        frames["question"]["request"]["tool_name"],
        "AskUserQuestion"
    );
    assert_eq!(
        decode_line(frames["cancel"].to_string().as_bytes()).unwrap(),
        Some(ClaudeInbound::ControlCancel("req_permission".into()))
    );
}

#[test]
fn decodes_data_frames_and_preserves_control_envelopes_and_unknown_data() {
    let frames = fixtures();
    for (key, expected) in [
        ("system", ClaudeInbound::System(frames["system"].clone())),
        ("user", ClaudeInbound::User(frames["user"].clone())),
        (
            "stream",
            ClaudeInbound::StreamEvent(frames["stream"].clone()),
        ),
        ("result", ClaudeInbound::Result(frames["result"].clone())),
        (
            "initialized",
            ClaudeInbound::ControlResponse(frames["initialized"].clone()),
        ),
        (
            "error",
            ClaudeInbound::ControlResponse(frames["error"].clone()),
        ),
        ("unknown", ClaudeInbound::Unknown(frames["unknown"].clone())),
    ] {
        assert_eq!(
            decode_line(frames[key].to_string().as_bytes()).unwrap(),
            Some(expected)
        );
    }
    let assistant = json!({"type":"assistant","message":{"id":"msg_1","content":[]}});
    assert_eq!(
        decode_line(assistant.to_string().as_bytes()).unwrap(),
        Some(ClaudeInbound::Assistant(assistant))
    );
}

#[test]
fn encodes_complete_sdk_envelopes_and_exactly_one_newline() {
    let frames = fixtures();
    for (key, frame) in [
        (
            "initialize",
            ClaudeOutbound::Initialize {
                request_id: "req_1_fixture".into(),
            },
        ),
        (
            "interrupt",
            ClaudeOutbound::Interrupt {
                request_id: "req_2_fixture".into(),
            },
        ),
        (
            "allow",
            ClaudeOutbound::ControlResponse {
                request_id: "req_permission".into(),
                response: Ok(frames["allow"]["response"]["response"].clone()),
            },
        ),
        (
            "error",
            ClaudeOutbound::ControlResponse {
                request_id: "req_permission".into(),
                response: Err("Fixture error".into()),
            },
        ),
        (
            "user",
            ClaudeOutbound::User {
                session_id: frames["user"]["session_id"].as_str().unwrap().into(),
                content: "第一行\n第二行".into(),
            },
        ),
    ] {
        let line = encode_line(&frame).unwrap();
        assert!(line.ends_with('\n'));
        assert_eq!(line.lines().count(), 1);
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), frames[key]);
    }
}

#[test]
fn rejects_bad_frames_and_skips_blank_lines() {
    for blank in [b"".as_slice(), b" \t\r\n"] {
        assert_eq!(decode_line(blank).unwrap(), None);
    }
    for invalid in [
        b"{".as_slice(),
        b"null",
        br#"{"subtype":"init"}"#,
        br#"{"type":1}"#,
        br#"{"type":"control_request","request":{"subtype":"interrupt"}}"#,
        br#"{"type":"control_request","request_id":"x","subtype":"interrupt"}"#,
        br#"{"type":"control_cancel_request"}"#,
        br#"{"type":"control_response","request_id":"x","subtype":"success"}"#,
        br#"{"type":"control_response","response":{"subtype":"error","request_id":"x"}}"#,
        b"\xFF",
    ] {
        assert!(decode_line(invalid).is_err(), "{invalid:?}");
    }
}
