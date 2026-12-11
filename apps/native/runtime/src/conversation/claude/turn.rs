use serde_json::Value;

use super::super::{ConversationEvent, MessageRole, ToolStatus};

#[derive(Default)]
pub(super) struct ClaudeStream {
    message_id: Option<String>,
    block_index: Option<u64>,
}

impl ClaudeStream {
    pub(super) fn partial(&mut self, frame: &Value, turn_id: &str) -> Option<ConversationEvent> {
        let event = &frame["event"];
        match event["type"].as_str()? {
            "message_start" => {
                self.message_id = event["message"]["id"].as_str().map(str::to_owned);
                self.block_index = None;
                None
            }
            "content_block_start" => {
                self.block_index = event["index"].as_u64();
                None
            }
            "content_block_stop" => {
                self.block_index = None;
                None
            }
            "message_stop" => {
                *self = Self::default();
                None
            }
            "content_block_delta" if event["delta"]["type"] == "text_delta" => {
                let text = event["delta"]["text"].as_str()?;
                let message_id = self.message_id.as_deref()?;
                let index = event["index"].as_u64()?;
                self.block_index = Some(index);
                Some(ConversationEvent::MessageDelta {
                    turn_id: turn_id.into(),
                    item_id: format!("{message_id}:{index}"),
                    text: text.into(),
                })
            }
            _ => None,
        }
    }

    pub(super) fn assistant(&self, frame: &Value, turn_id: &str) -> Vec<ConversationEvent> {
        let message = &frame["message"];
        let Some(blocks) = message["content"].as_array() else {
            return Vec::new();
        };
        let streaming_index = if frame["parent_tool_use_id"].is_null()
            && message["id"].as_str() == self.message_id.as_deref()
        {
            self.block_index
        } else {
            None
        };
        let Some(source_id) = frame["uuid"].as_str().or_else(|| message["id"].as_str()) else {
            return Vec::new();
        };
        blocks
            .iter()
            .enumerate()
            .filter_map(|(index, block)| {
                let item_id = match (streaming_index, message["id"].as_str()) {
                    (Some(base), Some(message_id)) => {
                        format!("{message_id}:{}", base + index as u64)
                    }
                    _ => format!("{source_id}:{index}"),
                };
                match block["type"].as_str()? {
                    "text" => Some(ConversationEvent::MessageDone {
                        turn_id: turn_id.into(),
                        item_id,
                        role: MessageRole::Assistant,
                        text: block["text"].as_str()?.into(),
                    }),
                    "tool_use" => Some(ConversationEvent::ToolStarted {
                        activity: None,
                        tool_id: block["id"].as_str()?.into(),
                        item_id,
                        name: block["name"].as_str()?.into(),
                        input: block["input"].clone(),
                    }),
                    _ => None,
                }
            })
            .collect()
    }
}

pub(super) fn tool_results(frame: &Value) -> impl Iterator<Item = ConversationEvent> + '_ {
    frame["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| {
            if block["type"] != "tool_result" {
                return None;
            }
            Some(ConversationEvent::ToolEnded {
                tool_id: block["tool_use_id"].as_str()?.into(),
                status: if block["is_error"] == true {
                    ToolStatus::Failed
                } else {
                    ToolStatus::Succeeded
                },
                output: block.get("content").cloned(),
            })
        })
}
