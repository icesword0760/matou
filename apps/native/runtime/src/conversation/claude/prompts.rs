//! Claude's MCP menu uses a different spelling from stream input. A server
//! status check is local to the existing session. Never start a second server
//! or put its command, URL, environment or headers in discovery.
use super::*;
use crate::protocol::claude_mcp_prompt;
use crate::protocol::OperationOutcome;
use sha2::{Digest, Sha256};

#[derive(Default)]
pub(super) struct Prompts {
    pub(super) names: Vec<String>,
    refresh: bool,
    request: Option<String>,
    grants: HashMap<String, Endpoint>,
    delivery: Option<Delivery>,
}

struct Delivery {
    operation: String,
    uuid: String,
    name: String,
    text: String,
    initialized: bool,
    failed: bool,
    missing: Option<u16>,
    outcome: Option<OperationOutcome>,
}

// The native client reports missing arguments before prompts/get, but
// exposes no parameter schema in the menu. Don't echo server errors or
// trust their text as proof of delivery. This is a hint after refusal only.
fn missing_arguments(source: &Value, name: &str) -> Option<u16> {
    let body = source.as_str()?.strip_prefix("<local-command-stderr>Error: Missing required argument")?
        .strip_suffix("</local-command-stderr>")?;
    let names = body.strip_prefix(": ").or_else(|| body.strip_prefix("s: "))?;
    let (missing, usage) = names.split_once(". Usage: /")?;
    let args = usage.strip_prefix(name)?.strip_prefix(' ')?;
    let mut count = 0u16;
    for part in missing.split(", ") {
        if part.is_empty() || part.len() > 64 || !part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || !args.split_ascii_whitespace().any(|arg| arg == part) { return None; }
        count = count.checked_add(1)?;
        if count > 256 { return None; }
    }
    Some(count)
}

struct Endpoint {
    ticket: String,
    identity: [u8; 32],
}

fn canonical(display: &str) -> Option<String> {
    let (host, prompt) = display.strip_suffix(" (MCP)")?.split_once(':')?;
    let name = format!("mcp__{host}__{prompt}");
    (claude_mcp_prompt(&name)? == (host, prompt)).then_some(name)
}

fn candidates(commands: &Value) -> Vec<String> {
    let Some(rows) = commands.as_array().filter(|rows| rows.len() <= 2048) else { return vec![] };
    let mut reserved = HashSet::new();
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for row in rows {
        let Some(name) = row["name"].as_str() else { return vec![] };
        if let Some(aliases) = row.get("aliases") {
            let Some(aliases) = aliases.as_array() else { return vec![] };
            for alias in aliases {
                let Some(alias) = alias.as_str() else { return vec![] };
                reserved.insert(alias.to_owned());
                if let Some(alias) = canonical(alias) { reserved.insert(alias); }
            }
        }
        if let Some(full) = canonical(name) {
            if !compact::visible(row) || row["builtin"] == true || !seen.insert(full.clone()) {
                reserved.insert(full);
            } else {
                found.push(full);
            }
        } else {
            reserved.insert(name.to_owned());
        }
    }
    found.retain(|name| !reserved.contains(name));
    found
}

fn unshadowed(skills: &Value, name: &str) -> bool {
    skills.as_array().is_some_and(|rows| rows.len() <= 2048 && rows.iter().all(|row| {
        row["name"].as_str().is_some_and(|n| n != name)
            && row.get("aliases").is_none_or(|v| v.as_array().is_some_and(|aliases|
                aliases.iter().all(|alias| alias.as_str().is_some_and(|a| a != name))))
    }))
}

fn identity(servers: &Value, host: &str) -> Option<[u8; 32]> {
    let mut found = None;
    for row in servers.as_array().filter(|rows| rows.len() <= 512)? {
        let name = row["name"].as_str()?;
        // Claude substitutes '_' for punctuation in a server name. Two
        // different registrations can otherwise resolve the same command.
        if !name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
            .eq(host.chars()) { continue; }
        if found.is_some() || name != host || row["status"] != "connected"
            || row["source"].as_str().is_none_or(str::is_empty)
            || !matches!(row["transport"].as_str(), Some("stdio" | "sse" | "http"))
            || !row["config"].is_object() || row["config"]["type"] != row["transport"]
        { return None; }
        let mut digest = Sha256::new();
        serde_json::to_writer(&mut digest, &(&row["source"], &row["scope"], &row["config"], &row["serverInfo"])).ok()?;
        found = Some(digest.finalize().into());
    }
    found
}

fn status(request_id: String) -> ClaudeOutbound {
    ClaudeOutbound::ControlRequest { request_id, request: json!({"subtype":"mcp_status"}) }
}

impl Prompts {
    pub(super) fn track(&mut self, op: &CheckedOperation, uuid: &str, name: &str, text: String) {
        self.delivery = Some(Delivery {
            operation: op.op_id().into(), uuid: uuid.into(), name: name.into(), text,
            initialized: false, failed: false, missing: None, outcome: None,
        });
    }

    pub(super) fn result(&self, op: &CheckedOperation) -> Option<OperationOutcome> {
        self.delivery.as_ref().filter(|d| d.operation == op.op_id())
            .map_or(Some(OperationOutcome::Unknown), |d| d.outcome)
    }

    // The expansion callback precedes prompts/get. Even an error fetching
    // the prompt can produce a "success" result with zero model turns.
    pub(super) fn observe(&mut self, frame: &ClaudeInbound, session: &str, cwd: &std::path::Path)
        -> (bool, Option<String>)
    {
        let Some(d) = self.delivery.as_mut().filter(|d| d.outcome.is_none()) else { return (false, None) };
        let root = |v: &Value| v["session_id"] == session && v["isReplay"] != true
            && v["parent_tool_use_id"].is_null() && v["isSidechain"] != true;
        let Some((host, prompt)) = claude_mcp_prompt(&d.name) else { return (false, None) };
        match frame {
            ClaudeInbound::System(v) if root(v) && v["subtype"] == "init" => {
                d.initialized = v["cwd"].as_str().is_some_and(|s| skill_file::same_path(cwd, s))
                    && v["slash_commands"].as_array().is_some_and(|rows|
                        rows.iter().filter(|n| **n == d.name).count() == 1)
                    && v["mcp_servers"].as_array().is_some_and(|rows| {
                        let mut hits = rows.iter().filter(|s| s["name"] == host);
                        hits.next().is_some_and(|s| s["status"] == "connected") && hits.next().is_none()
                    });
            }
            ClaudeInbound::System(v) if root(v) && d.initialized && !d.failed && v["subtype"] == "status"
                && v["status"] == "requesting"
                && v["user_message_uuids"].as_array().is_some_and(|a| a.len() == 1 && a[0] == d.uuid) =>
            {
                d.outcome = Some(OperationOutcome::Accepted);
                return (false, Some(std::mem::take(&mut d.text)));
            }
            ClaudeInbound::Assistant(v) if root(v) && v.get("local_command_source").is_some() => {
                let run = &v["local_command_run"];
                d.failed = v["local_command_outcome"]["kind"] == "failed"
                    && run["command"] == format!("{host}:{prompt} (MCP)")
                    && run["args"] == d.text[1 + d.name.len()..].trim_start();
                d.missing = missing_arguments(&v["local_command_source"], &d.name);
                return (true, None);
            }
            ClaudeInbound::Result(v) if root(v) => {
                d.outcome = Some(if d.failed && v["num_turns"] == 0 {
                    d.missing.map_or(OperationOutcome::Rejected, OperationOutcome::McpMissingArguments)
                } else {
                    OperationOutcome::Unknown
                });
                d.text.clear();
            }
            _ => {}
        }
        (false, None)
    }

    pub(super) fn changed(&mut self, commands: &Value) {
        self.names = candidates(commands);
        self.invalidate();
    }

    pub(super) fn invalidate(&mut self) {
        self.grants.clear();
        self.request = None;
        self.refresh = !self.names.is_empty();
    }

    pub(super) fn next_request(&mut self) -> Option<ClaudeOutbound> {
        if !std::mem::take(&mut self.refresh) { return None; }
        let id = request_id();
        self.request = Some(id.clone());
        Some(status(id))
    }

    pub(super) fn receive(&mut self, reply: &Value) -> bool {
        let Some(id) = &self.request else { return false };
        if reply["request_id"] != *id { return false; }
        self.request = None;
        if reply["subtype"] == "success" {
            let servers = &reply["response"]["mcpServers"];
            let mut endpoints = HashMap::new();
            for name in &self.names {
                let Some((host, _)) = claude_mcp_prompt(name) else { continue };
                if let Some(identity) = *endpoints.entry(host).or_insert_with(|| identity(servers, host)) {
                    self.grants.insert(name.clone(), Endpoint { ticket: request_id(), identity });
                }
            }
        }
        true
    }

    pub(super) fn retain(&mut self, visible: impl Fn(&str) -> bool) {
        self.grants.retain(|name, _| visible(name));
        self.names.retain(|name| visible(name));
    }

    pub(super) fn ticket(&self, name: &str) -> Option<&str> {
        self.grants.get(name).map(|grant| grant.ticket.as_str())
    }
}

impl ClaudeAdapter {
    // An MCP call cannot pin a local skill file. Check the serving process
    // before dispatch and again while the native expansion hook is paused.
    pub(super) fn prompt_endpoint_matches(&mut self, name: &str, ticket: &str) -> Result<bool, AdapterError> {
        let Some((host, _)) = claude_mcp_prompt(name) else { return Ok(false) };
        if self.skills.prompts.ticket(name) != Some(ticket) { return Ok(false); }
        let id = request_id();
        self.write(&status(id.clone()))?;
        let (reply, _) = self.wait_for_control_response(&id, self.control_timeout, None)?;
        Ok(reply["subtype"] == "success" && self.skills.prompts.grants.get(name).is_some_and(|grant|
            grant.ticket == ticket && identity(&reply["response"]["mcpServers"], host) == Some(grant.identity)))
    }

    pub(super) fn start_prompt(&mut self, op: &CheckedOperation, name: &str, ticket: &str, text: String)
        -> Result<DispatchAck, AdapterError>
    {
        op.check_target(&self.live_meta(), "mcp", op.action())?;
        if self.skills.prompts.ticket(name) != Some(ticket) {
            return Err(AdapterError::unsupported("claude_mcp_prompt"));
        }
        let revision = self.grant_revision;
        let id = request_id();
        self.write(&reload_request(id.clone()))?;
        let (reply, _) = self.wait_for_control_response(&id, self.control_timeout, None)?;
        if reply["subtype"] != "success" || !unshadowed(&reply["response"]["skills"], name)
            || !self.prompt_endpoint_matches(name, ticket)? || !self.pump_frames(Duration::ZERO)?
            || self.skills.prompts.ticket(name) != Some(ticket)
            || !self.idle() || self.grant_revision != revision || self.writes_revoked
            || self.shutdown_signal.requested()
        {
            self.skills.prompts.invalidate();
            self.withdraw_skills();
            return Ok(op.ack(false, None));
        }
        self.dispatch_skill(op, name, ticket, text, "mcp")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_prompt_ticket_for_name_or_endpoint_collisions() {
        let item = json!({"name":"my_garden:petal (MCP)", "argumentHint":""});
        let canonical = "mcp__my_garden__petal";
        assert_eq!(candidates(&json!([item])), [canonical]);
        for other in [item.clone(), json!({"name":canonical}),
            json!({"name":"other","aliases":[canonical]})]
        {
            assert!(candidates(&json!([item,other])).is_empty());
        }
        assert!(candidates(&json!([{"name":"my.garden:petal (MCP)"}])).is_empty());
        let live = json!({"name":"my_garden","status":"connected","source":"user",
            "transport":"stdio","config":{"type":"stdio","command":"test"}});
        assert!(identity(&json!([live]), "my_garden").is_some());
        let mut colliding = live.clone();
        colliding["name"] = json!("my.garden");
        assert_eq!(identity(&json!([live,colliding]), "my_garden"), None);
        let mut offline = live;
        offline["status"] = json!("failed");
        assert_eq!(identity(&json!([offline]), "my_garden"), None);
    }

    #[test]
    fn missing_arguments_must_include_usage_for_this_prompt() {
        let text = json!("<local-command-stderr>Error: Missing required arguments: a, b. Usage: /mcp__plants__care a b</local-command-stderr>");
        assert_eq!(missing_arguments(&text, "mcp__plants__care"), Some(2));
        assert_eq!(missing_arguments(&text, "mcp__plants__other"), None);
        assert_eq!(missing_arguments(&json!("ProtocolError: missing argument"), "mcp__plants__care"), None);
    }
}
