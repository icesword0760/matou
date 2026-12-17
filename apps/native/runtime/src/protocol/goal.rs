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
    InlineEdit(String),
}

impl GoalDecision {
    pub fn choice(&self) -> GoalChoice {
        match self {
            Self::Confirm(c) => *c,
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
                    StartNative => self.phase == None,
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
