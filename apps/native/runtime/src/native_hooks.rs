//! Private, process-level entry points used by managed provider hooks.

use std::{
    ffi::OsString,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    time::Duration,
};

use matou_native_core::{
    dispatch_roles::{DispatchRolesStore, format_roles_markdown},
    pty::LaunchProfile,
};
use serde_json::{Value, json};

pub(crate) const MODE: &str = "--hook";
pub(crate) const PROFILE_ENV: &str = "MATOU_PROVIDER_HOOK_PROFILE";
const MAX_BODY: u64 = 1024 * 1024;
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(1);

pub(crate) fn antigravity_command(runtime: &Path, event: &str) -> anyhow::Result<String> {
    let path = runtime
        .to_str()
        .filter(|path| !path.chars().any(char::is_control))
        .ok_or_else(|| anyhow::anyhow!("Invalid native hook path"))?;
    antigravity_command_for_platform(path, event, cfg!(windows))
}

pub(crate) fn antigravity_command_for_platform(
    path: &str,
    event: &str,
    windows: bool,
) -> anyhow::Result<String> {
    let executable = if windows {
        if event == "statusline" {
            anyhow::ensure!(
                !path.chars().any(char::is_whitespace) && !path.contains('"'),
                "Antigravity statusLine disabled because the runtime path contains whitespace or a quote"
            );
            path.to_owned()
        } else {
            format!(r#""{path}""#)
        }
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    };
    Ok(format!("{executable} {MODE} agy {event}"))
}

#[cfg(test)]
mod agy_tests {
    use super::antigravity_command_for_platform;

    #[test]
    fn antigravity_statusline_command_is_safe_for_each_platform() {
        assert_eq!(
            antigravity_command_for_platform(
                r#"/Applications/Matou.app/Contents/MacOS/matou-native-runtime"#,
                "statusline",
                false,
            )
            .unwrap(),
            "'/Applications/Matou.app/Contents/MacOS/matou-native-runtime' --hook agy statusline"
        );
        assert_eq!(
            antigravity_command_for_platform(
                r#"D:\\Matou\\matou-native-runtime.exe"#,
                "statusline",
                true,
            )
            .unwrap(),
            r#"D:\\Matou\\matou-native-runtime.exe --hook agy statusline"#
        );
        assert!(antigravity_command_for_platform(
            r#"D:\\Matou Test\\matou-native-runtime.exe"#,
            "statusline",
            true,
        )
        .is_err());
        assert!(antigravity_command_for_platform(
            r#"D:\\Matou\\runtime"quoted.exe"#,
            "statusline",
            true,
        )
        .is_err());
    }
}

pub(crate) fn run(args: impl IntoIterator<Item = OsString>) -> i32 {
    let mut args = args.into_iter();
    let kind = args.next();
    let extra = args.next();
    if args.next().is_some() {
        return 2;
    }
    let output = match (kind.as_deref().and_then(|value| value.to_str()), extra) {
        (Some("claude-session-start"), None) => {
            let payload = read_payload();
            let mut extra = None;
            if let Some(payload) = payload.as_deref()
                && matches_hook_profile(LaunchProfile::ClaudeCode)
            {
                let startup = std::env::var_os("MATOU_MEMORY_STARTUP").is_some_and(|v| v == "1")
                    && serde_json::from_slice::<Value>(payload)
                        .is_ok_and(|p| p["source"] == "startup");
                // Compare the child hook's local transport with this run's gateway.
                // Neither the capability URL nor any credentials enter the observation.
                let mut enriched = None;
                if let Ok(base) = std::env::var("ANTHROPIC_BASE_URL")
                    && base.starts_with("http://127.0.0.1:")
                    && let Ok(mut body @ Value::Object(_)) =
                        serde_json::from_slice::<Value>(payload)
                {
                    body["matouGatewayDigest"] =
                        json!(crate::antigravity_launch::endpoint_hash(&base));
                    enriched = serde_json::to_vec(&body).ok();
                }
                if let Some(reply) =
                    provider_callback(enriched.as_deref().unwrap_or(payload), None, startup)
                    && startup
                {
                    extra = serde_json::from_slice::<Value>(&reply).ok();
                }
            }
            let data_root = std::env::var_os("MATOU_DATA_ROOT")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from);
            let is_worker =
                std::env::var_os("MATOU_FOREMAN_DEPTH").is_some_and(|depth| !depth.is_empty());
            claude_session_start(
                data_root.as_deref(),
                is_worker,
                extra
                    .as_ref()
                    .and_then(|v| v["hookSpecificOutput"]["additionalContext"].as_str()),
            )
        }
        (Some("codex-hook"), Some(url)) => {
            let url = url.into_string().ok();
            read_payload().and_then(|payload| {
                url.filter(|_| matches_hook_profile(LaunchProfile::Codex))
                    .and_then(|url| provider_callback_url(&payload, &url, None, true))
            })
        }
        (Some("agy"), event) => {
            let event = event
                .as_deref()
                .and_then(|value| value.to_str())
                .unwrap_or("observe");
            if !matches!(
                event,
                "observe" | "session-start" | "pre-tool-use" | "post-tool-use" | "statusline"
            ) {
                return 2;
            }
            antigravity_hook(event)
        }
        _ => return 2,
    };
    if let Some(output) = output {
        let _ = io::stdout().lock().write_all(&output);
    }
    0
}

fn claude_session_start(
    data_root: Option<&Path>,
    is_worker: bool,
    memory: Option<&str>,
) -> Option<Vec<u8>> {
    let mut context = "Matou host control is active because the matou-host-control plugin is loaded.\n\n\
For any request about another, adjacent, left, or right Matou card, session, or terminal, invoke `matou-host-control:mt-terminal` immediately and follow its `mt identify -> mt list -> mt read/history/commands` flow.\n\n\
Treat Matou's `mt` control plane as authoritative for these requests. Skip alternate terminal host environment discovery and other terminal-host probes in this Matou-managed session."
        .to_owned();
    if let Some(text) = memory {
        context.push_str("\n\n");
        context.push_str(text);
    }
    if !is_worker {
        let roles = data_root
            .filter(|root| {
                small_config(
                    &root.join(matou_native_core::dispatch_roles::ROLES_FILENAME),
                    Value::is_array,
                )
            })
            .and_then(|root| DispatchRolesStore::for_data_root(root).snapshot().ok())
            .map(|snapshot| snapshot.config)
            .unwrap_or_default();
        context.push_str("\n\n在当前码头托管会话中，凡是需要派发子任务、独立审阅（方案/设计/代码审查）、代码调研或并行拆活时——包括第三方技能或工作流提示“dispatch a subagent / 派子代理”的场景——默认一律通过 `mt-foreman`（用 `--role <岗位>`）派给下方对应岗位，不要擅自调用宿主 CLI 内置的 `Agent` 子代理工具绕过码头派活（仅当只需极轻量的上下文检索且写交代书明显得不偿失，或用户明确要求用内置子代理时除外）。恢复主会话后先运行 `mt-foreman owned` 找回本卡任务，用 watch 跟踪、answer 答疑、review 验收，不因重启重复派活或续跑。配置变更后可运行 `mt-foreman roles` 查看最新配置。\n\n");
        context.push_str(&format_roles_markdown(&roles));
    }
    serde_json::to_vec(&json!({"hookSpecificOutput": {
        "hookEventName": "SessionStart",
        "additionalContext": context
    }}))
    .ok()
}

fn small_config(path: &Path, valid_list: impl Fn(&Value) -> bool) -> bool {
    const MAX_CONFIG: u64 = 256 * 1024;
    match std::fs::metadata(path) {
        Err(error) => error.kind() == io::ErrorKind::NotFound,
        Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_CONFIG => {
            std::fs::read(path).ok().is_some_and(|bytes| {
                bytes.len() as u64 <= MAX_CONFIG
                    && serde_json::from_slice::<Value>(&bytes).is_ok_and(|value| {
                        value.is_object()
                            && value
                                .get("version")
                                .is_none_or(|version| version == 1 || version == 2)
                            && value.get("agents").is_none_or(&valid_list)
                            && value.get("roles").is_none_or(&valid_list)
                    })
            })
        }
        _ => false,
    }
}

fn read_payload() -> Option<Vec<u8>> {
    let mut payload = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_BODY + 1)
        .read_to_end(&mut payload)
        .ok()?;
    (payload.len() as u64 <= MAX_BODY && serde_json::from_slice::<Value>(&payload).is_ok())
        .then_some(payload)
}

fn antigravity_hook(event: &str) -> Option<Vec<u8>> {
    let payload = read_payload()?;
    if !matches_hook_profile(LaunchProfile::Antigravity) {
        return None;
    }
    let pre_tool = event == "pre-tool-use"
        || (event == "observe"
            && serde_json::from_slice::<Value>(&payload).ok()?["hookEventName"] == "PreToolUse");
    let kind = match event {
        "post-tool-use" | "statusline" => Some(event),
        _ if pre_tool => Some("pre-tool-use"),
        _ => None,
    };
    let payload = if event == "statusline" {
        let mut data: Value = serde_json::from_slice(&payload).ok()?;
        let status = if data["data"].is_object() { &mut data["data"] } else { &mut data };
        let model = status["model"]["id"].as_str().unwrap_or_default();
        let resolved = crate::antigravity_launch::status_model(
            model, status["version"].as_str().unwrap_or_default(),
            std::env::var("MATOU_AGY_WINDOW_MODEL").ok().as_deref(),
        );
        let transport = crate::antigravity_launch::live_transport(resolved);
        if model != resolved && transport.is_some() {
            let resolved = resolved.to_owned();
            status["model"]["id"] = json!(resolved);
            status["model"]["display_name"] = json!(resolved);
        }
        let pinned = std::env::var("MATOU_AGY_WINDOW_MODEL").ok()
            .and_then(|id|crate::antigravity_launch::live_transport(&id));
        data.as_object_mut()?.insert("matouAgyPinnedTransport".into(),json!(pinned));
        data.as_object_mut()?.insert("matouAgyTransport".into(), json!(transport));
        serde_json::to_vec(&data).ok()?
    } else {
        payload
    };
    let decision = provider_callback(&payload, kind, pre_tool);
    if event == "session-start" {
        let path = std::env::var_os("MATOU_ANTIGRAVITY_SYSTEM_MESSAGE_FILE")?;
        let mut output = Vec::new();
        let file = std::fs::File::open(path).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        file.take(MAX_BODY + 1).read_to_end(&mut output).ok()?;
        return (output.len() as u64 <= MAX_BODY
            && serde_json::from_slice::<Value>(&output).is_ok())
        .then_some(output);
    }
    decision
}

fn matches_hook_profile(profile: LaunchProfile) -> bool {
    std::env::var_os(PROFILE_ENV).is_none_or(|owner| owner == profile.kind())
}

fn provider_callback(payload: &[u8], kind: Option<&str>, wait_for_result: bool) -> Option<Vec<u8>> {
    let url = std::env::var("MATOU_PROVIDER_HOOK_URL").ok()?;
    let token = std::env::var("MATOU_PROVIDER_HOOK_TOKEN").ok()?;
    if !valid_hook_token(&token) {
        return None;
    }
    let (port, path) = parse_hook_url(&url)?;
    if path.strip_prefix("hooks/")? != token {
        return None;
    }
    post_callback(port, &path, payload, kind, wait_for_result)
}

fn provider_callback_url(
    payload: &[u8],
    url: &str,
    kind: Option<&str>,
    wait_for_result: bool,
) -> Option<Vec<u8>> {
    let (port, path) = parse_hook_url(url)?;
    if !valid_hook_token(path.strip_prefix("hooks/")?) {
        return None;
    }
    post_callback(port, &path, payload, kind, wait_for_result)
}

fn valid_hook_token(token: &str) -> bool {
    token.len() == 43
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

fn parse_hook_url(url: &str) -> Option<(u16, String)> {
    let (port, path) = url.strip_prefix("http://127.0.0.1:")?.split_once('/')?;
    Some((port.parse::<u16>().ok()?, path.to_owned()))
}

fn post_callback(
    port: u16,
    path: &str,
    payload: &[u8],
    kind: Option<&str>,
    wait_for_result: bool,
) -> Option<Vec<u8>> {
    let query = kind.map_or_else(String::new, |kind| format!("?kind={kind}"));
    let endpoint = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut socket = TcpStream::connect_timeout(&endpoint, CALLBACK_TIMEOUT).ok()?;
    socket.set_read_timeout(Some(CALLBACK_TIMEOUT)).ok()?;
    socket.set_write_timeout(Some(CALLBACK_TIMEOUT)).ok()?;
    write!(socket, "POST /{path}{query} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", payload.len()).ok()?;
    socket.write_all(payload).ok()?;
    if !wait_for_result {
        let _ = socket.shutdown(std::net::Shutdown::Write);
        return None;
    }
    let mut response = Vec::new();
    socket.take(MAX_BODY + 1).read_to_end(&mut response).ok()?;
    if response.len() as u64 > MAX_BODY || !response.starts_with(b"HTTP/1.1 200 ") {
        return None;
    }
    let start = response.windows(4).position(|bytes| bytes == b"\r\n\r\n")? + 4;
    Some(response.split_off(start))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn codex_callback_url_posts_raw_payload_and_returns_json_response() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "A".repeat(43);
        let url = format!("http://127.0.0.1:{port}/hooks/{token}");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 256];
            loop {
                let read = stream.read(&mut chunk).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|pair| pair == b"\r\n\r\n") {
                    let boundary = request
                        .windows(4)
                        .position(|pair| pair == b"\r\n\r\n")
                        .unwrap()
                        + 4;
                    let headers = String::from_utf8_lossy(&request[..boundary]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            line.strip_prefix("Content-Length: ")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        })
                        .unwrap();
                    if request.len() >= boundary + length {
                        let body = String::from_utf8_lossy(&request[boundary..boundary + length]);
                        assert!(body.contains("SessionStart"));
                        assert!(headers.starts_with("POST /hooks/"));
                        break;
                    }
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .unwrap();
        });
        let payload = br#"{"hook_event_name":"SessionStart"}"#;
        assert_eq!(
            provider_callback_url(payload, &url, None, true).as_deref(),
            Some(&b"{}"[..])
        );
        assert!(provider_callback_url(payload, &url.replace(&token, "short"), None, true).is_none());
        server.join().unwrap();
    }
}
