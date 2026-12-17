//! Claude recognizes built-in /compact before UserPromptSubmit. A changed
//! resolver that treats it as a prompt (including a project command) must
//! pass that hook first. Both halves of this contract are required.
use super::*;
use super::super::protocol::{ControlRequest, PROMPT_GUARD};
use crate::protocol::OperationOutcome;

#[derive(Default)]
pub(super) struct Compaction {
    allowed: bool,
    pub(super) just_compacted: bool,
    pending: Option<Pending>,
    receipt: Option<(String, OperationOutcome)>,
}

struct Pending {
    operation: String,
    command: String,
    step: Step,
}

#[derive(PartialEq, Eq)]
enum Step {
    Sent, Queued, Started, Compacting, Summarized, Boundary, Blocked, Failed, Uncertain,
}

pub(super) fn visible(cmd: &Value) -> bool {
    cmd.get("userInvocable").is_none_or(|v| v == true)
        && cmd.get("user_invocable").is_none_or(|v| v == true)
        && cmd.get("isHidden").is_none_or(|v| v == false)
        && cmd.get("hidden").is_none_or(|v| v == false)
        && cmd.get("enabled").is_none_or(|v| v == true)
}

pub(super) fn builtin<'a>(commands: &'a Value, name: &str) -> Option<&'a Value> {
    let rows = commands.as_array()?;
    let mut hits = rows.iter().filter(|cmd| {
        cmd["name"] == name || cmd["aliases"].as_array()
            .is_some_and(|aliases| aliases.iter().any(|alias| alias == name))
    });
    let cmd = hits.next()?;
    (cmd["name"] == name && cmd["builtin"] == true && visible(cmd) && hits.next().is_none()).then_some(cmd)
}

impl Compaction {
    pub(super) fn commands_changed(&mut self, commands: &Value) {
        self.allowed &= builtin(commands, "compact").is_some();
    }
    pub(super) fn initialize(&mut self, reply: &Value) {
        self.allowed = reply["hooks_applied"] == true && reply["hook_on_failure_supported"] == true
            && builtin(&reply["commands"], "compact").is_some();
    }

    pub(super) fn lifecycle(&mut self, frame: &Value) {
        let Some(pending) = &mut self.pending else { return };
        if frame["command_uuid"] != pending.command { return }
        pending.step = match frame["state"].as_str() {
            Some("queued") if pending.step == Step::Sent => Step::Queued,
            Some("started") if pending.step == Step::Queued => Step::Started,
            _ => Step::Uncertain,
        };
    }

    pub(super) fn system(&mut self, frame: &Value) {
        // A revoked grant cannot be resurrected by a late announcement.
        match frame["subtype"].as_str() {
            Some("commands_changed") => self.commands_changed(&frame["commands"]),
            Some("init") => {
                if let Some(names) = frame.get("slash_commands") {
                    self.allowed &= names.as_array().is_some_and(|rows|
                        rows.iter().filter(|n| *n == "compact").count() == 1);
                }
            }
            _ => {}
        }
        let Some(pending) = &mut self.pending else { return };
        pending.step = match frame["subtype"].as_str() {
            Some("status") if frame["status"] == "compacting" && pending.step == Step::Started =>
                Step::Compacting,
            Some("status") if frame["compact_result"] == "failed" => Step::Failed,
            Some("status") if frame["compact_result"] == "success" && pending.step == Step::Compacting =>
                Step::Summarized,
            Some("compact_boundary") if frame["compact_metadata"]["trigger"] == "manual"
                && pending.step == Step::Summarized => Step::Boundary,
            Some("compact_boundary") => Step::Uncertain,
            _ => return,
        };
    }

    pub(super) fn finish(&mut self, frame: &Value, session: &str, interrupted: bool) -> bool {
        let Some(pending) = self.pending.take() else { return false };
        use OperationOutcome::*;
        let result = if frame["session_id"] != session || frame["isReplay"] == true {
            Unknown
        } else if interrupted && pending.step != Step::Boundary {
            CompactionInterrupted
        } else if pending.step == Step::Blocked || frame["is_error"] == true {
            Rejected
        } else if frame["subtype"] != "success" || frame["is_error"] != false || frame["num_turns"] != 0 {
            Unknown
        } else {
            match pending.step {
                Step::Boundary => Applied,
                Step::Started | Step::Failed if matches!(frame["result"].as_str(),
                    Some("Error: No messages to compact" | "Not enough messages to compact.")) => NoHistory,
                Step::Failed => Rejected,
                _ => Unknown,
            }
        };
        self.just_compacted = matches!(result, Applied | NoHistory);
        self.receipt = Some((pending.operation, result));
        result == Applied
    }

    pub(super) fn outcome(&self, op: &CheckedOperation) -> Option<OperationOutcome> {
        if self.pending.as_ref().is_some_and(|p| p.operation == op.op_id()) { return None; }
        Some(self.receipt.as_ref().filter(|(id,_)| id == op.op_id())
            .map(|(_,result)| *result).unwrap_or(OperationOutcome::Unknown))
    }

    pub(super) fn available(&self) -> bool { self.allowed }
    pub(super) fn running(&self) -> bool { self.pending.is_some() }
}

impl ClaudeAdapter {
    pub(super) fn start_compact(&mut self, op: &CheckedOperation, summary: &Option<String>)
        -> Result<DispatchAck, AdapterError>
    {
        if op.source() != "claude/compact" || !self.supports_compact() || self.compaction.pending.is_some()
            || self.compaction.receipt.as_ref().is_some_and(|(id, _)| id == op.op_id())
        {
            return Err(AdapterError::unsupported("claude_compact"));
        }
        if self.settings_only || self.compaction.just_compacted {
            return Err(adapter_error("no_history", "No new context to compact", false));
        }
        let command = Uuid::new_v4().to_string();
        self.write(&ClaudeOutbound::Command {
            session_id: self.session_id.clone(), uuid: command.clone(),
            text: summary.as_ref().map_or_else(|| "/compact".to_owned(), |s| format!("/compact {s}")),
        })?;
        self.compaction.pending = Some(Pending {
            operation: op.op_id().into(), command: command.clone(), step: Step::Sent,
        });
        self.begin_turn();
        Ok(op.ack(true, Some(command)))
    }

    pub(super) fn guard_prompt(&mut self, request: &ControlRequest) -> Result<bool, AdapterError> {
        if request.subtype != "hook_callback" || request.payload["callback_id"] != PROMPT_GUARD {
            return Ok(false);
        }
        let input = &request.payload["input"];
        let response = if self.compaction.pending.is_some()
            || self.local.running() && !self.local.admits(input, &self.spec.cwd)
            || input["hook_event_name"] != "UserPromptSubmit"
            || input["session_id"] != self.session_id
            || input["prompt"].as_str().is_some_and(|p| p.split_whitespace().next() == Some("/compact"))
        {
            if let Some(pending) = &mut self.compaction.pending { pending.step = Step::Blocked; }
            self.local.block();
            json!({"decision":"block","reason":"Matou expected a built-in command"})
        } else {
            json!({})
        };
        self.write(&ClaudeOutbound::ControlResponse {
            request_id: request.request_id.clone(), response: Ok(response),
        })?;
        Ok(true)
    }
}
