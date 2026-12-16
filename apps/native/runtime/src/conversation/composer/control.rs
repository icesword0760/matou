//! Runtime-only contract. The transport must attest atomic turn binding before
//! any busy action can be offered. No local queue or fallback to NewTurn.
#![allow(dead_code)] // consumed by the shared protocol integration
use super::{
    handoff::{self, Evidence::Known, *},
    operation::Progress,
};
use crate::conversation::{SendDestination, SendIntent};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Capabilities {
    pub steer: bool,
    pub queue: bool,
    pub stop: bool,
}
impl Capabilities {
    pub fn route(
        self,
        action: &ControlAction,
        generation: u64,
        live: Option<&str>,
    ) -> Option<Dispatch> {
        match action {
            ControlAction::Submit {
                intent,
                expected_turn,
                ..
            } if self.permits(*intent, expected_turn.as_deref(), live) => {
                Some(Dispatch::Send(*intent))
            }
            ControlAction::Stop {
                generation: g,
                expected_turn,
                ..
            } if self.stop
                && *g == generation
                && !expected_turn.trim().is_empty()
                && live == Some(expected_turn.as_str()) =>
            {
                Some(Dispatch::Stop)
            }
            _ => None,
        }
    }
    fn permits(self, intent: SendIntent, expected: Option<&str>, live: Option<&str>) -> bool {
        if expected != live {
            return false;
        }
        match intent {
            SendIntent::NewTurn => live.is_none(),
            SendIntent::SteerCurrent => self.steer && live.is_some_and(|t| !t.trim().is_empty()),
            SendIntent::QueueNext => self.queue && live.is_some_and(|t| !t.trim().is_empty()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dispatch {
    Send(SendIntent),
    Stop,
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ControlAction {
    Submit {
        op_id: String,
        generation: String,
        version: u64,
        intent: SendIntent,
        expected_turn: Option<String>,
    },
    Stop {
        op_id: String,
        generation: u64,
        expected_turn: String,
    },
}
impl ControlAction {
    pub fn id(&self) -> &str {
        match self {
            Self::Submit { op_id, .. } | Self::Stop { op_id, .. } => op_id,
        }
    }
}
pub(crate) enum ControlFact {
    Activity(HandoffSnapshot),
    /// Authoritative per-request lookup, never inferred from a generic turn end.
    CheckedDelivery {
        session: String,
        generation: u64,
        op_id: String,
        delivered: bool,
    },
    Delivery {
        session: String,
        generation: u64,
        op_id: String,
        destination: SendDestination,
        accepted: bool,
    },
}
#[derive(Clone)]
pub(crate) struct Outcome {
    pub action: ControlAction,
    pub progress: Progress,
    pub destination: Option<SendDestination>,
}
pub(crate) struct ControlState {
    pub generation: u64,
    pub activity: Option<HandoffSnapshot>,
    pub capabilities: Capabilities,
    pub blocked: Option<crate::owner::ConversationFault>,
    pub operations: Vec<Outcome>,
    pub frozen: bool,
    pub retained: Vec<String>,
    pub completed: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    Pause(String),
    Withdraw(String),
    Stop(String),
}
impl Step {
    fn receipt(&self) -> Receipt<'_> {
        match self {
            Self::Pause(id) => Receipt::Paused(id),
            Self::Withdraw(id) => Receipt::Withdrawn(id),
            Self::Stop(id) => Receipt::Stopped(id),
        }
    }
}

/// A frozen checklist inside the existing switch, never a second launcher.
/// Every record requires a fresh readback AND the corresponding business proof.
pub(crate) struct ControlSwitch {
    source: HandoffSnapshot,
    live: HandoffSnapshot,
    target: LaunchGuarantees,
    confirmation: Option<Confirmation>,
    done: Vec<Step>,
    failed: bool,
    ticket: Option<VerifiedLaunch>,
    verified: bool,
}
impl ControlSwitch {
    pub fn begin(
        source: &HandoffSnapshot,
        plan: &LaunchGuarantees,
        confirmation: Option<Confirmation>,
    ) -> Option<Self> {
        match handoff::preflight(source, plan) {
            Gate::Allow if confirmation.is_none() => {}
            Gate::Confirm if confirmation.as_ref()?.matches(source, plan) => {}
            _ => return None,
        }
        Some(Self {
            source: source.clone(),
            live: source.clone(),
            target: plan.clone(),
            confirmation,
            done: vec![],
            failed: false,
            ticket: None,
            verified: false,
        })
    }
    pub fn next(&self) -> Option<Step> {
        if self.failed || self.released() {
            return None;
        }
        if let Known(Some(id)) = &self.live.goal {
            return Some(Step::Pause(id.clone()));
        }
        if let Known(q) = &self.live.queue
            && let Some(id) = q.first()
        {
            return Some(Step::Withdraw(id.clone()));
        }
        if let Known(Some(id)) = &self.live.turn {
            return Some(Step::Stop(id.clone()));
        }
        None
    }
    pub fn abort(&mut self) {
        self.failed = true;
    }
    pub fn record(&mut self, proof: Step, observed: &HandoffSnapshot) -> bool {
        if self.next().as_ref() != Some(&proof) {
            self.abort();
            return false;
        }
        let mut expected = self.live.clone();
        match &proof {
            Step::Pause(_) => expected.goal = Known(None),
            Step::Withdraw(_) => {
                if let Known(q) = &mut expected.queue {
                    q.remove(0);
                }
            }
            Step::Stop(_) => expected.turn = Known(None),
        }
        if &expected != observed {
            self.abort();
            return false;
        }
        self.live = expected;
        self.done.push(proof);
        true
    }
    pub fn completed(&self) -> &[Step] {
        &self.done
    }
    pub fn activity(&self) -> &HandoffSnapshot {
        &self.live
    }
    pub fn retained(&self) -> Vec<&str> {
        handoff::retained(
            &self.source,
            &self.done.iter().map(Step::receipt).collect::<Vec<_>>(),
        )
    }
    pub fn released(&self) -> bool {
        self.ticket.is_some() || self.verified
    }
    pub fn release(&mut self, observed: &HandoffSnapshot, released: bool) -> Option<()> {
        if self.failed || self.released() {
            return None;
        }
        if observed != &self.live {
            self.abort();
            return None;
        }
        let ticket = handoff::issue(
            &self.source,
            &self.target,
            self.confirmation.as_ref(),
            &self.done.iter().map(Step::receipt).collect::<Vec<_>>(),
            released,
        )?;
        self.ticket = Some(ticket);
        Some(())
    }
    pub fn verify(&mut self, actual: &LaunchGuarantees) -> Gate {
        if self.failed {
            return Gate::Block;
        }
        let Some(ticket) = self.ticket.as_ref() else {
            return Gate::Block;
        };
        let result = handoff::verify_launch(ticket, actual);
        if result == Gate::Allow {
            self.verified = true
        } else {
            self.abort()
        }
        result
    }
    pub fn admit(&self, observed: &HandoffSnapshot, accepted: Option<&HandoffSnapshot>) -> Gate {
        if self.failed
            || !self.verified
            || handoff::admit_target(&self.source, observed) == Gate::Block
        {
            return Gate::Block;
        }
        match handoff::admit_target(&self.target.target, observed) {
            Gate::Confirm if accepted == Some(observed) => Gate::Allow,
            gate => gate,
        }
    }
}
