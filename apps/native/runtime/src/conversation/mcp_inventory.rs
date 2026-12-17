//! Read-only, per-session MCP status. Server discovery is not proof of
//! authentication and a cached tool list is not proof of connection.
use crate::protocol::{McpServer, McpState::*};
use serde_json::Value;

fn name(row: &Value) -> Option<String> {
    let text = row["name"].as_str()?.trim();
    (!text.is_empty()
        && text.len() <= 240
        && !text.chars().any(char::is_control)
        && !text.contains("://"))
    .then(|| crate::handoff::git_context::redact(text, &[]))
}

pub(super) fn codex(row: &Value) -> Option<McpServer> {
    let state = match row["runtimeStatus"].as_str() {
        Some("connected") if row["toolsError"].is_null() => Connected,
        Some("authenticationRequired") => SignIn,
        Some("starting") => Connecting,
        Some("notStarted") => Configured,
        Some("disabled") => Disabled,
        Some("failed" | "cancelled") => Failed,
        _ if row["authStatus"] == "notLoggedIn" => SignIn,
        _ if !row["toolsError"].is_null() => Failed,
        _ => Unknown,
    };
    Some(McpServer {
        name: name(row)?,
        state,
        tools: row["tools"]
            .as_object()
            .filter(|_| state == Connected)
            .map(|m| m.len()),
    })
}
pub(super) fn claude(row: &Value) -> Option<McpServer> {
    let state = match row["status"].as_str() {
        Some("connected") => Connected,
        Some("pending" | "connecting") => Connecting,
        Some("failed") => Failed,
        Some("disabled") => Disabled,
        Some("needs-auth" | "needs_auth") => SignIn,
        _ => Unknown,
    };
    Some(McpServer {
        name: name(row)?,
        state,
        tools: row["tools"]
            .as_array()
            .filter(|_| state == Connected)
            .map(|m| m.len()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn cached_inventory_is_not_a_live_connection() {
        let row = json!({"name":"demo","runtimeStatus":null,"tools":{"one":{}},"authStatus":"notLoggedIn","config":{"private":"hidden"}});
        let peer = codex(&row).unwrap();
        assert_eq!(peer.state, SignIn);
        assert!(peer.tools.is_none());
        assert!(!serde_json::to_string(&peer).unwrap().contains("hidden"));
        assert_eq!(
            claude(&json!({"name":"example","status":"connected","tools":[{}]}))
                .unwrap()
                .tools,
            Some(1)
        );
        assert!(
            claude(&json!({"name":"http://not-a-display-name","status":"connected"})).is_none()
        );
    }
}
