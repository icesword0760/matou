use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use agent_client_protocol::{
    AcpAgent, Agent, Client, JsonRpcMessage, RawJsonRpcMessage, Stdio, UntypedMessage,
    schema::ProtocolVersion,
    v1::{ConnectionTo, schema::*},
};
use serde_json::json;
use tokio::sync::oneshot;

pub fn launch(scenario: &str) -> AcpAgent {
    launch_agent(scenario, None)
}

pub fn launch_agent(scenario: &str, transcript: Option<&Path>) -> AcpAgent {
    let executable = env::current_exe().unwrap();
    let mut args = vec![executable.to_str().unwrap(), "--fake-acp-agent", scenario];
    args.extend(transcript.map(|path| path.to_str().unwrap()));
    AcpAgent::from_args(args).unwrap()
}

pub fn run_child_if_requested() {
    let mut args = env::args().skip(1);
    if args.next().as_deref() != Some("--fake-acp-agent") {
        return;
    }
    let scenario = args.next().unwrap();
    let transcript = args.next().map(PathBuf::from);
    let new_transcript = transcript.clone();
    let prompt_transcript = transcript.clone();
    let mode = scenario.clone();
    let recovery = scenario.clone();
    let prompt_mode = scenario.clone();
    let cancel_on_prompt = Arc::new(Mutex::new(None::<oneshot::Sender<()>>));
    let cancel_on_notification = Arc::clone(&cancel_on_prompt);
    if scenario == "exit" {
        std::process::exit(7);
    }
    if scenario == "wrong-version" {
        // The SDK's Agent role negotiates a supported version automatically.
        // Use its raw frame type to simulate a peer violating that handshake.
        let request: RawJsonRpcMessage =
            serde_json::from_str(&io::stdin().lines().next().unwrap().unwrap()).unwrap();
        let RawJsonRpcMessage::Request(request) = request else {
            panic!("expected initialize request");
        };
        assert_eq!(request.method.as_ref(), "initialize");
        println!(
            "{}",
            serde_json::to_string(&RawJsonRpcMessage::response(
                request.id,
                Ok(serde_json::json!({"protocolVersion": 99})),
            ))
            .unwrap()
        );
        std::thread::park();
        unreachable!();
    }
    if scenario == "partial-initialize" {
        io::stdout().write_all(b"{\"jsonrpc\":").unwrap();
        io::stdout().flush().unwrap();
        std::thread::park();
        unreachable!();
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime
        .block_on(
            Agent
                .v1()
                .name("matou-test-agent")
                .on_receive_request(
                    async move |request: InitializeRequest, responder, _| {
                        assert_eq!(request.protocol_version, ProtocolVersion::V1);
                        assert_eq!(request.client_info.unwrap().name, "matou");
                        if scenario == "forms" {
                            assert!(
                                request
                                    .client_capabilities
                                    .elicitation
                                    .unwrap()
                                    .form
                                    .is_some()
                            );
                        }
                        if scenario == "no-initialize" {
                            std::future::pending::<()>().await;
                        }
                        responder.respond(
                            InitializeResponse::new(ProtocolVersion::V1)
                                .agent_capabilities(capabilities(&scenario))
                                .agent_info(Implementation::new("matou-test-agent", "1.0.0")),
                        )?;
                        if scenario == "partial-after-initialize" {
                            // Let the SDK flush its complete response before writing a damaged frame.
                            std::thread::spawn(|| {
                                std::thread::sleep(Duration::from_millis(30));
                                io::stdout().write_all(b"{\"jsonrpc\":").unwrap();
                                io::stdout().flush().unwrap();
                            });
                        }
                        if scenario == "exit-after-initialize" {
                            std::thread::spawn(|| {
                                std::thread::sleep(Duration::from_millis(30));
                                std::process::exit(7);
                            });
                        }
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: NewSessionRequest, responder, cx| {
                        assert!(request.cwd.is_absolute());
                        assert!(request.mcp_servers.is_empty());
                        if let Some(path) = &new_transcript {
                            assert!(!path.exists(), "recovery must not create a new session");
                        }
                        if mode == "no-session" {
                            std::future::pending::<()>().await;
                        }
                        let id = if mode == "empty-id" {
                            " "
                        } else {
                            "fake-session"
                        };
                        if mode == "catalog" {
                            send_mixed_catalog(&cx, &id.into())?;
                        }
                        if mode == "live" {
                            send_catalog(&cx, &id.into(), true)?;
                        }
                        responder.respond(NewSessionResponse::new(id))
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: PromptRequest, responder, cx| {
                        assert_eq!(request.session_id.0.as_ref(), "fake-session");
                        match prompt_mode.as_str() {
                            "permissions" => {
                                assert_eq!(request.prompt, vec![text("local fixture input")]);
                                cx.spawn({
                                    let cx = cx.clone();
                                    async move {
                                        responder.respond(
                                            permission_round(&cx, &request.session_id).await?,
                                        )
                                    }
                                })
                            }
                            "forms" => cx.spawn({
                                let cx = cx.clone();
                                async move {
                                    responder.respond(form_round(&cx, &request.session_id).await?)
                                }
                            }),
                            "roundtrip-load" | "roundtrip-resume" => {
                                let path = prompt_transcript.as_ref().unwrap();
                                let mut rows = transcript_rows(path);
                                let input = if rows.is_empty() {
                                    "first fixture input"
                                } else {
                                    "local fixture input"
                                };
                                assert_eq!(request.prompt, vec![text(input)]);
                                rows.push(input.to_string());
                                fs::write(path, serde_json::to_vec(&rows).unwrap()).unwrap();
                                let message_id = format!("persisted-reply-{}", rows.len());
                                update(
                                    &cx,
                                    &request.session_id,
                                    assistant("same fixture reply", Some(&message_id)),
                                )?;
                                responder.respond(PromptResponse::new(StopReason::EndTurn))?;
                                // A background permission can outlive the root prompt.
                                cx.spawn({
                                    let cx = cx.clone();
                                    async move {
                                        let response = cx
                                            .send_request(permission(
                                                &request.session_id,
                                                "pending-after-turn",
                                            ))
                                            .block_task()
                                            .await?;
                                        assert_eq!(
                                            response.outcome,
                                            RequestPermissionOutcome::Cancelled
                                        );
                                        Ok(())
                                    }
                                })
                            }
                            "cancel" | "cancel-timeout" => {
                                assert_eq!(request.prompt, vec![text("local fixture input")]);
                                let (cancel, receive) = oneshot::channel();
                                assert!(
                                    cancel_on_prompt.lock().unwrap().replace(cancel).is_none(),
                                    "unsupported send must not write another prompt"
                                );
                                let withhold_terminal = prompt_mode == "cancel-timeout";
                                cx.spawn({
                                    let cx = cx.clone();
                                    async move {
                                        let approval = cx.send_request(permission(
                                            &request.session_id,
                                            "cancel-on-stop",
                                        ));
                                        receive.await.expect("session/cancel was never sent");
                                        assert_eq!(
                                            approval.block_task().await?.outcome,
                                            RequestPermissionOutcome::Cancelled
                                        );
                                        update(
                                            &cx,
                                            &request.session_id,
                                            assistant(
                                                "provider received cancel",
                                                Some("cancel-update"),
                                            ),
                                        )?;
                                        if withhold_terminal {
                                            std::future::pending::<()>().await;
                                        }
                                        tokio::time::sleep(Duration::from_millis(240)).await;
                                        responder
                                            .respond(PromptResponse::new(StopReason::Cancelled))
                                    }
                                })
                            }
                            "catalog" => {
                                assert_eq!(request.prompt, vec![text("/search release notes")]);
                                send_catalog(&cx, &request.session_id, false)?;
                                responder.respond(PromptResponse::new(StopReason::EndTurn))
                            }
                            _ => {
                                assert_eq!(request.prompt, vec![text("local fixture input")]);
                                send_live_updates(&cx, &request.session_id)?;
                                responder.respond(PromptResponse::new(StopReason::EndTurn))?;
                                cx.spawn({
                                    let cx = cx.clone();
                                    async move {
                                        let unknown = UntypedMessage::new(
                                            "_fixture/request",
                                            json!({"sample":true}),
                                        )?;
                                        let error = cx
                                            .send_request(unknown)
                                            .block_task()
                                            .await
                                            .unwrap_err();
                                        assert_eq!(
                                            error.code,
                                            agent_client_protocol::ErrorCode::METHOD_NOT_FOUND
                                        );
                                        update(&cx, &request.session_id, finished_command())
                                    }
                                })
                            }
                        }
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_notification(
                    async move |notification: CancelNotification, _| {
                        assert_eq!(notification.session_id.0.as_ref(), "fake-session");
                        cancel_on_notification
                            .lock()
                            .unwrap()
                            .take()
                            .expect("one session/cancel for the active prompt")
                            .send(())
                            .expect("prompt is still active");
                        Ok(())
                    },
                    agent_client_protocol::on_receive_notification!(),
                )
                .on_receive_request(
                    async move |request: UntypedMessage, responder, cx| {
                        match request.method() {
                            "session/resume" => {
                                assert_ne!(recovery, "load", "load-only capability was advertised");
                                let request = ResumeSessionRequest::parse_message(
                                    request.method(),
                                    request.params(),
                                )?;
                                assert!(request.cwd.is_absolute());
                                if recovery == "roundtrip-resume" {
                                    assert_eq!(request.session_id.0.as_ref(), "fake-session");
                                    // A replay before resume acknowledgement must not advance the live run.
                                    update(
                                        &cx,
                                        &request.session_id,
                                        assistant("stale pre-resume update", None),
                                    )?;
                                    return responder.respond(json!(ResumeSessionResponse::new()));
                                }
                                assert_eq!(request.session_id.0.as_ref(), "existing");
                                if recovery == "wrong-id" {
                                    return responder.respond(json!({ "sessionId": "different" }));
                                }
                                if recovery == "resume-error" {
                                    return responder.respond_with_error(
                                        agent_client_protocol::Error::method_not_found(),
                                    );
                                }
                                // Some providers incorrectly replay even on resume.
                                send_catalog(&cx, &request.session_id, true)?;
                                update(
                                    &cx,
                                    &request.session_id,
                                    assistant("replay should stay hidden", Some("old")),
                                )?;
                                responder.respond(json!(ResumeSessionResponse::new()))
                            }
                            "session/load" => {
                                assert!(
                                    matches!(recovery.as_str(), "load" | "roundtrip-load"),
                                    "resume must win when both are advertised"
                                );
                                let request = LoadSessionRequest::parse_message(
                                    request.method(),
                                    request.params(),
                                )?;
                                assert!(request.cwd.is_absolute());
                                if let Some(path) = &transcript {
                                    assert_eq!(request.session_id.0.as_ref(), "fake-session");
                                    replay_transcript(&cx, &request.session_id, path)?;
                                    return responder.respond(json!(LoadSessionResponse::new()));
                                }
                                assert_eq!(request.session_id.0.as_ref(), "existing");
                                send_history(&cx, &request.session_id)?;
                                responder.respond(json!(LoadSessionResponse::new()))
                            }
                            _ => responder.respond_with_error(
                                agent_client_protocol::Error::method_not_found(),
                            ),
                        }
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_to(Stdio::new()),
        )
        .unwrap();
    std::process::exit(0);
}

fn permission(id: &SessionId, tool: &'static str) -> RequestPermissionRequest {
    RequestPermissionRequest::new(
        id.clone(),
        ToolCallUpdate::new(
            tool,
            ToolCallUpdateFields::new()
                .title("Fixture action")
                .raw_input(json!({"item": tool})),
        ),
        vec![
            PermissionOption::new(
                "provider/allow:once",
                "Run once",
                PermissionOptionKind::AllowOnce,
            ),
            PermissionOption::new(
                "provider/deny:once",
                "Reject once",
                PermissionOptionKind::RejectOnce,
            ),
        ],
    )
}

async fn permission_round(
    cx: &ConnectionTo<Client>,
    id: &SessionId,
) -> agent_client_protocol::Result<PromptResponse> {
    // The hook-only tool is already done. The other three are actual ACP requests,
    // including one with the same title and tool ID as the completed update.
    for tool in ["hook-only", "allow"] {
        update(
            cx,
            id,
            SessionUpdate::ToolCall(
                ToolCall::new(tool, "Fixture action").status(ToolCallStatus::Completed),
            ),
        )?;
    }
    // Send the requests concurrently so responding to one never releases another.
    let allow = cx.send_request(permission(id, "allow")).block_task();
    let deny = cx.send_request(permission(id, "deny")).block_task();
    let cancel = cx.send_request(permission(id, "cancel")).block_task();
    let expired = cx.send_request(permission(id, "expired"));
    for (reply, expected) in [
        (allow.await?, "provider/allow:once"),
        (deny.await?, "provider/deny:once"),
    ] {
        let RequestPermissionOutcome::Selected(selected) = reply.outcome else {
            panic!("expected selected option");
        };
        assert_eq!(selected.option_id.0.as_ref(), expected);
    }
    assert_eq!(cancel.await?.outcome, RequestPermissionOutcome::Cancelled);
    expired.cancel()?;
    let error = expired.block_task().await.unwrap_err();
    assert_eq!(
        error.code,
        agent_client_protocol::Error::request_cancelled().code
    );
    Ok(PromptResponse::new(StopReason::EndTurn))
}

async fn form_round(
    cx: &ConnectionTo<Client>,
    id: &SessionId,
) -> agent_client_protocol::Result<PromptResponse> {
    let schema: ElicitationSchema = serde_json::from_value(json!({
        "type": "object",
        "required": ["route", "notes"],
        "properties": {
            "route": {"type":"string","oneOf":[{"const":"path-A","title":"Path A"},{"const":"path-B","title":"Path B"}]},
            "extras": {"type":"array","items":{"type":"string","enum":["one","two"]}},
            "notes": {"type":"string","minLength":2},
            "optional": {"type":"string"}
        }
    })).unwrap();
    let form = |schema| {
        CreateElicitationRequest::new(
            ElicitationFormMode::new(ElicitationSessionScope::new(id.clone()), schema),
            "Choose local fixture options",
        )
    };
    let result = cx.send_request(form(schema.clone())).block_task().await?;
    assert_eq!(
        json!(result),
        json!({"action":"accept","content":{
            "route":"path-B","extras":["two","one"],"notes":"中文"
        }})
    );
    let result = cx.send_request(form(schema)).block_task().await?;
    assert_eq!(result.action, ElicitationAction::Cancel);
    let unknown = ElicitationSchema::new().property(
        "supplier",
        ElicitationPropertySchema::Other(OtherElicitationPropertySchema::new(
            "future",
            Default::default(),
        )),
        false,
    );
    let error = cx
        .send_request(form(unknown))
        .block_task()
        .await
        .unwrap_err();
    assert_eq!(error.data, Some(json!("unsupported")));
    Ok(PromptResponse::new(StopReason::EndTurn))
}

fn send_mixed_catalog(
    cx: &ConnectionTo<Client>,
    id: &SessionId,
) -> agent_client_protocol::Result<()> {
    cx.send_notification(UntypedMessage::new("session/update", json!({
        "sessionId":id,
        "update":{"sessionUpdate":"available_commands_update","availableCommands":[
            {"name":"compact","description":"Compact"},
            {"name":"search","description":"Search","input":{"hint":"Query"}},
            {"name":"vendor","description":"Future command","input":{"type":"structured","fields":[]}},
            {"name":"invalid name","description":"Invalid command"},
            {"name":"search","description":"Duplicate"}
        ]}
    }))?)
}

fn capabilities(scenario: &str) -> AgentCapabilities {
    match scenario {
        "resume" | "wrong-id" | "resume-error" | "roundtrip-resume" => AgentCapabilities::new()
            .load_session(true)
            .session_capabilities(
                SessionCapabilities::new().resume(SessionResumeCapabilities::new()),
            ),
        "no-recovery-capability" => AgentCapabilities::new(),
        _ => AgentCapabilities::new().load_session(true),
    }
}

fn text(value: &str) -> ContentBlock {
    ContentBlock::Text(TextContent::new(value))
}

fn assistant(value: &str, id: Option<&str>) -> SessionUpdate {
    SessionUpdate::AgentMessageChunk(
        ContentChunk::new(text(value)).message_id(id.map(MessageId::new)),
    )
}

fn update(
    cx: &ConnectionTo<Client>,
    id: &SessionId,
    event: SessionUpdate,
) -> agent_client_protocol::Result<()> {
    cx.send_notification(SessionNotification::new(id.clone(), event))
}

fn send_catalog(
    cx: &ConnectionTo<Client>,
    id: &SessionId,
    populated: bool,
) -> agent_client_protocol::Result<()> {
    let commands = if populated {
        vec![AvailableCommand::new("compact", "Compact history")]
    } else {
        vec![]
    };
    update(
        cx,
        id,
        SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands)),
    )
}

fn finished_command() -> SessionUpdate {
    SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        "command-1",
        ToolCallUpdateFields::new()
            .status(ToolCallStatus::Completed)
            .raw_output(json!({"exit_code": 0})),
    ))
}

fn send_live_updates(
    cx: &ConnectionTo<Client>,
    id: &SessionId,
) -> agent_client_protocol::Result<()> {
    cx.send_notification(UntypedMessage::new(
        "_fixture/unknown",
        json!({"fixture":true}),
    )?)?;
    cx.send_notification(UntypedMessage::new(
        "session/update",
        json!({
            "sessionId": id, "update": {"sessionUpdate":"vendor_update","token":"fixture"}
        }),
    )?)?;
    update(
        cx,
        &"other-session".into(),
        assistant("other card", Some("wrong")),
    )?;
    update(cx, id, assistant("fixture", Some("response-1")))?;
    update(
        cx,
        id,
        SessionUpdate::ToolCall(
            ToolCall::new("command-1", "Local fake command")
                .kind(ToolKind::Execute)
                .status(ToolCallStatus::InProgress)
                .raw_input(json!({"CommandLine":"fixture"})),
        ),
    )?;
    update(cx, id, assistant(" fixture", Some("response-1")))?;
    send_catalog(cx, id, false)
}

fn transcript_rows(path: &Path) -> Vec<String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("{error}"),
    }
}

fn replay_transcript(
    cx: &ConnectionTo<Client>,
    id: &SessionId,
    path: &Path,
) -> agent_client_protocol::Result<()> {
    let rows = transcript_rows(path);
    for (index, message) in rows.iter().enumerate() {
        let user_text = if index == 0 && rows.len() > 1 {
            "provider-normalized first fixture input"
        } else {
            message
        };
        let user_id = MessageId::new(format!("persisted-user-{}", index + 1));
        update(
            cx,
            id,
            SessionUpdate::UserMessageChunk(ContentChunk::new(text(user_text)).message_id(user_id)),
        )?;
        let message_id = format!("persisted-reply-{}", index + 1);
        update(cx, id, assistant("same fixture reply", Some(&message_id)))?;
    }
    Ok(())
}

fn send_history(cx: &ConnectionTo<Client>, id: &SessionId) -> agent_client_protocol::Result<()> {
    update(
        cx,
        id,
        SessionUpdate::UserMessageChunk(ContentChunk::new(text("historic user"))),
    )?;
    update(cx, id, assistant("loaded", Some("loaded-1")))?;
    update(cx, id, assistant(" loaded", Some("loaded-1")))?;
    update(cx, id, assistant("second historic answer", None))?;
    update(
        cx,
        id,
        SessionUpdate::ToolCall(
            ToolCall::new("command-1", "Completed command")
                .kind(ToolKind::Execute)
                .status(ToolCallStatus::InProgress),
        ),
    )?;
    update(cx, id, finished_command())?;
    update(
        cx,
        id,
        SessionUpdate::ToolCall(
            ToolCall::new("unfinished", "Old running command")
                .kind(ToolKind::Execute)
                .status(ToolCallStatus::InProgress),
        ),
    )
}

pub fn run_tests(tests: &[(&str, fn())]) {
    let mut passed = 0;
    for (name, test) in tests {
        print!("test {name} ... ");
        io::stdout().flush().unwrap();
        if std::panic::catch_unwind(test).is_ok() {
            passed += 1;
            println!("ok");
        }
    }
    println!("{passed}/{} passed", tests.len());
    assert_eq!(passed, tests.len());
}
