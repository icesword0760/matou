use super::*;
use hyper::body::{Body, Frame};
use std::{
    io,
    pin::Pin,
    task::{Context as TaskContext, Poll},
};
use tokio::sync::mpsc;

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    args: String,
}
pub(super) struct Output {
    protocol: Protocol,
    model: String,
    names: request::Names,
    id: String,
    text: String,
    calls: BTreeMap<u64, Call>,
    reason: Option<String>,
    input: u64,
    output: u64,
    cached: Option<u64>,
    reasoning: Option<u64>,
}
fn event(data: Value) -> String {
    if let Some(kind) = data["type"].as_str() {
        format!("event: {kind}\ndata: {data}\n\n")
    } else {
        format!("data: {data}\n\n")
    }
}
impl Output {
    pub(super) fn new(protocol: Protocol, model: &str, names: request::Names) -> Self {
        Self {
            protocol,
            model: model.into(),
            names,
            id: uuid::Uuid::new_v4().simple().to_string(),
            text: String::new(),
            calls: BTreeMap::new(),
            reason: None,
            input: 0,
            output: 0,
            cached: None,
            reasoning: None,
        }
    }
    fn responses(&self, items: Value, status: &str) -> Value {
        let mut data = json!({"id":format!("resp_{}",self.id),"object":"response","model":self.model,"status":status,"output":items,"usage":{"input_tokens":self.input,"output_tokens":self.output,"total_tokens":self.input+self.output}});
        if let Some(n) = self.cached {
            data["usage"]["input_tokens_details"] = json!({"cached_tokens":n});
        }
        if let Some(n) = self.reasoning {
            data["usage"]["output_tokens_details"] = json!({"reasoning_tokens":n});
        }
        if status == "incomplete" {
            data["incomplete_details"] = json!({"reason":"max_output_tokens"})
        }
        data
    }
    fn message(&self, content: Value, stop: Value) -> Value {
        let mut data = json!({"type":"message","id":format!("msg_{}",self.id),"model":self.model,"role":"assistant","content":content,"stop_reason":stop,"stop_sequence":null,"usage":{"input_tokens":self.input,"output_tokens":self.output}});
        if let Some(n) = self.cached {
            data["usage"]["input_tokens"] = json!(self.input - n);
            data["usage"]["cache_read_input_tokens"] = json!(n);
        }
        data
    }
    fn gemini(&self, parts: Value, stop: Option<&str>) -> Value {
        let mut data = json!({"candidates":[{"index":0,"content":{"role":"model","parts":parts}}],"modelVersion":self.model});
        if let Some(reason) = stop {
            data["candidates"][0]["finishReason"] = json!(reason);
            data["usageMetadata"] = json!({"promptTokenCount":self.input,"candidatesTokenCount":self.output,"totalTokenCount":self.input+self.output});
            if let Some(n) = self.cached {
                data["usageMetadata"]["cachedContentTokenCount"] = json!(n);
            }
            if let Some(n) = self.reasoning {
                data["usageMetadata"]["thoughtsTokenCount"] = json!(n);
                data["usageMetadata"]["candidatesTokenCount"] = json!(self.output - n);
            }
        }
        data
    }
    pub(super) fn begin(&self) -> String {
        match self.protocol {
            Protocol::Responses => event(
                json!({"type":"response.created","response":self.responses(json!([]),"in_progress")}),
            ),
            Protocol::Messages => {
                event(json!({"type":"message_start","message":self.message(json!([]),Value::Null)}))
            }
            Protocol::Gemini => String::new(),
        }
    }
    pub(super) fn delta(&mut self, chunk: &Value, stream: bool) -> Result<String> {
        ensure!(chunk["error"].is_null(), "Chat error");
        if let Some(n) = chunk["usage"]["prompt_tokens"].as_u64() {
            self.input = n
        }
        if let Some(n) = chunk["usage"]["completion_tokens"].as_u64() {
            self.output = n
        }
        let usage = &chunk["usage"];
        if let Some(n) = usage["prompt_tokens_details"]["cached_tokens"].as_u64() {
            self.cached = Some(n);
        }
        if let Some(n) = usage["completion_tokens_details"]["reasoning_tokens"].as_u64() {
            self.reasoning = Some(n);
        }
        ensure!(
            self.input.checked_add(self.output).is_some()
                && self.cached.unwrap_or(0) <= self.input
                && self.reasoning.unwrap_or(0) <= self.output,
            "Invalid usage"
        );
        if stream && chunk.get("choices").is_none() && usage.is_object() {
            return Ok(String::new());
        }
        let choices = chunk["choices"].as_array().context("Missing choices")?;
        if choices.is_empty() && chunk["usage"].is_object() {
            return Ok(String::new());
        }
        ensure!(
            choices.len() == 1 && self.reason.is_none(),
            "Unexpected choices"
        );
        let choice = &choices[0];
        let d = &choice[if stream { "delta" } else { "message" }];
        ensure!(
            d.is_object()
                && d["audio"].is_null()
                && d["images"].is_null()
                && d["function_call"].is_null()
                && d["refusal"].is_null(),
            "Unsupported Chat response"
        );
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.reason = Some(reason.into());
        }
        if !d["tool_calls"].is_null() {
            for (pos, t) in d["tool_calls"]
                .as_array()
                .context("Invalid calls")?
                .iter()
                .enumerate()
            {
                ensure!(
                    t["type"].is_null() || t["type"] == "function",
                    "Unsupported call"
                );
                let index = if stream {
                    t["index"].as_u64().context("Missing call index")?
                } else {
                    pos as u64
                };
                ensure!(index < 128, "Too many calls");
                let call = self.calls.entry(index).or_default();
                for (field, v) in [
                    (&mut call.id, &t["id"]),
                    (&mut call.name, &t["function"]["name"]),
                    (&mut call.args, &t["function"]["arguments"]),
                ] {
                    if !v.is_null() {
                        field.push_str(v.as_str().context("Invalid function field")?)
                    }
                }
            }
        }
        if d["content"].is_null() || d["content"] == "" {
            return Ok(String::new());
        }
        let text = d["content"].as_str().context("Invalid Chat text")?;
        let first = self.text.is_empty();
        self.text.push_str(text);
        if !stream {
            return Ok(String::new());
        }
        let mut events = String::new();
        match self.protocol {
            Protocol::Gemini => events += &event(self.gemini(json!([{"text":text}]), None)),
            Protocol::Messages => {
                if first {
                    events += &event(
                        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                    )
                }
                events += &event(
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
                );
            }
            Protocol::Responses => {
                let id = format!("msg_{}", self.id);
                if first {
                    events += &event(
                        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":id,"status":"in_progress","role":"assistant","content":[]}}),
                    );
                    events += &event(
                        json!({"type":"response.content_part.added","item_id":id,"output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}),
                    );
                }
                events += &event(
                    json!({"type":"response.output_text.delta","item_id":id,"output_index":0,"content_index":0,"delta":text}),
                );
            }
        }
        Ok(events)
    }
    // Tool arguments are not executable until every fragment and the finish reason
    // have arrived. A truncated or unrecognised call fails the entire response.
    pub(super) fn finish(self, stream: bool) -> Result<(Value, String)> {
        let truncated = match self.reason.as_deref() {
            Some("length") if self.calls.is_empty() => true,
            Some("stop") if self.calls.is_empty() => false,
            Some("tool_calls") if !self.calls.is_empty() => false,
            _ => anyhow::bail!("Incomplete response"),
        };
        ensure!(
            !self.calls.is_empty() || !self.text.is_empty(),
            "Missing Chat output"
        );
        let mut items = vec![];
        let mut events = String::new();
        if !self.text.is_empty() {
            match self.protocol {
                Protocol::Gemini if !stream => items.push(json!({"text":self.text})),
                Protocol::Gemini => {}
                Protocol::Messages => {
                    items.push(json!({"type":"text","text":self.text}));
                    events += &event(json!({"type":"content_block_stop","index":0}));
                }
                Protocol::Responses => {
                    let id = format!("msg_{}", self.id);
                    let part = json!({"type":"output_text","text":self.text,"annotations":[]});
                    let item = json!({"type":"message","id":id,"status":"completed","role":"assistant","content":[part]});
                    events += &event(
                        json!({"type":"response.output_text.done","item_id":id,"output_index":0,"content_index":0,"text":self.text}),
                    );
                    events += &event(
                        json!({"type":"response.content_part.done","item_id":id,"output_index":0,"content_index":0,"part":part}),
                    );
                    events += &event(
                        json!({"type":"response.output_item.done","output_index":0,"item":item}),
                    );
                    items.push(item);
                }
            }
        }
        let mut ids = std::collections::BTreeSet::new();
        for (expected, (&index, call)) in self.calls.iter().enumerate() {
            ensure!(index == expected as u64, "Missing call fragment");
            let tool = self
                .names
                .get(&call.name)
                .context("Unknown Chat function")?;
            let name = &tool.name;
            let ns = &tool.namespace;
            let args: Value = serde_json::from_str(&call.args)?;
            ensure!(
                args.is_object() && !call.id.trim().is_empty() && ids.insert(&call.id),
                "Invalid Chat function call"
            );
            let index = items.len();
            match self.protocol {
                Protocol::Gemini => {
                    items.push(json!({"functionCall":{"id":call.id,"name":name,"args":args}}))
                }
                Protocol::Messages => {
                    items.push(json!({"type":"tool_use","id":call.id,"name":name,"input":args}));
                    events += &event(
                        json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":call.id,"name":name,"input":{}}}),
                    );
                    events += &event(
                        json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":call.args}}),
                    );
                    events += &event(json!({"type":"content_block_stop","index":index}));
                }
                Protocol::Responses => {
                    let (prefix, kind, field, delta_kind, value) = if tool.custom {
                        #[derive(serde::Deserialize)]
                        #[serde(deny_unknown_fields)]
                        struct Wrapped {
                            input: String,
                        }
                        let wrapped: Wrapped = serde_json::from_str(&call.args)?;
                        (
                            "ctc",
                            "custom_tool_call",
                            "input",
                            "custom_tool_call_input",
                            wrapped.input,
                        )
                    } else {
                        (
                            "fc",
                            "function_call",
                            "arguments",
                            "function_call_arguments",
                            call.args.clone(),
                        )
                    };
                    let id = format!("{prefix}_{}_{index}", self.id);
                    let mut item = json!({"type":kind,"id":id,"name":name,"call_id":call.id,(field):"","status":"in_progress"});
                    if let Some(ns) = ns {
                        item["namespace"] = json!(ns)
                    }
                    events += &event(
                        json!({"type":"response.output_item.added","output_index":index,"item":item}),
                    );
                    events += &event(
                        json!({"type":format!("response.{delta_kind}.delta"),"item_id":id,"output_index":index,"delta":value}),
                    );
                    events += &event(
                        json!({"type":format!("response.{delta_kind}.done"),"item_id":id,"output_index":index,(field):value}),
                    );
                    item[field] = json!(value);
                    item["status"] = json!("completed");
                    events += &event(
                        json!({"type":"response.output_item.done","output_index":index,"item":item}),
                    );
                    items.push(item);
                }
            }
        }
        let items = Value::Array(items);
        let data = match self.protocol {
            Protocol::Responses => {
                let status = if truncated { "incomplete" } else { "completed" };
                let data = self.responses(items, status);
                events += &event(json!({"type":format!("response.{status}"),"response":data}));
                data
            }
            Protocol::Gemini => {
                let data = self.gemini(items, Some(if truncated { "MAX_TOKENS" } else { "STOP" }));
                events += &event(data.clone());
                data
            }
            Protocol::Messages => {
                let reason = if truncated {
                    "max_tokens"
                } else if self.calls.is_empty() {
                    "end_turn"
                } else {
                    "tool_use"
                };
                let data = self.message(items, json!(reason));
                events += &event(
                    json!({"type":"message_delta","delta":{"stop_reason":reason,"stop_sequence":null},"usage":data["usage"]}),
                );
                events += &event(json!({"type":"message_stop"}));
                data
            }
        };
        Ok((data, events))
    }
    pub(super) fn complete(mut self, data: Value) -> Result<Value> {
        self.delta(&data, false)?;
        Ok(self.finish(false)?.0)
    }
}

pub(super) struct Events(
    pub(super) mpsc::Receiver<Bytes>,
    pub(super) tokio::task::JoinHandle<()>,
);
impl Drop for Events {
    fn drop(&mut self) {
        self.1.abort();
    }
}
impl Body for Events {
    type Data = Bytes;
    type Error = io::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        self.0.poll_recv(cx).map(|v| {
            v.map(|bytes| {
                if bytes.is_empty() {
                    Err(io::ErrorKind::UnexpectedEof.into())
                } else {
                    Ok(Frame::data(bytes))
                }
            })
        })
    }
}
pub(super) fn stream(body: Incoming, guard: http_proxy::AbortOnDrop, output: Output) -> Reply {
    let (tx, rx) = mpsc::channel(4);
    let task = tokio::spawn(async move {
        let _guard = guard;
        let message = "Chat stream failed or returned unsupported content. Check model compatibility and retry.";
        let failure = match output.protocol {
            Protocol::Responses => {
                let mut response = output.responses(json!([]), "failed");
                response["error"] = json!({"code":"server_error","message":message});
                json!({"type":"response.failed","response":response})
            }
            Protocol::Gemini => json!({"error":{"code":502,"status":"INTERNAL","message":message}}),
            Protocol::Messages => {
                json!({"type":"error","error":{"type":"api_error","message":message}})
            }
        };
        if pump(body, &tx, output).await.is_err() {
            let _ = tx.send(event(failure).into()).await;
        }
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Events(rx, task).boxed_unsync())
        .unwrap()
}
async fn pump(mut body: Incoming, tx: &mpsc::Sender<Bytes>, mut output: Output) -> Result<()> {
    let start = output.begin();
    if !start.is_empty() {
        tx.send(start.into()).await?;
    }
    let mut remaining = LIMIT;
    let mut line = vec![];
    let mut data = vec![];
    while let Some(frame) = body.frame().await {
        let Ok(bytes) = frame?.into_data() else {
            continue;
        };
        remaining = remaining
            .checked_sub(bytes.len())
            .context("Chat body too large")?;
        for piece in bytes.split_inclusive(|b| *b == b'\n') {
            line.extend_from_slice(piece);
            if !line.ends_with(b"\n") {
                continue;
            }
            let s = std::str::from_utf8(&line)?.trim_end_matches(['\r', '\n']);
            ensure!(
                !s.strip_prefix("event:")
                    .is_some_and(|kind| kind.trim() == "error"),
                "Chat stream error"
            );
            if let Some(field) = s.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push(b'\n')
                }
                data.extend_from_slice(field.trim().as_bytes());
            } else if s.is_empty() && !data.is_empty() {
                if data == b"[DONE]" {
                    tx.send(output.finish(true)?.1.into()).await?;
                    return Ok(());
                }
                let events = output.delta(&serde_json::from_slice(&data)?, true)?;
                if !events.is_empty() {
                    tx.send(events.into()).await?;
                }
                data.clear();
            }
            line.clear();
        }
    }
    anyhow::bail!("Chat stream interrupted")
}

pub(super) fn relay(mut body: Incoming, guard: http_proxy::AbortOnDrop, stream: bool) -> Reply {
    let (tx, rx) = mpsc::channel(4);
    let task = tokio::spawn(async move {
        let _guard = guard;
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else {
                let _ = tx.send(Bytes::new()).await;
                break;
            };
            if let Ok(bytes) = frame.into_data()
                && !bytes.is_empty()
                && tx.send(bytes).await.is_err()
            {
                break;
            }
        }
    });
    Response::builder()
        .header(
            header::CONTENT_TYPE,
            if stream {
                "text/event-stream"
            } else {
                "application/json"
            },
        )
        .body(Events(rx, task).boxed_unsync())
        .unwrap()
}
