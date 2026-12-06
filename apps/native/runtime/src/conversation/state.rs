use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum EngineState {
    Starting,
    Ready {
        idle: bool,
        root_running: bool,
        waiting: bool,
        background_tasks: usize,
    },
    Stopping,
    Stopped,
    Switching,
    Recovering,
    StopUnconfirmed,
    RecoveryFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineTransition {
    Started,
    TurnStarted,
    TurnEnded,
    ApprovalPending,
    ApprovalAnswered,
    BackgroundTaskStarted,
    BackgroundTaskEnded,
    StopRequested,
    StopConfirmed,
    StopTimedOut,
    SwitchStarted,
    ResumeStarted,
    ResumeSucceeded,
    ResumeFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionError {
    pub from: EngineState,
    pub action: EngineTransition,
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cannot apply {:?} in {:?}", self.action, self.from)
    }
}

impl std::error::Error for TransitionError {}

#[derive(Debug)]
pub struct EngineStateMachine {
    state: EngineState,
    generation: u64,
    waiting_requests: usize,
}

impl Default for EngineStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl EngineStateMachine {
    pub fn new() -> Self {
        Self {
            state: EngineState::Starting,
            generation: 0,
            waiting_requests: 0,
        }
    }

    pub fn state(&self) -> &EngineState {
        &self.state
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn bump_generation(&mut self) -> u64 {
        self.generation = self
            .generation
            .checked_add(1)
            .expect("generation exhausted");
        self.generation
    }

    pub(super) fn begin_run(&mut self, generation: u64) {
        *self = Self {
            generation,
            ..Self::new()
        };
    }

    pub fn apply(&mut self, action: EngineTransition) -> Result<(), TransitionError> {
        use EngineState::*;
        use EngineTransition::*;

        let next = match (self.state, action) {
            (Starting, Started) | (Recovering, ResumeSucceeded) => Self::ready(false, 0, 0),
            (Starting | Ready { .. } | Recovering | StopUnconfirmed, StopRequested) => {
                self.waiting_requests = 0;
                Stopping
            }
            (Stopping | StopUnconfirmed, StopConfirmed) => Stopped,
            (Stopping, StopTimedOut) => StopUnconfirmed,
            (Stopped, SwitchStarted) => Switching,
            (Stopped | Switching | RecoveryFailed, ResumeStarted) => Recovering,
            (Recovering, ResumeFailed) => RecoveryFailed,
            (
                Ready {
                    root_running,
                    background_tasks,
                    ..
                },
                _,
            ) => self.update_ready(action, root_running, background_tasks)?,
            _ => {
                return Err(TransitionError {
                    from: self.state,
                    action,
                });
            }
        };
        self.state = next;
        Ok(())
    }

    fn update_ready(
        &mut self,
        action: EngineTransition,
        mut root_running: bool,
        mut background_tasks: usize,
    ) -> Result<EngineState, TransitionError> {
        use EngineTransition::*;

        match action {
            TurnStarted if !root_running => root_running = true,
            TurnEnded if root_running => root_running = false,
            ApprovalPending => self.waiting_requests += 1,
            ApprovalAnswered if self.waiting_requests > 0 => self.waiting_requests -= 1,
            BackgroundTaskStarted => background_tasks += 1,
            BackgroundTaskEnded if background_tasks > 0 => background_tasks -= 1,
            _ => {
                return Err(TransitionError {
                    from: self.state,
                    action,
                });
            }
        }
        Ok(Self::ready(
            root_running,
            self.waiting_requests,
            background_tasks,
        ))
    }

    fn ready(root_running: bool, waiting_requests: usize, background_tasks: usize) -> EngineState {
        EngineState::Ready {
            idle: !root_running && waiting_requests == 0 && background_tasks == 0,
            root_running,
            waiting: waiting_requests != 0,
            background_tasks,
        }
    }
}
