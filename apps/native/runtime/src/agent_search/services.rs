//! Dedicated search APIs return documents, not an assistant turn. Keep only
//! source fields, and adapt them to the calling client's search result shape.
use super::*;
use matou_native_core::provider_config::SearchService;

fn request(api: SearchService, q: &str) -> Value {
    match api {
        SearchService::Kimi => json!({"text_query":q}),
        SearchService::Glm => {
            json!({"search_query":q,"search_engine":"search_std","search_intent":false})
        }
        SearchService::MiniMax => json!({"q":q}),
    }
}

struct Hit {
    url: String,
    title: String,
    snippet: String,
}
pub(super) struct Results(Vec<Hit>);
fn parse(api: SearchService, data: &Value) -> Result<Results, SearchError> {
    if !data["error"].is_null() {
        return Err(SearchError::Rejected);
    }
    let (list, link, summary) = match api {
        SearchService::Kimi => ("search_results", "url", "snippet"),
        SearchService::Glm => ("search_result", "link", "content"),
        SearchService::MiniMax => {
            match data["base_resp"]["status_code"].as_u64() {
                Some(0) => (),
                Some(1004 | 2049) => return Err(SearchError::Auth),
                Some(1002 | 1008) => return Err(SearchError::Limited),
                Some(_) => return Err(SearchError::Rejected),
                None => return Err(SearchError::Unverified),
            }
            ("organic", "link", "snippet")
        }
    };
    let mut hits = vec![];
    for row in data[list]
        .as_array()
        .ok_or(SearchError::Unverified)?
        .iter()
        .take(10)
    {
        let url = protocols::source(&row[link]).ok_or(SearchError::Unverified)?;
        let text = |key: &str, max| {
            row[key]
                .as_str()
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(max)
                .collect::<String>()
        };
        let title = text("title", 256);
        let snippet = text(summary, 1800);
        if title.is_empty() && snippet.is_empty() {
            continue;
        }
        hits.push(Hit {
            url: url.into(),
            title,
            snippet,
        });
    }
    if hits.is_empty() {
        return Err(SearchError::Unverified);
    }
    Ok(Results(hits))
}

impl Results {
    pub(super) fn text(&self) -> String {
        self.0
            .iter()
            .map(|h| format!("{}\n{}\n{}", h.title, h.snippet, h.url))
            .collect::<Vec<_>>()
            .join("\n\n")
    }
    pub(super) fn gemini(&self, q: &str) -> Value {
        let chunks = self
            .0
            .iter()
            .map(|h| json!({"web":{"uri":h.url,"title":h.title}}))
            .collect::<Vec<_>>();
        json!({"candidates":[{"finishReason":"STOP","content":{"role":"model","parts":[{"text":self.text()}]},"groundingMetadata":{"webSearchQueries":[q],"groundingChunks":chunks}}]})
    }
    pub(super) fn messages(&self, q: &str, model: &str) -> Value {
        let id = format!("srvtoolu_{}", uuid::Uuid::new_v4().simple());
        let rows = self
            .0
            .iter()
            .map(|h| json!({"type":"web_search_result","url":h.url,"title":h.title}))
            .collect::<Vec<_>>();
        json!({"id":format!("msg_{}",uuid::Uuid::new_v4().simple()),"type":"message","role":"assistant","model":model,"stop_reason":"end_turn","stop_sequence":null,
            "usage":{"input_tokens":0,"output_tokens":0,"server_tool_use":{"web_search_requests":1}},"content":[
            {"type":"server_tool_use","id":id,"name":"web_search","input":{"query":q}},
            {"type":"web_search_tool_result","tool_use_id":id,"content":rows},
            {"type":"text","text":self.text()}]})
    }
}

impl Destination {
    pub(super) async fn documents(
        &self,
        proxy: &ProxyEnvironment,
        q: &str,
    ) -> Result<Results, SearchError> {
        let api = SearchService::at(&self.base).ok_or(SearchError::Rejected)?;
        let data = self.fetch(proxy, "", request(api, q)).await?;
        parse(api, &data)
    }
}

fn stream(mut message: Value) -> String {
    let parts = message["content"].take();
    message["content"] = json!([]);
    message["stop_reason"] = Value::Null;
    let mut out = String::new();
    let mut event = |mut v: Value, kind: &str| {
        v["type"] = json!(kind);
        out.push_str(&format!("event: {kind}\ndata: {v}\n\n"));
    };
    event(json!({"message":message}), "message_start");
    for (index, part) in parts.as_array().into_iter().flatten().enumerate() {
        let mut start = part.clone();
        let delta = match part["type"].as_str() {
            Some("text") => {
                start["text"] = json!("");
                Some(json!({"type":"text_delta","text":part["text"]}))
            }
            Some("server_tool_use") => {
                start["input"] = json!({});
                Some(json!({"type":"input_json_delta","partial_json":part["input"].to_string()}))
            }
            _ => None,
        };
        event(
            json!({"index":index,"content_block":start}),
            "content_block_start",
        );
        if let Some(delta) = delta {
            event(json!({"index":index,"delta":delta}), "content_block_delta");
        }
        event(json!({"index":index}), "content_block_stop");
    }
    event(
        json!({"delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":0}}),
        "message_delta",
    );
    event(json!({}), "message_stop");
    out
}

fn claude_query(data: &Value) -> Option<&str> {
    let tool = protocols::single(&data["tools"])?;
    if tool["name"] != "web_search"
        || tool["max_uses"] == 0
        || ["allowed_domains", "blocked_domains", "user_location"]
            .iter()
            .any(|k| tool.get(k).is_some())
    {
        return None;
    }
    let turn = protocols::single(&data["messages"])?;
    if turn["role"] != "user" {
        return None;
    }
    let content = &turn["content"];
    if content.is_string() {
        return protocols::query_text(content);
    }
    protocols::user_text(&data["messages"], "content")
}

pub(crate) async fn claude(
    api: SearchService,
    key: &str,
    proxy: &ProxyEnvironment,
    data: &Value,
) -> Reply {
    let Some(q) = claude_query(data) else {
        return SearchError::Rejected.reply();
    };
    let model = data["model"].as_str().unwrap_or_default();
    let Ok(dest) = Destination::new(api.url(), key, model) else {
        return SearchError::Auth.reply();
    };
    let hits = match dest.documents(proxy, q).await {
        Ok(v) => v,
        Err(e) => return e.reply(),
    };
    let message = hits.messages(q, model);
    if data["stream"] != true {
        return reply(StatusCode::OK, message);
    }
    let mut response = Response::new(
        Full::new(Bytes::from(stream(message)))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/event-stream"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dedicated_search_adapts_only_real_documents() {
        let hit = json!({"title":"Title","snippet":"Snippet","content":"Excerpt","url":"https://example.org/k","link":"https://example.org/g"});
        for (api, body, result) in [
            (
                SearchService::Kimi,
                json!({"text_query":"q"}),
                json!({"search_results":[hit]}),
            ),
            (
                SearchService::Glm,
                json!({"search_query":"q","search_engine":"search_std","search_intent":false}),
                json!({"search_result":[hit]}),
            ),
            (
                SearchService::MiniMax,
                json!({"q":"q"}),
                json!({"base_resp":{"status_code":0},"organic":[hit]}),
            ),
        ] {
            assert_eq!(request(api, "q"), body);
            let hits = parse(api, &result).ok().unwrap();
            assert!(hits.text().contains("https://example.org/"));
            assert!(protocols::verified_gemini(&hits.gemini("q")));
            let msg = hits.messages("q", "fixture");
            assert!(protocols::verified_messages(&msg));
            let events = stream(msg);
            assert!(
                events.contains("web_search_tool_result") && events.contains("event: message_stop")
            );
            assert!(parse(api, &json!({})).is_err());
            assert!(parse(api, &json!({"error":{}})).is_err());
        }
        assert!(
            parse(
                SearchService::MiniMax,
                &json!({"base_resp":{"status_code":1004},"organic":[hit]})
            )
            .is_err()
        );
        assert!(
            parse(
                SearchService::Kimi,
                &json!({"search_results":[{"title":"bad","url":"http://127.0.0.1/x"}]})
            )
            .is_err()
        );
    }
    #[test]
    fn claude_does_not_forward_history_or_drop_filters() {
        let mut body = json!({"tools":[{"name":"web_search"}],"messages":[{"role":"user","content":"query"}],"system":"private"});
        assert_eq!(claude_query(&body), Some("query"));
        body["tools"][0]["allowed_domains"] = json!(["example.org"]);
        assert_eq!(claude_query(&body), None);
        body["tools"][0] = json!({"name":"web_search"});
        body["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"user","content":"history"}));
        assert_eq!(claude_query(&body), None);
    }
}
