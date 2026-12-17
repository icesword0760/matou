//! Bind local command output to the live SDK connection and the command UUID.
//! A generic success, a model reply, or a replay never changes the goal bar.
use super::*;
use crate::protocol::{
    CommandSource, Discovery, GoalChoice, GoalPhase, GoalView, OperationOutcome,
};

#[derive(Default)]
pub(super) struct Local {
    supported: bool,
    rename: Option<String>,
    enabled: bool,
    view: Option<GoalView>,
    pending: Option<Pending>,
    receipt: Option<(String, OperationOutcome)>,
}

struct Pending {
    command: String,
    operation: String,
    purpose: Purpose,
    expected: String,
    state: Step,
}
#[derive(PartialEq, Eq)]
enum Purpose {
    Goal(GoalChoice),
    Rename,
}
#[derive(PartialEq, Eq)]
enum Step {
    Sent,
    Queued,
    Started,
    Invalid,
}

impl Local {
    pub(super) fn initialize(&mut self, reply: &Value, resuming: bool) {
        self.supported =
            reply["hooks_applied"] == true && reply["hook_on_failure_supported"] == true;
        let mut view = GoalView::native(request_id(), true);
        if resuming {
            view.phase = GoalPhase::Inactive;
        }
        self.view = Some(view);
    }
    pub(super) fn changed(&mut self, commands: &Value) {
        self.rename =
            (self.supported && compact::builtin(commands, "rename").is_some()).then(request_id);
        self.enabled = self.supported && compact::builtin(commands, "goal").is_some();
        if let Some(v) = &mut self.view {
            v.ticket = request_id();
        }
    }
    pub(super) fn lifecycle(&mut self, f: &Value) {
        let Some(q) = self
            .pending
            .as_mut()
            .filter(|p| f["command_uuid"] == p.command)
        else {
            return;
        };
        q.state = match (&q.state, f["state"].as_str()) {
            (Step::Sent, Some("queued")) => Step::Queued,
            (Step::Queued, Some("started")) => Step::Started,
            _ => Step::Invalid,
        };
    }
    pub(super) fn running(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn outcome(&self, op: &CheckedOperation) -> Option<OperationOutcome> {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.operation == op.op_id())
        {
            return None;
        }
        Some(
            self.receipt
                .as_ref()
                .filter(|(id, _)| id == op.op_id())
                .map_or(OperationOutcome::Unknown, |(_, out)| *out),
        )
    }
    pub(super) fn finish(&mut self) {
        if let Some(p) = self.pending.take() {
            self.receipt = Some((p.operation, OperationOutcome::Unknown));
        }
    }
    // Only goal creation triggers UserPromptSubmit in this SDK. It must be
    // the exact objective the user confirmed, on this connection and project.
    pub(super) fn admits(&self, input: &Value, cwd: &std::path::Path) -> bool {
        self.enabled
            && self.pending.as_ref().is_some_and(|p| {
                p.state == Step::Started
                    && p.purpose == Purpose::Goal(GoalChoice::StartNative)
                    && input["prompt"] == format!("/goal {}", p.expected)
                    && input["cwd"]
                        .as_str()
                        .is_some_and(|d| crate::conversation::skill_file::same_path(cwd, d))
            })
    }
    pub(super) fn block(&mut self) {
        if let Some(p) = self.pending.take() {
            self.receipt = Some((p.operation, OperationOutcome::Rejected));
        }
    }
}

fn read_goal(choice: GoalChoice, expected: &str, response: &str) -> Option<(GoalPhase, String)> {
    use GoalChoice::*;
    match choice {
        StartNative if response.strip_prefix("Goal set: ") == Some(expected) => {
            Some((GoalPhase::Active, expected.into()))
        }
        Read if response.starts_with("No goal set.") => Some((GoalPhase::None, String::new())),
        Read if response.starts_with("Goal active: ") => {
            let text = response.strip_prefix("Goal active: ")?.trim();
            let objective = text.strip_suffix(" (not yet evaluated)").unwrap_or(text);
            (!objective.is_empty() && objective.len() <= 16 * 1024)
                .then(|| (GoalPhase::Active, objective.into()))
        }
        Clear if response.strip_prefix("Goal cleared: ") == Some(expected) => {
            Some((GoalPhase::None, String::new()))
        }
        _ => None,
    }
}

impl ClaudeAdapter {
    pub(super) fn expose_local(&mut self) {
        // Keep the same Arc until the grant or the readback really changes.
        for (name, grant) in [
            (
                "rename",
                self.local
                    .rename
                    .as_ref()
                    .map(|ticket| CommandSource::ClaudeRename {
                        ticket: ticket.clone(),
                    }),
            ),
            (
                "goal",
                self.local
                    .view
                    .as_ref()
                    .filter(|_| self.local.enabled)
                    .cloned()
                    .map(CommandSource::NativeGoal),
            ),
        ] {
            let Some(Discovery::Ready(rows)) = self.discovery.as_deref() else {
                return;
            };
            let mut candidates = rows.iter().enumerate().filter(|(_, e)| e.name == name);
            let Some((i, row)) = candidates.next() else {
                continue;
            };
            if row.skill_ticket.is_some()
                || !matches!(
                    &row.source,
                    CommandSource::Session
                        | CommandSource::ClaudeRename { .. }
                        | CommandSource::NativeGoal(_)
                )
            {
                continue;
            }
            let expected = grant
                .filter(|_| candidates.next().is_none())
                .unwrap_or(CommandSource::Session);
            if row.source != expected
                && let Some(Discovery::Ready(entries)) =
                    self.discovery.as_mut().map(std::sync::Arc::make_mut)
            {
                entries[i].source = expected;
            }
        }
    }
    pub(super) fn start_title(
        &mut self,
        op: &CheckedOperation,
        title: &str,
    ) -> Result<DispatchAck, AdapterError> {
        let denied = || AdapterError::unsupported("Claude rename");
        let ticket = self.local.rename.as_ref().ok_or_else(denied)?;
        op.check_target(
            &self.live_meta(),
            ticket,
            &CheckedAction::ClaudeRename(title.into()),
        )?;
        if self.local.running()
            || self.permission_fact().is_none()
            || !matches!(self.discovery.as_deref(),Some(Discovery::Ready(rows))
            if rows.iter().filter(|i|i.name=="rename").map(|i|&i.source).eq([&CommandSource::ClaudeRename{ticket:ticket.clone()}]))
        {
            return Err(denied());
        }
        self.local_command(
            op,
            Purpose::Rename,
            title.into(),
            format!("/rename {title}"),
        )
    }
    pub(super) fn start_goal(
        &mut self,
        op: &CheckedOperation,
        choice: GoalChoice,
        objective: &str,
    ) -> Result<DispatchAck, AdapterError> {
        let denied = || AdapterError::unsupported("Claude goal");
        let view = self.local.view.as_ref().ok_or_else(denied)?;
        op.check_target(
            &self.live_meta(),
            &view.ticket,
            &CheckedAction::SessionGoal {
                choice,
                objective: objective.into(),
            },
        )?;
        if !self.local.enabled
            || self.local.running()
            || self.permission_fact().is_none()
            || !view.allows(choice)
            || !matches!(self.discovery.as_deref(),Some(Discovery::Ready(rows))
                if rows.iter().filter(|i|i.name=="goal").map(|i|&i.source).eq([&CommandSource::NativeGoal(view.clone())]))
        {
            return Err(denied());
        }
        let text = match choice {
            GoalChoice::Read => "/goal".to_string(),
            GoalChoice::Clear => "/goal clear".into(),
            GoalChoice::StartNative => format!("/goal {objective}"),
            _ => return Err(denied()),
        };
        let expected = if choice == GoalChoice::Clear {
            view.objective.clone()
        } else {
            objective.into()
        };
        self.local_command(op, Purpose::Goal(choice), expected, text)
    }

    fn local_command(
        &mut self,
        op: &CheckedOperation,
        purpose: Purpose,
        expected: String,
        text: String,
    ) -> Result<DispatchAck, AdapterError> {
        let command = Uuid::new_v4().to_string();
        self.write(&ClaudeOutbound::Command {
            session_id: self.session_id.clone(),
            uuid: command.clone(),
            text,
        })?;
        self.local.pending = Some(Pending {
            command: command.clone(),
            operation: op.op_id().into(),
            purpose,
            expected,
            state: Step::Sent,
        });
        self.begin_turn();
        Ok(op.ack(true, Some(command)))
    }
    pub(super) fn observe_local(&mut self, f: &Value) {
        if f["isReplay"] == true
            || f["isSidechain"] == true
            || !f["parent_tool_use_id"].is_null()
            || f["session_id"] != self.session_id
        {
            return;
        }
        let Some(p) = self.local.pending.take() else {
            return;
        };
        let output = f["local_command_source"]
            .as_str()
            .and_then(|s| s.strip_prefix("<local-command-stdout>"))
            .and_then(|s| s.strip_suffix("</local-command-stdout>"));
        let content = f["message"]["content"]
            .as_array()
            .filter(|a| a.len() == 1)
            .and_then(|a| a[0]["text"].as_str());
        let mut outcome = OperationOutcome::Unknown;
        if p.state == Step::Started
            && let Some(s) = output.filter(|s| Some(*s) == content)
        {
            if p.purpose == Purpose::Rename
                && self.local.rename.is_some()
                && s.strip_prefix("Session renamed to: ") == Some(&p.expected)
            {
                outcome = OperationOutcome::Applied;
            } else if self.local.enabled
                && let Purpose::Goal(choice) = p.purpose
                && let Some((phase, objective)) = read_goal(choice, &p.expected, s)
            {
                let mut next = GoalView::native(request_id(), true);
                next.phase = phase;
                next.objective = objective;
                self.local.view = Some(next);
                self.expose_local();
                outcome = OperationOutcome::Applied;
                if choice == GoalChoice::StartNative
                    && let Some(turn_id) = self.turn_id.clone()
                {
                    self.settings_only = false;
                    self.compaction.just_compacted = false;
                    self.emit(ConversationEvent::MessageDone {
                        item_id: format!("{turn_id}:user"),
                        turn_id,
                        role: MessageRole::User,
                        text: format!("/goal {}", p.expected),
                    });
                }
            } else if s.starts_with("Error:") || s.contains("hooks are restricted") {
                outcome = OperationOutcome::Rejected;
            }
        }
        self.local.receipt = Some((p.operation, outcome));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_an_exact_goal_receipt_confirms_that_objective() {
        use GoalChoice::*;
        assert!(read_goal(StartNative, "blue", "Goal set: green").is_none());
        assert!(read_goal(Clear, "blue", "Goal active: blue").is_none());
        assert!(read_goal(Read, "", "Goal set: blue").is_none());
        assert_eq!(
            read_goal(StartNative, "blue", "Goal set: blue"),
            Some((GoalPhase::Active, "blue".into()))
        );
        assert_eq!(
            read_goal(Read, "", "Goal active: blue (not yet evaluated)"),
            Some((GoalPhase::Active, "blue".into()))
        );
        assert_eq!(
            read_goal(Clear, "blue", "Goal cleared: blue"),
            Some((GoalPhase::None, String::new()))
        );
    }
}
