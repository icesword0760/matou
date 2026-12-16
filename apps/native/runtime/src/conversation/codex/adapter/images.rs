//! turn/start supplies a turn ID. Only item/completed supplies the actual
//! user-message ID, and it can arrive on either side of the RPC response.
use crate::{
    conversation::{ConversationEvent as Event, EventEnvelope, MessageRole},
    protocol::SentImages,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(super) struct Echo {
    generation: u64,
    positions: Vec<(String, usize)>,
    input: [u8; 32],
    accepted: Option<String>,
    observed: Option<(String, String)>,
}

impl Echo {
    pub(super) fn new(generation: u64, positions: Vec<(String, usize)>, input: &Value) -> Option<Self> {
        Some(Self {
            generation,
            positions,
            input: fingerprint(input)?,
            accepted: None,
            observed: None,
        })
    }

    pub(super) fn accept(&mut self, turn: &str) {
        if self.observed.as_ref().is_some_and(|(id, _)| id != turn) {
            self.observed = None;
        }
        self.accepted = Some(turn.into());
    }

    pub(super) fn observe(&mut self, params: &Value) {
        let item = &params["item"];
        if item["type"] == "userMessage"
            && let (Some(turn), Some(id)) = (params["turnId"].as_str(), item["id"].as_str())
            && !id.is_empty() && !turn.is_empty()
            && self.accepted.as_deref().is_none_or(|expected| expected == turn)
            && fingerprint(&item["content"]) == Some(self.input)
        {
            self.observed = Some((turn.into(), id.into()));
        }
    }
}

// Ignore unknown annotations on valid text/image blocks. Do not retain any
// file contents, text or base64 payload past the send.
fn fingerprint(content: &Value) -> Option<[u8; 32]> {
    let mut hash = Sha256::new();
    for part in content.as_array()? {
        let (kind, bytes) = match part["type"].as_str()? {
            "image" => (1u8, part["url"].as_str()?.as_bytes()),
            "text" => (2, part["text"].as_str()?.as_bytes()),
            _ => return None,
        };
        hash.update([kind]);
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    Some(hash.finalize().into())
}

pub(super) fn take(slot: &mut Option<Echo>, event: &EventEnvelope) -> Option<SentImages> {
    let echo = slot.as_ref()?;
    if echo.generation != event.meta.generation { return None }
    match &event.event {
        Event::MessageDone { turn_id, item_id, role: MessageRole::User, .. }
            if echo.accepted.as_ref() == Some(turn_id)
                && echo.observed.as_ref().is_some_and(|(turn, item)| turn == turn_id && item == item_id) =>
        {
            Some(SentImages {
                generation: echo.generation,
                message: item_id.clone(),
                positions: slot.take()?.positions,
            })
        }
        Event::TurnEnded { turn_id, .. } if echo.accepted.as_ref() == Some(turn_id) => {
            *slot = None;
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{EventMeta, ProviderId};
    use serde_json::json;

    #[test]
    fn image_link_requires_the_actual_user_echo_in_either_rpc_order() {
        let input = json!([{"type":"text","text":"[图片]"}, {"type":"image","url":"data:image/png;base64,AA=="}]);
        let positions = vec![("preview".to_string(), "[图片]".len())];
        let mut event = EventEnvelope {
            meta: EventMeta { provider: ProviderId::Codex, card_id: "c".into(),
                generation: 4, session_id: "s".into(), sequence: 1 },
            event: Event::MessageDone { turn_id: "turn".into(), item_id: "item".into(),
                role: MessageRole::User, text: "[图片][图片]".into() },
        };
        for early in [true, false] {
            let mut slot = Echo::new(4, positions.clone(), &input);
            let echo = json!({"turnId":"turn","item":{"id":"item","type":"userMessage","content":input}});
            if !early { slot.as_mut().unwrap().accept("turn"); }
            for (key, value) in [
                ("/turnId", json!("other")),
                ("/item/id", json!("other")),
                ("/item/content/1", json!({"type":"text","text":"[图片]"})),
                ("/item/content/1/url", json!("data:image/png;base64,Aw==")),
            ] {
                let mut wrong = echo.clone();
                *wrong.pointer_mut(key).unwrap() = value;
                slot.as_mut().unwrap().observe(&wrong);
                assert!(take(&mut slot, &event).is_none());
            }
            slot.as_mut().unwrap().observe(&echo);
            if early {
                assert!(take(&mut slot, &event).is_none());
                slot.as_mut().unwrap().accept("turn");
            }
            event.meta.generation = 5;
            assert!(take(&mut slot, &event).is_none());
            event.meta.generation = 4;
            assert_eq!(take(&mut slot, &event).unwrap(), SentImages {
                generation: 4, message: "item".into(), positions: positions.clone()
            });
            assert!(take(&mut slot, &event).is_none());
        }
    }
}
