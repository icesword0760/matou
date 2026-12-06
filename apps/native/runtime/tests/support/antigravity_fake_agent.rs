use std::{
    env,
    io::{self, Write},
    time::Duration,
};

use agent_client_protocol::{
    AcpAgent, Agent, Client, JsonRpcMessage, RawJsonRpcMessage, Stdio, UntypedMessage,
    schema::ProtocolVersion,
    v1::{ConnectionTo, schema::*},
};
use serde_json::json;

pub fn launch(scenario: &str) -> AcpAgent {
    AcpAgent::from_args([
        env::current_exe().unwrap().to_str().unwrap(),
        "--fake-acp-agent",
        scenario,
    ])
    .unwrap()
}

pub fn run_child_if_requested() {
    let mut args = env::args().skip(1);
    if args.next().as_deref() != Some("--fake-acp-agent") {
        return;
    }
    let scenario = args.next().unwrap();
    let mode = scenario.clone();
    let recovery = scenario.clone();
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
                        if mode == "no-session" {
                            std::future::pending::<()>().await;
                        }
                        let id = if mode == "empty-id" {
                            " "
                        } else {
                            "fake-session"
                        };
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
                                let error =
                                    cx.send_request(unknown).block_task().await.unwrap_err();
                                assert_eq!(
                                    error.code,
                                    agent_client_protocol::ErrorCode::METHOD_NOT_FOUND
                                );
                                update(&cx, &request.session_id, finished_command())
                            }
                        })
                    },
                    agent_client_protocol::on_receive_request!(),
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
                                assert_eq!(
                                    recovery, "load",
                                    "resume must win when both are advertised"
                                );
                                let request = LoadSessionRequest::parse_message(
                                    request.method(),
                                    request.params(),
                                )?;
                                assert!(request.cwd.is_absolute());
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

fn capabilities(scenario: &str) -> AgentCapabilities {
    match scenario {
        "resume" | "wrong-id" | "resume-error" => AgentCapabilities::new()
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
    for (name, test) in tests {
        print!("test {name} ... ");
        io::stdout().flush().unwrap();
        test();
        println!("ok");
    }
    println!("{} passed", tests.len());
}
