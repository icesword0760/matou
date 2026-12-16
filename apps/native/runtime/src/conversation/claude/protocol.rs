use std::fmt;

use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeInbound {
    System(Value),
    Assistant(Value),
    User(Value),
    Result(Value),
    StreamEvent(Value),
    ControlRequest(ControlRequest),
    ControlResponse(Value),
    ControlCancel(String),
    Unknown(Value),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ControlRequest {
    pub request_id: String,
    pub subtype: String,
    pub payload: Value,
}

pub(super) const PROMPT_GUARD: &str = "matou-check-prompt";
pub(super) const EXPANSION_GUARD: &str = "matou-check-expansion";

#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeOutbound {
    Initialize {
        request_id: String,
    },
    Command {
        session_id: String,
        uuid: String,
        text: String,
    },
    UserBlocks {
        session_id: String,
        content: Value,
    },
    User {
        session_id: String,
        content: String,
    },
    ControlResponse {
        request_id: String,
        response: Result<Value, String>,
    },
    Interrupt {
        request_id: String,
    },
    ControlRequest {
        request_id: String,
        request: Value,
    },
}

#[derive(Debug)]
pub enum ProtocolError {
    Json(serde_json::Error),
    InvalidField(&'static str),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => error.fmt(f),
            Self::InvalidField(field) => write!(f, "Missing or invalid Claude frame field {field}"),
        }
    }
}

impl std::error::Error for ProtocolError {}

pub fn decode_line(line: &[u8]) -> Result<Option<ClaudeInbound>, ProtocolError> {
    if line.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let value = serde_json::from_slice::<Value>(line).map_err(ProtocolError::Json)?;
    let inbound = match required_string(&value["type"], "type")? {
        "system" => ClaudeInbound::System(value),
        "assistant" => ClaudeInbound::Assistant(value),
        "user" => ClaudeInbound::User(value),
        "result" => ClaudeInbound::Result(value),
        "stream_event" => ClaudeInbound::StreamEvent(value),
        "control_request" => {
            let request_id = required_string(&value["request_id"], "request_id")?.into();
            let payload = value["request"].clone();
            let subtype = required_string(&payload["subtype"], "request.subtype")?.into();
            ClaudeInbound::ControlRequest(ControlRequest {
                request_id,
                subtype,
                payload,
            })
        }
        "control_response" => {
            let response = &value["response"];
            required_string(&response["request_id"], "response.request_id")?;
            match response["subtype"].as_str() {
                Some("success")
                    if response["response"].is_null() || response["response"].is_object() => {}
                Some("error") if response["error"].is_string() => {}
                _ => return Err(ProtocolError::InvalidField("response payload")),
            }
            ClaudeInbound::ControlResponse(value)
        }
        "control_cancel_request" => ClaudeInbound::ControlCancel(
            required_string(&value["request_id"], "request_id")?.into(),
        ),
        _ => ClaudeInbound::Unknown(value),
    };
    Ok(Some(inbound))
}

pub fn encode_line(frame: &ClaudeOutbound) -> Result<String, ProtocolError> {
    let value = match frame {
        ClaudeOutbound::Initialize { request_id } => {
            request_frame(request_id, &json!({
                "subtype":"initialize",
                "hooks":{
                    "UserPromptSubmit":[{"hookCallbackIds":[PROMPT_GUARD],"onFailure":"block"}],
                    "UserPromptExpansion":[{"hookCallbackIds":[EXPANSION_GUARD],"onFailure":"block"}]
                }
            }))
        }
        ClaudeOutbound::Command { session_id, uuid, text } => json!({
            "type":"user","uuid":uuid,"session_id":session_id,"parent_tool_use_id":null,
            "message":{"role":"user","content":text}
        }),
        ClaudeOutbound::Interrupt { request_id } => {
            request_frame(request_id, &json!({"subtype":"interrupt"}))
        }
        ClaudeOutbound::ControlRequest {
            request_id,
            request,
        } => request_frame(request_id, request),
        ClaudeOutbound::UserBlocks {
            session_id,
            content,
        } => json!({
            "type":"user","message":{"role":"user","content":content},
            "parent_tool_use_id":null,"session_id":session_id
        }),
        ClaudeOutbound::User {
            session_id,
            content,
        } => json!({
            "type": "user",
            "message": {"role": "user", "content": content},
            "parent_tool_use_id": null,
            "session_id": session_id,
        }),
        ClaudeOutbound::ControlResponse {
            request_id,
            response,
        } => {
            let response = match response {
                Ok(value) => json!({"subtype":"success","request_id":request_id,"response":value}),
                Err(error) => json!({"subtype":"error","request_id":request_id,"error":error}),
            };
            json!({"type":"control_response","response":response})
        }
    };
    let mut line = serde_json::to_string(&value).map_err(ProtocolError::Json)?;
    line.push('\n');
    Ok(line)
}

fn request_frame(request_id: &str, request: &Value) -> Value {
    json!({"type":"control_request","request_id":request_id,"request":request})
}

fn required_string<'a>(value: &'a Value, field: &'static str) -> Result<&'a str, ProtocolError> {
    value
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or(ProtocolError::InvalidField(field))
}
