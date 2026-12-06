use std::{
    env,
    io::{self, Write},
    time::Duration,
};

use agent_client_protocol::{
    AcpAgent, Agent, RawJsonRpcMessage, Stdio,
    schema::ProtocolVersion,
    v1::schema::{AgentCapabilities, Implementation, InitializeRequest, InitializeResponse},
};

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
                        if scenario == "no-initialize" {
                            std::future::pending::<()>().await;
                        }
                        responder.respond(
                            InitializeResponse::new(ProtocolVersion::V1)
                                .agent_capabilities(AgentCapabilities::new().load_session(true))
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
                .connect_to(Stdio::new()),
        )
        .unwrap();
    std::process::exit(0);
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
