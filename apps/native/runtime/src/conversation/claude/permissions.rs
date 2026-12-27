use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::super::{
    AdapterError, ApprovalDecision, ApprovalOption, ApprovalOptionKind, ConversationEvent,
    EventEnvelope, EventMeta, Question, QuestionAnswer, QuestionOption, RequestOutcome,
};
use super::{process::adapter_error, protocol::ControlRequest};

const ALLOW: &str = "allow";
const DENY: &str = "deny";
const CANCEL: &str = "cancel";

#[derive(Default)]
pub(super) struct Permissions {
    seen: HashSet<String>,
    pending: HashMap<String, Pending>,
}

struct Pending {
    meta: EventMeta,
    tool_use_id: String,
    root_turn: Option<String>,
    action: Action,
    sent: Option<RequestOutcome>,
    write_ok: bool,
}

pub(super) enum Action {
    Approval {
        input: Value,
        suggestions: Vec<(ApprovalOption, Value)>,
        supports_updated_input: bool,
    },
    Question {
        input: Value,
        questions: Vec<Question>,
    },
}

pub(super) struct ToolRequest {
    pub request_id: String,
    tool: String,
    tool_use_id: String,
    is_agent: bool,
    action: Action,
}

impl ToolRequest {
    pub fn parse(request: ControlRequest) -> Result<Self, &'static str> {
        if request.subtype != "can_use_tool" {
            return Err("Unsupported Claude control request subtype");
        }
        let payload = request.payload;
        let tool = string(&payload["tool_name"]).ok_or("Missing tool_name")?;
        let tool_use_id = string(&payload["tool_use_id"]).ok_or("Missing tool_use_id")?;
        let input = payload
            .get("input")
            .filter(|v| v.is_object())
            .ok_or("Missing tool input")?
            .clone();
        let action = if tool == "AskUserQuestion" {
            let questions = parse_questions(&input).ok_or("Invalid AskUserQuestion input")?;
            Action::Question { input, questions }
        } else {
            Action::Approval {
                input,
                suggestions: parse_suggestions(&payload),
                supports_updated_input: payload["supports_updated_input"] == true,
            }
        };
        Ok(Self {
            request_id: request.request_id,
            tool: tool.into(),
            tool_use_id: tool_use_id.into(),
            is_agent: string(&payload["agent_id"]).is_some(),
            action,
        })
    }

    pub fn event(&self) -> ConversationEvent {
        match &self.action {
            Action::Question { questions, .. } => ConversationEvent::QuestionRequested {
                tool_id: Some(self.tool_use_id.clone()),
                request_id: self.request_id.clone(),
                questions: questions.clone(),
                cancel_supported: true,
            },
            Action::Approval {
                input,
                suggestions,
                supports_updated_input,
            } => {
                let mut options = vec![option(ALLOW, "允许一次", ApprovalOptionKind::Allow)];
                options.extend(suggestions.iter().map(|(option, _)| option.clone()));
                options.push(option(DENY, "拒绝", ApprovalOptionKind::Deny));
                options.push(option(CANCEL, "取消", ApprovalOptionKind::Cancel));
                ConversationEvent::ApprovalRequested {
                    tool_id: Some(self.tool_use_id.clone()),
                    request_id: self.request_id.clone(),
                    tool: self.tool.clone(),
                    input: input.clone(),
                    options,
                    supports_updated_input: *supports_updated_input,
                }
            }
        }
    }
}

impl Permissions {
    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn remember(&mut self, id: &str) -> bool {
        self.seen.insert(id.into())
    }

    pub fn insert(&mut self, request: ToolRequest, meta: EventMeta, turn: Option<&str>) {
        self.pending.insert(
            request.request_id,
            Pending {
                meta,
                tool_use_id: request.tool_use_id,
                root_turn: if request.is_agent {
                    None
                } else {
                    turn.map(str::to_owned)
                },
                action: request.action,
                sent: None,
                write_ok: false,
            },
        );
    }

    pub fn action(&self, id: &str, meta: &EventMeta) -> Result<&Action, AdapterError> {
        let Some(entry) = self.pending.get(id).filter(|entry| entry.meta == *meta) else {
            return Err(adapter_error(
                "request_expired",
                "The Claude request has expired",
                false,
            ));
        };
        if entry.sent.is_some() {
            return Err(adapter_error(
                "request_not_pending",
                "This Claude request has already been answered",
                false,
            ));
        }
        Ok(&entry.action)
    }

    pub fn mark_sent(&mut self, id: &str, outcome: RequestOutcome, write_ok: bool) {
        if let Some(entry) = self.pending.get_mut(id) {
            entry.sent = Some(outcome);
            entry.write_ok = write_ok;
        }
    }

    pub fn all_pending_sent_cleanly(&self) -> bool {
        !self.pending.is_empty()
            && self
                .pending
                .values()
                .all(|entry| entry.sent.is_some() && entry.write_ok)
    }

    pub fn confirm_all_sent(&mut self) -> Vec<ConversationEvent> {
        let mut matched: Vec<_> = self
            .pending
            .iter()
            .filter_map(|(id, entry)| {
                let outcome = entry.sent.filter(|_| entry.write_ok)?;
                Some((entry.meta.sequence, id.clone(), outcome))
            })
            .collect();
        matched.sort_by_key(|(seq, _, _)| *seq);
        matched
            .into_iter()
            .map(|(_, id, outcome)| {
                self.pending.remove(&id);
                resolved(id, outcome)
            })
            .collect()
    }

    pub fn confirm_tool_progress(&mut self, tool_use_id: &str) -> Vec<ConversationEvent> {
        let mut matched: Vec<_> = self
            .pending
            .iter()
            .filter_map(|(id, entry)| {
                if entry.tool_use_id != tool_use_id {
                    return None;
                }
                let outcome = entry.sent?;
                Some((entry.meta.sequence, id.clone(), outcome))
            })
            .collect();
        matched.sort_by_key(|(seq, _, _)| *seq);
        matched
            .into_iter()
            .map(|(_, id, outcome)| {
                self.pending.remove(&id);
                resolved(id, outcome)
            })
            .collect()
    }

    pub fn cancel(&mut self, id: &str) -> Option<ConversationEvent> {
        self.remember(id);
        self.pending
            .remove(id)
            .map(|_| resolved(id.into(), RequestOutcome::Cancelled))
    }

    pub fn confirm_tool_result(&mut self, tool_use_id: &str) -> Vec<ConversationEvent> {
        let matched: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, entry)| entry.tool_use_id == tool_use_id)
            .map(|(id, entry)| (id.clone(), entry.sent.unwrap_or(RequestOutcome::Expired)))
            .collect();
        matched
            .into_iter()
            .map(|(id, outcome)| {
                self.pending.remove(&id);
                resolved(id, outcome)
            })
            .collect()
    }

    pub fn expire_all(&mut self) -> Vec<EventEnvelope> {
        let mut pending: Vec<_> = self
            .pending
            .drain()
            .map(|(id, entry)| EventEnvelope {
                meta: entry.meta,
                event: resolved(id, RequestOutcome::Expired),
            })
            .collect();
        pending.sort_by_key(|item| item.meta.sequence);
        pending
    }

    pub fn expire_root(&mut self, turn: &str) -> Vec<ConversationEvent> {
        let ids: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, entry)| entry.root_turn.as_deref() == Some(turn))
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter()
            .map(|id| {
                self.pending.remove(&id);
                resolved(id, RequestOutcome::Expired)
            })
            .collect()
    }
}

impl Action {
    pub fn approval(
        &self,
        decision: ApprovalDecision,
    ) -> Result<(Value, RequestOutcome), AdapterError> {
        let Self::Approval {
            input,
            suggestions,
            supports_updated_input,
        } = self
        else {
            return Err(invalid_answer());
        };
        let (response, outcome) = match decision {
            ApprovalDecision::Allow {
                option_id,
                updated_input,
            } => {
                let update = if option_id == ALLOW {
                    None
                } else {
                    Some(
                        suggestions
                            .iter()
                            .find(|(option, _)| option.id == option_id)
                            .map(|(_, update)| update)
                            .ok_or_else(invalid_answer)?,
                    )
                };
                let input = if *supports_updated_input {
                    match &updated_input {
                        Some(replacement) if replacement.is_object() => replacement,
                        Some(_) => return Err(invalid_answer()),
                        None => input,
                    }
                } else {
                    input
                };
                let mut response = json!({"behavior":"allow","updatedInput":input});
                if let Some(update) = update {
                    response["updatedPermissions"] = json!([update]);
                }
                (response, RequestOutcome::Answered)
            }
            ApprovalDecision::Deny { option_id, message }
                if option_id.as_deref().is_none_or(|id| id == DENY) =>
            {
                (
                    deny(message.as_deref().unwrap_or("User denied the request")),
                    RequestOutcome::Answered,
                )
            }
            ApprovalDecision::Cancel => (cancel_response(), RequestOutcome::Cancelled),
            _ => return Err(invalid_answer()),
        };
        Ok((response, outcome))
    }

    pub fn question(&self, answers: Vec<QuestionAnswer>) -> Result<Value, AdapterError> {
        let Self::Question { input, questions } = self else {
            return Err(invalid_answer());
        };
        if answers.len() != questions.len() {
            return Err(invalid_answer());
        }
        let mut mapped = Map::new();
        for answer in answers {
            let question = questions
                .iter()
                .find(|item| item.id == answer.question_id)
                .ok_or_else(invalid_answer)?;
            let mut seen = HashSet::new();
            let mut values = Vec::new();
            for id in &answer.selected_option_ids {
                let option = question
                    .options
                    .iter()
                    .find(|option| option.id == *id)
                    .ok_or_else(invalid_answer)?;
                if !seen.insert(id) {
                    return Err(invalid_answer());
                }
                values.push(option.label.as_str());
            }
            if let Some(text) = answer
                .free_text
                .as_deref()
                .filter(|text| !text.trim().is_empty())
            {
                values.push(text);
            }
            if values.is_empty()
                || (!question.multiple && values.len() > 1)
                || mapped
                    .insert(question.prompt.clone(), Value::String(values.join(", ")))
                    .is_some()
            {
                return Err(invalid_answer());
            }
        }
        let mut updated = input.clone();
        updated["answers"] = Value::Object(mapped);
        Ok(json!({"behavior":"allow","updatedInput":updated}))
    }

    pub fn cancel_question(&self) -> Result<Value, AdapterError> {
        match self {
            Self::Question { .. } => Ok(cancel_response()),
            _ => Err(invalid_answer()),
        }
    }
}

fn parse_questions(input: &Value) -> Option<Vec<Question>> {
    let incoming = input["questions"].as_array()?;
    if incoming.is_empty() {
        return None;
    }
    let mut prompts = HashSet::new();
    let mut questions = Vec::new();
    for (index, item) in incoming.iter().enumerate() {
        let prompt = string(&item["question"])?;
        if !prompts.insert(prompt) {
            return None;
        }
        let id = string(&item["id"])
            .map(str::to_owned)
            .unwrap_or_else(|| format!("question:{index}"));
        let options = item["options"]
            .as_array()?
            .iter()
            .enumerate()
            .map(|(index, option)| {
                Some(QuestionOption {
                    description: string(&option["description"]).map(str::to_owned),
                    id: string(&option["id"])
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("option:{index}")),
                    label: string(&option["label"])?.into(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        questions.push(Question {
            header: string(&item["header"]).map(str::to_owned),
            id,
            prompt: prompt.into(),
            options,
            multiple: item["multiSelect"] == true,
            allow_free_text: true,
            required: true,
        });
    }
    Some(questions)
}

fn parse_suggestions(payload: &Value) -> Vec<(ApprovalOption, Value)> {
    let mut seen = HashSet::from([ALLOW.to_owned(), DENY.to_owned(), CANCEL.to_owned()]);
    payload["permission_suggestions"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, update)| {
            let default_label = match update["type"].as_str()? {
                "addRules"
                    if update["behavior"] == "allow" && update["destination"] == "session" =>
                {
                    "本会话允许"
                }
                "addRules" if update["behavior"] == "allow" => "为此资源保存允许规则",
                "addDirectories" => "允许并添加目录",
                "setMode" if update["mode"] == "acceptEdits" && update["destination"] == "session" =>
                    "本会话自动接受编辑",
                "setMode" => {
                    // A permission mode is broader than a one-off tool approval.
                    // Only offer updates whose exact scope and mode are known.
                    let scope = match string(&update["destination"])? {
                        "session" => "本会话",
                        "userSettings" => "用户设置",
                        "projectSettings" => "项目设置",
                        "localSettings" => "本地设置",
                        "cliArg" => "启动参数",
                        _ => return None,
                    };
                    let mode = match string(&update["mode"])? {
                        "acceptEdits" => "自动接受编辑",
                        "default" => "默认审批",
                        "plan" => "计划模式",
                        "dontAsk" => "不询问",
                        "auto" => "自动审批",
                        "bypassPermissions" => "跳过权限检查",
                        _ => return None,
                    };
                    &format!("{scope}改为{mode}")
                }
                _ => return None,
            };
            let label = if update["type"] == "setMode" {
                default_label
            } else {
                string(&update["label"]).unwrap_or(default_label)
            };
            let id = string(&update["id"])
                .map(str::to_owned)
                .unwrap_or_else(|| format!("suggestion:{index}"));
            if !seen.insert(id.clone()) {
                return None;
            }
            Some((
                option(&id, label, ApprovalOptionKind::Allow),
                update.clone(),
            ))
        })
        .collect()
}

fn string(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

fn option(id: &str, label: &str, kind: ApprovalOptionKind) -> ApprovalOption {
    ApprovalOption {
        id: id.into(),
        label: label.into(),
        kind,
    }
}

fn deny(message: &str) -> Value {
    json!({"behavior":"deny","message":message})
}

fn cancel_response() -> Value {
    deny(super::CANCELLED_REQUEST)
}

fn invalid_answer() -> AdapterError {
    adapter_error(
        "invalid_answer",
        "The answer does not match the Claude request options",
        false,
    )
}

pub(super) fn resolved(request_id: String, outcome: RequestOutcome) -> ConversationEvent {
    ConversationEvent::RequestResolved {
        request_id,
        outcome,
    }
}
