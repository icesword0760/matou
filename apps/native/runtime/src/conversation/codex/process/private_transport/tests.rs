use super::websocket::{message, send, upgrade};
use super::*;
use crate::conversation::codex::protocol::RequestId;
use serde_json::json;

#[cfg(unix)]
#[test]
fn private_address_is_unique_short_and_deleted_on_drop() {
    let first = Endpoint::new(&endpoint::default_root().unwrap()).unwrap();
    let second = Endpoint::new(&endpoint::default_root().unwrap()).unwrap();
    assert!(first.path != second.path);
    assert!(first.path.is_absolute());
    let dir = first.path.parent().unwrap().to_owned();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    }
    assert!(endpoint::socket_address(&dir.join("x".repeat(110))).is_err());
    drop(first);
    assert!(!dir.exists());
}

#[test]
fn upgrade_requires_matching_challenge_and_bounded_headers() {
    let challenge = "dGhlIHNhbXBsZSBub25jZQ==";
    let headers = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";
    assert!(upgrade(&mut &headers[..], challenge).is_ok());
    assert!(upgrade(&mut &headers[..], "other").is_err());
    assert!(upgrade(&mut &[65; 16385][..], challenge).is_err());
}

#[test]
fn fragmented_reverse_request_with_ping_and_masked_pong() {
    let mut bytes = b"\x01\x06{\"id\":\x89\x01z".to_vec();
    let end = br#"7,"method":"ask","params":{}}"#;
    bytes.extend([128, end.len() as u8]);
    bytes.extend(end);
    let mut pong = Vec::new();
    let text = message(&mut bytes.as_slice(), |data| send(&mut pong, 10, data)).unwrap();
    assert!(matches!(
        decode_inbound(&text),
        Ok(CodexInbound::ServerRequest {
            id: RequestId::Number(7),
            ..
        })
    ));
    assert_eq!(&pong[..2], &[138, 129]);
    assert_eq!(pong[6] ^ pong[2], b'z');
}

#[test]
fn invalid_messages_fail_before_payload_allocation() {
    for header in [
        &[129, 127, 0, 0, 0, 0, 16, 0, 0, 1][..],
        &[129, 128],
        &[128, 0],
        &[9, 0],
        &[129, 1, 255],
        &[129, 126, 0, 1, 65],
    ] {
        assert_eq!(
            message(&mut &header[..], |_| Ok(())).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}

pub(crate) fn isolated_launch() -> (CodexLaunch, tempfile::TempDir, PathBuf) {
    #[cfg(unix)]
    let root = endpoint::default_root().unwrap();
    #[cfg(windows)]
    let root = {
        let root = PathBuf::from(
            std::env::var_os("MATOU_TEST_CODEX_ROOT").expect("isolated empty local root required"),
        );
        endpoint::validate_root(&root).unwrap();
        assert!(std::fs::read_dir(&root).unwrap().next().is_none());
        root
    };
    let home = tempfile::tempdir_in(&root).unwrap();
    #[cfg(windows)]
    {
        let fake = home.path().join("codex.exe");
        std::fs::write(&fake, b"@exit /b 0\r\n").unwrap();
        assert!(native::verify(&fake).is_err());
        std::fs::remove_file(fake).unwrap();
    }
    let launch = CodexLaunch {
        executable: std::env::var_os("MATOU_TEST_CODEX_NATIVE").unwrap().into(),
        inherit_env: false,
        env: [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "CODEX_HOME",
            "TMPDIR",
            "TMP",
            "TEMP",
        ]
        .into_iter()
        .map(|key| (key.into(), home.path().as_os_str().to_owned()))
        .chain(
            ["SYSTEMROOT", "WINDIR", "PATH"]
                .into_iter()
                .filter_map(|key| std::env::var_os(key).map(|v| (key.into(), v))),
        )
        .collect(),
        args: vec![],
        ..Default::default()
    };
    (launch, home, root)
}

#[test]
#[ignore = "requires MATOU_TEST_CODEX_NATIVE absolute native CLI in isolated offline environment"]
fn private_service_native_reconnect() {
    let (launch, home, root) = isolated_launch();
    let mut service =
        PrivateService::start_in(launch, home.path(), &root, Duration::from_secs(10)).unwrap();
    let address = service.remote().unwrap().to_owned();
    for _ in 0..2 {
        let mut client = service.attach(Duration::from_secs(8)).unwrap();
        assert!(service.remote().is_err());
        assert!(service.attach(Duration::from_secs(1)).is_err());
        client.write(&CodexOutbound::Request {
            id: RequestId::Number(1),
            method:"initialize".into(),
            params:json!({"clientInfo":{"name":"matou","version":"1"},"capabilities":{"experimentalApi":true}}),
        }).unwrap();
        assert!(matches!(
            client.read(Duration::from_secs(8)).unwrap(),
            Some(CodexInbound::Response {
                id: RequestId::Number(1),
                result: Some(_),
                error: None
            })
        ));
        client
            .write(&CodexOutbound::Notification {
                method: "initialized".into(),
            })
            .unwrap();
        client.shutdown().unwrap();
        assert!(service.remote().unwrap() == address);
    }
    let last_client = service.attach(Duration::from_secs(8)).unwrap();
    drop(service);
    let socket = Path::new(address.strip_prefix("unix://").unwrap());
    assert!(socket.exists());
    drop(last_client);
    assert!(!socket.exists());
    assert!(!socket.parent().unwrap().exists());
}

#[cfg(unix)]
fn fixture_service() -> PrivateService {
    let root = endpoint::default_root().unwrap();
    let endpoint = Endpoint::new(&root).unwrap();
    std::fs::write(&endpoint.path, b"").unwrap();
    let process = SessionProcess::spawn(Command::new("/bin/sleep").env_clear().arg("15")).unwrap();
    PrivateService {
        listener: Arc::new(Listener {
            process: Some(process),
            endpoint,
            sealed: AtomicBool::new(false),
        }),
        launch: CodexLaunch::default(),
        cwd: root,
    }
}

#[cfg(unix)]
#[test]
fn stalled_proxy_is_reaped_without_restarting_listener() {
    let mut service = fixture_service();
    let address = service.remote().unwrap().to_owned();
    let process = SessionProcess::spawn(
        Command::new("/bin/sleep")
            .env_clear()
            .arg("15")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped()),
    )
    .unwrap();
    let begin = Instant::now();
    assert_eq!(
        service
            .connect(process, Duration::from_millis(100))
            .err()
            .unwrap()
            .code,
        "private_transport_unavailable"
    );
    assert!(begin.elapsed() < Duration::from_secs(3));
    assert_eq!(service.remote().unwrap(), address);
}

#[cfg(unix)]
#[test]
fn inherited_pipe_timeout_seals_listener() {
    let mut service = fixture_service();
    let process = SessionProcess::spawn(
        Command::new("/bin/sh")
            .env_clear()
            .args(["-c", "/bin/sleep 3 & wait"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped()),
    )
    .unwrap();
    let begin = Instant::now();
    assert_eq!(
        service
            .connect(process, Duration::from_millis(200))
            .err()
            .unwrap()
            .code,
        "stop_unconfirmed"
    );
    assert!(begin.elapsed() < Duration::from_secs(2));
    assert_eq!(service.remote().unwrap_err().code, "stop_unconfirmed");
    assert_eq!(
        service
            .attach(Duration::from_millis(10))
            .err()
            .unwrap()
            .code,
        "stop_unconfirmed"
    );
}

#[cfg(unix)]
#[test]
fn dropped_client_with_stuck_worker_seals_listener() {
    let mut service = fixture_service();
    let (tx, rx) = mpsc::channel::<()>();
    let process = SessionProcess::spawn(Command::new("/bin/sleep").env_clear().arg("15")).unwrap();
    drop(AppServer {
        process: Some(process),
        input: None,
        output: mpsc::channel().1,
        observed: Default::default(),
        private: Some(Workers {
            listener: service.listener.clone(),
            confirmed: false,
            threads: vec![thread::spawn(move || {
                let _ = rx.recv();
            })],
        }),
    });
    drop(tx);
    assert_eq!(service.remote().unwrap_err().code, "stop_unconfirmed");
}

#[cfg(unix)]
#[test]
fn explicit_root_rejects_shared_or_redirected_paths() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir_in(endpoint::default_root().unwrap()).unwrap();
    let dir = root.path();
    let endpoint = Endpoint::new(dir).unwrap();
    assert!(endpoint.path.starts_with(dir));
    symlink(dir, dir.join("link")).unwrap();
    assert!(Endpoint::new(&dir.join("link")).is_err());
    assert!(Endpoint::new(&dir.join("..")).is_err());
    assert!(Endpoint::new(Path::new(".")).is_err());
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(Endpoint::new(dir).is_err());
}

#[cfg(unix)]
#[test]
fn disguised_codex_script_never_runs() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let executable = home.path().join("codex");
    std::fs::write(&executable, b"#!/bin/sh\n: > executed\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let launch = CodexLaunch {
        executable,
        inherit_env: false,
        ..Default::default()
    };
    assert!(PrivateService::start(launch, home.path(), Duration::from_secs(1)).is_err());
    assert!(!home.path().join("executed").exists());
}

#[cfg(windows)]
#[test]
fn windows_requires_explicit_local_disk_root() {
    assert!(endpoint::default_root().is_err());
    for path in [
        r"relative",
        r"D:\isolated\..",
        r"\\server\share",
        r"\\?\D:\isolated",
        r"D:\alias.",
    ] {
        assert!(endpoint::validate_root(Path::new(path)).is_err());
    }
}

#[test]
fn managed_listener_preserves_prepared_settings() {
    let args = [
        "-c",
        "check_for_update_on_startup=false",
        "-c",
        "model_reasoning_effort=\"high\"",
        "--model",
        "local-test",
        "--ask-for-approval",
        "on-request",
        "--sandbox",
        "read-only",
    ];
    let launch = CodexLaunch {
        args: args.iter().map(OsString::from).collect(),
        ..Default::default()
    };
    assert!(prepared_args(&launch.args));
    let cmd = command(&launch, Path::new("."));
    assert_eq!(
        cmd.get_args().collect::<Vec<_>>(),
        args.into_iter().chain(["app-server"]).collect::<Vec<_>>()
    );
}

#[test]
fn managed_plan_rejects_overrides_and_incomplete_permissions() {
    for extra in [
        vec!["--listen", "stdio://"],
        vec!["-c", "model_provider=other"],
        vec!["--model", "--remote"],
        vec!["--ask-for-approval", "never"],
        vec!["resume"],
    ] {
        let args = ["-c", "check_for_update_on_startup=false"]
            .into_iter()
            .chain(extra)
            .map(OsString::from)
            .collect::<Vec<_>>();
        assert!(!prepared_args(&args));
    }
    for mode in ["readOnly", "askForApproval", "approveForMe", "fullAccess"] {
        let mut args = vec![
            "-c".into(),
            "check_for_update_on_startup=false".into(),
            "-c".into(),
            r#"tui.status_line=["fast-mode"]"#.into(),
        ];
        crate::codex_permissions::append_args(
            &mut args,
            Some(&json!(mode)),
            Path::new("."),
            &Default::default(),
        );
        assert!(prepared_args(
            &args.into_iter().map(OsString::from).collect::<Vec<_>>()
        ));
    }

    // Full managed provider + Foreman + search + --yolo bundle must pass prepared_args.
    let full_managed_yolo = [
        "-c",
        r#"shell_environment_policy.set.MATOU_CONTROL_IDENTITY_FILE="/tmp/matou/identity-1""#,
        "-c",
        "check_for_update_on_startup=false",
        "-c",
        r#"model_provider="matou_managed""#,
        "-c",
        r#"model_providers.matou_managed.name="matou_managed""#,
        "-c",
        r#"model_providers.matou_managed.base_url="http://127.0.0.1:8317/v1""#,
        "-c",
        r#"model_providers.matou_managed.env_key="MATOU_CODEX_ROUTE_KEY""#,
        "-c",
        r#"model_providers.matou_managed.wire_api="responses""#,
        "-c",
        "model_providers.matou_managed.requires_openai_auth=false",
        "-c",
        r#"model_providers.matou_managed.capabilities.remote_compaction="unsupported""#,
        "-c",
        "model_providers.matou_managed.supports_websockets=false",
        "-c",
        r#"tui.terminal_title=["thread-id","model"]"#,
        "-c",
        r#"model_reasoning_effort="high""#,
        "--model",
        "gpt-5.4",
        crate::shell_input::CODEX_BYPASS,
        "-c",
        r#"shell_environment_policy.set.MATOU_AGENT_STATUS_DIR="/tmp/matou/agent-status/c1""#,
        "-c",
        r#"shell_environment_policy.set.MATOU_FOREMAN_ROLES_FILE="/tmp/matou/dispatch-roles.json""#,
        "-c",
        r#"developer_instructions="Matou foreman instructions""#,
    ];
    assert!(prepared_args(
        &full_managed_yolo
            .into_iter()
            .map(OsString::from)
            .collect::<Vec<_>>()
    ));
}
