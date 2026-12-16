//! Newline-delimited app-server RPC (Codex 0.169.1).
use std::fmt;

use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RequestId {
    Number(i64),
    Text(String),
}

impl RequestId {
    pub(super) fn from_wire(value: &Value) -> Result<Self, ProtocolError> {
        match value {
            Value::String(id) => Ok(Self::Text(id.clone())),
            _ => value
                .as_i64()
                .map(Self::Number)
                .ok_or_else(|| invalid("invalid request id")),
        }
    }

    pub(super) fn wire(&self) -> Value {
        match self {
            Self::Number(id) => json!(id),
            Self::Text(id) => json!(id),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum CodexInbound {
    Response {
        id: RequestId,
        result: Option<Value>,
        error: Option<Value>,
    },
    Notification {
        method: String,
        params: Value,
    },
    ServerRequest {
        id: RequestId,
        method: String,
        params: Value,
    },
}

#[derive(Debug, PartialEq)]
pub enum CodexOutbound {
    Request {
        id: RequestId,
        method: String,
        params: Value,
    },
    Response {
        id: RequestId,
        result: Value,
    },
    ErrorResponse {
        id: RequestId,
        code: i64,
        message: String,
    },
    Notification {
        method: String,
    },
}

#[derive(Debug)]
pub struct ProtocolError(String);

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProtocolError {}

fn invalid(message: &str) -> ProtocolError {
    ProtocolError(message.into())
}

pub fn decode_inbound(line: &str) -> Result<CodexInbound, ProtocolError> {
    let value: Value =
        serde_json::from_str(line).map_err(|error| ProtocolError(error.to_string()))?;
    let Value::Object(mut fields) = value else {
        return Err(invalid("expected an RPC object"));
    };
    if fields
        .remove("jsonrpc")
        .is_some_and(|version| version != "2.0")
    {
        return Err(invalid("invalid JSON-RPC version"));
    }
    let id = fields
        .remove("id")
        .as_ref()
        .map(RequestId::from_wire)
        .transpose()?;
    let method = fields.remove("method");
    let result = fields.remove("result");
    let error = fields.remove("error");
    if let Some(method) = method {
        if result.is_some() || error.is_some() {
            return Err(invalid("method frame cannot contain a result or error"));
        }
        let Value::String(method) = method else {
            return Err(invalid("invalid RPC method"));
        };
        if method.is_empty() {
            return Err(invalid("empty RPC method"));
        }
        let params = fields.remove("params").unwrap_or(Value::Null);
        return Ok(match id {
            Some(id) => CodexInbound::ServerRequest { id, method, params },
            None => CodexInbound::Notification { method, params },
        });
    }
    if let Some(id) = id
        && result.is_some() != error.is_some()
    {
        if let Some(error) = &error
            && (error["code"].as_i64().is_none() || error["message"].as_str().is_none())
        {
            return Err(invalid("invalid RPC error object"));
        }
        return Ok(CodexInbound::Response { id, result, error });
    }
    Err(invalid(
        "expected a method or a response with id and exactly one result/error",
    ))
}

pub fn encode_outbound(frame: &CodexOutbound) -> Result<String, ProtocolError> {
    let value = match frame {
        CodexOutbound::Request { id, method, params } => {
            json!({"id": id.wire(), "method": method, "params": params})
        }
        CodexOutbound::Response { id, result } => json!({"id": id.wire(), "result": result}),
        CodexOutbound::ErrorResponse { id, code, message } => {
            json!({"id": id.wire(), "error": {"code": code, "message": message}})
        }
        CodexOutbound::Notification { method } => json!({"method": method}),
    };
    let mut line =
        serde_json::to_string(&value).map_err(|error| ProtocolError(error.to_string()))?;
    line.push('\n');
    Ok(line)
}
