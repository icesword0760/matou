//! An asynchronous Codex question is a delivered agent message, not a JSON-RPC
//! request. Its originating turn can finish before the user answers. A reply
//! is new user input in that same thread and must never be replayed on restore.
use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::{questions::checked_values, requests::invalid_answer};
use crate::conversation::{
    AdapterError, ConversationEvent as Event, EventMeta, MessageRole, Question, QuestionAnswer,
    QuestionOption, history::AnsweredQuestion,
};

const PREFIX: &str = "codex-async:";
const OPEN: &str = "<send_user_message_question_reply>";
const CLOSE: &str = "</send_user_message_question_reply>";

/// Keep the provider's original order and IDs. An ordinary Markdown list
/// (or an unrecognized form) remains a regular assistant message.
pub(super) fn event(item: &Value) -> Option<Event> {
    if item["type"] != "agentMessage" || item["delivery"] != "async" {
        return None;
    }
    let call = item["id"].as_str().filter(|s| !s.trim().is_empty())?;
    let entries = item["questions"].as_array().filter(|v| !v.is_empty())?;
    let mut questions = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let title = entry["title"].as_str().filter(|s| !s.trim().is_empty())?;
        let mut options = Vec::new();
        let mut labels = HashSet::new();
        if !entry["options"].is_null() {
            for option in entry["options"].as_array()? {
                let label = option
                    .as_str()
                    .filter(|s| !s.trim().is_empty() && labels.insert(*s))?;
                options.push(QuestionOption {
                    id: label.into(),
                    label: label.into(),
                    description: None,
                });
            }
        }
        questions.push(Question {
            id: json!(["request_user_input_async", call, index]).to_string(),
            header: None,
            prompt: title.into(),
            options,
            multiple: false,
            allow_free_text: true,
            required: true,
        });
    }
    Some(Event::QuestionRequested {
        request_id: format!("{PREFIX}{call}"),
        tool_id: None,
        questions,
        // Dismissing only closes the local form. There is no pending RPC.
        cancel_supported: true,
    })
}

#[derive(Default)]
pub(super) struct Forms {
    pending: HashMap<String, (EventMeta, Vec<Question>)>,
    echoes: HashSet<String>,
}

impl Forms {
    pub(super) fn observe(&mut self, meta: &EventMeta, event: &Event) -> bool {
        match event {
            Event::QuestionRequested {
                request_id,
                questions,
                ..
            } if request_id.starts_with(PREFIX) => {
                self.pending
                    .entry(request_id.clone())
                    .or_insert_with(|| (meta.clone(), questions.clone()));
            }
            // The request card already renders the human-readable answer.
            Event::MessageDone {
                role: MessageRole::User,
                text,
                ..
            } => return self.echoes.remove(text),
            _ => {}
        }
        false
    }

    pub(super) fn owns(id: &str) -> bool {
        id.starts_with(PREFIX)
    }

    pub(super) fn prepare(
        &self,
        meta: &EventMeta,
        id: &str,
        answers: &[QuestionAnswer],
    ) -> Result<String, AdapterError> {
        let (_, questions) = self
            .pending
            .get(id)
            .filter(|(original, _)| original == meta)
            .ok_or_else(|| invalid_answer("This Codex question is no longer active"))?;
        if questions.len() != answers.len() {
            return Err(invalid_answer("Answer every Codex question"));
        }
        let mut replies = Vec::with_capacity(questions.len());
        for question in questions {
            let answer = answers
                .iter()
                .find(|a| a.question_id == question.id)
                .ok_or_else(|| invalid_answer("Missing Codex question ID"))?;
            let values = checked_values(question, answer)?;
            let [value] = values.as_slice() else {
                return Err(invalid_answer("Choose one answer for each Codex question"));
            };
            replies.push(json!({
                "questionItemId": question.id, "question": question.prompt, "answer": value
            }));
        }
        Ok(format!("{OPEN}\n{}\n{CLOSE}", Value::Array(replies)))
    }

    pub(super) fn expect_echo(&mut self, text: &str) {
        self.echoes.insert(text.to_owned());
    }

    pub(super) fn reject(&mut self, text: &str) {
        self.echoes.remove(text);
    }

    pub(super) fn finish(&mut self, meta: &EventMeta, id: &str) -> Result<(), AdapterError> {
        if !self
            .pending
            .get(id)
            .is_some_and(|(original, _)| original == meta)
        {
            return Err(invalid_answer("This Codex question is no longer active"));
        }
        self.pending.remove(id);
        Ok(())
    }
}

/// Normalize a full native reply for read-only history. Never interpret
/// ordinary text as a new actionable question.
pub(in crate::conversation) fn history_reply(text: &str) -> Option<Vec<AnsweredQuestion>> {
    let body = text.trim().strip_prefix(OPEN)?.strip_suffix(CLOSE)?;
    let replies: Vec<Value> = serde_json::from_str(body).ok()?;
    if replies.is_empty() {
        return None;
    }
    let mut pairs = Vec::with_capacity(replies.len());
    let mut call = None;
    for (index, item) in replies.iter().enumerate() {
        let id: Value = serde_json::from_str(item["questionItemId"].as_str()?).ok()?;
        let name = id[1].as_str().filter(|v| !v.is_empty())?;
        if id != json!(["request_user_input_async", name, index])
            || call.is_some_and(|expected| expected != name)
        {
            return None;
        }
        call = Some(name.to_owned());
        pairs.push(AnsweredQuestion {
            header: None,
            prompt: item["question"].as_str()?.into(),
            answer: Some(item["answer"].as_str()?.into()),
        });
    }
    Some(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{ProviderId, codex::stream::Stream};

    fn meta() -> EventMeta {
        EventMeta {
            provider: ProviderId::Codex,
            card_id: "card".into(),
            session_id: "s".into(),
            generation: 4,
            sequence: 5,
        }
    }
    fn fixture() -> Value {
        json!({"type":"agentMessage","id":"call_1","delivery":"async","phase":"final_answer",
            "text":"去哪？\n\n- 海边\n- 书店\n- 太空",
            "questions":[{"title":"去哪？","options":["海边","书店","太空"]},
                {"title":"什么时候？","options":null}]})
    }

    #[test]
    fn late_async_answer_keeps_native_ids_order_and_round_trips_history() {
        let mut stream = Stream::default();
        stream.begin("turn").unwrap();
        let packet = json!({"threadId":"s","turnId":"turn","item":fixture()});
        let events = stream
            .notification("s", "item/completed", &packet)
            .unwrap()
            .unwrap();
        let [
            Event::QuestionRequested {
                request_id,
                questions,
                cancel_supported: true,
                ..
            },
        ] = events.as_slice()
        else {
            panic!("Expected one question instead of a markdown duplicate");
        };
        let mut forms = Forms::default();
        forms.observe(&meta(), &events[0]);
        assert!(
            stream
                .notification("s", "item/completed", &packet)
                .unwrap()
                .unwrap()
                .is_empty()
        );
        let end = stream
            .notification(
                "s",
                "turn/completed",
                &json!({"threadId":"s","turn":{"id":"turn","status":"completed"}}),
            )
            .unwrap()
            .unwrap();
        assert!(matches!(end.as_slice(), [Event::TurnEnded { .. }]));
        assert_eq!(questions[0].options.len(), 3);
        assert!(questions[1].options.is_empty() && questions.iter().all(|q| q.allow_free_text));
        let mut answers = [
            QuestionAnswer {
                question_id: questions[1].id.clone(),
                selected_option_ids: vec![],
                free_text: Some("周六".into()),
            },
            QuestionAnswer {
                question_id: questions[0].id.clone(),
                selected_option_ids: vec!["书店".into()],
                free_text: None,
            },
        ];
        assert!(
            forms
                .prepare(
                    &EventMeta {
                        generation: 6,
                        ..meta()
                    },
                    request_id,
                    &answers
                )
                .is_err()
        );
        let text = forms.prepare(&meta(), request_id, &answers).unwrap();
        assert!(text.contains(r#""questionItemId":"[\"request_user_input_async\",\"call_1\",0]""#));
        let rows = history_reply(&text).unwrap();
        assert_eq!(rows[0].answer.as_deref(), Some("书店"));
        assert_eq!(rows[1].answer.as_deref(), Some("周六"));
        answers[1].selected_option_ids.push("海边".into());
        assert!(forms.prepare(&meta(), request_id, &answers).is_err());
        forms.expect_echo(&text);
        forms.finish(&meta(), request_id).unwrap();
        assert!(forms.finish(&meta(), request_id).is_err());
        let echo = Event::MessageDone {
            turn_id: "next".into(),
            item_id: "u".into(),
            role: MessageRole::User,
            text,
        };
        assert!(forms.observe(&meta(), &echo));
        assert!(!forms.observe(&meta(), &echo));
    }

    #[test]
    fn markdown_and_incomplete_or_ambiguous_forms_stay_text() {
        for replacement in [
            Value::Null,
            json!([]),
            json!([{"title":"题目","options":["a","a"]}]),
            json!([{"title":"题目","options":[{"label":"a"}]}]),
        ] {
            let mut item = fixture();
            item["questions"] = replacement;
            assert!(event(&item).is_none());
        }
        let mut item = fixture();
        item["delivery"] = Value::Null;
        assert!(event(&item).is_none());
    }
}
