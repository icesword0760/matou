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
    Form(Vec<FormQuestion>),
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
                .find(|field| field.main.question.id == answer.question_id)
                .ok_or_else(|| invalid_answer("Unknown ACP form field"))?;
            if !supplied.insert(&field.main.question.id) {
                return Err(invalid_answer("An ACP form field was answered twice"));
            }
            field.encode(answer, &mut content)?;
        }
        if fields.iter().any(|field| {
            field.main.question.required && !content.contains_key(&field.main.question.id)
        }) {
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
    let fields = form_questions(
        schema
            .properties
            .into_iter()
            .map(|(id, schema)| Field::new(id, schema, &required))
            .collect::<Result<Vec<_>, _>>()?,
        &request.message,
    );
    let event = Event::QuestionRequested {
        tool_id: None,
        request_id: id.into(),
        questions: fields.iter().map(FormQuestion::display).collect(),
        cancel_supported: true,
    };
    Ok((Interaction::Form(fields), event))
}

// The native picker represents a choice and its optional text as separate
// ACP properties. Preserve both validators and IDs when showing them together.
struct FormQuestion {
    main: Field,
    other: Option<Field>,
}

fn form_questions(fields: Vec<Field>, message: &str) -> Vec<FormQuestion> {
    let mut fields = fields.into_iter().peekable();
    let mut questions = Vec::new();
    while let Some(main) = fields.next() {
        let q = &main.question;
        let other = fields.next_if(|field| {
            let other = &field.question;
            !q.required
                && !q.options.is_empty()
                && !other.required
                && other.allow_free_text
                && other.id.strip_suffix("_other") == Some(q.id.as_str())
                && other
                    .prompt
                    .strip_prefix("Other\nOptional free-form answer to: ")
                    == Some(q.prompt.as_str())
        });
        questions.push(FormQuestion { main, other });
    }
    let generic = message == "The agent has a question."
        || message == format!("The agent has {} questions.", questions.len());
    if !generic && !message.is_empty() {
        for field in &mut questions {
            let prompt = &mut field.main.question.prompt;
            *prompt = format!("{message}\n{prompt}");
        }
    }
    questions
}

impl FormQuestion {
    fn display(&self) -> Question {
        let mut question = self.main.question.clone();
        question.allow_free_text |= self.other.is_some();
        question
    }

    fn encode(
        &self,
        mut answer: QuestionAnswer,
        content: &mut BTreeMap<String, ElicitationContentValue>,
    ) -> Result<(), AdapterError> {
        if let Some(other) = &self.other
            && let Some(text) = answer.free_text.take()
        {
            if !self.main.question.multiple && !answer.selected_option_ids.is_empty() {
                return Err(invalid_answer("Select one value or enter an alternative"));
            }
            let input = QuestionAnswer {
                question_id: other.question.id.clone(),
                selected_option_ids: Vec::new(),
                free_text: Some(text),
            };
            if let Some(value) = other.value(input)? {
                content.insert(other.question.id.clone(), value);
            }
        }
        if let Some(value) = self.main.value(answer)? {
            content.insert(self.main.question.id.clone(), value);
        }
        Ok(())
    }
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

#[cfg(test)]
mod form_tests {
    use super::*;

    fn field(id: &str, schema: Value) -> Field {
        Field::new(id.into(), serde_json::from_value(schema).unwrap(), &[]).unwrap()
    }

    #[test]
    fn native_other_input_shares_one_page_but_keeps_wire_ids_and_validation() {
        let questions = form_questions(
            vec![
                field(
                    "q1",
                    json!({"type":"array","title":"带什么","items":{"type":"string","enum":["水","帽子"]}}),
                ),
                field(
                    "q1_other",
                    json!({"type":"string","title":"Other","description":"Optional free-form answer to: 带什么","maxLength":2}),
                ),
                field(
                    "q2",
                    json!({"type":"string","title":"去哪","enum":["书店","公园"]}),
                ),
                field(
                    "q2_other",
                    json!({"type":"string","title":"Other","description":"Optional free-form answer to: 去哪"}),
                ),
            ],
            "The agent has 2 questions.",
        );
        assert_eq!(questions.len(), 2);
        let first = questions[0].display();
        assert_eq!(first.prompt, "带什么");
        assert!(first.multiple && first.allow_free_text);
        let answer = |id: &str, options: &[&str], text: &str| QuestionAnswer {
            question_id: id.into(),
            selected_option_ids: options.iter().map(|v| v.to_string()).collect(),
            free_text: Some(text.into()),
        };
        let mut content = BTreeMap::new();
        assert!(
            questions[0]
                .encode(answer("q1", &[], "超出长度"), &mut content)
                .is_err()
        );
        assert!(
            questions[1]
                .encode(answer("q2", &["书店"], "其他"), &mut content)
                .is_err()
        );
        questions[0]
            .encode(answer("q1", &["水", "帽子"], "帐篷"), &mut content)
            .unwrap();
        questions[1]
            .encode(answer("q2", &[], "蓝湾码头"), &mut content)
            .unwrap();
        assert_eq!(
            json!(content),
            json!({"q1":["水","帽子"],"q1_other":"帐篷","q2_other":"蓝湾码头"})
        );
    }

    #[test]
    fn unrelated_text_even_with_other_suffix_keeps_its_own_page() {
        let questions = form_questions(
            vec![
                field(
                    "q1",
                    json!({"type":"string","title":"地点","enum":["书店","公园"]}),
                ),
                field("q1_other", json!({"type":"string","title":"集合时间"})),
            ],
            "出游",
        );
        assert_eq!(questions.len(), 2);
        assert!(!questions[0].display().allow_free_text);
        assert_eq!(questions[1].display().prompt, "出游\n集合时间");
    }
}
