//! A goal can start new paid rounds. Parsing and binding its explicit
//! confirmation use the same state in the desktop and the card owner.
use super::{Binding, Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GoalPhase {
    None,
    Active,
    Inactive,
    Paused,
    Blocked,
    Complete,
    BudgetLimited,
    UsageLimited,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalView {
    pub ticket: String,
    pub phase: GoalPhase,
    pub objective: String,
    #[serde(flatten)]
    pub usage: GoalUsage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GoalUsage {
    /// The provider runs its own loop without a client-enforced budget.
    Native {
        can_query: bool,
    },
    Rounds {
        rounds: u32,
        limit: u32,
    },
    Tokens {
        used: u64,
        budget: Option<u64>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GoalChoice {
    StartNative,
    Read,
    Start(u8),
    Edit,
    Pause,
    Resume,
    Extend,
    Clear,
    StartTokens(u32),
    ExtendTokens,
}

/// Inline editing has its own buffer. It cannot consume an unrelated chat draft.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GoalDecision {
    Confirm(GoalChoice),
    /// Explicit goal-mode submission; the complete draft is objective text.
    NewObjective(GoalChoice),
    /// Explicit two-step quota increase followed by a separately checked resume.
    ExtendAndResume(GoalChoice),
    InlineEdit(String),
}

pub type GoalSubmit = GoalDecision;

/// A paid continuation requires a matched success receipt and fresh facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalRestartStage {
    ExitingPlan { applied: bool },
    Extending { previous_ticket: String, applied: bool },
    Resuming,
}

impl GoalRestartStage {
    pub fn mark_applied(&mut self) {
        match self {
            Self::ExitingPlan { applied } | Self::Extending { applied, .. } => *applied = true,
            Self::Resuming => {}
        }
    }
    pub fn ready_to_resume(&self, ticket: &str, plan_active: bool) -> bool {
        !plan_active && match self {
            Self::ExitingPlan { applied } => *applied,
            Self::Extending { previous_ticket, applied } => *applied && previous_ticket != ticket,
            Self::Resuming => false,
        }
    }
}

impl GoalChoice {
    pub fn independent_control(self) -> bool {
        matches!(self, Self::Pause | Self::Read)
    }

    pub fn restarts(self) -> bool {
        matches!(self, Self::Start(_) | Self::StartTokens(_) | Self::StartNative | Self::Resume)
    }
}

impl GoalDecision {
    pub fn choice(&self) -> GoalChoice {
        match self {
            Self::Confirm(c) | Self::NewObjective(c) | Self::ExtendAndResume(c) => *c,
            Self::InlineEdit(_) => GoalChoice::Edit,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalInput<'a> {
    View,
    New(&'a str),
    Edit(&'a str),
    Control(GoalChoice),
}

impl GoalView {
    pub(crate) fn native(ticket: String, can_query: bool) -> Self {
        Self {
            ticket,
            phase: GoalPhase::None,
            objective: String::new(),
            usage: GoalUsage::Native { can_query },
        }
    }

    pub fn token_goal(&self) -> bool {
        matches!(self.usage, GoalUsage::Tokens { .. })
    }

    pub fn extended_token_budget(&self) -> Option<u64> {
        let GoalUsage::Tokens {
            used,
            budget: Some(limit),
        } = self.usage
        else {
            return None;
        };
        // Codex may cross the budget in one step. Offer the displayed amount
        // above actual use so that the user can explicitly resume afterwards.
        used.max(limit)
            .checked_add(8_000)
            .filter(|n| *n <= i64::MAX as u64)
    }

    pub fn allows(&self, choice: GoalChoice) -> bool {
        use GoalChoice::*;
        use GoalPhase::*;
        let stopped = matches!(
            self.phase,
            Paused | Inactive | Blocked | BudgetLimited | UsageLimited
        );
        let (rounds, limit) = match self.usage {
            GoalUsage::Native { can_query } => {
                return match choice {
                    Read => can_query,
                    StartNative => {
                        matches!(self.phase, None | Complete)
                            || (self.phase == Inactive && self.objective.is_empty())
                    }
                    Clear => {
                        can_query
                            && matches!(self.phase, Active | Complete | Inactive)
                            && !self.objective.is_empty()
                    }
                    _ => false,
                };
            }
            GoalUsage::Rounds { rounds, limit } => (rounds, limit),
            GoalUsage::Tokens { used, budget } => {
                return match choice {
                    StartTokens(2_000 | 8_000 | 32_000) => self.phase == None,
                    Pause => self.phase == Active,
                    Resume => stopped && budget.is_none_or(|limit| used < limit),
                    Clear => stopped || self.phase == Complete,
                    Edit => stopped,
                    ExtendTokens => stopped && self.extended_token_budget().is_some(),
                    _ => false,
                };
            }
        };
        match choice {
            Start(1 | 3 | 10) => matches!(self.phase, None | Complete),
            Start(_) | StartTokens(_) | StartNative | Read | ExtendTokens => false,
            Pause => matches!(self.phase, Active | Inactive),
            Resume => stopped && rounds < limit,
            Clear => stopped || self.phase == Complete,
            Edit => stopped,
            Extend => stopped && rounds == limit && limit <= u32::MAX - 3,
        }
    }
}

impl Binding {
    pub fn goal_submit_input<'a>(&self, text: &'a str, submit: Option<&GoalSubmit>) -> Option<GoalInput<'a>> {
        if let Some(GoalSubmit::NewObjective(choice)) = submit {
            return (self.key.is_goal() && !self.follow_up && self.token.is_none()
                && matches!(choice, GoalChoice::Start(_) | GoalChoice::StartTokens(_) | GoalChoice::StartNative)
                && self.consume == (0..text.len()) && self.args == (0..text.len())
                && text.len() <= 16 * 1024 && !text.contains('\0') && !text.trim().is_empty())
                .then_some(GoalInput::New(text.trim()));
        }
        self.goal_input(text)
    }

    pub fn goal_input<'a>(&self, text: &'a str) -> Option<GoalInput<'a>> {
        use GoalChoice::*;
        if !self.key.is_goal() || self.follow_up {
            return None;
        }
        let start = if let Some(t) = &self.token {
            if text.get(t.clone()) != Some("/goal")
                || !text[..t.start].trim().is_empty()
                || text[t.end..].starts_with(|c: char| !c.is_whitespace())
            {
                return None;
            }
            t.end
        } else if self.consume == (0..0) && self.args == (0..0) {
            return Some(GoalInput::View);
        } else {
            0
        };
        let tail = text[start..].trim_start();
        if self.args != (text.len() - tail.len()..text.len())
            || self.consume != (0..text.len())
            || tail.len() > 16 * 1024
            || tail.contains('\0')
            || tail.lines().any(|line| line.trim_start().starts_with('/'))
        {
            return None;
        }
        let tail = tail.trim_end();
        if tail.is_empty() {
            return Some(GoalInput::View);
        }
        // An explicitly attached draft is always an objective, even if it
        // happens to be the single word "clear".
        if self.token.is_none() {
            return Some(GoalInput::New(tail));
        }
        let (verb, rest) = tail.split_once(char::is_whitespace).unwrap_or((tail, ""));
        let rest = rest.trim();
        match verb.to_ascii_lowercase().as_str() {
            "pause" if rest.is_empty() => Some(GoalInput::Control(Pause)),
            "resume" if rest.is_empty() => Some(GoalInput::Control(Resume)),
            "clear" if rest.is_empty() => Some(GoalInput::Control(Clear)),
            "edit" if !rest.is_empty() => Some(GoalInput::Edit(rest)),
            "pause" | "resume" | "clear" | "edit" | "status" | "show" | "stop" | "cancel" => None,
            _ => Some(GoalInput::New(tail)),
        }
    }
}

impl<'a> GoalInput<'a> {
    /// None is a refusal. Only create/edit carry an objective.
    pub fn confirm(self, view: &GoalView, choice: GoalChoice) -> Option<&'a str> {
        use GoalChoice::*;
        if !view.allows(choice) {
            return None;
        }
        match (self, choice) {
            (Self::New(text), Start(_) | StartTokens(_) | StartNative)
            | (Self::Edit(text), Edit) => Some(text),
            (Self::Control(expected), actual) if expected == actual => Some(""),
            (Self::View, Pause | Resume | Extend | ExtendTokens | Clear | Read) => Some(""),
            _ => None,
        }
    }
}

#[cfg(test)]
mod submit_tests {
    use super::*;
    use crate::protocol::Key;

    fn binding(text: &str, token: bool) -> Binding {
        Binding {
            key: Key { scope: 1, revision: 1, connection: 1, id: "dsh-goal".into(), source: "dsh-goal:1".into(), version: "fresh".into() },
            token: token.then_some(0..5),
            args: if token { 6..text.len() } else { 0..text.len() },
            consume: 0..text.len(), follow_up: false,
        }
    }

    #[test]
    fn explicit_new_objective_preserves_control_words() {
        for text in ["clear", "pause", "edit the deployment", "/goal resume"] {
            let b = binding(text, false);
            assert_eq!(b.goal_submit_input(text, Some(&GoalSubmit::NewObjective(GoalChoice::Start(3)))), Some(GoalInput::New(text)));
        }
    }

    #[test]
    fn typed_goal_commands_keep_their_control_semantics() {
        for (text, choice) in [("/goal clear", GoalChoice::Clear), ("/goal pause", GoalChoice::Pause), ("/goal resume", GoalChoice::Resume)] {
            assert_eq!(binding(text, true).goal_submit_input(text, None), Some(GoalInput::Control(choice)));
        }
    }

    #[test]
    fn explicit_objective_rejects_invalid_or_forged_start() {
        for text in ["", " \n ", "bad\0goal"] {
            assert!(binding(text, false).goal_submit_input(text, Some(&GoalSubmit::NewObjective(GoalChoice::Start(3)))).is_none());
        }
        let text = "x".repeat(16 * 1024 + 1);
        assert!(binding(&text, false).goal_submit_input(&text, Some(&GoalSubmit::NewObjective(GoalChoice::Start(3)))).is_none());
        assert!(binding("resume", false).goal_submit_input("resume", Some(&GoalSubmit::NewObjective(GoalChoice::Resume))).is_none());
    }

    #[test]
    fn only_pause_and_read_have_emergency_draft_exemption() {
        assert!(GoalChoice::Pause.independent_control());
        assert!(GoalChoice::Read.independent_control());
        for choice in [GoalChoice::Clear, GoalChoice::Edit, GoalChoice::Extend, GoalChoice::ExtendTokens, GoalChoice::Resume, GoalChoice::Start(3), GoalChoice::StartTokens(8_000), GoalChoice::StartNative] {
            assert!(!choice.independent_control());
        }
    }

    #[test]
    fn resumed_native_goal_without_objective_allows_starting_new_goal() {
        let mut resumed = GoalView::native("t1".into(), true);
        resumed.phase = GoalPhase::Inactive;
        assert!(
            resumed.allows(GoalChoice::StartNative),
            "resumed Claude session with no active objective must allow StartNative"
        );
        resumed.objective = "existing objective".into();
        assert!(
            !resumed.allows(GoalChoice::StartNative),
            "inactive native goal with an existing objective must not silently overwrite"
        );
        resumed.phase = GoalPhase::Active;
        assert!(!resumed.allows(GoalChoice::StartNative));
    }
}

#[cfg(test)]
mod restart_tests {
    use super::*;

    #[test]
    fn a06_plan_exit_waits_for_success_and_confirmed_off() {
        let mut stage = GoalRestartStage::ExitingPlan { applied: false };
        assert!(!stage.ready_to_resume("ticket", false));
        stage.mark_applied();
        assert!(!stage.ready_to_resume("ticket", true));
        assert!(stage.ready_to_resume("ticket", false));
    }

    #[test]
    fn a07_extension_success_requires_new_ticket_then_one_resume() {
        let mut stage = GoalRestartStage::Extending { previous_ticket: "old".into(), applied: false };
        assert!(!stage.ready_to_resume("new", false));
        stage.mark_applied();
        assert!(!stage.ready_to_resume("old", false));
        assert!(!stage.ready_to_resume("new", true));
        assert!(stage.ready_to_resume("new", false));
        stage = GoalRestartStage::Resuming;
        assert!(!stage.ready_to_resume("newer", false), "a failed or unknown resume cannot trigger another paid attempt");
    }
}
