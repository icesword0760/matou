use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ApprovalOption, EventMeta, Question, RequestOutcome};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PendingRequest {
    pub request_id: String,
    pub meta: EventMeta,
    pub kind: RequestKind,
    pub state: RequestState,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum RequestKind {
    Approval {
        tool: String,
        input: Value,
        options: Vec<ApprovalOption>,
    },
    Question {
        questions: Vec<Question>,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum RequestState {
    Pending,
    Responding,
    Acknowledged,
    Cancelled,
    Expired,
    DeliveryUnknown,
}

impl RequestState {
    fn is_open(self) -> bool {
        matches!(
            self,
            Self::Pending | Self::Responding | Self::DeliveryUnknown
        )
    }
}

impl From<RequestOutcome> for RequestState {
    fn from(outcome: RequestOutcome) -> Self {
        match outcome {
            RequestOutcome::Answered => Self::Acknowledged,
            RequestOutcome::Cancelled => Self::Cancelled,
            RequestOutcome::Expired => Self::Expired,
            RequestOutcome::DeliveryUnknown => Self::DeliveryUnknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestError {
    Duplicate,
    Unknown,
    StaleGeneration,
    NotPending,
    AlreadyResponding,
}

/// Requests for one card. Previous generations retain their status for readback.
#[derive(Debug, Default)]
pub struct RequestRegistry {
    requests: BTreeMap<String, BTreeMap<u64, PendingRequest>>,
}

impl RequestRegistry {
    pub fn insert(&mut self, request: PendingRequest) -> Result<(), RequestError> {
        let generation = request.meta.generation;
        let generations = self.requests.entry(request.request_id.clone()).or_default();
        if let Some(mut latest) = generations.last_entry() {
            if *latest.key() == generation {
                return Err(RequestError::Duplicate);
            }
            if *latest.key() > generation {
                return Err(RequestError::StaleGeneration);
            }
            latest.get_mut().state = RequestState::Expired;
        }
        generations.insert(generation, request);
        Ok(())
    }

    pub fn begin_response(
        &mut self,
        request_id: &str,
        meta: &EventMeta,
    ) -> Result<(), RequestError> {
        let request = self.current_mut(request_id, meta)?;
        match request.state {
            RequestState::Pending => {
                request.state = RequestState::Responding;
                Ok(())
            }
            RequestState::Responding => Err(RequestError::AlreadyResponding),
            _ => Err(RequestError::NotPending),
        }
    }

    pub fn acknowledge(&mut self, request_id: &str, meta: &EventMeta) -> Result<(), RequestError> {
        self.finish_response(request_id, meta, RequestState::Acknowledged)
    }

    pub fn mark_delivery_unknown(
        &mut self,
        request_id: &str,
        meta: &EventMeta,
    ) -> Result<(), RequestError> {
        self.finish_response(request_id, meta, RequestState::DeliveryUnknown)
    }

    pub fn expire_generation(&mut self, generation: u64) -> Vec<String> {
        let mut expired = Vec::new();
        for (id, generations) in &mut self.requests {
            if let Some(request) = generations.get_mut(&generation) {
                if request.state.is_open() {
                    request.state = RequestState::Expired;
                    expired.push(id.clone());
                }
            }
        }
        expired
    }

    pub fn state(&self, request_id: &str, generation: u64) -> Option<RequestState> {
        Some(self.requests.get(request_id)?.get(&generation)?.state)
    }

    pub fn pending(&self) -> Vec<&PendingRequest> {
        self.requests
            .values()
            .filter_map(|generations| generations.last_key_value().map(|(_, request)| request))
            .filter(|request| request.state == RequestState::Pending)
            .collect()
    }

    pub(super) fn open_requests_in_generation(
        &self,
        generation: u64,
    ) -> impl Iterator<Item = &PendingRequest> {
        self.requests
            .values()
            .filter_map(move |generations| generations.get(&generation))
            .filter(|request| request.state.is_open())
    }

    pub(super) fn resolve_open(
        &mut self,
        request_id: &str,
        generation: u64,
        outcome: RequestOutcome,
    ) -> Option<RequestState> {
        let request = self.requests.get_mut(request_id)?.get_mut(&generation)?;
        if !request.state.is_open() || request.state == outcome.into() {
            return None;
        }
        let previous = request.state;
        request.state = outcome.into();
        Some(previous)
    }

    pub(super) fn current_mut(
        &mut self,
        request_id: &str,
        meta: &EventMeta,
    ) -> Result<&mut PendingRequest, RequestError> {
        let latest = self
            .requests
            .get_mut(request_id)
            .and_then(BTreeMap::last_entry)
            .ok_or(RequestError::Unknown)?;
        if *latest.key() != meta.generation {
            return Err(RequestError::StaleGeneration);
        }
        if latest.get().meta != *meta {
            return Err(RequestError::Unknown);
        }
        Ok(latest.into_mut())
    }

    fn finish_response(
        &mut self,
        request_id: &str,
        meta: &EventMeta,
        state: RequestState,
    ) -> Result<(), RequestError> {
        let request = self.current_mut(request_id, meta)?;
        if request.state != RequestState::Responding {
            return Err(RequestError::NotPending);
        }
        request.state = state;
        Ok(())
    }
}
