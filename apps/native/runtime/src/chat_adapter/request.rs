use super::*;
use anyhow::bail;

// Chat has a flat function namespace; keep the inverse map per request.
#[derive(Clone)]
pub(super) struct Tool {
    pub namespace: Option<String>,
    pub name: String,
    pub custom: bool,
}
pub(super) type Names = BTreeMap<String, Tool>;
pub(super) struct Chat {
    pub body: Value,
    pub names: Names,
}
fn list(v: &Value) -> Result<&[Value]> {
    Ok(v.as_array().context("Expected list")?)
}
fn string(v: &Value) -> Result<&str> {
    v.as_str().context("Expected text")
}
fn text(v: &Value) -> Result<String> {
    if let Some(s) = v.as_str() {
        return Ok(s.to_owned());
    }
    let mut parts = vec![];
    for part in list(v)? {
        ensure!(
            matches!(
                part["type"].as_str(),
                Some("input_text" | "output_text" | "text")
            ),
            "Unsupported content"
        );
        parts.push(string(&part["text"])?);
    }
    Ok(parts.join("\n"))
}
fn role(v: &Value) -> Result<&str> {
    Ok(match string(v)? {
        "developer" | "system" => "system",
        "user" => "user",
        "assistant" | "model" => "assistant",
        _ => bail!("Unsupported role"),
    })
}
fn name(namespace: Option<&str>, function: &str) -> Result<String> {
    use sha2::{Digest, Sha256};
    for part in namespace.into_iter().chain([function]) {
        ensure!(
            !part.trim().is_empty() && !part.chars().any(char::is_control),
            "Invalid tool name"
        );
    }
    let flat = namespace.map_or_else(|| function.to_owned(), |ns| format!("{ns}__{function}"));
    if flat.len() <= 64
        && flat
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Ok(flat);
    }
    let digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(namespace, function))?)
    );
    let prefix: String = function
        .chars()
        .take(30)
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    Ok(format!("{prefix}_{}", &digest[..32]))
}
fn normalize_gemini_type(raw: &str) -> Option<&'static str> {
    match raw {
        "OBJECT" | "object" => Some("object"),
        "STRING" | "string" => Some("string"),
        "INTEGER" | "integer" => Some("integer"),
        "NUMBER" | "number" => Some("number"),
        "BOOLEAN" | "boolean" => Some("boolean"),
        "ARRAY" | "array" => Some("array"),
        "NULL" | "null" => Some("null"),
        _ => None,
    }
}

/// Convert a Gemini OpenAPI/Protobuf `Schema` object (e.g. `type: "OBJECT"`,
/// `type: "INTEGER"`, `nullable: true`) into standard lowercase JSON Schema
/// accepted by strict OpenAI Chat Completions providers.
pub(crate) fn normalize_gemini_schema(schema: &Value) -> Value {
    let Some(obj) = schema.as_object() else {
        return schema.clone();
    };
    let mut out = serde_json::Map::with_capacity(obj.len());
    let nullable = obj.get("nullable").and_then(Value::as_bool) == Some(true);
    for (k, v) in obj {
        match k.as_str() {
            "nullable" | "propertyOrdering" => continue,
            "minItems" | "maxItems" | "minLength" | "maxLength" | "minProperties"
            | "maxProperties" => {
                if let Some(n) = v.as_str().and_then(|s| s.parse::<u64>().ok()) {
                    out.insert(k.clone(), json!(n));
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
            "minimum" | "maximum" => {
                if let Some(n) = v.as_str().and_then(|s| s.parse::<f64>().ok()) {
                    out.insert(k.clone(), json!(n));
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
            "type" => {
                if let Some(raw) = v.as_str()
                    && let Some(lower) = normalize_gemini_type(raw)
                {
                    if nullable && lower != "null" {
                        out.insert(k.clone(), json!([lower, "null"]));
                    } else {
                        out.insert(k.clone(), json!(lower));
                    }
                } else if let Some(arr) = v.as_array() {
                    let mapped: Vec<Value> = arr
                        .iter()
                        .map(|item| {
                            item.as_str()
                                .and_then(normalize_gemini_type)
                                .map(|s| json!(s))
                                .unwrap_or_else(|| item.clone())
                        })
                        .collect();
                    out.insert(k.clone(), Value::Array(mapped));
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
            "properties" | "$defs" | "definitions" => {
                if let Some(map) = v.as_object() {
                    let mut next = serde_json::Map::with_capacity(map.len());
                    for (prop_name, prop_schema) in map {
                        next.insert(prop_name.clone(), normalize_gemini_schema(prop_schema));
                    }
                    out.insert(k.clone(), Value::Object(next));
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
            "items" | "additionalProperties" | "not" => {
                if v.is_object() {
                    out.insert(k.clone(), normalize_gemini_schema(v));
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
            "anyOf" | "oneOf" | "allOf" | "prefixItems" => {
                if let Some(arr) = v.as_array() {
                    out.insert(
                        k.clone(),
                        Value::Array(arr.iter().map(normalize_gemini_schema).collect()),
                    );
                } else {
                    out.insert(k.clone(), v.clone());
                }
            }
            _ => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(out)
}

fn declaration(
    tools: &mut Vec<Value>,
    names: &mut Names,
    tool: &Value,
    ns: Option<&str>,
    schema: &Value,
    custom: bool,
) -> Result<()> {
    let function = string(&tool["name"])?;
    let alias = name(ns, function)?;
    let info = Tool {
        namespace: ns.map(str::to_owned),
        name: function.into(),
        custom,
    };
    ensure!(
        names.insert(alias.clone(), info).is_none(),
        "Duplicate or ambiguous tool"
    );
    let mut spec = json!({"name":alias,"description":tool["description"].as_str().unwrap_or_default(),"parameters":{"type":"object","properties":{}}});
    if custom {
        ensure!(
            (tool["format"].is_null() || tool["format"] == json!({"type":"text"}))
                && schema.is_null(),
            "Cannot enforce custom grammar"
        );
        spec["parameters"] = json!({"type":"object","properties":{"input":{"type":"string","description":"Exact raw tool input"}},"required":["input"],"additionalProperties":false});
    } else if !schema.is_null() {
        ensure!(schema.is_object(), "Invalid tool schema");
        spec["parameters"] = schema.clone();
    }
    if tool["strict"] == true {
        spec["strict"] = json!(true)
    }
    tools.push(json!({"type":"function","function":spec}));
    Ok(())
}
fn translate_tools(protocol: Protocol, data: &Value, body: &mut Value) -> Result<Names> {
    let mut tools = vec![];
    let mut names = Names::new();
    if !data["tools"].is_null() {
        for t in list(&data["tools"])? {
            match protocol {
                Protocol::Responses if t["type"] == "namespace" => {
                    for nested in list(&t["tools"])? {
                        ensure!(
                            nested["type"] == "function" || nested["type"] == "custom",
                            "Unsupported nested tool"
                        );
                        declaration(
                            &mut tools,
                            &mut names,
                            nested,
                            Some(string(&t["name"])?),
                            &nested["parameters"],
                            nested["type"] == "custom",
                        )?;
                    }
                }
                Protocol::Responses if t["type"] == "function" || t["type"] == "custom" => {
                    declaration(
                        &mut tools,
                        &mut names,
                        t,
                        None,
                        &t["parameters"],
                        t["type"] == "custom",
                    )?
                }
                Protocol::Messages if t["type"].is_null() || t["type"] == "custom" => {
                    declaration(&mut tools, &mut names, t, None, &t["input_schema"], false)?
                }
                Protocol::Gemini if t.as_object().is_some_and(|o| o.len() == 1) => {
                    for f in list(&t["functionDeclarations"])? {
                        let schema = match f.get("parametersJsonSchema") {
                            Some(s) if !s.is_null() => s.clone(),
                            _ => normalize_gemini_schema(&f["parameters"]),
                        };
                        declaration(&mut tools, &mut names, f, None, &schema, false)?;
                    }
                }
                _ => bail!("Unsupported tool"),
            }
        }
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools)
    }
    let config = &data["toolConfig"]["functionCallingConfig"];
    let choice = &data["tool_choice"];
    let mode = if !config.is_null() {
        &config["mode"]
    } else if choice.is_object() {
        &choice["type"]
    } else {
        choice
    };
    let allowed = &config["allowedFunctionNames"];
    if !mode.is_null() {
        body["tool_choice"] = match string(mode)? {
            "auto" | "AUTO" if allowed.is_null() => json!("auto"),
            "none" | "NONE" => json!("none"),
            "required" | "any" | "ANY" if allowed.is_null() => json!("required"),
            "function" | "custom" | "tool" | "ANY" => {
                let id = if !allowed.is_null() {
                    ensure!(list(allowed)?.len() == 1, "Unsupported tool subset");
                    string(&allowed[0])?
                } else {
                    string(&choice["name"])?
                };
                let ns = choice["namespace"].as_str();
                let alias = name(ns, id)?;
                let info = names.get(&alias).context("Unknown function")?;
                ensure!(
                    info.namespace.as_deref() == ns
                        && info.name == id
                        && info.custom == (choice["type"] == "custom"),
                    "Wrong tool choice"
                );
                json!({"type":"function","function":{"name":alias}})
            }
            _ => bail!("Unsupported tool selection"),
        };
    }
    if choice["disable_parallel_tool_use"] == true {
        body["parallel_tool_calls"] = json!(false)
    }
    Ok(names)
}
fn call(id: &str, name: &str, args: &str) -> Value {
    json!({"id":id,"type":"function","function":{"name":name,"arguments":args}})
}
fn result(id: &str, text: String) -> Value {
    json!({"role":"tool","tool_call_id":id,"content":text})
}
fn responses(data: &Value, messages: &mut Vec<Value>) -> Result<()> {
    ensure!(
        data["previous_response_id"].is_null() && data["conversation"].is_null(),
        "Stateful requests unsupported"
    );
    if !data["instructions"].is_null() {
        messages.push(json!({"role":"system","content":string(&data["instructions"])?}))
    }
    if let Some(s) = data["input"].as_str() {
        messages.push(json!({"role":"user","content":s}));
        return Ok(());
    }
    let mut call_types = BTreeMap::new();
    for item in list(&data["input"])? {
        match item["type"].as_str() {
            None | Some("message") => {
                let role = role(&item["role"])?;
                let content = &item["content"];
                let value = if role == "user"
                    && content
                        .as_array()
                        .is_some_and(|a| a.iter().any(|p| p["type"] == "input_image"))
                {
                    let mut parts = vec![];
                    for p in list(content)? {
                        parts.push(match p["type"].as_str() {
                            Some("input_text" | "text") => {
                                json!({"type":"text","text":string(&p["text"])?})
                            }
                            Some("input_image") => image(p)?,
                            _ => bail!("Unsupported image content"),
                        });
                    }
                    Value::Array(parts)
                } else {
                    json!(text(content)?)
                };
                messages.push(json!({"role":role,"content":value}));
            }
            Some("function_call" | "custom_tool_call") => {
                let id = string(&item["call_id"])?;
                let custom = item["type"] == "custom_tool_call";
                ensure!(call_types.insert(id, custom).is_none(), "Duplicate call ID");
                let args = if custom {
                    json!({"input":string(&item["input"])?}).to_string()
                } else {
                    string(&item["arguments"])?.to_owned()
                };
                let f = call(
                    id,
                    &name(item["namespace"].as_str(), string(&item["name"])?)?,
                    &args,
                );
                if let Some(calls) = messages
                    .last_mut()
                    .and_then(|v| v["tool_calls"].as_array_mut())
                {
                    calls.push(f)
                } else {
                    messages.push(json!({"role":"assistant","tool_calls":[f]}))
                }
            }
            Some("function_call_output" | "custom_tool_call_output") => {
                let id = string(&item["call_id"])?;
                ensure!(
                    call_types.remove(id) == Some(item["type"] == "custom_tool_call_output"),
                    "Mismatched result type"
                );
                messages.push(result(id, text(&item["output"])?))
            }
            _ => bail!("Unsupported response item"),
        }
    }
    Ok(())
}
fn image(part: &Value) -> Result<Value> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let (mime, encoded) = if part["type"] == "input_image" {
        ensure!(part["file_id"].is_null(), "Unsupported file reference");
        string(&part["image_url"])?
            .strip_prefix("data:")
            .and_then(|s| s.split_once(";base64,"))
            .context("Inline image required")?
    } else if part["type"] == "image" {
        let src = &part["source"];
        ensure!(src["type"] == "base64", "Inline image required");
        (string(&src["media_type"])?, string(&src["data"])?)
    } else {
        let src = &part["inlineData"];
        (string(&src["mimeType"])?, string(&src["data"])?)
    };
    ensure!(
        matches!(
            mime,
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        ) && !encoded.is_empty()
            && STANDARD.decode(encoded).is_ok(),
        "Invalid inline image"
    );
    let mut out =
        json!({"type":"image_url","image_url":{"url":format!("data:{mime};base64,{encoded}")}});
    if !part["detail"].is_null() {
        ensure!(
            matches!(part["detail"].as_str(), Some("auto" | "low" | "high")),
            "Invalid image detail"
        );
        out["image_url"]["detail"] = part["detail"].clone();
    }
    Ok(out)
}
fn blocks(data: &Value, gemini: bool, messages: &mut Vec<Value>) -> Result<()> {
    let system = if gemini {
        &data["systemInstruction"]["parts"]
    } else {
        &data["system"]
    };
    if !system.is_null() {
        let content = if gemini {
            list(system)?
                .iter()
                .map(|p| string(&p["text"]))
                .collect::<Result<Vec<_>>>()?
                .join("\n")
        } else {
            text(system)?
        };
        messages.push(json!({"role":"system","content":content}));
    }
    // Gemini may omit IDs. A name alone must identify exactly one pending call.
    let mut pending = Vec::<(String, String)>::new();
    for item in list(&data[if gemini { "contents" } else { "messages" }])? {
        let role = if gemini && item["role"].is_null() {
            "user"
        } else {
            role(&item["role"])?
        };
        let parts = &item[if gemini { "parts" } else { "content" }];
        if let Some(s) = parts.as_str() {
            messages.push(json!({"role":role,"content":s}));
            continue;
        }
        let mut texts = vec![];
        let mut mixed = vec![];
        let images = role == "user"
            && list(parts)?.iter().any(|p| {
                if gemini {
                    p.get("inlineData").is_some()
                } else {
                    p["type"] == "image"
                }
            });
        let mut calls = vec![];
        for part in list(parts)? {
            if gemini {
                ensure!(
                    part.as_object().is_some_and(|o| o.keys().all(|k| matches!(
                        k.as_str(),
                        "text" | "functionCall" | "functionResponse" | "inlineData"
                    )) && [
                        "text",
                        "functionCall",
                        "functionResponse",
                        "inlineData"
                    ]
                    .iter()
                    .filter(|k| o.contains_key(**k))
                    .count()
                        == 1),
                    "Unsupported Gemini part"
                )
            }
            if (gemini && part["text"].is_string()) || (!gemini && part["type"] == "text") {
                ensure!(calls.is_empty(), "Cannot move text before tool calls");
                let value = string(&part["text"])?;
                if images {
                    mixed.push(json!({"type":"text","text":value}));
                } else {
                    texts.push(value);
                }
            } else if images
                && (if gemini {
                    part["inlineData"].is_object()
                } else {
                    part["type"] == "image"
                })
            {
                mixed.push(image(part)?);
            } else if role == "assistant"
                && (if gemini {
                    part["functionCall"].is_object()
                } else {
                    part["type"] == "tool_use"
                })
            {
                let f = if gemini { &part["functionCall"] } else { part };
                let function = string(&f["name"])?;
                let id = if gemini && f["id"].is_null() {
                    format!("call_{}_{}", messages.len(), calls.len())
                } else {
                    string(&f["id"])?.to_owned()
                };
                let args = &f[if gemini { "args" } else { "input" }];
                ensure!(args.is_object(), "Invalid tool input");
                calls.push(call(&id, &name(None, function)?, &args.to_string()));
                if gemini {
                    pending.push((function.into(), id));
                }
            } else if role == "user" && gemini && part["functionResponse"].is_object() {
                ensure!(
                    mixed.is_empty() && texts.is_empty(),
                    "Tool results must come first"
                );
                let r = &part["functionResponse"];
                ensure!(
                    r["parts"].is_null() && r["response"].is_object(),
                    "Unsupported tool result"
                );
                if r["id"].is_null() {
                    ensure!(
                        pending
                            .iter()
                            .filter(|(name, _)| r["name"] == *name)
                            .count()
                            == 1,
                        "Ambiguous tool result"
                    );
                }
                let i = pending
                    .iter()
                    .position(|(name, id)| {
                        r["name"] == *name && (r["id"].is_null() || r["id"] == *id)
                    })
                    .context("Unknown tool call")?;
                messages.push(result(&pending.remove(i).1, r["response"].to_string()));
            } else if role == "user" && !gemini && part["type"] == "tool_result" {
                ensure!(
                    mixed.is_empty() && texts.is_empty(),
                    "Tool results must come first"
                );
                let mut output = text(&part["content"])?;
                if part["is_error"] == true {
                    output.insert_str(0, "Tool error: ")
                }
                messages.push(result(string(&part["tool_use_id"])?, output));
            } else {
                bail!("Unsupported content block")
            }
        }
        if !mixed.is_empty() {
            messages.push(json!({"role":role,"content":mixed}));
        } else if !calls.is_empty() || !texts.is_empty() {
            let mut msg = json!({"role":role,"content":texts.join("\n")});
            if !calls.is_empty() {
                msg["tool_calls"] = Value::Array(calls)
            }
            messages.push(msg);
        }
    }
    Ok(())
}
pub(super) fn convert(protocol: Protocol, data: &Value, model: &str, stream: bool) -> Result<Chat> {
    let mut messages = vec![];
    match protocol {
        Protocol::Responses => responses(data, &mut messages)?,
        Protocol::Gemini => blocks(data, true, &mut messages)?,
        Protocol::Messages => blocks(data, false, &mut messages)?,
    }
    ensure!(!messages.is_empty(), "Empty request");
    // Chat requires a contiguous group of results after each assistant tool turn.
    let mut waiting = std::collections::BTreeSet::new();
    for msg in &messages {
        if msg["role"] == "tool" {
            ensure!(
                waiting.remove(string(&msg["tool_call_id"])?),
                "Unexpected tool result"
            );
        } else {
            ensure!(waiting.is_empty(), "Missing tool result");
            for c in msg["tool_calls"].as_array().into_iter().flatten() {
                let id = string(&c["id"])?;
                ensure!(
                    !id.trim().is_empty() && waiting.insert(id),
                    "Invalid tool ID"
                );
            }
        }
    }
    ensure!(waiting.is_empty(), "Incomplete tool turn");
    let mut body = json!({"model":model,"messages":messages,"stream":stream});
    if stream {
        body["stream_options"] = json!({"include_usage":true})
    }
    let names = translate_tools(protocol, data, &mut body)?;
    let effort = match protocol {
        Protocol::Responses => &data["reasoning"]["effort"],
        Protocol::Messages => &data["output_config"]["effort"],
        Protocol::Gemini => &data["generationConfig"]["thinkingConfig"]["thinkingLevel"],
    };
    if !effort.is_null() {
        let level = string(effort)?.to_ascii_lowercase();
        ensure!(
            matches!(
                level.as_str(),
                "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
            ),
            "Unsupported reasoning effort"
        );
        body["reasoning_effort"] = json!(level);
    }
    let cfg = if protocol == Protocol::Gemini {
        &data["generationConfig"]
    } else {
        data
    };
    ensure!(
        cfg["responseModalities"].is_null()
            && cfg["responseSchema"].is_null()
            && cfg["responseMimeType"].is_null()
            && cfg["responseJsonSchema"].is_null()
            && data["output_config"]["format"].is_null()
            && data["modalities"].is_null(),
        "Unsupported output"
    );
    let format = &data["text"]["format"];
    if !format.is_null() && format["type"] != "text" {
        ensure!(format["type"] == "json_schema", "Unsupported format");
        let mut schema = format.clone();
        schema.as_object_mut().unwrap().remove("type");
        body["response_format"] = json!({"type":"json_schema","json_schema":schema});
    }
    for (from, to) in [
        ("max_output_tokens", "max_tokens"),
        ("max_tokens", "max_tokens"),
        ("maxOutputTokens", "max_tokens"),
        ("temperature", "temperature"),
        ("top_p", "top_p"),
        ("topP", "top_p"),
        ("stopSequences", "stop"),
        ("stop_sequences", "stop"),
        ("parallel_tool_calls", "parallel_tool_calls"),
    ] {
        if !cfg[from].is_null() {
            body[to] = cfg[from].clone()
        }
    }
    Ok(Chat { body, names })
}
