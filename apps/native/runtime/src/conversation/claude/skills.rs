//! A slash-command announcement is only a menu. The matched reload lists
//! shadowed copies too. Keep a file lease through the SDK expansion callback.
use super::*;
use super::super::protocol::{ControlRequest, EXPANSION_GUARD, PROMPT_GUARD};
use crate::conversation::skill_file;
use crate::protocol::{CommandSource, Discovery};
use std::{collections::HashMap, path::PathBuf, sync::Arc, thread::JoinHandle};

#[path = "prompts.rs"]
mod prompts;

#[derive(Default)]
pub(super) struct Skills {
    can_reload:bool,
    supported: bool,
    plugin_reload: Option<String>,
    prompts: prompts::Prompts,
    candidates: HashMap<String, String>,
    plugins: HashMap<String, PathBuf>,
    grants: HashMap<String, Grant>,
    refresh: bool,
    request: Option<String>,
    verification: Option<JoinHandle<HashMap<String, Grant>>>,
    pending: Option<Invocation>,
}

struct Grant {
    path: String,
    source: CommandSource,
    fingerprint: skill_file::Version,
    ticket: String,
}

struct Invocation {
    uuid: String,
    origin: &'static str,
    name: String,
    text: String,
    ticket: String,
    step: Step,
}

enum Step { Sent, Queued, Started, Submitted(String), Verifying, Expanded, Invalid, Blocked }

fn unique(rows: &Value) -> HashMap<String, String> {
    let mut found = HashMap::new();
    let mut reserved = HashSet::new();
    let Some(items) = rows.as_array().filter(|v| v.len() <= 2048) else { return found };
    for row in items {
        if let Some(aliases) = row["aliases"].as_array() {
            reserved.extend(aliases.iter().filter_map(Value::as_str));
        }
        let Some(name) = row["name"].as_str() else { return HashMap::new() };
        let plugin = skill_file::plugin_skill(name);
        if (!skill_file::valid_name(name) && plugin.is_none()) || matches!(name, "compact" | "reload-plugins") || row["builtin"] == true
            || !compact::visible(row) || found.contains_key(name)
        {
            reserved.insert(name);
            continue;
        }
        if let Some(d) = row["description"].as_str().filter(|d| d.len() <= 2048 &&
            match plugin {
                Some((id, _)) => d.starts_with(&format!("({id}) ")),
                None => d.ends_with(" (project)") || d.ends_with(" (user)"),
            })
        {
            found.insert(name.to_owned(), d.to_owned());
        } else {
            reserved.insert(name);
        }
    }
    for name in reserved { found.remove(name); }
    found
}

// Use only the roots reported by this session. A plugin alias, its
// description or a global installation record alone cannot select a file.
fn plugin_roots(plugins: &Value) -> HashMap<String, PathBuf> {
    let mut roots = HashMap::new();
    let mut seen = HashSet::new();
    let Some(rows) = plugins.as_array().filter(|rows| rows.len() <= 512) else { return roots };
    for row in rows {
        let Some(name) = row["name"].as_str() else { return HashMap::new() };
        if !seen.insert(name.to_ascii_lowercase()) {
            roots.remove(&name.to_ascii_lowercase());
            continue;
        }
        if skill_file::valid_name(name)
            && let Some((id, origin)) = row["source"].as_str().and_then(|s| s.split_once('@'))
            && id == name && origin != "builtin" && skill_file::valid_name(origin)
            && let Some(path) = row["path"].as_str().filter(|p| p.len() <= 2048)
            && std::path::Path::new(path).is_absolute()
        {
            roots.insert(name.to_owned(), PathBuf::from(path));
        }
    }
    roots
}

fn verify(cwd: PathBuf, personal: Option<PathBuf>, plugins: HashMap<String, PathBuf>, candidates: HashMap<String, String>)
    -> HashMap<String, Grant>
{
    candidates.into_iter().filter_map(|(name, description)| {
        let (source, root, leaf, expected) = if let Some((id, leaf)) = skill_file::plugin_skill(&name) {
            (CommandSource::Plugin, plugins.get(id)?.clone(), leaf, description.strip_prefix(&format!("({id}) "))?)
        } else if let Some(d) = description.strip_suffix(" (project)") {
            (CommandSource::Project, cwd.join(".claude"), name.as_str(), d)
        } else {
            (CommandSource::Personal, personal.clone()?, name.as_str(), description.strip_suffix(" (user)")?)
        };
        let path = root.join("skills").join(leaf).join("SKILL.md").into_os_string().into_string().ok()?;
        let file = skill_file::read(&path, leaf)?;
        if file.description != expected { return None; }
        Some((name, Grant { path, source, fingerprint: file.version, ticket: request_id() }))
    }).collect()
}

impl Skills {
    pub(super) fn initialize(&mut self, reply: &Value) {
        // Require the actual callback contract of this connection. Patch
        // versions change independently of the command catalog.
        self.supported = reply["hooks_applied"] == true
            && reply["hook_on_failure_supported"] == true
            && reply["commands"].is_array();
    }

    pub(super) fn changed(&mut self, commands: &Value) {
        if !self.supported { return }
        self.can_reload = compact::builtin(commands, "reload-skills").is_some();
        self.plugin_reload = compact::builtin(commands, "reload-plugins")
            .filter(|cmd| matches!(cmd["argumentHint"].as_str(), Some("[--force]" | "")))
            .map(|_| request_id());
        self.plugins.clear();
        self.prompts.changed(commands);
        self.candidates = unique(commands);
        self.invalidate();
    }

    pub(super) fn loaded(&mut self, plugins: &Value) {
        if !self.supported || !self.candidates.keys().any(|k| k.contains(':')) { return; }
        let roots = plugin_roots(plugins);
        if roots != self.plugins {
            self.plugins = roots;
            self.invalidate();
        }
    }

    fn invalidate(&mut self) {
        self.request = None;
        self.grants.clear();
        self.refresh = self.verification.is_some() || !self.candidates.is_empty();
    }

    pub(super) fn reapply(&mut self, discovery: &mut Option<Arc<Discovery>>) {
        let Some(Discovery::Ready(entries)) = discovery.as_mut().map(Arc::make_mut) else {
            self.grants.clear();
            return;
        };
        let mut names = HashSet::new();
        let mut duplicates = HashSet::new();
        for row in entries.iter() {
            if !names.insert(row.name.as_str()) { duplicates.insert(row.name.as_str()); }
        }
        self.grants.retain(|name, _| names.contains(name.as_str()) && !duplicates.contains(name.as_str()));
        self.prompts.retain(|name| names.contains(name) && !duplicates.contains(name));
        let reload = self.plugin_reload.as_ref().filter(|_| !duplicates.contains("reload-plugins"));
        for row in entries {
            if row.name == "reload-plugins" {
                row.source = match reload {
                    Some(ticket) => CommandSource::ClaudePlugins { ticket: ticket.clone() },
                    None => CommandSource::Session,
                };
            } else if let Some(ticket) = self.prompts.ticket(&row.name) {
                row.source = CommandSource::McpPrompt;
                row.skill_ticket = Some(ticket.into());
            } else if let Some(grant) = self.grants.get(&row.name) {
                row.source = grant.source.clone();
                row.skill_ticket = Some(grant.ticket.clone());
            } else if reload.is_some() && row.name.contains(':') && self.candidates.contains_key(&row.name) {
                row.source = CommandSource::Plugin;
            }
        }
    }

    pub(super) fn lifecycle(&mut self, frame: &Value) {
        let Some(call) = &mut self.pending else { return };
        if frame["command_uuid"] != call.uuid { return; }
        call.step = match (&call.step, frame["state"].as_str()) {
            (Step::Sent, Some("queued")) => Step::Queued,
            (Step::Queued, Some("started")) => Step::Started,
            _ => Step::Invalid,
        };
    }
}

fn reload_request(request_id: String) -> ClaudeOutbound {
    ClaudeOutbound::ControlRequest { request_id, request: json!({"subtype":"reload_skills"}) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_grants_require_a_unique_loaded_root_and_a_qualified_name() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let dir = root.join("skills/petal");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"),
            "---\nname: petal\ndescription: Local guide\n---\nBody").unwrap();
        let loaded = json!({"name":"garden","source":"garden@local","path":root});
        let command = json!({"name":"garden:petal","description":"(garden) Local guide","aliases":["petal"]});
        let candidates = unique(&json!([command,{"name":"petal","description":"Local guide (project)"}]));
        assert!(!candidates.contains_key("petal"));
        let check = |plugins| verify(root.clone(), None, plugin_roots(&plugins), candidates.clone());
        assert!(check(json!([])).is_empty());
        assert!(check(json!([loaded, loaded])).is_empty());
        assert!(check(json!([{"name":"garden","source":"other@local","path":root}])).is_empty());
        assert_eq!(check(json!([loaded]))["garden:petal"].source, CommandSource::Plugin);
        assert!(unique(&json!([command,command])).is_empty());
        std::fs::write(dir.join("SKILL.md"),
            "---\nname: petal\ndescription: Replaced\n---\nBody").unwrap();
        assert!(check(json!([loaded])).is_empty());
    }
}

impl ClaudeAdapter {
    pub(super) fn prompt_result(&self, op: &CheckedOperation) -> Option<crate::protocol::OperationOutcome> {
        self.skills.prompts.result(op)
    }

    pub(super) fn observe_prompt(&mut self, frame: &ClaudeInbound) -> bool {
        let (internal, message) = self.skills.prompts.observe(frame, &self.session_id, &self.spec.cwd);
        if let Some(text) = message && let Some(turn_id) = self.turn_id.clone() {
            self.emit(ConversationEvent::MessageDone {
                item_id: format!("{turn_id}:user"), turn_id, role: MessageRole::User, text,
            });
        }
        internal
    }

    pub(super) fn reapply_commands(&mut self) {
        self.skills.reapply(&mut self.discovery);
        self.expose_local();
    }

    pub(super) fn update_commands(&mut self, commands: &Value) {
        self.local.changed(commands);
        self.skills.changed(commands);
        self.discovery = Some(super::super::super::composer::catalog::announced(
            commands.as_array().into_iter().flatten()
                .filter(|cmd| compact::visible(cmd))
                .filter_map(|cmd| cmd["name"].as_str())
                .map(|name| (name, CommandSource::Session))
                .chain(self.skills.prompts.names.iter().map(|name| (name.as_str(), CommandSource::McpPrompt)))
        ));
        self.reapply_commands();
    }

    pub(super) fn preview_skill(&self,name:&str,ticket:&str)->Option<String> {
        let grant=self.skills.grants.get(name).filter(|g|g.ticket==ticket)?;
        let leaf=skill_file::plugin_skill(name).map_or(name, |(_,leaf)|leaf);
        let file=skill_file::read(&grant.path,leaf)?;
        (file.version==grant.fingerprint).then_some(file.body)
    }

    pub(super) fn reload_local_skills(&mut self)->Result<(),AdapterError> {
        let denied=||AdapterError::unsupported("Claude skill refresh");
        if !self.skills.can_reload || !self.idle() || self.writes_revoked || self.skills.pending.is_some()
            || self.skills.request.is_some() {return Err(denied());}
        let previous=self.skills.candidates.clone();
        let revision=self.grant_revision;
        self.withdraw_skills();
        let request=request_id();
        self.write(&reload_request(request.clone()))?;
        let (reply,_) = self.wait_for_control_response(&request,self.control_timeout,None)?;
        let rows=&reply["response"]["skills"];
        if reply["subtype"]!="success" || !rows.is_array() || revision!=self.grant_revision
            || self.writes_revoked || !self.idle() {return Err(denied());}
        let mut candidates=unique(rows);
        // Only locally verified files may be added. Existing builtins and
        // server commands keep their own namespace after a catalog refresh.
        let Some(Discovery::Ready(items))=self.discovery.as_mut().map(Arc::make_mut) else{return Err(denied())};
        // commands_changed can arrive before the correlated reload reply.
        // Replace both generations of local candidates, never a builtin.
        items.retain(|row| !self.skills.candidates.contains_key(&row.name)
            && !(previous.contains_key(&row.name) && !candidates.contains_key(&row.name)));
        candidates.retain(|name,_| !items.iter().any(|row|row.name==*name));
        let cwd=self.spec.cwd.clone();
        let personal=crate::owner::claude_config_dir_for(&cwd,&self.launch.env);
        let grants=verify(cwd,personal,self.skills.plugins.clone(),candidates.clone());
        let mut names:Vec<_>=grants.keys().cloned().collect();
        names.sort();
        for name in names {
            items.push(crate::protocol::DiscoveredCommand {name,source:CommandSource::Session,skill_ticket:None});
        }
        self.skills.verification=None;
        self.skills.refresh=false;
        self.skills.candidates=candidates;
        self.skills.grants=grants;
        self.reapply_commands();
        Ok(())
    }

    pub(super) fn reload_plugins(&mut self, op: &CheckedOperation) -> Result<DispatchAck, AdapterError> {
        let denied = || AdapterError::unsupported("claude_plugins");
        let ticket = self.skills.plugin_reload.as_deref().ok_or_else(denied)?;
        if !self.idle() || self.permission.is_none() || self.skills.pending.is_some() {
            return Err(denied());
        }
        op.check_target(&self.live_meta(), ticket, &CheckedAction::ClaudeReloadPlugins)?;
        // This is the SDK control, never a user turn. Retire all old file
        // leases before applying plugin changes, even if the reply is lost.
        let revision = self.grant_revision;
        let id = request_id();
        self.skills.plugin_reload = Some(id.clone());
        self.skills.plugins.clear();
        self.skills.prompts.invalidate();
        self.withdraw_skills();
        self.write(&ClaudeOutbound::ControlRequest {
            request_id: id.clone(),
            request: json!({"subtype":"reload_plugins", "hold_on_cache_impact":true}),
        })?;
        let (response, _) = self.wait_for_control_response(&id, self.control_timeout, None)?;
        let result = &response["response"];
        if response["subtype"] == "error" || result["held"] == true {
            return Ok(op.ack(false, None));
        }
        if response["subtype"] != "success" || result["held"] != false
            || result["error_count"] != 0 || !result["commands"].is_array() || !result["plugins"].is_array()
            || !self.idle() || self.grant_revision != revision
            || self.skills.plugin_reload.as_ref() != Some(&id)
        {
            return Err(adapter_error("plugin_reload_unknown", "Plugin reload not confirmed", false));
        }
        self.compaction.commands_changed(&result["commands"]);
        self.update_commands(&result["commands"]);
        self.skills.loaded(&result["plugins"]);
        Ok(op.ack(true, None))
    }

    pub(super) fn poll_skills(&mut self) -> Result<(), AdapterError> {
        if !self.skills.supported || !self.idle() || self.writes_revoked || self.permission.is_none() {
            return Ok(());
        }
        if let Some(request) = self.skills.prompts.next_request() {
            self.write(&request)?;
        }
        if let Some(check) = &self.skills.verification {
            if !check.is_finished() { return Ok(()); }
            let handle = self.skills.verification.take().unwrap();
            if !self.skills.refresh {
                self.skills.grants = handle.join().unwrap_or_default();
                self.reapply_commands();
            }
        }
        if self.skills.refresh {
            self.skills.refresh = false;
            if self.skills.candidates.is_empty() { return Ok(()); }
            let id = request_id();
            self.write(&reload_request(id.clone()))?;
            self.skills.request = Some(id);
        }
        Ok(())
    }

    pub(super) fn skill_catalog_reply(&mut self, frame: &Value) {
        let reply = &frame["response"];
        if self.matches_session(&frame["session_id"]) && self.skills.prompts.receive(reply) {
            self.reapply_commands();
            return;
        }
        let Some(id) = &self.skills.request else { return; };
        if reply["request_id"] != *id { return; }
        self.skills.request = None;
        if reply["subtype"] != "success" || !self.matches_session(&frame["session_id"]) { return; }
        let mut candidates = unique(&reply["response"]["skills"]);
        candidates.retain(|name, desc| self.skills.candidates.get(name) == Some(desc));
        if candidates.is_empty() { return; }
        let cwd = self.spec.cwd.clone();
        let personal = crate::owner::claude_config_dir_for(&cwd, &self.launch.env);
        let plugins = self.skills.plugins.clone();
        self.skills.verification = std::thread::Builder::new().name("claude-skills".into())
            .spawn(move || verify(cwd, personal, plugins, candidates)).ok();
    }


    fn withdraw_skills(&mut self) {
        self.skills.invalidate();
        if let Some(Discovery::Ready(rows)) = self.discovery.as_mut().map(Arc::make_mut) {
            for row in rows {
                if row.skill_ticket.take().is_some() { row.source = CommandSource::Session; }
            }
        }
        self.reapply_commands();
    }

    pub(super) fn start_skill(&mut self, op: &CheckedOperation, name: &str, ticket: &str, text: &str)
        -> Result<DispatchAck, AdapterError>
    {
        let denied = || AdapterError::unsupported("claude_skill");
        let prefix = format!("/{name}");
        let suffix = text.trim().strip_prefix(&prefix).ok_or_else(denied)?;
        if self.permission.is_none() || self.skills.pending.is_some() || text.len() > 65536
            || (!suffix.is_empty() && !suffix.starts_with(char::is_whitespace))
            || !crate::protocol::valid_slash_skill_args(suffix)
        {
            return Err(denied());
        }
        // Expansion normalizes only the separator. Send that spelling to both
        // callbacks so repeated spaces within the actual argument stay intact.
        let text = if suffix.is_empty() { prefix } else { format!("{prefix} {}", suffix.trim_start()) };
        if op.source() == "mcp" {
            return self.start_prompt(op, name, ticket, text);
        }
        let grant = self.skills.grants.get(name).filter(|g| g.ticket == ticket).ok_or_else(denied)?;
        let (source, origin) = match grant.source {
            CommandSource::Project => ("repo", "projectSettings"),
            CommandSource::Personal => ("user", "userSettings"),
            CommandSource::Plugin => ("plugin", "plugin"),
            _ => return Err(denied()),
        };
        op.check_target(&self.live_meta(), source, op.action())?;
        let leaf = skill_file::plugin_skill(name).map_or(name, |(_, leaf)| leaf);
        let Some(lease) = skill_file::read(&grant.path, leaf)
            .filter(|lease| lease.version == grant.fingerprint) else {
            self.withdraw_skills();
            return Ok(op.ack(false, None));
        };
        // The effective menu hides lower-priority copies. Reload while the
        // selected file and its ancestors are locked, before queuing any user input.
        let id = request_id();
        self.write(&reload_request(id.clone()))?;
        let revision = self.grant_revision;
        let (reply, _) = self.wait_for_control_response(&id, self.control_timeout, None)?;
        let current = unique(&reply["response"]["skills"]);
        if reply["subtype"] != "success" || !self.pump_frames(Duration::ZERO)?
            || !self.idle() || self.permission.is_none() || self.writes_revoked
            || self.grant_revision != revision || self.shutdown_signal.requested()
            || !self.skills.grants.get(name).is_some_and(|g| g.ticket == ticket)
            || !current.get(name).is_some_and(|d| Some(d) == self.skills.candidates.get(name))
        {
            self.withdraw_skills();
            return Ok(op.ack(false, None));
        }
        let result = self.dispatch_skill(op, name, ticket, text, origin);
        drop(lease);
        result
    }

    fn dispatch_skill(&mut self, op: &CheckedOperation, name: &str, ticket: &str, text: String, origin: &'static str)
        -> Result<DispatchAck, AdapterError>
    {
        let uuid = Uuid::new_v4().to_string();
        self.write(&ClaudeOutbound::Command {
            session_id: self.session_id.clone(), uuid: uuid.clone(), text: text.clone(),
        })?;
        self.settings_only = false;
        self.skills.pending = Some(Invocation {
            uuid: uuid.clone(), name: name.to_owned(), text: text.clone(),
            ticket: ticket.to_owned(), origin, step: Step::Sent,
        });
        let result = self.wait_for_expansion();
        self.skills.pending = None;
        match result {
            Ok(true) => {
                self.compaction.just_compacted = false;
                if matches!(self.images, Images::AwaitUser) { self.images = Images::AwaitInit; }
                let turn_id = self.begin_turn();
                if origin == "mcp" {
                    self.skills.prompts.track(op, &uuid, name, text);
                } else {
                    self.emit(ConversationEvent::MessageDone {
                        item_id: format!("{turn_id}:user"), turn_id, role: MessageRole::User, text,
                    });
                }
                Ok(op.ack(true, Some(uuid)))
            }
            Ok(false) => {
                if origin == "mcp" { self.skills.prompts.invalidate(); }
                self.withdraw_skills();
                Ok(op.ack(false, None))
            }
            Err(_) => {
                let error = adapter_error("delivery_unknown", "Claude skill delivery unconfirmed", false);
                self.terminal_error = Some(error.clone());
                Err(error)
            }
        }
    }

    fn wait_for_expansion(&mut self) -> Result<bool, AdapterError> {
        let deadline = Instant::now() + self.control_timeout;
        loop {
            match self.skills.pending.as_ref().map(|p| &p.step) {
                Some(Step::Expanded) => return Ok(true),
                Some(Step::Blocked) => return Ok(false),
                _ => {}
            }
            let wait = deadline.saturating_duration_since(Instant::now());
            if wait.is_zero() { return Err(AdapterError::unsupported("missing_skill_expansion")); }
            if let Some(line) = self.read(self.shutdown_signal.wait_slice(wait)?)?
                && let Some(frame) = self.decode(&line)
            {
                if matches!(&frame, ClaudeInbound::Result(_) | ClaudeInbound::Assistant(_) | ClaudeInbound::StreamEvent(_)) {
                    return Err(AdapterError::unsupported("missing_skill_expansion"));
                }
                self.route(frame)?;
            }
        }
    }


    pub(super) fn skill_guard(&mut self, request: &ControlRequest) -> Result<bool, AdapterError> {
        let callback = request.payload["callback_id"].as_str();
        if request.subtype != "hook_callback" || (callback != Some(EXPANSION_GUARD)
            && (callback != Some(PROMPT_GUARD) || self.skills.pending.is_none()))
        {
            return Ok(false);
        }
        let input = &request.payload["input"];
        let mut verify = None;
        let mut allowed = if let Some(call) = self.skills.pending.as_mut()
            && (if call.origin == "mcp" { self.skills.prompts.ticket(&call.name) == Some(call.ticket.as_str()) }
                else { self.skills.grants.get(&call.name).is_some_and(|grant| grant.ticket == call.ticket) })
            && !self.writes_revoked && !self.shutdown_signal.requested()
            && self.permission.is_some() && self.permission == claude_permission(input, "permission_mode")
            && input["session_id"] == self.session_id && input["prompt"] == call.text
            && input["cwd"].as_str().is_some_and(|s| skill_file::same_path(&self.spec.cwd, s))
            && let Some(prompt) = input["prompt_id"].as_str().filter(|v| !v.is_empty() && v.len() <= 128)
        {
            match (&call.step, callback, input["hook_event_name"].as_str()) {
                (Step::Started, Some(PROMPT_GUARD), Some("UserPromptSubmit")) => {
                    call.step = Step::Submitted(prompt.to_owned());
                    true
                }
                (Step::Submitted(first), Some(EXPANSION_GUARD), Some("UserPromptExpansion"))
                    if first == prompt
                    && input["expansion_type"] == if call.origin == "mcp" { "mcp_prompt" } else { "slash_command" }
                    && input["command_name"] == call.name
                    && input["command_source"] == call.origin
                    && input["command_args"] == call.text[1 + call.name.len()..].trim_start() => {
                    if call.origin == "mcp" {
                        call.step = Step::Verifying;
                        verify = Some((call.name.clone(), call.ticket.clone()));
                    } else {
                        call.step = Step::Expanded;
                    }
                    true
                }
                _ => false,
            }
        } else { false };
        if let Some((name, ticket)) = verify {
            let revision = self.grant_revision;
            allowed = self.prompt_endpoint_matches(&name, &ticket)? && revision == self.grant_revision
                && !self.writes_revoked && !self.shutdown_signal.requested()
                && self.skills.pending.as_ref().is_some_and(|call| matches!(call.step, Step::Verifying));
            if allowed && let Some(call) = &mut self.skills.pending { call.step = Step::Expanded; }
        }
        let response = if allowed { json!({}) } else {
            if let Some(call) = &mut self.skills.pending { call.step = Step::Blocked; }
            json!({"decision":"block","reason":"Skill source or selection changed"})
        };
        self.write(&ClaudeOutbound::ControlResponse {
            request_id: request.request_id.clone(), response: Ok(response),
        })?;
        Ok(true)
    }
}
