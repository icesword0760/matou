//! Thread goals are independent of the skill list. Each write is bound to a
//! previously displayed goal and verified with a fresh native read.
use super::*;
use crate::protocol::{GoalChoice, GoalPhase, GoalUsage, GoalView, OperationOutcome};

#[derive(Clone, PartialEq, Eq)]
struct Snapshot {
    created: Option<u64>,
    updated: Option<u64>,
    view: GoalView,
}

impl Snapshot {
    fn parse(thread: &str, raw: &Value) -> Option<Self> {
        let ticket = uuid::Uuid::new_v4().to_string();
        if raw.is_null() {
            return Some(Self {
                created: None,
                updated: None,
                view: GoalView {
                    ticket,
                    phase: GoalPhase::None,
                    objective: String::new(),
                    usage: GoalUsage::Tokens {
                        used: 0,
                        budget: None,
                    },
                },
            });
        }
        if raw["threadId"] != thread {
            return None;
        }
        let phase = match raw["status"].as_str()? {
            "active" => GoalPhase::Active,
            "paused" => GoalPhase::Paused,
            "complete" => GoalPhase::Complete,
            "blocked" => GoalPhase::Blocked,
            "usageLimited" => GoalPhase::UsageLimited,
            "budgetLimited" => GoalPhase::BudgetLimited,
            _ => return None,
        };
        let objective = raw["objective"].as_str()?;
        let used = raw["tokensUsed"].as_u64()?;
        let budget = match raw.get("tokenBudget")? {
            Value::Null => None,
            value => Some(value.as_u64().filter(|v| *v > 0 && *v <= i64::MAX as u64)?),
        };
        let created = raw["createdAt"].as_u64()?;
        let updated = raw["updatedAt"].as_u64()?;
        if updated < created
            || objective.trim().is_empty()
            || objective.len() > 64 * 1024
            || objective.contains('\0')
            || phase == GoalPhase::BudgetLimited && budget.is_none()
        {
            return None;
        }
        Some(Self {
            created: Some(created),
            updated: Some(updated),
            view: GoalView {
                ticket,
                phase,
                objective: objective.to_owned(),
                usage: GoalUsage::Tokens { used, budget },
            },
        })
    }

    fn same_target(&self, other: &Self) -> bool {
        let (GoalUsage::Tokens { budget: old, .. }, GoalUsage::Tokens { budget: new, .. }) =
            (self.view.usage, other.view.usage)
        else {
            return false;
        };
        self.created == other.created
            && self.view.phase == other.view.phase
            && self.view.objective == other.view.objective
            && old == new
            && (self.view.phase == GoalPhase::Active
                || self.updated == other.updated && self.view.usage == other.view.usage)
    }

    fn confirms(&self, next: &Self, choice: GoalChoice, objective: &str) -> bool {
        use GoalChoice::*;
        use GoalPhase::*;
        let (
            GoalUsage::Tokens {
                budget: before,
                used: prior,
            },
            GoalUsage::Tokens { budget, used },
        ) = (self.view.usage, next.view.usage)
        else {
            return false;
        };
        let phase = next.view.phase;
        if choice == Clear {
            return phase == None;
        }
        if let StartTokens(n) = choice {
            return next.view.objective == objective && phase == Active && budget == Some(n.into());
        }
        if self.created != next.created
            || used < prior
            || self.updated > next.updated
            || choice != Edit && next.view.objective != self.view.objective
        {
            return false;
        }
        match choice {
            Pause => phase == Paused && before == budget,
            Resume => phase == Active && before == budget,
            Edit => {
                next.view.objective == objective
                    && before == budget
                    && matches!(phase, Paused | BudgetLimited | UsageLimited | Blocked)
            }
            ExtendTokens => {
                budget == self.view.extended_token_budget()
                    && matches!(phase, Paused | BudgetLimited | UsageLimited | Blocked)
            }
            _ => false,
        }
    }
}

#[derive(Default)]
pub(super) struct Goals {
    pending: Option<RequestId>,
    state: Option<Snapshot>,
    applied: Option<(String, String, CheckedAction)>,
}

impl Goals {
    pub(super) fn view(&self) -> Option<&GoalView> {
        self.state.as_ref().map(|s| &s.view)
    }

    pub(super) fn awaiting(&self, id: &RequestId) -> bool {
        self.pending.as_ref() == Some(id)
    }

    pub(super) fn observe(&mut self, thread: &str, raw: Option<&Value>) {
        // A change notification supersedes any outstanding initial snapshot.
        self.pending = None;
        let next = raw.and_then(|value| Snapshot::parse(thread, value));
        self.state = next.map(|mut state| {
            if let Some(old) = &self.state
                && old.same_target(&state)
            {
                state.view.ticket.clone_from(&old.view.ticket);
            }
            state
        });
    }

    pub(super) fn result(&self, op: &CheckedOperation) -> OperationOutcome {
        if self.applied.as_ref().is_some_and(|(id, scope, action)| {
            id == op.op_id() && scope == op.source() && action == op.action()
        }) {
            OperationOutcome::Applied
        } else {
            OperationOutcome::Unknown
        }
    }
}

impl CodexAdapter {
    pub(super) fn probe_goal(&mut self, thread: &str) {
        self.goals.pending = self
            .request("thread/goal/get", json!({"threadId":thread}))
            .ok();
    }

    fn current_goal(&mut self, thread: &str) -> Option<Snapshot> {
        let reply = self
            .rpc(
                "thread/goal/get",
                json!({"threadId":thread}),
                self.control_timeout,
                "goal_read_timeout",
            )
            .ok();
        self.goals
            .observe(thread, reply.as_ref().and_then(|r| r.get("goal")));
        self.goals.state.clone()
    }

    pub(super) fn change_goal(
        &mut self,
        op: &CheckedOperation,
        live: &EventMeta,
        choice: GoalChoice,
        objective: &str,
    ) -> Result<DispatchAck, AdapterError> {
        use GoalChoice::*;
        let denied = || AdapterError::unsupported("Codex goal not available");
        let unknown = || {
            failure(
                DELIVERY_UNKNOWN,
                "Codex did not confirm the goal change",
                false,
            )
        };
        if self.managed.is_none()
            || !self.approval.available()
            || self.stream.reviewing()
            || self.skill_lease.is_some()
            || self.goals.view().is_none_or(|g| g.ticket != op.source())
            || self
                .goals
                .applied
                .as_ref()
                .is_some_and(|(id, _, _)| id == op.op_id())
        {
            return Err(denied());
        }
        let thread = live.session_id.as_str();
        let scope = self.material_scope();
        if matches!(choice, StartTokens(_) | Resume) && !self.verify_sandbox() {
            return Err(denied());
        }
        let old = self.current_goal(thread).ok_or_else(denied)?;
        let view = &old.view;
        if !view.allows(choice)
            || !self.approval.available()
            || self.material_scope() != scope
            || self.requests.has_pending()
            || self.stream.root.is_some() && choice != Pause
            || self.terminal_error.is_some()
            || self.shutdown_signal.requested()
            || self.stream.reviewing()
            || objective.len() > 16 * 1024
            || objective.contains('\0')
            || matches!(choice, StartTokens(_) | Edit) != !objective.trim().is_empty()
        {
            return Err(denied());
        }
        op.check_target(
            live,
            &view.ticket,
            &CheckedAction::SessionGoal {
                choice,
                objective: objective.into(),
            },
        )?;
        let mut params = json!({"threadId":thread, "origin":"user"});
        let mut method = "thread/goal/set";
        match choice {
            StartTokens(n) => {
                params["objective"] = json!(objective);
                params["status"] = json!("active");
                params["tokenBudget"] = json!(n);
            }
            Edit => {
                params["objective"] = json!(objective);
                params["status"] = json!("paused");
            }
            Pause => params["status"] = json!("paused"),
            Resume => params["status"] = json!("active"),
            ExtendTokens => {
                params["tokenBudget"] = json!(view.extended_token_budget().ok_or_else(denied)?);
                params["status"] = json!("paused");
            }
            Clear => method = "thread/goal/clear",
            Start(_) | Extend => return Err(denied()),
        }
        let result = self.rpc(method, params, self.control_timeout, DELIVERY_UNKNOWN);
        if let Err(error) = &result
            && error.code == "rpc_rejected"
        {
            return Err(denied());
        }
        let current = self.current_goal(thread).ok_or_else(unknown)?;
        let reply = result.map_err(|_| unknown())?;
        let confirmed = if choice == Clear {
            reply["cleared"] == true && current.view.phase == GoalPhase::None
        } else {
            reply.get("goal").and_then(|g| Snapshot::parse(thread, g)).is_some_and(|ack| {
                old.confirms(&ack, choice, objective)
                    && current.created == ack.created && current.updated >= ack.updated
                    && current.view.objective == ack.view.objective
                    && (old.confirms(&current, choice, objective)
                        || matches!(choice, StartTokens(_) | Resume) && matches!(current.view.phase,
                            GoalPhase::Complete | GoalPhase::BudgetLimited | GoalPhase::UsageLimited | GoalPhase::Blocked)
                            && matches!((ack.view.usage, current.view.usage),
                                (GoalUsage::Tokens { budget: a, .. }, GoalUsage::Tokens { budget: b, .. }) if a == b))
            })
        };
        if !confirmed || self.material_scope() != scope || !self.approval.available() {
            return Err(unknown());
        }
        self.goals.applied = Some((op.op_id().into(), op.source().into(), op.action().clone()));
        Ok(op.ack(true, Some(current.view.ticket)))
    }
}
