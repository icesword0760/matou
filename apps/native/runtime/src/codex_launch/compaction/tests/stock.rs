//! Run only with an isolated HOME, no external network, and a stock CLI binary.
use super::*;
use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    sync::mpsc,
};

fn answer(listener: &TcpListener, model: &str, answer: &str, tokens: usize) -> Value {
    let (mut socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert!(reader.read_line(&mut headers).unwrap() > 0);
    }
    let headers = headers.to_ascii_lowercase();
    assert!(headers.starts_with("post /api/v1/responses "));
    assert!(headers.contains(&format!("authorization: bearer fixture-{model}\r\n")));
    let size = headers
        .lines()
        .find_map(|s| s.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut data = vec![0; size];
    reader.read_exact(&mut data).unwrap();
    let request: Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(request["model"], model);
    let item = json!({"type":"message","role":"assistant","id":format!("msg_{answer}"),"content":[{"type":"output_text","text":answer}]});
    let response = json!({"id":format!("resp_{answer}"),"status":"completed","output":[item],"usage":{"input_tokens":tokens,"output_tokens":3,"total_tokens":tokens+3}});
    let mut body = String::new();
    for event in [
        json!({"type":"response.created","response":{"id":response["id"]}}),
        json!({"type":"response.output_item.done","item":item}),
        json!({"type":"response.completed","response":response}),
    ] {
        body += &format!(
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap()
        );
    }
    write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
    request
}

#[test]
#[ignore = "requires MATOU_TEST_CODEX and a loopback-only sandbox"]
fn stock_manual_auto_and_cold_resume() {
    let bin = std::env::var_os("MATOU_TEST_CODEX").unwrap();
    for auto in [false, true] {
        let (a, main) = upstream();
        let (b, summary) = upstream();
        let mut route = fixture("gpt-5.4", a.endpoint);
        route.compaction = Some(Box::new(fixture("gpt-5.3-codex", b.endpoint)));
        let mock = thread::spawn(move || {
            let first = answer(&main, "gpt-5.4", "ORIGINAL", if auto { 35000 } else { 80 });
            assert!(first["input"].to_string().contains("question one"));
            let second = answer(&summary, "gpt-5.3-codex", "SUMMARY_ONLY", 80);
            assert!(second["input"].to_string().contains("ORIGINAL"));
            assert_eq!(second["reasoning"]["effort"], "low");
            let last = answer(&main, "gpt-5.4", "DONE", 80);
            assert!(last["input"].to_string().contains("SUMMARY_ONLY"));
        });
        let dir = tempfile::tempdir().unwrap();
        let mut id = Value::Null;
        for step in 0..3 {
            if auto && step == 1 {
                continue;
            }
            let mut args = Vec::new();
            let mut env = BTreeMap::new();
            let _router = crate::codex_launch::managed_provider(&route, &mut args, &mut env)
                .unwrap()
                .unwrap();
            let mut cmd = Command::new(&bin);
            cmd.current_dir(dir.path())
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", dir.path())
                .env("CODEX_HOME", dir.path())
                .env("TMPDIR", dir.path())
                .envs(env)
                .arg("app-server")
                .args(args)
                .args([
                    "-c",
                    "model=\"gpt-5.4\"",
                    "-c",
                    "check_for_update_on_startup=false",
                ]);
            if auto {
                cmd.args(["-c", "model_auto_compact_token_limit=30000"]);
            }
            stock_turn(
                cmd,
                &mut id,
                None,
                step == 1,
                if step == 0 {
                    "question one"
                } else {
                    "continue"
                },
            );
        }
        mock.join().unwrap();
    }
}

pub(crate) fn stock_turn(
    mut cmd: Command,
    id: &mut Value,
    model: Option<&str>,
    compact: bool,
    question: &str,
) {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(output)
            .lines()
            .map_while(std::result::Result::ok)
        {
            if tx
                .send(serde_json::from_str::<Value>(&line).unwrap())
                .is_err()
            {
                break;
            }
        }
    });
    let wait = |key: Value| loop {
        let event = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(
            event.get("error").is_none() && event["method"] != "error",
            "unexpected CLI error: {event}"
        );
        if event["id"] == key || event["method"] == key {
            break event;
        }
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut send = |v: Value| writeln!(input, "{v}").unwrap();
        send(
            json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"fixture","version":"1"}}}),
        );
        wait(json!(1));
        send(json!({"method":"initialized","params":{}}));
        // app-server only overrides a resumed thread's model through params;
        // setting a config default is not equivalent to the TUI's --model.
        let mut params = json!({});
        if let Some(model) = model {
            params["model"] = json!(model);
        }
        let method = if id.is_null() {
            "thread/start"
        } else {
            params["threadId"] = id.clone();
            "thread/resume"
        };
        send(json!({"id":2,"method":method,"params":params}));
        let next = wait(json!(2))["result"]["thread"]["id"].clone();
        assert!(next.is_string());
        if id.is_null() {
            *id = next;
        } else {
            assert_eq!(*id, next);
        }
        if compact {
            send(json!({"id":3,"method":"thread/compact/start","params":{"threadId":id}}));
        } else {
            send(
                json!({"id":3,"method":"turn/start","params":{"threadId":id,"input":[{"type":"text","text":question}]}}),
            );
        }
        wait(json!(3));
        assert_eq!(
            wait(json!("turn/completed"))["params"]["turn"]["status"],
            "completed"
        );
    }));
    drop(input);
    let _ = child.kill();
    let _ = child.wait();
    if let Err(err) = result {
        std::panic::resume_unwind(err);
    }
}
