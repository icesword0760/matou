use super::*;

#[test]
fn failed_initialize_reports_unconfirmed_stop_after_join() {
    for confirmed in [false, true] {
        let mut agent = adapter(AcpAgentConfig::new("unused"));
        let (stop, shutdown) = oneshot::channel();
        let thread = thread::spawn(move || {
            shutdown.blocking_recv().unwrap();
            if confirmed {
                Ok(())
            } else {
                Err(stop_unconfirmed("job still active"))
            }
        });
        let worker = ConnectionThread {
            builtins: None,
            images: false,
            image_receiver: None,
            requests_seen: 0,
            material: None,
            commands: async_channel::bounded(2).0,
            events: mpsc::channel().1,
            stop: Some(stop),
            thread: Some(thread),
            generation: 1,
        };
        let error = agent
            .finish_initialize(worker, Err(failure("initialize_failed", "rejected", false)))
            .unwrap_err();
        if confirmed {
            assert_eq!(error.code, "initialize_failed");
            assert_eq!(error.message, "rejected");
        } else {
            assert_eq!(error.code, "stop_unconfirmed");
            assert_eq!(error.message, "job still active");
        }
        assert!(agent.worker.is_none());
    }
}

fn adapter(config: AcpAgentConfig) -> AntigravityAdapter {
    AntigravityAdapter::new(
        AcpAgent::new(config),
        StartSpec {
            provider: ProviderId::Antigravity,
            card_id: "process-test".into(),
            generation: 1,
            cwd: std::env::current_dir().unwrap(),
        },
    )
    .with_startup_timeout(Duration::from_secs(4))
}

#[test]
fn stderr_is_drained_past_the_capture_limit_without_a_newline() {
    let bytes = format!("discard-this{}exit-detail", "x".repeat(100_000));
    let tail = process::stderr_tail(bytes.as_bytes());
    assert!(tail.ends_with("exit-detail"));
    assert!(tail.starts_with("[stderr truncated;"));
    assert!(!tail.contains("discard-this"));
    assert_eq!(tail.split_once('\n').unwrap().1.len(), 64 * 1024);
}

#[test]
fn startup_exit_retains_bounded_stderr() {
    let mut agent = adapter(AcpAgentConfig::new("node").args(["-e", r#"
        process.stdin.once('data', () => {
            process.stderr.write('discard-this' + 'x'.repeat(100000) + 'exit-detail', () => process.exit(7));
        });
    "#]));
    let error = agent.initialize().unwrap_err();
    assert_eq!(error.code, "worker_gone");
    assert!(error.message.contains("exit-detail"), "missing stderr tail: {}", error.message);
    assert!(!error.message.contains("discard-this"));
}

#[cfg(windows)]
#[test]
fn cmd_shutdown_waits_for_descendant_holding_output_but_not_for_eof() {
    use std::{
        fs,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
        fn WaitForSingleObject(handle: RawHandle, milliseconds: u32) -> u32;
    }
    let dir = tempfile::tempdir().unwrap();
    let launcher = dir.path().join("acp wrapper.cmd");
    let script = dir.path().join("agent.js");
    fs::write(&launcher, "@node \"%~dp0agent.js\" %1\r\n").unwrap();
    fs::write(
        script,
        r#"
        if (process.argv[2] !== 'acp') process.exit(2);
        process.stdin.once('data', data => {
            const leaf = require('child_process').spawn(process.execPath,
                ['-e', 'setTimeout(()=>process.exit(),15000)'],
                {stdio:['ignore','inherit','inherit']});
            require('fs').writeFileSync(process.env.PID_PATH, String(leaf.pid));
            console.log(JSON.stringify({jsonrpc:'2.0',id:JSON.parse(data).id,
                result:{protocolVersion:1,agentCapabilities:{}}}));
            process.stdin.on('end', () => {
                require('fs').writeFileSync(process.env.PID_PATH+'.closed', 'eof');
                process.exit(0);
            });
            process.stdin.resume();
        });
    "#,
    )
    .unwrap();
    let start = |name: &str| {
        let path = dir.path().join(name);
        let mut agent = adapter(
            AcpAgentConfig::new(&launcher)
                .arg("acp")
                .env("PID_PATH", path.to_str().unwrap()),
        );
        agent.initialize().unwrap();
        let pid = fs::read_to_string(path).unwrap().parse().unwrap();
        let raw = unsafe { OpenProcess(0x00100000, 0, pid) };
        assert!(!raw.is_null());
        (agent, unsafe { OwnedHandle::from_raw_handle(raw) })
    };
    let (mut first, child) = start("first");
    let (mut other, sibling) = start("other");
    let before = Instant::now();
    first.shutdown().unwrap();
    assert!(before.elapsed() < Duration::from_secs(3));
    assert!(dir.path().join("first.closed").exists());
    assert_eq!(unsafe { WaitForSingleObject(child.as_raw_handle(), 0) }, 0);
    assert_eq!(
        unsafe { WaitForSingleObject(sibling.as_raw_handle(), 0) },
        258
    );
    other.shutdown().unwrap();
    assert_eq!(
        unsafe { WaitForSingleObject(sibling.as_raw_handle(), 0) },
        0
    );
}

#[test]
fn wrapper_exit_bounds_protocol_even_if_inherited_stdout_never_closes() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(async {
        let (still_open, done) = oneshot::channel();
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            process::drive(std::future::pending(), done, || Ok(true)),
        )
        .await
        .expect("job cleanup never reached");
        drop(still_open);
        assert_eq!(result.unwrap_err().code, "worker_gone");
    });
}

#[test]
fn silent_protocol_does_not_hide_later_wrapper_exit() {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let (_foreground, finished) = oneshot::channel();
            let mut checks = 0;
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                process::drive(std::future::pending(), finished, || {
                    checks += 1;
                    Ok(checks >= 2)
                }),
            )
            .await
            .expect("late wrapper exit did not trigger cleanup");
            assert_eq!(result.unwrap_err().code, "worker_gone");
            assert_eq!(checks, 2);
        });
}

#[test]
fn foreground_completion_bounds_a_blocked_protocol_write() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(async {
        let (foreground, finished) = oneshot::channel();
        drop(foreground);
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            process::drive(std::future::pending(), finished, || Ok(false)),
        )
        .await
        .expect("blocked write prevented job cleanup");
        assert_eq!(result.unwrap_err().code, "worker_gone");
    });
}

#[cfg(unix)]
#[test]
fn idle_acp_connection_does_not_busy_spin_cpu() {
    fn cpu_micros() -> u64 {
        let mut usage = unsafe { std::mem::zeroed::<libc::rusage>() };
        assert_eq!(unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) }, 0);
        let to_us = |tv: libc::timeval| {
            (tv.tv_sec as u64) * 1_000_000 + (tv.tv_usec as u64)
        };
        to_us(usage.ru_utime) + to_us(usage.ru_stime)
    }

    let mut agent = adapter(AcpAgentConfig::new("node").args([
        "-e",
        r#"
        let buf = '';
        process.stdin.setEncoding('utf8');
        process.stdin.on('data', chunk => {
            buf += chunk;
            let idx;
            while ((idx = buf.indexOf('\n')) !== -1) {
                const line = buf.slice(0, idx).trim();
                buf = buf.slice(idx + 1);
                if (!line) continue;
                const msg = JSON.parse(line);
                if (msg.method === 'initialize') {
                    process.stdout.write(JSON.stringify({
                        jsonrpc: '2.0',
                        id: msg.id,
                        result: { protocolVersion: 1, agentCapabilities: {} }
                    }) + '\n');
                }
            }
        });
        process.stdin.resume();
    "#,
    ]));
    agent.initialize().unwrap();
    // Settle initial thread startup, then sample 500ms of pure idle connection time.
    std::thread::sleep(Duration::from_millis(40));
    let before = cpu_micros();
    std::thread::sleep(Duration::from_millis(500));
    let elapsed_cpu_ms = (cpu_micros().saturating_sub(before)) / 1_000;
    agent.shutdown().unwrap();
    assert!(
        elapsed_cpu_ms < 50,
        "idle ACP worker busy-spun CPU: {elapsed_cpu_ms}ms CPU used during 500ms idle window"
    );
}
