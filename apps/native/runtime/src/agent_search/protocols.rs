use super::*;
const BAD: StatusCode = StatusCode::BAD_REQUEST;
const FAILED: StatusCode = StatusCode::BAD_GATEWAY;
pub(super) fn single(v: &Value) -> Option<&Value> {
    match v.as_array()?.as_slice() {
        [one] => Some(one),
        _ => None,
    }
}
pub(super) fn query_text(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 8192)
}
pub(super) fn source(v: &Value) -> Option<&str> {
    let raw = v.as_str()?;
    let url = url::Url::parse(raw).ok()?;
    let public_host = match url.host()? {
        url::Host::Domain(host) => {
            let host = host.trim_end_matches('.');
            host.contains('.')
                && !host.ends_with(".localhost")
                && !host.ends_with(".local")
                && host.split('.').all(|label| {
                    !label.is_empty()
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
        }
        url::Host::Ipv4(ip) => {
            !(ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_broadcast())
        }
        url::Host::Ipv6(ip) => {
            !(ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.to_ipv4().is_some())
        }
    };
    (public_host
        && (raw.starts_with("https://") || raw.starts_with("http://"))
        && !raw.contains('\\')
        && !raw.chars().any(char::is_whitespace)
        && url.username().is_empty()
        && url.password().is_none()
        && !raw.chars().any(char::is_control))
    .then_some(raw)
}
pub(super) fn user_text<'a>(array: &'a Value, parts: &str) -> Option<&'a str> {
    let turn = single(array)?;
    if turn["role"] != "user" {
        return None;
    }
    query_text(&single(&turn[parts])?["text"])
}
pub(super) fn gemini_query(data: &Value, effort: Option<&str>) -> Option<Value> {
    let tool = single(&data["tools"])?;
    if tool.as_object()?.len() != 1 || !tool["googleSearch"].is_object() {
        return None;
    }
    let q = user_text(&data["contents"], "parts")?;
    let mut request =
        json!({"contents":[{"role":"user","parts":[{"text":q}]}],"tools":[{"googleSearch":{}}]});
    if let Some(level) = effort {
        request["generationConfig"] =
            json!({"thinkingConfig":{"thinkingLevel":level.to_ascii_uppercase()}});
    }
    Some(request)
}
pub(super) fn extract_responses_citations(result: &Value) -> Option<(String, Vec<(String, String)>)> {
    if !result["error"].is_null() || result.get("status").is_some_and(|s| s != "completed") {
        return None;
    }
    let mut searched = false;
    let mut texts = Vec::new();
    let mut links: Vec<(String, String)> = Vec::new();
    for item in result["output"].as_array()? {
        if item["type"] == "web_search_call" {
            if item["status"] != "completed" {
                return None;
            }
            searched = true;
            continue;
        }
        if !searched || item["type"] != "message" {
            continue;
        }
        if item.get("status").is_some_and(|s| s != "completed")
            || item.get("role").is_some_and(|r| r != "assistant")
        {
            return None;
        }
        for part in item["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["type"] == "output_text")
        {
            let Some(text) = part["text"].as_str().filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            texts.push(text);
            for annotation in part["annotations"].as_array().into_iter().flatten() {
                if annotation["type"] == "url_citation" {
                    let url = source(&annotation["url"])?;
                    if !links.iter().any(|(existing, _)| existing == url) {
                        let title = annotation["title"].as_str().unwrap_or_default().to_owned();
                        links.push((url.to_owned(), title));
                    }
                }
            }
        }
    }
    (!texts.is_empty() && !links.is_empty()).then(|| (texts.join("\n"), links))
}
fn format_sources(text: String, links: Vec<(String, String)>) -> String {
    let urls = links.into_iter().map(|(url, _)| url).collect::<Vec<_>>();
    format!("{text}\n\nSources:\n{}", urls.join("\n"))
}
pub(super) fn citations(result: &Value) -> Option<String> {
    let (text, links) = extract_responses_citations(result)?;
    Some(format_sources(text, links))
}
pub(super) fn extract_gemini_citations(result: &Value) -> Option<(String, Vec<(String, String)>)> {
    if !verified_gemini(result) {
        return None;
    }
    let c = single(&result["candidates"])?;
    let text = c["content"]["parts"]
        .as_array()?
        .iter()
        .filter(|p| p["thought"] != true)
        .filter_map(|p| p["text"].as_str())
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        return None;
    }
    let mut links: Vec<(String, String)> = Vec::new();
    for chunk in c["groundingMetadata"]["groundingChunks"].as_array()? {
        let url = source(&chunk["web"]["uri"])?;
        if !links.iter().any(|(existing, _)| existing == url) {
            let title = chunk["web"]["title"].as_str().unwrap_or_default().to_owned();
            links.push((url.to_owned(), title));
        }
    }
    (!links.is_empty()).then_some((text, links))
}
pub(super) fn gemini_search_answer(query: &str, text: String, links: Vec<(String, String)>) -> Value {
    let chunks = links
        .into_iter()
        .map(|(uri, title)| json!({"web": {"uri": uri, "title": title}}))
        .collect::<Vec<_>>();
    json!({
        "candidates": [{
            "finishReason": "STOP",
            "content": {"role": "model", "parts": [{"text": text}]},
            "groundingMetadata": {
                "webSearchQueries": [query],
                "groundingChunks": chunks
            }
        }]
    })
}
pub(super) fn messages_search_answer(query: &str, text: String, links: Vec<(String, String)>) -> Value {
    let rows = links
        .into_iter()
        .map(|(url, title)| json!({"type": "web_search_result", "url": url, "title": title}))
        .collect::<Vec<_>>();
    json!({
        "stop_reason": "end_turn",
        "content": [
            {"type": "server_tool_use", "id": "matou_search_1", "name": "web_search", "input": {"query": query}},
            {"type": "web_search_tool_result", "tool_use_id": "matou_search_1", "content": rows},
            {"type": "text", "text": text}
        ]
    })
}
pub(super) fn verified_gemini(result: &Value) -> bool {
    let Some(c) = single(&result["candidates"]) else {
        return false;
    };
    let grounding = &c["groundingMetadata"];
    result["error"].is_null()
        && c["finishReason"] == "STOP"
        && result["promptFeedback"]["blockReason"].is_null()
        && c["content"]["parts"].as_array().is_some_and(|parts| {
            parts.iter().any(|p| {
                p["thought"] != true && p["text"].as_str().is_some_and(|s| !s.trim().is_empty())
            })
        })
        && grounding["webSearchQueries"]
            .as_array()
            .is_some_and(|qs| qs.iter().any(|q| query_text(q).is_some()))
        && grounding["groundingChunks"]
            .as_array()
            .is_some_and(|chunks| {
                !chunks.is_empty() && chunks.iter().all(|c| source(&c["web"]["uri"]).is_some())
            })
}
pub(super) fn verified_messages(result: &Value) -> bool {
    let Some(parts) = result["content"].as_array() else {
        return false;
    };
    if !result["error"].is_null() || result["stop_reason"] != "end_turn" {
        return false;
    }
    let mut pending = std::collections::BTreeSet::new();
    let mut found = false;
    for p in parts {
        if p["type"] == "server_tool_use" && p["name"] == "web_search" {
            let Some(id) = query_text(&p["id"]) else {
                return false;
            };
            if !pending.insert(id) {
                return false;
            }
        } else if p["type"] == "web_search_tool_result" {
            let Some(id) = query_text(&p["tool_use_id"]) else {
                return false;
            };
            let Some(rows) = p["content"].as_array() else {
                return false;
            };
            if !pending.remove(id)
                || rows
                    .iter()
                    .any(|row| row["type"] != "web_search_result" || source(&row["url"]).is_none())
            {
                return false;
            }
            found |= !rows.is_empty();
        }
    }
    found && pending.is_empty()
}
// Only forward the query, not the card history or the original tool definitions.
fn messages_request(model: &str, query: &str) -> Value {
    json!({"model":model,"max_tokens":2048,"messages":[{"role":"user","content":format!("Use web_search for this query and cite sources: {query}")}],
        "tools":[{"type":"web_search_20250305","name":"web_search","max_uses":1}],"thinking":{"type":"disabled"}})
}

fn messages_answer(result: &Value, query: &str) -> Option<Value> {
    if !verified_messages(result) {
        return None;
    }
    let parts = result["content"].as_array()?;
    let text = parts
        .iter()
        .filter(|p| p["type"] == "text")
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        return None;
    }
    let chunks = parts.iter().filter(|p| p["type"] == "web_search_tool_result").flat_map(|p|p["content"].as_array().into_iter().flatten()).map(|item| {
        json!({"web":{"uri":item["url"],"title":item["title"].as_str().unwrap_or_default()}})
    }).collect::<Vec<_>>();
    Some(
        json!({"candidates":[{"finishReason":"STOP","content":{"role":"model","parts":[{"text":text}]},
        "groundingMetadata":{"webSearchQueries":[query],"groundingChunks":chunks}}]}),
    )
}

impl State {
    async fn search_messages(&self, dest: &Destination, query: &str) -> Result<Value, SearchError> {
        let result = dest
            .fetch(&self.proxy, "/messages", messages_request(&dest.model, query))
            .await?;
        messages_answer(&result, query).ok_or(SearchError::Unverified)
    }

    async fn responses_subscription_search(
        &self,
        sub: &SubscriptionSearch,
        query: &str,
    ) -> Result<(String, Vec<(String, String)>), SearchError> {
        let mut request = json!({
            "model": format!("{}/{}", sub.binding.model_prefix(), sub.model),
            "input": query,
            "tools": [{"type": "web_search"}],
            "tool_choice": "required",
            "store": false,
        });
        if let Some(level) = &self.effort {
            request["reasoning"] = json!({"effort": level});
        }
        let result = sub.fetch("/v1/responses", request).await?;
        extract_responses_citations(&result).ok_or(SearchError::Unverified)
    }

    async fn gemini_subscription_search(
        &self,
        sub: &SubscriptionSearch,
        query: &str,
    ) -> Result<Value, SearchError> {
        let mut request = json!({
            "contents": [{"role": "user", "parts": [{"text": query}]}],
            "tools": [{"googleSearch": {}}],
        });
        if let Some(level) = &self.effort {
            request["generationConfig"] = if level == "none" {
                json!({"thinkingConfig": {"thinkingBudget": 0}})
            } else if level == "enabled" {
                json!({"thinkingConfig": {"thinkingBudget": -1}})
            } else {
                json!({"thinkingConfig": {"thinkingLevel": level.to_ascii_uppercase()}})
            };
        }
        let path = format!(
            "/v1beta/models/{}/{}:generateContent",
            sub.binding.model_prefix(),
            sub.model
        );
        let result = sub.fetch(&path, request).await?;
        if !verified_gemini(&result) {
            return Err(SearchError::Unverified);
        }
        Ok(result)
    }

    async fn subscription_gemini_search(
        &self,
        sub: &SubscriptionSearch,
        query: &str,
    ) -> Result<Value, SearchError> {
        if sub.binding.is_antigravity() {
            self.gemini_subscription_search(sub, query).await
        } else {
            let (text, links) = self.responses_subscription_search(sub, query).await?;
            Ok(gemini_search_answer(query, text, links))
        }
    }

    async fn subscription_messages_search(
        &self,
        sub: &SubscriptionSearch,
        query: &str,
    ) -> Result<Value, SearchError> {
        let (text, links) = if sub.binding.is_antigravity() {
            let raw = self.gemini_subscription_search(sub, query).await?;
            extract_gemini_citations(&raw).ok_or(SearchError::Unverified)?
        } else {
            self.responses_subscription_search(sub, query).await?
        };
        Ok(messages_search_answer(query, text, links))
    }

    async fn subscription_mcp_search(
        &self,
        sub: &SubscriptionSearch,
        query: &str,
    ) -> Result<String, SearchError> {
        let (text, links) = if sub.binding.is_antigravity() {
            let raw = self.gemini_subscription_search(sub, query).await?;
            extract_gemini_citations(&raw).ok_or(SearchError::Unverified)?
        } else {
            self.responses_subscription_search(sub, query).await?
        };
        Ok(format_sources(text, links))
    }

    pub(super) async fn gemini(
        &self,
        main: &Destination,
        uri: &Uri,
        data: Value,
        raw: Bytes,
    ) -> Result<Reply, StatusCode> {
        let path = uri.path_and_query().ok_or(BAD)?.as_str();
        let generate = main.gemini_path("generateContent").ok_or(BAD)?;
        let stream = main
            .gemini_path("streamGenerateContent?alt=sse")
            .ok_or(BAD)?;
        if path != generate && path != stream {
            return Err(BAD);
        }
        let tools = data["tools"].as_array();
        if tools.is_some_and(|tools| {
            tools
                .iter()
                .any(|t| t.get("googleSearch").is_some() || t.get("google_search").is_some())
        }) {
            if path != generate {
                return Err(BAD);
            }
            if matches!(&self.search, SearchReceiver::Api(dest) if SearchService::at(&dest.base).is_some())
                && data["tools"][0]["googleSearch"]
                    .as_object()
                    .is_some_and(|v| v.contains_key("excludeDomains") || v.contains_key("allowedDomains"))
            {
                return Err(BAD);
            }
            let request = gemini_query(&data, self.effort.as_deref()).ok_or(BAD)?;
            let q = user_text(&request["contents"], "parts").ok_or(BAD)?;
            let result = match &self.search {
                SearchReceiver::Subscription(sub) => self.subscription_gemini_search(sub, q).await,
                SearchReceiver::Api(dest) => {
                    if SearchService::at(&dest.base).is_some() {
                        dest.documents(&self.proxy, q)
                            .await
                            .map(|hits| hits.gemini(q))
                    } else if dest.base == matou_native_core::provider_config::DEEPSEEK_SEARCH {
                        self.search_messages(dest, q).await
                    } else {
                        dest.fetch(
                            &self.proxy,
                            &dest.gemini_path("generateContent").ok_or(BAD)?,
                            request,
                        )
                        .await
                    }
                }
            };
            let result = match result {
                Ok(v) => v,
                Err(e) => return Ok(e.reply()),
            };
            if !verified_gemini(&result) {
                return Ok(SearchError::Unverified.reply());
            }
            return Ok(reply(StatusCode::OK, result));
        }
        // Main and compaction requests stream back unchanged. A failed search never
        // enters this branch, even when the search server rejects the requested level.
        let (body, driver) = timeout(Duration::from_secs(300), main.post(&self.proxy, path, raw))
            .await
            .ok()
            .flatten()
            .ok_or(FAILED)?;
        if !body.status().is_success() {
            return Err(FAILED);
        }
        let body = body.into_body();
        let mut response = Response::new(
            Limited::new(body, LIMIT)
                .map_frame(move |mut frame| {
                    let _keep = &driver;
                    if let Some(t) = frame.trailers_mut() {
                        t.clear();
                    }
                    frame
                })
                .boxed_unsync(),
        );
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static(if path == stream {
                "text/event-stream"
            } else {
                "application/json"
            }),
        );
        Ok(response)
    }
    pub(super) async fn messages(&self, data: Value) -> Result<Reply, StatusCode> {
        let q = user_text(&data["messages"], "content").ok_or(BAD)?;
        let tool = single(&data["tools"]).ok_or(BAD)?;
        if data["model"] != self.search.model()
            || tool["type"] != "web_search_20250305"
            || tool["name"] != "web_search"
            || data["thinking"]["type"] != "disabled"
        {
            return Err(BAD);
        }
        let result = match &self.search {
            SearchReceiver::Subscription(sub) => {
                if tool["max_uses"].as_u64().unwrap_or(0) == 0 {
                    return Err(BAD);
                }
                match self.subscription_messages_search(sub, q).await {
                    Ok(v) => v,
                    Err(e) => return Ok(e.reply()),
                }
            }
            SearchReceiver::Api(dest) => {
                if SearchService::at(&dest.base).is_some() {
                    if tool["max_uses"].as_u64().unwrap_or(0) == 0
                        || tool.get("blocked_domains").is_some()
                        || tool.get("allowed_domains").is_some()
                    {
                        return Err(BAD);
                    }
                    return Ok(match dest.documents(&self.proxy, q).await {
                        Ok(hits) => reply(StatusCode::OK, hits.messages(q, &dest.model)),
                        Err(e) => e.reply(),
                    });
                }
                let request = json!({"model":dest.model,"max_tokens":data["max_tokens"].as_u64().ok_or(BAD)?,"messages":[{"role":"user","content":[{"type":"text","text":q}]}],"tools":[{"type":"web_search_20250305","name":"web_search","max_uses":tool["max_uses"].as_u64().ok_or(BAD)?}],"thinking":{"type":"disabled"}});
                match dest.fetch(&self.proxy, "/messages", request).await {
                    Ok(v) => v,
                    Err(e) => return Ok(e.reply()),
                }
            }
        };
        if !verified_messages(&result) {
            return Ok(SearchError::Unverified.reply());
        }
        Ok(reply(StatusCode::OK, result))
    }
    pub(super) async fn mcp(&self, data: Value) -> Result<Reply, StatusCode> {
        if data["jsonrpc"] != "2.0" {
            return Err(BAD);
        }
        let id = &data["id"];
        let params = &data["params"];
        let result = match data["method"].as_str().ok_or(BAD)? {
            name if name.starts_with("notifications/") && id.is_null() => {
                return Ok(reply(StatusCode::ACCEPTED, Value::Null));
            }
            _ if !id.is_number() && !id.is_string() => return Err(BAD),
            "initialize" => {
                json!({"protocolVersion":params["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"matou-web","version":"1.0"}})
            }
            "ping" => json!({}),
            "tools/list" => {
                json!({"tools":[{"name":"search_web","description":"Search the public web for current information. Send only a concise public query, never private context. Cite the returned source URLs.","inputSchema":{"type":"object","properties":{"query":{"type":"string","minLength":1,"maxLength":8192}},"required":["query"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"destructiveHint":false,"openWorldHint":true}}]})
            }
            "tools/call"
                if params["name"] == "search_web"
                    && params["arguments"]
                        .as_object()
                        .is_some_and(|a| a.len() == 1) =>
            {
                let q = query_text(&params["arguments"]["query"]).ok_or(BAD)?;
                let answer = match &self.search {
                    SearchReceiver::Subscription(sub) => {
                        self.subscription_mcp_search(sub, q).await
                    }
                    SearchReceiver::Api(dest) => {
                        let mut request = json!({"model":dest.model,"input":q,"tools":[{"type":"web_search"}],"tool_choice":"required","store":false});
                        if let Some(level) = &self.effort {
                            request["reasoning"] = json!({"effort":level});
                        }
                        if SearchService::at(&dest.base).is_some() {
                            dest.documents(&self.proxy, q)
                                .await
                                .map(|hits| hits.text())
                        } else if dest.base == matou_native_core::provider_config::DEEPSEEK_SEARCH {
                            self.search_messages(dest, q).await.map(|v| {
                                let c = &v["candidates"][0];
                                let links = c["groundingMetadata"]["groundingChunks"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|item| item["web"]["uri"].as_str())
                                    .collect::<Vec<_>>();
                                format!(
                                    "{}\n\nSources:\n{}",
                                    c["content"]["parts"][0]["text"]
                                        .as_str()
                                        .unwrap_or_default(),
                                    links.join("\n")
                                )
                            })
                        } else {
                            dest.fetch(&self.proxy, "/responses", request)
                                .await
                                .and_then(|v| citations(&v).ok_or(SearchError::Unverified))
                        }
                    }
                };
                match answer {
                    Ok(answer) => {
                        json!({"isError":false,"content":[{"type":"text","text":answer}]})
                    }
                    Err(e) => {
                        let (code, message) = e.detail();
                        json!({"isError":true,"content":[{"type":"text","text":format!("{code}: {message}")}]})
                    }
                }
            }
            _ => {
                return Ok(reply(
                    StatusCode::OK,
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported method"}}),
                ));
            }
        };
        Ok(reply(
            StatusCode::OK,
            json!({"jsonrpc":"2.0","id":id,"result":result}),
        ))
    }
}

#[test]
fn messages_search_requires_linked_results_and_real_sources() {
    let mut result = json!({"stop_reason":"end_turn","content":[{"type":"server_tool_use","name":"web_search","id":"s"},{"type":"web_search_tool_result","tool_use_id":"s","content":[{"type":"web_search_result","url":"https://python.org/"}]},{"type":"text","text":"answer"}]});
    let answer = messages_answer(&result, "python").unwrap();
    assert!(verified_gemini(&answer));
    assert_eq!(
        answer["candidates"][0]["groundingMetadata"]["groundingChunks"][0]["web"]["uri"],
        "https://python.org/"
    );
    result["content"][1]["tool_use_id"] = json!("bad");
    assert!(messages_answer(&result, "python").is_none());
}
