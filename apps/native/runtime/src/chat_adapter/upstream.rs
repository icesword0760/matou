//! Translate the canonical Chat conversation into a provider's verified wire protocol.
use super::*;
use tokio::sync::mpsc;

fn text_parts(content: &Value) -> Result<Vec<String>> {
    match content {
        Value::Null => Ok(Vec::new()),
        Value::String(text) => Ok(vec![text.clone()]),
        Value::Array(parts) => parts
            .iter()
            .map(|part| {
                ensure!(
                    matches!(
                        part["type"].as_str(),
                        Some("text" | "input_text" | "output_text")
                    ),
                    "Unsupported conversation content"
                );
                Ok(part["text"].as_str().context("Missing text")?.to_owned())
            })
            .collect(),
        _ => anyhow::bail!("Unsupported conversation content"),
    }
}

fn tool_text(content: &Value) -> String {
    if content.is_null() {
        String::new()
    } else if let Some(text) = content.as_str() {
        text.to_owned()
    } else if content.is_array()
        && let Ok(parts) = text_parts(content)
    {
        parts.join("\n")
    } else {
        content.to_string()
    }
}

fn chat_usage(input: u64, output: u64, cached: u64, reasoning: u64) -> Value {
    json!({
        "prompt_tokens": input,
        "completion_tokens": output,
        "total_tokens": input.saturating_add(output),
        "prompt_tokens_details": {"cached_tokens": cached},
        "completion_tokens_details": {"reasoning_tokens": reasoning}
    })
}

fn response_usage(usage: &Value) -> Value {
    // Responses already counts cached and reasoning tokens in its totals.
    chat_usage(
        usage["input_tokens"].as_u64().unwrap_or(0),
        usage["output_tokens"].as_u64().unwrap_or(0),
        usage["input_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0),
        usage["output_tokens_details"]["reasoning_tokens"]
            .as_u64()
            .unwrap_or(0),
    )
}

fn encode(chat: &Value, gemini: bool) -> Result<Value> {
    let mut messages: Vec<Value> = vec![];
    let mut system = vec![];
    let mut names = BTreeMap::new();
    for message in chat["messages"]
        .as_array()
        .context("Missing conversation")?
    {
        let role = message["role"].as_str().context("Missing role")?;
        let content = &message["content"];
        if matches!(role, "system" | "developer") {
            system.extend(text_parts(content)?);
            continue;
        }
        let mut parts = vec![];
        if role == "tool" {
            let id = message["tool_call_id"]
                .as_str()
                .context("Missing tool ID")?;
            let content = tool_text(content);
            parts.push(if gemini {
                let name = names.get(id).context("Unknown tool result")?;
                json!({"functionResponse":{"name":name,"response":{"result":content}}})
            } else {
                json!({"type":"tool_result","tool_use_id":id,"content":content})
            });
        } else {
            for text in text_parts(content)?
                .into_iter()
                .filter(|text| !text.is_empty())
            {
                parts.push(if gemini {
                    json!({"text":text})
                } else {
                    json!({"type":"text","text":text})
                });
            }
            for call in message["tool_calls"].as_array().into_iter().flatten() {
                let id = call["id"].as_str().context("Missing tool ID")?;
                let name = call["function"]["name"]
                    .as_str()
                    .context("Missing tool name")?;
                names.insert(id.to_owned(), name.to_owned());
                let args: Value = serde_json::from_str(
                    call["function"]["arguments"]
                        .as_str()
                        .context("Invalid arguments")?,
                )?;
                parts.push(if gemini {
                    json!({"functionCall":{"name":name,"args":args}})
                } else {
                    json!({"type":"tool_use","id":id,"name":name,"input":args})
                });
            }
        }
        ensure!(!parts.is_empty(), "Empty message");
        let wire_role = if role == "assistant" {
            if gemini { "model" } else { "assistant" }
        } else {
            "user"
        };
        let field = if gemini { "parts" } else { "content" };
        if let Some(last) = messages.last_mut().filter(|last| last["role"] == wire_role) {
            last[field]
                .as_array_mut()
                .context("Invalid upstream turn")?
                .extend(parts);
        } else {
            messages.push(json!({"role":wire_role,field:parts}));
        }
    }
    let mut body = if gemini {
        json!({"contents":messages})
    } else {
        json!({"model":chat["model"],"messages":messages,"max_tokens":chat["max_tokens"].as_u64().unwrap_or(8192),"stream":chat["stream"]})
    };
    if !system.is_empty() {
        if gemini {
            body["systemInstruction"] = json!({"parts":[{"text":system.join("\n")}]});
        } else {
            body["system"] = json!(system.join("\n"));
        }
    }
    let tools:Vec<Value> = chat["tools"].as_array().into_iter().flatten().map(|tool| {
        let f=&tool["function"];
        if gemini {json!({"name":f["name"],"description":f["description"],"parameters":f["parameters"]})} else {json!({"name":f["name"],"description":f["description"],"input_schema":f["parameters"]})}
    }).collect();
    if !tools.is_empty() {
        body["tools"] = if gemini {
            json!([{"functionDeclarations":tools}])
        } else {
            json!(tools)
        };
    }
    if !chat["tool_choice"].is_null() {
        let choice = &chat["tool_choice"];
        let kind = choice.as_str().unwrap_or("function");
        if gemini {
            body["toolConfig"] = json!({"functionCallingConfig":{"mode":match kind {"none"=>"NONE","auto"=>"AUTO",_=>"ANY"}}});
            if kind == "function" {
                body["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"] =
                    json!([choice["function"]["name"]]);
            }
        } else {
            body["tool_choice"] = match kind {
                "none" => json!({"type":"none"}),
                "auto" => json!({"type":"auto"}),
                "required" => json!({"type":"any"}),
                _ => json!({"type":"tool","name":choice["function"]["name"]}),
            };
        }
    }
    for (a, b) in [
        ("temperature", "temperature"),
        ("top_p", "topP"),
        ("max_tokens", "maxOutputTokens"),
        ("stop", "stopSequences"),
    ] {
        if !chat[a].is_null() {
            if gemini {
                if body["generationConfig"].is_null() {
                    body["generationConfig"] = json!({});
                }
                body["generationConfig"][b] = chat[a].clone();
            } else if a != "max_tokens" {
                body[if a == "stop" { "stop_sequences" } else { a }] = chat[a].clone();
            }
        }
    }
    if let Some(level) = chat["reasoning_effort"].as_str() {
        if gemini {
            if body["generationConfig"].is_null() {
                body["generationConfig"] = json!({});
            }
            body["generationConfig"]["thinkingConfig"] = if level == "none" {
                json!({"thinkingBudget":0})
            } else {
                json!({"thinkingLevel":level.to_uppercase()})
            };
        } else {
            if level == "none" {
                body["thinking"] = json!({"type":"disabled"});
            } else {
                body["output_config"] =
                    json!({"effort":match level {"minimal"=>"low","xhigh"=>"high",_=>level}});
            }
        }
    }
    if !gemini && !chat["thinking"].is_null() {
        body["thinking"] = chat["thinking"].clone();
        if body["thinking"]["type"] == "enabled" {
            ensure!(
                body["max_tokens"].as_u64().unwrap_or(8192) > 1024,
                "Insufficient thinking budget"
            );
            body["thinking"]["budget_tokens"] = json!(1024);
        }
    }
    Ok(body)
}

pub(super) async fn handle(
    state: &State,
    data: Value,
    hot: HotTarget,
    stream: bool,
) -> Result<Reply, StatusCode> {
    let thinking = data_thinking(&data);
    let mut chat = if state.passthrough {
        if (data["model"] != state.launch_model && data["model"] != hot.model)
            || !data["messages"].is_array()
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        request::Chat {
            body: data,
            names: Default::default(),
        }
    } else {
        request::convert(state.protocol, &data, &hot.model, stream)
            .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?
    };
    chat.body["model"] = json!(hot.model);
    State::apply_effort(&hot, &mut chat.body, thinking.as_deref());
    let gemini = state.upstream.as_deref() == Some("gemini");
    let responses = state.upstream.as_deref() == Some("openai-responses");
    let body = if responses {
        encode_responses(&chat.body)
    } else {
        encode(&chat.body, gemini)
    }
    .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    let mut uri = state.uri.clone();
    if gemini {
        let base = state.uri.to_string();
        let base = base
            .rsplit_once("/models/")
            .ok_or(StatusCode::BAD_GATEWAY)?
            .0;
        uri = format!(
            "{base}/models/{}:{}",
            hot.model,
            if stream {
                "streamGenerateContent?alt=sse"
            } else {
                "generateContent"
            }
        )
        .parse()
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    }
    let (res, guard) = timeout(
        Duration::from_secs(300),
        state.post_uri(body.to_string().into(), &uri),
    )
    .await
    .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
    .ok_or(StatusCode::BAD_GATEWAY)?;
    if !res.status().is_success() {
        return Err(if res.status().is_redirection() {
            StatusCode::BAD_GATEWAY
        } else {
            res.status()
        });
    }
    let output = response::Output::new(state.protocol, &state.launch_model, chat.names);
    if stream {
        return Ok(stream_reply(
            res.into_body(),
            guard,
            output,
            state.passthrough,
            gemini,
            responses,
        ));
    }
    let raw = Limited::new(res.into_body(), LIMIT)
        .collect()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?
        .to_bytes();
    let value: Value = serde_json::from_slice(&raw).map_err(|_| StatusCode::BAD_GATEWAY)?;
    drop(guard);
    let canonical = if responses {
        complete_responses(value)
    } else {
        complete(value, gemini)
    }
    .map_err(|_| StatusCode::BAD_GATEWAY)?;
    Ok(reply(
        StatusCode::OK,
        if state.passthrough {
            canonical
        } else {
            output
                .complete(canonical)
                .map_err(|_| StatusCode::BAD_GATEWAY)?
        },
    ))
}
fn data_thinking(body: &Value) -> Option<String> {
    body["thinking"]["type"].as_str().map(str::to_owned)
}
fn complete(value: Value, gemini: bool) -> Result<Value> {
    ensure!(
        value.get("error").is_none_or(Value::is_null),
        "Upstream error"
    );
    let (parts, reason, input, output) = if gemini {
        (
            &value["candidates"][0]["content"]["parts"],
            if value["candidates"][0]["finishReason"] == "MAX_TOKENS" {
                "length"
            } else {
                "stop"
            },
            value["usageMetadata"]["promptTokenCount"]
                .as_u64()
                .unwrap_or(0),
            value["usageMetadata"]["candidatesTokenCount"]
                .as_u64()
                .unwrap_or(0),
        )
    } else {
        (
            &value["content"],
            if value["stop_reason"] == "max_tokens" {
                "length"
            } else {
                "stop"
            },
            value["usage"]["input_tokens"].as_u64().unwrap_or(0),
            value["usage"]["output_tokens"].as_u64().unwrap_or(0),
        )
    };
    let cached = if gemini {
        value["usageMetadata"]["cachedContentTokenCount"]
            .as_u64()
            .unwrap_or(0)
    } else {
        value["usage"]["cache_read_input_tokens"]
            .as_u64()
            .unwrap_or(0)
    };
    let reasoning = if gemini {
        value["usageMetadata"]["thoughtsTokenCount"]
            .as_u64()
            .unwrap_or(0)
    } else {
        0
    };
    let input = if gemini {
        input
    } else {
        input.saturating_add(cached).saturating_add(
            value["usage"]["cache_creation_input_tokens"]
                .as_u64()
                .unwrap_or(0),
        )
    };
    let output = output.saturating_add(reasoning);
    Ok(complete_parts(
        parts.as_array().context("Missing upstream content")?,
        gemini,
        reason,
        chat_usage(input, output, cached, reasoning),
    ))
}

fn complete_parts(parts: &[Value], gemini: bool, reason: &str, usage: Value) -> Value {
    let mut text = String::new();
    let mut calls = vec![];
    for part in parts {
        if let Some(s) = part["text"].as_str().filter(|_| part["thought"] != true) {
            text.push_str(s);
        }
        if part["type"] == "tool_use" || part["functionCall"].is_object() {
            let f = if gemini { &part["functionCall"] } else { part };
            calls.push(json!({"id":if gemini {format!("call_{}",calls.len())}else{f["id"].as_str().unwrap_or("").to_owned()},"type":"function","function":{"name":f["name"],"arguments":if gemini {f["args"].to_string()}else{f["input"].to_string()}}}));
        }
    }
    let mut message = json!({"role":"assistant","content":text});
    if !calls.is_empty() {
        message["tool_calls"] = json!(calls);
    }
    let finish = if message["tool_calls"].is_array() {
        "tool_calls"
    } else {
        reason
    };
    json!({"choices":[{"message":message,"finish_reason":finish}],"usage":usage})
}
fn stream_reply(
    body: Incoming,
    guard: http_proxy::AbortOnDrop,
    output: response::Output,
    passthrough: bool,
    gemini: bool,
    responses: bool,
) -> Reply {
    let (tx, rx) = mpsc::channel(4);
    let task = tokio::spawn(async move {
        let _guard = guard;
        let result = pump_upstream(body, &tx, output, passthrough, gemini, responses).await;
        if result.is_err() {
            let error = json!({"error":{"type":"api_error","message":"Upstream stream failed"}});
            let _ = tx
                .send(Bytes::from(format!("event: error\ndata: {error}\n\n")))
                .await;
        }
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(response::Events(rx, task).boxed_unsync())
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn messages_and_gemini_tools_round_trip() {
        let chat = json!({"model":"test","stream":true,"messages":[{"role":"system","content":"rules"},{"role":"user","content":"hi"},{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","function":{"name":"read","arguments":"{\"file\":\"a\"}"}}]},{"role":"tool","tool_call_id":"call_1","content":"ok"}],"tools":[{"function":{"name":"read","parameters":{"type":"object"}}}]});
        for gemini in [false, true] {
            let body = encode(&chat, gemini).unwrap();
            assert!(body.to_string().contains("rules"));
            assert!(body.to_string().contains("read"));
            assert!(!body.to_string().contains("chat/completions"));
            let value = if gemini {
                json!({"candidates":[{"content":{"parts":[{"text":"hello"},{"functionCall":{"name":"read","args":{"file":"a"}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":2}})
            } else {
                json!({"content":[{"type":"text","text":"hello"},{"type":"tool_use","id":"call_1","name":"read","input":{"file":"a"}}],"usage":{"input_tokens":9,"output_tokens":2},"stop_reason":"tool_use"})
            };
            let result = complete(value, gemini).unwrap();
            assert_eq!(result["choices"][0]["message"]["content"], "hello");
            assert_eq!(result["choices"][0]["finish_reason"], "tool_calls");
            assert_eq!(result["usage"]["prompt_tokens"], 9);
        }
    }
}

fn encode_responses(chat: &Value) -> Result<Value> {
    let mut input = vec![];
    for m in chat["messages"]
        .as_array()
        .context("Missing conversation")?
    {
        if m["role"] == "tool" {
            input.push(json!({"type":"function_call_output","call_id":m["tool_call_id"],"output":m["content"]}));
            continue;
        }
        if !m["content"].is_null() {
            input.push(json!({"role":m["role"],"content":m["content"]}));
        }
        for c in m["tool_calls"].as_array().into_iter().flatten() {
            input.push(json!({"type":"function_call","call_id":c["id"],"name":c["function"]["name"],"arguments":c["function"]["arguments"]}));
        }
    }
    let mut body =
        json!({"model":chat["model"],"input":input,"stream":chat["stream"],"store":false});
    let tools: Vec<_> = chat["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            let mut f = t["function"].clone();
            f["type"] = json!("function");
            f
        })
        .collect();
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    for key in ["temperature", "top_p", "tool_choice"] {
        if !chat[key].is_null() {
            body[key] = chat[key].clone();
        }
    }
    if body["tool_choice"].is_object() {
        body["tool_choice"] =
            json!({"type":"function","name":chat["tool_choice"]["function"]["name"]});
    }
    if !chat["max_tokens"].is_null() {
        body["max_output_tokens"] = chat["max_tokens"].clone();
    }
    if !chat["reasoning_effort"].is_null() {
        body["reasoning"] = json!({"effort":chat["reasoning_effort"]});
    }
    Ok(body)
}
fn complete_responses(value: Value) -> Result<Value> {
    ensure!(
        value.get("error").is_none_or(Value::is_null) && value["status"] != "failed",
        "Upstream error"
    );
    let mut content = vec![];
    for item in value["output"]
        .as_array()
        .context("Missing response output")?
    {
        if item["type"] == "message" {
            for p in item["content"].as_array().into_iter().flatten() {
                if p["type"] == "output_text" {
                    content.push(json!({"type":"text","text":p["text"]}));
                }
            }
        } else if item["type"] == "function_call" {
            let args: Value =
                serde_json::from_str(item["arguments"].as_str().context("Missing arguments")?)?;
            content.push(
                json!({"type":"tool_use","id":item["call_id"],"name":item["name"],"input":args}),
            );
        }
    }
    let reason = if value["status"] == "incomplete" {
        "length"
    } else {
        "stop"
    };
    Ok(complete_parts(
        &content,
        false,
        reason,
        response_usage(&value["usage"]),
    ))
}

async fn pump_upstream(
    mut body: Incoming,
    tx: &mpsc::Sender<Bytes>,
    mut output: response::Output,
    passthrough: bool,
    gemini: bool,
    responses: bool,
) -> Result<()> {
    if !passthrough {
        let start = output.begin();
        if !start.is_empty() {
            tx.send(Bytes::from(start)).await?;
        }
    }
    let mut line = vec![];
    let mut data = vec![];
    let mut remaining = LIMIT;
    let mut ended = false;
    let mut tools = BTreeMap::<u64, u64>::new();
    let mut input = 0;
    let mut cache_read = 0;
    while let Some(frame) = body.frame().await {
        let bytes = match frame?.into_data() {
            Ok(v) => v,
            Err(_) => continue,
        };
        remaining = remaining
            .checked_sub(bytes.len())
            .context("Upstream body too large")?;
        for piece in bytes.split_inclusive(|b| *b == b'\n') {
            line.extend_from_slice(piece);
            if !line.ends_with(b"\n") {
                continue;
            }
            let s = std::str::from_utf8(&line)?.trim_end_matches(['\r', '\n']);
            if let Some(field) = s.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push(b'\n');
                }
                data.extend_from_slice(field.trim().as_bytes());
            } else if s.is_empty() && !data.is_empty() {
                let v: Value = serde_json::from_slice(&data)?;
                data.clear();
                ensure!(
                    v.get("error").is_none_or(Value::is_null) && v["type"] != "error",
                    "Upstream stream error"
                );
                let mut chunk = json!({"choices":[{"index":0,"delta":{},"finish_reason":null}]});
                if responses {
                    match v["type"].as_str() {
                        Some("response.output_text.delta") => {
                            chunk["choices"][0]["delta"]["content"] = v["delta"].clone()
                        }
                        Some("response.output_item.added")
                            if v["item"]["type"] == "function_call" =>
                        {
                            let index =
                                v["output_index"].as_u64().context("Missing output index")?;
                            let n = tools.len() as u64;
                            tools.insert(index, n);
                            chunk["choices"][0]["delta"]["tool_calls"] = json!([{"index":n,"id":v["item"]["call_id"],"type":"function","function":{"name":v["item"]["name"],"arguments":""}}]);
                        }
                        Some("response.function_call_arguments.delta") => {
                            let n = tools
                                .get(&v["output_index"].as_u64().context("Missing output index")?)
                                .context("Unknown tool")?;
                            chunk["choices"][0]["delta"]["tool_calls"] =
                                json!([{"index":n,"function":{"arguments":v["delta"]}}]);
                        }
                        Some("response.completed" | "response.incomplete") => {
                            ended = true;
                            chunk["choices"][0]["finish_reason"] =
                                json!(if v["type"] == "response.incomplete" {
                                    "length"
                                } else if tools.is_empty() {
                                    "stop"
                                } else {
                                    "tool_calls"
                                });
                            chunk["usage"] = response_usage(&v["response"]["usage"]);
                        }
                        Some("response.failed") => anyhow::bail!("Upstream response failed"),
                        _ => {}
                    }
                } else if gemini {
                    let mut calls = vec![];
                    let mut text = String::new();
                    for part in v["candidates"][0]["content"]["parts"]
                        .as_array()
                        .into_iter()
                        .flatten()
                    {
                        if let Some(s) = part["text"].as_str().filter(|_| part["thought"] != true) {
                            text.push_str(s);
                        }
                        if part["functionCall"].is_object() {
                            let f = &part["functionCall"];
                            let n = tools.len() as u64;
                            tools.insert(n, n);
                            calls.push(json!({"index":n,"id":format!("call_{n}"),"type":"function","function":{"name":f["name"],"arguments":f["args"].to_string()}}));
                        }
                    }
                    chunk["choices"][0]["delta"]["content"] = json!(text);
                    if !calls.is_empty() {
                        chunk["choices"][0]["delta"]["tool_calls"] = json!(calls);
                    }
                    if let Some(reason) = v["candidates"][0]["finishReason"].as_str() {
                        ended = true;
                        chunk["choices"][0]["finish_reason"] = json!(if reason == "MAX_TOKENS" {
                            "length"
                        } else if tools.is_empty() {
                            "stop"
                        } else {
                            "tool_calls"
                        });
                    }
                    if v["usageMetadata"].is_object() {
                        let usage = &v["usageMetadata"];
                        let reasoning = usage["thoughtsTokenCount"].as_u64().unwrap_or(0);
                        let generated = usage["candidatesTokenCount"].as_u64().unwrap_or(0);
                        chunk["usage"] = json!({
                            "prompt_tokens":usage["promptTokenCount"],
                            "completion_tokens":generated.saturating_add(reasoning),
                            "prompt_tokens_details":{"cached_tokens":usage["cachedContentTokenCount"]},
                            "completion_tokens_details":{"reasoning_tokens":reasoning}
                        });
                    }
                } else {
                    match v["type"].as_str() {
                        Some("message_start") => {
                            let usage = &v["message"]["usage"];
                            cache_read = usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
                            input = usage["input_tokens"]
                                .as_u64()
                                .unwrap_or(0)
                                .saturating_add(cache_read)
                                .saturating_add(
                                    usage["cache_creation_input_tokens"].as_u64().unwrap_or(0),
                                );
                            chunk["usage"] = json!({"prompt_tokens":input,"completion_tokens":0,
                                "prompt_tokens_details":{"cached_tokens":cache_read}});
                        }
                        Some("content_block_start") => {
                            let b = &v["content_block"];
                            if b["type"] == "tool_use" {
                                let n = tools.len() as u64;
                                tools.insert(v["index"].as_u64().context("Missing tool index")?, n);
                                chunk["choices"][0]["delta"]["tool_calls"] = json!([{"index":n,"id":b["id"],"type":"function","function":{"name":b["name"],"arguments":""}}]);
                            } else if let Some(t) = b["text"].as_str() {
                                chunk["choices"][0]["delta"]["content"] = json!(t);
                            }
                        }
                        Some("content_block_delta") => {
                            let d = &v["delta"];
                            if let Some(t) = d["text"].as_str() {
                                chunk["choices"][0]["delta"]["content"] = json!(t);
                            } else if let Some(a) = d["partial_json"].as_str() {
                                let n = tools
                                    .get(&v["index"].as_u64().context("Missing tool index")?)
                                    .context("Unknown tool")?;
                                chunk["choices"][0]["delta"]["tool_calls"] =
                                    json!([{"index":n,"function":{"arguments":a}}]);
                            }
                        }
                        Some("message_delta") => {
                            chunk["choices"][0]["finish_reason"] =
                                json!(match v["delta"]["stop_reason"].as_str() {
                                    Some("max_tokens") => "length",
                                    Some("tool_use") => "tool_calls",
                                    _ => "stop",
                                });
                            chunk["usage"] = json!({"prompt_tokens":input,"completion_tokens":v["usage"]["output_tokens"],
                                "prompt_tokens_details":{"cached_tokens":cache_read}});
                        }
                        Some("message_stop") => ended = true,
                        _ => {}
                    }
                }
                if chunk["choices"][0]["delta"]
                    .as_object()
                    .is_some_and(|m| m.is_empty())
                    && chunk["choices"][0]["finish_reason"].is_null()
                {
                    if chunk["usage"].is_object() {
                        chunk["choices"] = json!([]);
                    } else {
                        line.clear();
                        if ended && !gemini {
                            break;
                        }
                        continue;
                    }
                }
                let events = if passthrough {
                    format!("data: {chunk}\n\n")
                } else {
                    output.delta(&chunk, true)?
                };
                if !events.is_empty() {
                    tx.send(Bytes::from(events)).await?;
                }
                if ended && !gemini {
                    break;
                }
            }
            line.clear();
        }
        if ended && !gemini {
            break;
        }
    }
    ensure!(ended, "Upstream stream interrupted");
    tx.send(Bytes::from(if passthrough {
        "data: [DONE]\n\n".to_owned()
    } else {
        output.finish(true)?.1
    }))
    .await?;
    Ok(())
}

#[cfg(test)]
pub(super) mod parallel_regression_tests {
    use super::*;

    pub(crate) fn conversation() -> Value {
        json!({"model":"deepseek-chat","messages":[
            {"role":"system","content":[{"type":"text","text":"rule one"},{"type":"text","text":"rule two"}]},
            {"role":"user","content":[{"type":"text","text":"MARKER"},{"type":"text","text":"second part"}]},
            {"role":"assistant","content":null,"tool_calls":[
                {"id":"a","function":{"name":"read_first","arguments":"{}"}},
                {"id":"b","function":{"name":"read_second","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"a","content":{"value":42}},
            {"role":"tool","tool_call_id":"b","content":null},
            {"role":"user","content":[{"type":"text","text":"continue"},{"type":"text","text":"please"}]}
        ]})
    }

    #[test]
    fn parallel_tools_and_multipart_text_form_alternating_native_turns() {
        for gemini in [false, true] {
            let body = encode(&conversation(), gemini).unwrap();
            let rows = body[if gemini { "contents" } else { "messages" }]
                .as_array()
                .unwrap();
            assert_eq!(rows.len(), 3);
            assert_eq!(
                rows.iter()
                    .map(|m| m["role"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                vec!["user", if gemini { "model" } else { "assistant" }, "user"]
            );
            let field = if gemini { "parts" } else { "content" };
            assert_eq!(rows[0][field].as_array().unwrap().len(), 2);
            let last = rows[2][field].as_array().unwrap();
            assert_eq!(last.len(), 4);
            if gemini {
                assert_eq!(last[0]["functionResponse"]["name"], "read_first");
                assert_eq!(
                    last[0]["functionResponse"]["response"]["result"],
                    r#"{"value":42}"#
                );
                assert_eq!(last[1]["functionResponse"]["name"], "read_second");
                assert_eq!(last[1]["functionResponse"]["response"]["result"], "");
                assert_eq!(
                    body["systemInstruction"]["parts"][0]["text"],
                    "rule one\nrule two"
                );
            } else {
                assert_eq!(last[0]["tool_use_id"], "a");
                assert_eq!(last[0]["content"], r#"{"value":42}"#);
                assert_eq!(last[1]["tool_use_id"], "b");
                assert_eq!(last[1]["content"], "");
                assert_eq!(body["system"], "rule one\nrule two");
            }
        }
        assert_eq!(
            tool_text(&json!([{"type":"text","text":"one"},{"type":"text","text":"two"}])),
            "one\ntwo"
        );
        assert_eq!(tool_text(&json!(false)), "false");
        assert!(text_parts(&json!([{"type":"image_url","image_url":"secret"}])).is_err());
    }

    #[test]
    fn responses_usage_preserves_cache_and_reasoning_without_double_counting() {
        let usage = json!({"input_tokens":20,"output_tokens":12,
            "input_tokens_details":{"cached_tokens":8},"output_tokens_details":{"reasoning_tokens":5}});
        let response = json!({"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}],"usage":usage});
        let converted = complete_responses(response).unwrap();
        assert_eq!(converted["usage"]["total_tokens"], 32);
        assert_eq!(converted["usage"]["prompt_tokens"], 20);
        assert_eq!(converted["usage"]["completion_tokens"], 12);
        assert_eq!(
            converted["usage"]["prompt_tokens_details"]["cached_tokens"],
            8
        );
        assert_eq!(
            converted["usage"]["completion_tokens_details"]["reasoning_tokens"],
            5
        );
    }
}
