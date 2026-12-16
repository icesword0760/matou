use std::collections::{BTreeMap, HashSet};

use serde_json::{Map, Value, json};

use super::super::{AdapterError, Question, QuestionAnswer, QuestionOption};
use super::requests::invalid_answer;

pub(super) enum Questions {
    Native(Vec<Question>),
    Mcp(Vec<McpField>),
}

pub(super) struct McpField {
    question: Question,
    value: McpValue,
}

enum McpValue {
    Text(Bounds<u64>),
    Choice,
    Multiple(Bounds<u64>),
    Boolean,
    Number { integer: bool, bounds: Bounds<f64> },
}

struct Bounds<T> {
    min: Option<T>,
    max: Option<T>,
}

impl<T: PartialOrd + Copy> Bounds<T> {
    fn parse(
        schema: &Value,
        min: &str,
        max: &str,
        parse: impl Fn(&Value) -> Option<T>,
    ) -> Result<Self, AdapterError> {
        let bound = |key| match &schema[key] {
            Value::Null => Ok(None),
            value => parse(value).map(Some).ok_or_else(unsupported_form),
        };
        let bounds = Self {
            min: bound(min)?,
            max: bound(max)?,
        };
        if let (Some(min), Some(max)) = (bounds.min, bounds.max)
            && min > max
        {
            return Err(unsupported_form());
        }
        Ok(bounds)
    }

    fn contains(&self, value: T) -> bool {
        self.min.is_none_or(|min| value >= min) && self.max.is_none_or(|max| value <= max)
    }
}

impl Questions {
    pub(super) fn native(params: &Value) -> Result<Self, AdapterError> {
        let entries = params["questions"]
            .as_array()
            .ok_or_else(|| invalid_answer("Missing Codex questions"))?;
        let mut ids = HashSet::new();
        let mut questions = Vec::new();
        for entry in entries {
            let id = entry["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| invalid_answer("Missing Codex question ID"))?;
            if !ids.insert(id) {
                return Err(invalid_answer("Duplicate Codex question ID"));
            }
            if entry["isSecret"] == true {
                return Err(AdapterError::unsupported(
                    "Secret Codex questions require a masked input",
                ));
            }
            let prompt = entry["question"]
                .as_str()
                .ok_or_else(|| invalid_answer("Missing Codex question text"))?;
            let options = match &entry["options"] {
                Value::Null => Vec::new(),
                Value::Array(entries) => {
                    let mut labels = HashSet::new();
                    let mut options = Vec::new();
                    for entry in entries {
                        let label = entry["label"]
                            .as_str()
                            .filter(|label| !label.is_empty() && labels.insert(*label))
                            .ok_or_else(|| invalid_answer("Invalid Codex question option"))?;
                        options.push(QuestionOption {
                            description: entry["description"].as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned),
                            id: label.into(),
                            label: label.into(),
                        });
                    }
                    options
                }
                _ => return Err(invalid_answer("Invalid Codex question options")),
            };
            questions.push(Question {
                header: entry["header"].as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned),
                id: id.into(),
                prompt: prompt.into(),
                multiple: false,
                required: true,
                allow_free_text: options.is_empty() || entry["isOther"] == true,
                options,
            });
        }
        if questions.is_empty() {
            return Err(invalid_answer("No Codex questions were provided"));
        }
        Ok(Self::Native(questions))
    }

    pub(super) fn mcp(params: &Value) -> Result<Self, AdapterError> {
        let schema = &params["requestedSchema"];
        if params["mode"] != "form"
            || schema["type"] != "object"
            || !has_only_keys(schema, &["$schema", "type", "properties", "required"])
        {
            return Err(unsupported_form());
        }
        let properties = schema["properties"]
            .as_object()
            .ok_or_else(unsupported_form)?;
        let required = match &schema["required"] {
            Value::Null => HashSet::new(),
            Value::Array(entries) => {
                let mut required = HashSet::new();
                for entry in entries {
                    let key = entry
                        .as_str()
                        .filter(|key| properties.contains_key(*key))
                        .ok_or_else(unsupported_form)?;
                    if !required.insert(key) {
                        return Err(unsupported_form());
                    }
                }
                required
            }
            _ => return Err(unsupported_form()),
        };
        let mut fields = properties
            .iter()
            .map(|(name, schema)| McpField::parse(name, schema, required.contains(name.as_str())))
            .collect::<Result<Vec<_>, _>>()?;
        let message = params["message"].as_str().ok_or_else(unsupported_form)?;
        let Some(first) = fields.first_mut() else {
            return Err(unsupported_form());
        };
        if !message.is_empty() {
            first.question.prompt = format!("{message}\n{}", first.question.prompt);
        }
        Ok(Self::Mcp(fields))
    }

    pub(super) fn cards(&self) -> Vec<Question> {
        match self {
            Self::Native(questions) => questions.clone(),
            Self::Mcp(fields) => fields.iter().map(|field| field.question.clone()).collect(),
        }
    }

    pub(super) fn answer(&self, answers: &[QuestionAnswer]) -> Result<Value, AdapterError> {
        let mut by_id = BTreeMap::new();
        for answer in answers {
            if by_id.insert(answer.question_id.as_str(), answer).is_some() {
                return Err(invalid_answer("A question was answered more than once"));
            }
        }
        let mut values = Map::new();
        let mut insert =
            |question: &Question, format: &dyn Fn(&[&str]) -> Result<Value, AdapterError>| {
                if let Some(answer) = by_id.remove(question.id.as_str()) {
                    let selected = checked_values(question, answer)?;
                    if !selected.is_empty() {
                        values.insert(question.id.clone(), format(&selected)?);
                        return Ok(());
                    }
                }
                if question.required {
                    return Err(invalid_answer(&format!(
                        "Question {} requires an answer",
                        question.id
                    )));
                }
                Ok(())
            };
        match self {
            Self::Native(questions) => {
                for question in questions {
                    insert(question, &|values| Ok(json!({"answers":values})))?;
                }
            }
            Self::Mcp(fields) => {
                for field in fields {
                    insert(&field.question, &|values| {
                        field.value.encode(&field.question.id, values)
                    })?;
                }
            }
        }
        if !by_id.is_empty() {
            return Err(invalid_answer("Unknown question ID"));
        }
        Ok(match self {
            Self::Native(_) => json!({"answers":values}),
            Self::Mcp(_) => json!({"action":"accept","content":values}),
        })
    }

    pub(super) fn cancel(&self) -> Result<Value, AdapterError> {
        match self {
            Self::Native(_) => Err(AdapterError::unsupported(
                "Codex user input has no cancel response",
            )),
            Self::Mcp(_) => Ok(json!({"action":"cancel"})),
        }
    }
}

impl McpField {
    fn parse(id: &str, schema: &Value, required: bool) -> Result<Self, AdapterError> {
        let kind = schema["type"].as_str().ok_or_else(unsupported_form)?;
        let (value, options, constraints): (_, _, &[&str]) = match kind {
            "string" if schema.get("enum").is_some() || schema.get("oneOf").is_some() => (
                McpValue::Choice,
                select_options(schema, "oneOf")?,
                &["enum", "enumNames", "oneOf"],
            ),
            "string" if schema["format"].is_null() => (
                McpValue::Text(Bounds::parse(
                    schema,
                    "minLength",
                    "maxLength",
                    Value::as_u64,
                )?),
                Vec::new(),
                &["minLength", "maxLength", "format"],
            ),
            "array" => {
                let items = &schema["items"];
                if !(has_only_keys(items, &["anyOf"])
                    || items["type"] == "string" && has_only_keys(items, &["type", "enum"]))
                {
                    return Err(unsupported_form());
                }
                (
                    McpValue::Multiple(Bounds::parse(
                        schema,
                        "minItems",
                        "maxItems",
                        Value::as_u64,
                    )?),
                    select_options(items, "anyOf")?,
                    &["items", "minItems", "maxItems"],
                )
            }
            "boolean" => (
                McpValue::Boolean,
                vec![
                    QuestionOption {
                        description: None,
                        id: "true".into(),
                        label: "Yes".into(),
                    },
                    QuestionOption {
                        description: None,
                        id: "false".into(),
                        label: "No".into(),
                    },
                ],
                &[],
            ),
            "integer" | "number" => (
                McpValue::Number {
                    integer: kind == "integer",
                    bounds: Bounds::parse(schema, "minimum", "maximum", Value::as_f64)?,
                },
                Vec::new(),
                &["minimum", "maximum"],
            ),
            _ => return Err(unsupported_form()),
        };
        if id.is_empty()
            || !schema.as_object().is_some_and(|keys| {
                keys.keys().all(|key| {
                    ["type", "title", "description", "default"].contains(&key.as_str())
                        || constraints.contains(&key.as_str())
                })
            })
        {
            return Err(unsupported_form());
        }
        let title = schema["title"].as_str().unwrap_or(id);
        let prompt = match schema["description"]
            .as_str()
            .filter(|text| !text.is_empty())
        {
            Some(text) if text != title => format!("{title}\n{text}"),
            _ => title.to_owned(),
        };
        let question = Question {
            header: None,
            id: id.into(),
            prompt,
            required,
            options,
            multiple: matches!(value, McpValue::Multiple(_)),
            allow_free_text: matches!(value, McpValue::Text(_) | McpValue::Number { .. }),
        };
        Ok(Self { question, value })
    }
}

impl McpValue {
    fn encode(&self, id: &str, values: &[&str]) -> Result<Value, AdapterError> {
        let invalid = || invalid_answer(&format!("Value for {id} does not satisfy the form"));
        let first = values.first().ok_or_else(invalid)?;
        match self {
            Self::Text(bounds) if bounds.contains(first.chars().count() as u64) => Ok(json!(first)),
            Self::Choice => Ok(json!(first)),
            Self::Multiple(bounds) if bounds.contains(values.len() as u64) => Ok(json!(values)),
            Self::Boolean => Ok(json!(*first == "true")),
            Self::Number { integer, bounds } => {
                let number =
                    serde_json::from_str::<serde_json::Number>(first).map_err(|_| invalid())?;
                if *integer && !(number.is_i64() || number.is_u64())
                    || !number.as_f64().is_some_and(|value| bounds.contains(value))
                {
                    return Err(invalid());
                }
                Ok(Value::Number(number))
            }
            _ => Err(invalid()),
        }
    }
}

fn has_only_keys(object: &Value, allowed: &[&str]) -> bool {
    object
        .as_object()
        .is_some_and(|keys| keys.keys().all(|key| allowed.contains(&key.as_str())))
}

fn select_options(schema: &Value, titled: &str) -> Result<Vec<QuestionOption>, AdapterError> {
    let mut options = Vec::new();
    let mut ids = HashSet::new();
    if let Some(entries) = schema["enum"].as_array() {
        if schema.get(titled).is_some() {
            return Err(unsupported_form());
        }
        let names = schema["enumNames"].as_array();
        if names.is_some_and(|names| names.len() != entries.len()) {
            return Err(unsupported_form());
        }
        for (index, entry) in entries.iter().enumerate() {
            let id = entry
                .as_str()
                .filter(|id| ids.insert(*id))
                .ok_or_else(unsupported_form)?;
            let label = match names {
                Some(names) => names[index].as_str().ok_or_else(unsupported_form)?,
                None => id,
            };
            options.push(QuestionOption {
                description: None,
                id: id.into(),
                label: label.into(),
            });
        }
    } else if let Some(entries) = schema[titled].as_array() {
        for entry in entries {
            let id = entry["const"]
                .as_str()
                .filter(|id| ids.insert(*id))
                .ok_or_else(unsupported_form)?;
            let label = entry["title"].as_str().ok_or_else(unsupported_form)?;
            options.push(QuestionOption {
                description: entry["description"].as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned),
                id: id.into(),
                label: label.into(),
            });
        }
    }
    if options.is_empty() || options.iter().any(|option| option.id.is_empty()) {
        return Err(unsupported_form());
    }
    Ok(options)
}

pub(super) fn checked_values<'a>(
    question: &Question,
    answer: &'a QuestionAnswer,
) -> Result<Vec<&'a str>, AdapterError> {
    let mut values = Vec::new();
    for id in &answer.selected_option_ids {
        if !question.options.iter().any(|option| option.id == *id) || values.contains(&id.as_str())
        {
            return Err(invalid_answer(&format!(
                "Invalid option for {}",
                question.id
            )));
        }
        values.push(id.as_str());
    }
    if let Some(text) = answer
        .free_text
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        if !question.allow_free_text || !values.is_empty() {
            return Err(invalid_answer(&format!(
                "Free text is not valid for {}",
                question.id
            )));
        }
        values.push(text);
    }
    if !question.multiple && values.len() > 1 {
        return Err(invalid_answer(&format!(
            "Choose one value for {}",
            question.id
        )));
    }
    Ok(values)
}

fn unsupported_form() -> AdapterError {
    AdapterError::unsupported("Unsupported Codex MCP elicitation schema or mode")
}
