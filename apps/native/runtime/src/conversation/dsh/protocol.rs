use std::fmt;

use serde_json::{Value, json};

/// JSON-RPC identifiers accepted by the DSH SDK wire protocol.
///
/// JSON-RPC permits strings and integers for request identifiers. Keeping the
/// variant instead of converting everything to text means a response can be
/// sent with the exact identifier the server used.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RequestId {
    Number(i64),
    Text(String),
}

impl RequestId {
    pub fn from_wire(value: &Value) -> Result<Self, ProtocolError> {
        match value {
            Value::String(id) if !id.is_empty() => Ok(Self::Text(id.clone())),
            Value::Number(number) => number
                .as_i64()
                .map(Self::Number)
                .ok_or_else(|| invalid("request id must be an integer")),
            _ => Err(invalid("request id must be a string or integer")),
        }
    }

    fn wire(&self) -> Value {
        match self {
            Self::Number(id) => json!(id),
            Self::Text(id) => json!(id),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DshInbound {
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

#[derive(Debug, Clone, PartialEq)]
pub enum DshOutbound {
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError(String);

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProtocolError {}

fn invalid(message: impl Into<String>) -> ProtocolError {
    ProtocolError(message.into())
}

pub fn decode_inbound(line: &str) -> Result<DshInbound, ProtocolError> {
    if line.trim().is_empty() {
        return Err(invalid("empty JSON-RPC frame"));
    }
    let value: Value = serde_json::from_str(line).map_err(|error| invalid(error.to_string()))?;
    let Value::Object(mut fields) = value else {
        return Err(invalid("expected a JSON-RPC object"));
    };
    match fields.remove("jsonrpc") {
        Some(Value::String(version)) if version == "2.0" => {}
        _ => return Err(invalid("invalid JSON-RPC version")),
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
            return Err(invalid("method frame cannot contain result or error"));
        }
        let Value::String(method) = method else {
            return Err(invalid("RPC method must be a string"));
        };
        if method.trim().is_empty() {
            return Err(invalid("RPC method must not be empty"));
        }
        let params = fields.remove("params").unwrap_or(Value::Null);
        return Ok(match id {
            Some(id) => DshInbound::ServerRequest { id, method, params },
            None => DshInbound::Notification { method, params },
        });
    }

    let Some(id) = id else {
        return Err(invalid("response frame requires an id"));
    };
    if result.is_some() == error.is_some() {
        return Err(invalid("response requires exactly one result or error"));
    }
    if let Some(error) = &error {
        let Some(object) = error.as_object() else {
            return Err(invalid("RPC error must be an object"));
        };
        if object.get("code").and_then(Value::as_i64).is_none()
            || object.get("message").and_then(Value::as_str).is_none()
        {
            return Err(invalid(
                "RPC error requires integer code and string message",
            ));
        }
    }
    Ok(DshInbound::Response { id, result, error })
}

pub fn encode_outbound(frame: &DshOutbound) -> Result<String, ProtocolError> {
    let value = match frame {
        DshOutbound::Request { id, method, params } => {
            if method.trim().is_empty() {
                return Err(invalid("RPC method must not be empty"));
            }
            json!({
                "jsonrpc": "2.0",
                "id": id.wire(),
                "method": method,
                "params": params,
            })
        }
        DshOutbound::Response { id, result } => {
            json!({"jsonrpc":"2.0", "id":id.wire(), "result":result})
        }
        DshOutbound::ErrorResponse { id, code, message } => {
            json!({"jsonrpc":"2.0", "id":id.wire(), "error":{"code":code,"message":message}})
        }
    };
    let mut line = serde_json::to_string(&value).map_err(|error| invalid(error.to_string()))?;
    line.push('\n');
    Ok(line)
}
