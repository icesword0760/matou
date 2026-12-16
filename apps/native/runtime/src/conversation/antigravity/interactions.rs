use std::collections::{BTreeMap, HashSet};

use agent_client_protocol::{
    Error as AcpError, JsonRpcMessage, UntypedMessage,
    v1::{
        Responder,
        schema::{
            CLIENT_METHOD_NAMES, CreateElicitationRequest, CreateElicitationResponse,
            ElicitationAcceptAction, ElicitationAction, ElicitationContentValue, ElicitationMode,
            ElicitationPropertySchema, ElicitationScope, EnumOption, MultiSelectItems,
            PermissionOptionKind, RequestPermissionOutcome, RequestPermissionRequest,
            RequestPermissionResponse, SelectedPermissionOutcome,
        },
    },
};
use serde_json::{Value, json};

use crate::conversation::{
    AdapterError, ApprovalDecision, ApprovalOption, ApprovalOptionKind, ConversationEvent as Event,
    Question, QuestionAnswer, QuestionOption, RequestOutcome,
};

use super::adapter::failure;

#[derive(Default)]
pub(super) struct Interactions {
    next_id: u64,
    pending: BTreeMap<String, Pending>,
}

struct Pending {
    interaction: Interaction,
    responder: Responder,
    exposed: bool,
}

enum Interaction {
    Permission(Vec<ApprovalOption>),
    Form(Vec<Field>),
}

impl Interactions {
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn register(
        &mut self,
        session_id: Option<&str>,
        message: &UntypedMessage,
        responder: Responder,
        exposed: bool,
    ) -> Result<Event, AdapterError> {
        let id = format!("acp-request-{}", self.next_id);
        let (interaction, event) = match parse(session_id, message, &id) {
            Ok(request) => request,
            Err(error) => {
                let _ = responder
                    .respond_with_error(AcpError::invalid_params().data(json!(error.code)));
                return Err(error);
            }
        };
        self.next_id += 1;
        self.pending.insert(
            id,
            Pending {
                interaction,
                responder,
                exposed,
            },
        );
        Ok(event)
    }

    pub fn approval(&mut self, id: &str, decision: ApprovalDecision) -> Result<(), AdapterError> {
        let Interaction::Permission(options) = self.pending(id)? else {
            return Err(invalid_answer(
                "This ACP request is not a permission request",
            ));
        };
        let (option_id, kind) = match decision {
            ApprovalDecision::Cancel => return self.respond(id, permission_cancelled()),
            ApprovalDecision::Allow {
                option_id,
                updated_input: None,
            } => (option_id, ApprovalOptionKind::Allow),
            ApprovalDecision::Deny {
                option_id: Some(option_id),
                ..
            } => (option_id, ApprovalOptionKind::Deny),
            _ => {
                return Err(invalid_answer(
                    "Choose an original ACP permission option without editing the tool input",
                ));
            }
        };
        if !options
            .iter()
            .any(|option| option.id == option_id && option.kind == kind)
        {
            return Err(invalid_answer(
                "The ACP permission option does not match this request",
            ));
        }
        self.respond(
            id,
            json!(RequestPermissionResponse::new(
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id)),
            )),
        )
    }

    pub fn form(
        &mut self,
        id: &str,
        answers: Option<Vec<QuestionAnswer>>,
    ) -> Result<(), AdapterError> {
        let Interaction::Form(fields) = self.pending(id)? else {
            return Err(invalid_answer("This ACP request is not a form"));
        };
        let Some(answers) = answers else {
            return self.respond(id, form_cancelled());
        };
        let mut content = BTreeMap::new();
        let mut supplied = HashSet::new();
        for answer in answers {
            let field = fields
                .iter()
                .find(|field| field.question.id == answer.question_id)
                .ok_or_else(|| invalid_answer("Unknown ACP form field"))?;
            if !supplied.insert(&field.question.id) {
                return Err(invalid_answer("An ACP form field was answered twice"));
            }
            if let Some(value) = field.value(answer)? {
                content.insert(field.question.id.clone(), value);
            }
        }
        if fields
            .iter()
            .any(|field| field.question.required && !content.contains_key(&field.question.id))
        {
            return Err(invalid_answer("Fill in the required ACP form fields"));
        }
        self.respond(
            id,
            json!(CreateElicitationResponse::new(
                ElicitationAcceptAction::new().content(content),
            )),
        )
    }

    fn pending(&self, id: &str) -> Result<&Interaction, AdapterError> {
        self.pending
            .get(id)
            .filter(|pending| !pending.responder.cancellation().is_cancelled())
            .map(|pending| &pending.interaction)
            .ok_or_else(|| {
                failure(
                    "request_not_pending",
                    "The ACP request is no longer open",
                    false,
                )
            })
    }

    fn respond(&mut self, id: &str, value: Value) -> Result<(), AdapterError> {
        let pending = self
            .pending
            .remove(id)
            .expect("validated pending ACP request");
        if pending.responder.cancellation().is_cancelled() {
            let _ = pending
                .responder
                .respond_with_error(AcpError::request_cancelled());
            return Err(failure(
                "delivery_unknown",
                "The ACP request expired while answering",
                false,
            ));
        }
        pending
            .responder
            .respond(value)
            .map_err(|error| failure("delivery_unknown", error, false))
    }

    pub fn expire(&mut self, all: bool, events: &mut Vec<Event>) {
        for (request_id, pending) in self.pending.extract_if(.., |_, pending| {
            all || pending.responder.cancellation().is_cancelled()
        }) {
            if pending.exposed {
                events.push(Event::RequestResolved {
                    request_id,
                    outcome: RequestOutcome::Expired,
                });
            }
            let _ = pending
                .responder
                .respond_with_error(AcpError::request_cancelled());
        }
    }

    pub fn cancel_for_stop(&mut self, events: &mut Vec<Event>) {
        for (request_id, pending) in std::mem::take(&mut self.pending) {
            if pending.exposed {
                events.push(Event::RequestResolved {
                    request_id,
                    outcome: RequestOutcome::Expired,
                });
            }
            if pending.responder.cancellation().is_cancelled() {
                let _ = pending
                    .responder
                    .respond_with_error(AcpError::request_cancelled());
                continue;
            }
            let value = match pending.interaction {
                Interaction::Permission(_) => permission_cancelled(),
                Interaction::Form(_) => form_cancelled(),
            };
            let _ = pending.responder.respond(value);
        }
    }
}

fn parse(
    session_id: Option<&str>,
    message: &UntypedMessage,
    id: &str,
) -> Result<(Interaction, Event), AdapterError> {
    let session_id =
        session_id.ok_or_else(|| failure("not_ready", "ACP session is not open", false))?;
    let method = message.method();
    let params = message.params();
    if method == CLIENT_METHOD_NAMES.session_request_permission {
        let request = RequestPermissionRequest::parse_message(method, params)
            .map_err(|error| failure("invalid_request", error, false))?;
        if request.session_id.0.as_ref() != session_id {
            return Err(failure(
                "wrong_identity",
                "ACP permission targets another session",
                false,
            ));
        }
        let mut ids = HashSet::new();
        let mut options = Vec::new();
        for option in request.options {
            let kind = match option.kind {
                PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways => {
                    ApprovalOptionKind::Allow
                }
                PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways => {
                    ApprovalOptionKind::Deny
                }
                _ => return Err(AdapterError::unsupported("Unknown ACP permission option")),
            };
            let id = option.option_id.0.to_string();
            if id.is_empty() || !ids.insert(id.clone()) {
                return Err(failure(
                    "invalid_request",
                    "Invalid ACP permission option ID",
                    false,
                ));
            }
            options.push(ApprovalOption {
                id,
                label: option.name,
                kind,
            });
        }
        if options.is_empty() {
            return Err(failure(
                "invalid_request",
                "ACP permission request has no options",
                false,
            ));
        }
        let fields = request.tool_call.fields;
        let event = Event::ApprovalRequested {
            tool_id: Some(request.tool_call.tool_call_id.0.to_string()),
            request_id: id.into(),
            tool: fields
                .title
                .unwrap_or_else(|| request.tool_call.tool_call_id.0.to_string()),
            input: fields.raw_input.unwrap_or(Value::Null),
            options: options.clone(),
            supports_updated_input: false,
        };
        return Ok((Interaction::Permission(options), event));
    }

    let request =
        CreateElicitationRequest::parse_message(method, params).map_err(|_| unsupported_form())?;
    let ElicitationMode::Form(form) = request.mode else {
        return Err(unsupported_form());
    };
    let ElicitationScope::Session(scope) = form.scope else {
        return Err(unsupported_form());
    };
    if scope.session_id.0.as_ref() != session_id {
        return Err(failure(
            "wrong_identity",
            "ACP form targets another session",
            false,
        ));
    }
    let schema = form.requested_schema;
    let raw = &params["requestedSchema"];
    if raw.get("type").is_some_and(|kind| kind != "object") {
        return Err(unsupported_form());
    }
    let required = schema.required.unwrap_or_default();
    if schema.properties.is_empty()
        || required
            .iter()
            .any(|id| !schema.properties.contains_key(id))
    {
        return Err(unsupported_form());
    }
    let fields = schema
        .properties
        .into_iter()
        .map(|(id, schema)| Field::new(id, schema, &required, &request.message))
        .collect::<Result<Vec<_>, _>>()?;
    let event = Event::QuestionRequested {
        tool_id: None,
        request_id: id.into(),
        questions: fields.iter().map(|field| field.question.clone()).collect(),
        cancel_supported: true,
    };
    Ok((Interaction::Form(fields), event))
}

struct Field {
    question: Question,
    min: Option<u64>,
    max: Option<u64>,
}

impl Field {
    fn new(
        id: String,
        schema: ElicitationPropertySchema,
        required: &[String],
        message: &str,
    ) -> Result<Self, AdapterError> {
        let (title, description, options, multiple, allow_free_text, min, max) = match schema {
            ElicitationPropertySchema::String(s) if s.pattern.is_none() && s.format.is_none() => {
                let (options, free_text) = match (s.enum_values, s.one_of) {
                    (Some(options), None) => (plain_options(options), false),
                    (None, Some(options)) => (titled_options(options), false),
                    (None, None) => (vec![], true),
                    _ => return Err(unsupported_form()),
                };
                (
                    s.title,
                    s.description,
                    options,
                    false,
                    free_text,
                    s.min_length.map(u64::from),
                    s.max_length.map(u64::from),
                )
            }
            ElicitationPropertySchema::Array(s) => {
                let options = match s.items {
                    MultiSelectItems::String(items) => plain_options(items.values),
                    MultiSelectItems::Titled(items) => titled_options(items.options),
                    _ => return Err(unsupported_form()),
                };
                (
                    s.title,
                    s.description,
                    options,
                    true,
                    false,
                    s.min_items,
                    s.max_items,
                )
            }
            _ => return Err(unsupported_form()),
        };
        let mut option_ids = HashSet::new();
        if id.is_empty()
            || (!allow_free_text && options.is_empty())
            || options.iter().any(|option| !option_ids.insert(&option.id))
            || matches!((min, max), (Some(min), Some(max)) if min > max)
        {
            return Err(unsupported_form());
        }
        let mut prompt = title.unwrap_or_else(|| id.clone());
        if let Some(description) = description {
            prompt.push_str("\n");
            prompt.push_str(&description);
        }
        if !message.is_empty() {
            prompt = format!("{message}\n{prompt}");
        }
        Ok(Self {
            question: Question {
                header: None,
                required: required.contains(&id),
                id,
                prompt,
                options,
                multiple,
                allow_free_text,
            },
            min,
            max,
        })
    }

    fn value(
        &self,
        answer: QuestionAnswer,
    ) -> Result<Option<ElicitationContentValue>, AdapterError> {
        let values = answer.selected_option_ids;
        let invalid = || invalid_answer("The answer does not match the ACP form field");
        if self.question.allow_free_text {
            if !values.is_empty() {
                return Err(invalid());
            }
            return answer
                .free_text
                .map(|text| {
                    let length = text.chars().count() as u64;
                    if !self.in_bounds(length) || (self.question.required && text.trim().is_empty())
                    {
                        return Err(invalid());
                    }
                    Ok(text.into())
                })
                .transpose();
        }
        if answer.free_text.is_some() {
            return Err(invalid());
        }
        if values.is_empty() {
            return Ok(None);
        }
        let mut seen = HashSet::new();
        if values.iter().any(|id| {
            !seen.insert(id) || !self.question.options.iter().any(|option| option.id == *id)
        }) {
            return Err(invalid());
        }
        if self.question.multiple {
            if !self.in_bounds(values.len() as u64) {
                return Err(invalid());
            }
            return Ok(Some(ElicitationContentValue::StringArray(values)));
        }
        match values.as_slice() {
            [value] if self.in_bounds(value.chars().count() as u64) => {
                Ok(Some(value.clone().into()))
            }
            _ => Err(invalid()),
        }
    }

    fn in_bounds(&self, value: u64) -> bool {
        self.min.is_none_or(|min| value >= min) && self.max.is_none_or(|max| value <= max)
    }
}

fn plain_options(values: Vec<String>) -> Vec<QuestionOption> {
    values
        .into_iter()
        .map(|id| QuestionOption {
            description: None,
            label: id.clone(),
            id,
        })
        .collect()
}

fn titled_options(values: Vec<EnumOption>) -> Vec<QuestionOption> {
    values
        .into_iter()
        .map(|option| QuestionOption {
            description: None,
            id: option.value,
            label: option.title,
        })
        .collect()
}

fn permission_cancelled() -> Value {
    json!(RequestPermissionResponse::new(
        RequestPermissionOutcome::Cancelled
    ))
}

fn form_cancelled() -> Value {
    json!(CreateElicitationResponse::new(ElicitationAction::Cancel))
}

fn invalid_answer(message: &str) -> AdapterError {
    failure("invalid_answer", message, false)
}

fn unsupported_form() -> AdapterError {
    AdapterError::unsupported("Unsupported ACP elicitation form")
}

pub(in crate::conversation) fn answer_was_not_written(error: &AdapterError) -> bool {
    matches!(
        error.code.as_str(),
        "invalid_answer" | "request_not_pending" | "stale_generation" | "wrong_identity"
    )
}
