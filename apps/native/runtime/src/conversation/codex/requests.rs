use std::collections::{BTreeMap, HashSet};

use serde_json::Value;

use super::super::{AdapterError, ConversationEvent, EventMeta, RequestOutcome};
use super::{approval::Approval, process::failure, protocol::RequestId, questions::Questions};

pub(in crate::conversation) const DELIVERY_UNKNOWN: &str = "delivery_unknown";

pub(in crate::conversation) fn answer_was_not_written(error: &AdapterError) -> bool {
    matches!(
        error.code.as_str(),
        "unsupported"
            | "invalid_answer"
            | "wrong_request_identity"
            | "stale_generation"
            | "request_not_pending"
    )
}

pub(super) fn invalid_answer(message: &str) -> AdapterError {
    failure("invalid_answer", message, false)
}

fn key(id: &RequestId) -> String {
    match id {
        RequestId::Number(id) => id.to_string(),
        RequestId::Text(id) => Value::String(id.clone()).to_string(),
    }
}

pub(super) struct Request {
    pub(super) id: RequestId,
    meta: EventMeta,
    turn: Option<String>,
    item: Option<String>,
    pub(super) prompt: Prompt,
    pub(super) sent: Option<RequestOutcome>,
}

pub(super) enum Prompt {
    Approval(Approval),
    Question(Questions),
}

impl Prompt {
    pub(super) fn parse(method: &str, params: &Value) -> Result<Self, AdapterError> {
        if params["threadId"].as_str().is_none()
            || (method != "mcpServer/elicitation/request"
                && (params["turnId"].as_str().is_none() || params["itemId"].as_str().is_none()))
        {
            return Err(failure(
                "invalid_request",
                "Missing Codex request identity",
                false,
            ));
        }
        match method {
            "item/tool/requestUserInput" => Questions::native(params).map(Self::Question),
            "mcpServer/elicitation/request" => Questions::mcp(params).map(Self::Question),
            _ => Approval::parse(method, params).map(Self::Approval),
        }
    }

    pub(super) fn event(&self, id: &RequestId, params: &Value) -> ConversationEvent {
        let request_id = key(id);
        let tool_id = params["itemId"].as_str().map(str::to_owned);
        match self {
            Self::Approval(approval) => ConversationEvent::ApprovalRequested {
                tool_id,
                request_id,
                tool: approval.tool.into(),
                input: params.clone(),
                options: approval.options(),
                supports_updated_input: false,
            },
            Self::Question(questions) => ConversationEvent::QuestionRequested {
                tool_id,
                request_id,
                questions: questions.cards(),
                cancel_supported: matches!(questions, Questions::Mcp(_)),
            },
        }
    }
}

#[derive(Default)]
pub(super) struct Requests {
    seen: HashSet<RequestId>,
    active: BTreeMap<String, Request>,
}

impl Requests {
    pub(super) fn has_pending(&self) -> bool {
        !self.active.is_empty()
    }

    pub(super) fn observe(&mut self, id: &RequestId) -> bool {
        self.seen.insert(id.clone())
    }

    pub(super) fn register(
        &mut self,
        id: RequestId,
        params: &Value,
        prompt: Prompt,
        meta: EventMeta,
    ) {
        self.active.insert(
            key(&id),
            Request {
                id,
                meta,
                turn: params["turnId"].as_str().map(str::to_owned),
                item: params["itemId"].as_str().map(str::to_owned),
                prompt,
                sent: None,
            },
        );
    }

    pub(super) fn for_answer(
        &mut self,
        meta: &EventMeta,
        key: &str,
        generation: u64,
    ) -> Result<&mut Request, AdapterError> {
        if meta.generation != generation {
            return Err(failure(
                "stale_generation",
                "The Codex request belongs to an older run",
                false,
            ));
        }
        let request = self
            .active
            .get_mut(key)
            .filter(|request| request.sent.is_none())
            .ok_or_else(|| {
                failure(
                    "request_not_pending",
                    "The Codex request is no longer pending",
                    false,
                )
            })?;
        if &request.meta != meta {
            return Err(failure(
                "wrong_request_identity",
                "The Codex request identity does not match",
                false,
            ));
        }
        Ok(request)
    }

    pub(super) fn resolve(&mut self, id: RequestId) -> Option<ConversationEvent> {
        let request_id = key(&id);
        self.seen.insert(id);
        self.active
            .remove(&request_id)
            .map(|request| resolved(request_id, request))
    }

    pub(super) fn finish(&mut self, turn: &str, item: Option<&str>) -> Vec<ConversationEvent> {
        let ids: Vec<_> = self
            .active
            .iter()
            .filter(|(_, request)| {
                request.turn.as_deref() == Some(turn)
                    && item.is_none_or(|id| request.item.as_deref() == Some(id))
            })
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| self.active.remove(&id).map(|request| resolved(id, request)))
            .collect()
    }
}

fn resolved(request_id: String, request: Request) -> ConversationEvent {
    ConversationEvent::RequestResolved {
        request_id,
        outcome: request.sent.unwrap_or(RequestOutcome::Expired),
    }
}
