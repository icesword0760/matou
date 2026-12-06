//! The native client for local control discovery, terminal reads, and navigation.

use serde::Serialize;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
};

use std::{path::Path, time::Duration};

pub(crate) const MODE: &str = "--mt";
pub(crate) const FOREMAN_MODE: &str = "--mt-foreman";

#[cfg(unix)]
pub(crate) fn install_shim(data_root: &Path) -> anyhow::Result<std::path::PathBuf> {
    use std::{
        fs::{self, DirBuilder, Permissions},
        os::unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        },
    };

    // The control server has already created and validated the private parent.
    let dir = data_root.join("control/bin");
    match DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = fs::symlink_metadata(&dir)?;
    // SAFETY: geteuid only reads the current process credential.
    anyhow::ensure!(
        metadata.is_dir() && metadata.uid() == unsafe { libc::geteuid() },
        "mt bin directory is not an owned directory"
    );
    fs::set_permissions(&dir, Permissions::from_mode(0o700))?;
    let executable = std::env::current_exe()?;
    for (name, mode) in [("mt", MODE), ("mt-foreman", FOREMAN_MODE)] {
        let mut shim = tempfile::NamedTempFile::new_in(&dir)?;
        shim.write_all(b"#!/bin/sh\nexec '")?;
        for part in executable.as_os_str().as_bytes().split_inclusive(|byte| *byte == b'\'') {
            if let Some(path) = part.strip_suffix(b"'") {
                shim.write_all(path)?;
                shim.write_all(b"'\\''")?;
            } else {
                shim.write_all(part)?;
            }
        }
        writeln!(shim, "' {mode} \"$@\"")?;
        shim.as_file().set_permissions(Permissions::from_mode(0o700))?;
        shim.persist(dir.join(name))?;
    }
    Ok(dir)
}

#[cfg(windows)]
pub(crate) fn install_shim(data_root: &Path) -> anyhow::Result<std::path::PathBuf> {
    let dir = data_root.join("control/bin");
    std::fs::create_dir_all(&dir)?;
    for (name, mode) in [("mt.cmd", MODE), ("mt-foreman.cmd", FOREMAN_MODE)] {
        let mut shim = tempfile::NamedTempFile::new_in(&dir)?;
        write!(shim,
            "@echo off\r\nsetlocal DisableDelayedExpansion\r\n\"%MATOU_CONTROL_RUNTIME%\" {mode} %*\r\n"
        )?;
        shim.persist(dir.join(name))?;
    }
    Ok(dir)
}

#[cfg(unix)]
type ControlStream = tokio::net::UnixStream;
#[cfg(windows)]
type ControlStream = tokio::net::windows::named_pipe::NamedPipeClient;

#[cfg(unix)]
async fn connect(endpoint: &Path) -> io::Result<ControlStream> {
    ControlStream::connect(endpoint).await
}

#[cfg(windows)]
async fn connect(endpoint: &Path) -> io::Result<ControlStream> {
    crate::host_control::connect_pipe(endpoint).await
}

const MISSING_IDENTITY: &str = "`mt` 仅在 Matou 托管终端中可用；当前进程缺少会话控制身份";
const NOT_CONNECTED: &str = "未连接到 Matou Host Control；请在 Matou 托管终端中重试";

/// Invoke the CLI from the runtime child before the stdio handshake.
pub fn run(args: impl IntoIterator<Item = OsString>) -> i32 {
    let args: Vec<_> = args.into_iter().collect();
    if let [ctx, exec, rest @ ..] = args.as_slice()
        && ctx == "ctx"
        && exec == "exec"
    {
        let mut stderr = io::stderr().lock();
        return match crate::context_guard::cli::run_ctx_exec(
            rest,
            &mut io::stdout().lock(),
            &mut stderr,
        ) {
            Ok(code) => code,
            Err(error) => {
                let _ = writeln!(stderr, "{error:#}");
                1
            }
        };
    }
    let args: Vec<_> = args
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    run_with(
        &args,
        || control_identity(|name| std::env::var_os(name)),
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    )
}

pub(crate) fn control_identity(
    get: impl Fn(&str) -> Option<OsString>,
) -> (Option<OsString>, Option<String>) {
    let endpoint = get("MATOU_CONTROL_ENDPOINT").filter(|value| !value.is_empty());
    let token = |name| {
        get(name)
            .and_then(|value| value.into_string().ok())
            .filter(|value| !value.is_empty())
    };
    let token = token("MATOU_CONTROL_TOKEN").or_else(|| token("DSH_MATOU_CONTROL_TOKEN"));
    #[cfg(unix)]
    if (endpoint.is_none() || token.is_none())
        && let Some(file) = get(crate::host_control::CONTROL_IDENTITY_FILE_ENV)
        && let Some(identity) = read_identity_file(Path::new(&file))
    {
        return (
            Some(identity.endpoint.into_os_string()),
            Some(identity.token),
        );
    }
    (endpoint, token)
}

#[cfg(unix)]
fn read_identity_file(path: &Path) -> Option<crate::host_control::ControlIdentityFile> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::{
        fs::OpenOptions,
        os::unix::{
            fs::{MetadataExt, OpenOptionsExt},
            net::SocketAddr,
        },
    };

    const MAX_IDENTITY_BYTES: u64 = 4096;
    if !path.is_absolute() {
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    // SAFETY: geteuid only reads the current process credential.
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o7777 != 0o600
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_IDENTITY_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_IDENTITY_BYTES {
        return None;
    }
    let identity: crate::host_control::ControlIdentityFile = serde_json::from_slice(&bytes).ok()?;
    if !identity.endpoint.is_absolute()
        || identity
            .endpoint
            .as_os_str()
            .as_encoded_bytes()
            .contains(&0)
        || SocketAddr::from_pathname(&identity.endpoint).is_err()
        || URL_SAFE_NO_PAD.decode(&identity.token).ok()?.len() != 32
    {
        return None;
    }
    Some(identity)
}

pub(crate) fn run_with(
    args: &[String],
    identity: impl FnOnce() -> (Option<OsString>, Option<String>),
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> i32 {
    let Some(command) = args
        .first()
        .filter(|arg| !matches!(arg.as_str(), "--help" | "-h"))
    else {
        return if writeln!(stdout, "{HELP}").is_ok() {
            0
        } else {
            1
        };
    };
    let json_output = json_output_requested(command, &args[1..]);
    if command == "skin" {
        return run_skin_check(&args[1..], stdout, stderr);
    }
    if command == "ctx" {
        return match crate::context_guard::cli::run_ctx_command(&args[1..], None) {
            Ok(text) => {
                let output = if json_output {
                    cap_ctx_response(&text, |text| pretty_json(&json!({ "text": text })))
                } else {
                    text
                };
                if writeln!(stdout, "{output}").is_ok() {
                    0
                } else {
                    1
                }
            }
            Err(error) => {
                let cli_err = |message: &str| CliError::new("INVALID_ARGUMENT", message);
                let message = &error.to_string();
                let output = cap_ctx_response(message, |message| cli_err(message).format(json_output));
                let _ = writeln!(stderr, "{output}");
                cli_err(message).exit_code()
            }
        };
    }
    let (endpoint, token) = identity();
    let result = request(command, &args[1..], endpoint, token);
    match result {
        Ok(result) => {
            let partial = result.as_ref().is_some_and(|value| {
                value["kind"] == "fork-batch"
                    && value["failed"].as_u64().is_some_and(|count| count > 0)
            });
            let output = if json_output {
                result
                    .as_ref()
                    .map(pretty_json)
                    .unwrap_or_else(|| "undefined".into())
            } else {
                let value = result.as_ref().unwrap_or(&Value::Null);
                match command.as_str() {
                    "identify" => format_identity(value),
                    "list" => format_list(value),
                    "commands" => format_commands(value),
                    "send" if value["status"].is_string() => match value["status"].as_str() {
                        Some("Staged") => "已填入对方卡片草稿".into(),
                        Some("Queued") => "消息已排队".into(),
                        Some("Delivered") => "消息已提交".into(),
                        _ => "送达未确认".into(),
                    },
                    "send" if args.iter().any(|arg| arg == "--enter") => "已发送文本并回车".into(),
                    "send" => "已发送文本".into(),
                    "key" => format!(
                        "已发送按键 {}",
                        args.get(2)
                            .and_then(|key| normalize_key(key).ok())
                            .unwrap_or_default()
                    ),
                    "create" | "fork" | "remove" | "close" => format_action(value),
                    _ => value["text"].as_str().unwrap_or_default().into(),
                }
            };
            if writeln!(stdout, "{output}").is_ok() {
                if partial { 6 } else { 0 }
            } else {
                1
            }
        }
        Err(error) => {
            let _ = writeln!(stderr, "{}", error.format(json_output));
            error.exit_code()
        }
    }
}

fn cap_ctx_response(text: &str, format: impl Fn(&str) -> String) -> String {
    let limit = crate::context_guard::filter::HARD_CAP_BYTES - 1;
    let output = format(text);
    if output.len() <= limit {
        return output;
    }

    let (mut start, mut end) = (0, text.len());
    while start < end {
        let mid = start + (end - start).div_ceil(2);
        let candidate = &text[..text.floor_char_boundary(mid)];
        if format(&format!("{candidate}\n... [capped at 8.8 KB]")).len() <= limit {
            start = mid;
        } else {
            end = mid - 1;
        }
    }
    format(&format!(
        "{}\n... [capped at 8.8 KB]",
        &text[..text.floor_char_boundary(start)]
    ))
}

fn request(
    command: &str,
    args: &[String],
    endpoint: Option<OsString>,
    token: Option<String>,
) -> Result<Option<Value>, CliError> {
    let (Some(endpoint), Some(token)) = (
        endpoint.filter(|value| !value.is_empty()),
        token.filter(|value| !value.is_empty()),
    ) else {
        return Err(CliError::new("CAPABILITY_DENIED", MISSING_IDENTITY));
    };
    if matches!(command, "read" | "history" | "commands") {
        let (target, method, mut params) = terminal_request(command, args)?;
        let client = Client::new(Path::new(&endpoint), &token)?;
        params["target"] = client.terminal_selector(target)?;
        return client.request(method, params);
    }
    if matches!(command, "send" | "key") {
        let target = positional(args.first(), &format!("{command} 需要目标"))?;
        let client = Client::new(Path::new(&endpoint), &token)?;
        let target = client.terminal_selector(target)?;
        if command == "key" {
            let raw = args.get(1).ok_or_else(|| usage("key 需要按键名称"))?;
            return client.request(
                "terminal.send-key",
                json!({"target": target, "key": normalize_key(raw)?}),
            );
        }
        let mut text_parts = Vec::new();
        let mut params = json!({ "target": target });
        let mut args = args[1..].iter();
        let (mut replace, mut append, mut submit) = (false, false, false);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--replace" => replace = true,
                "--append" => append = true,
                "--enter" => submit = true,
                "--json" => {}
                flag @ ("--generation" | "--draft-version" | "--delivery-id") => {
                    let value = args
                        .next()
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| usage(format!("{flag} 需要值")))?;
                    let (field, value) = match flag {
                        "--generation" => ("generation", json!(value)),
                        "--delivery-id" => ("deliveryId", json!(value)),
                        _ => (
                            "draftVersion",
                            json!(
                                value
                                    .parse::<u64>()
                                    .map_err(|_| usage("--draft-version 需要非负整数"))?
                            ),
                        ),
                    };
                    params[field] = value;
                }
                text => text_parts.push(text),
            }
        }
        match (replace, append) {
            (true, true) => return Err(usage("--replace 和 --append 不能同时使用")),
            (true, false) => params["mode"] = json!("replace"),
            (false, true) => params["mode"] = json!("append"),
            (false, false) => {}
        }
        let text = text_parts.join(" ");
        let text = text.trim();
        if text.is_empty() {
            return Err(usage("send 需要发送文本"));
        }
        params["text"] = json!(text);
        params["submit"] = json!(submit);
        return client.request("terminal.send-text", params);
    }
    if matches!(command, "create" | "fork" | "remove" | "close") {
        let client = Client::new(Path::new(&endpoint), &token)?;
        let (method, params) = structure_request(&client, command, args)?;
        return client.request(method, params);
    }
    if matches!(command, "focus" | "switch") {
        let (method, entity, target) = navigation_request(command, args)?;
        let client = Client::new(Path::new(&endpoint), &token)?;
        let selector = if target == "current" {
            json!({"kind": "current", "entity": entity})
        } else {
            client.selector(target, true)?
        };
        let result = client.request(method, json!({"target": selector}))?;
        if wants_json(args) {
            return Ok(result);
        }
        return Ok(Some(
            json!({"text": client.format_navigation(result.as_ref())}),
        ));
    }
    let (method, params) = discovery_request(command, args)?;
    Client::new(Path::new(&endpoint), &token)?.request(method, params)
}

fn wants_json(args: &[String]) -> bool {
    args.iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| arg == "--json")
}

fn usage(message: impl Into<String>) -> CliError {
    CliError::new("INVALID_REQUEST", message)
}

fn json_output_requested(command: &str, args: &[String]) -> bool {
    let fields: &[&str] = match command {
        "create" => &[
            "--path",
            "--title",
            "--submission-key",
            "--workspace",
            "--task",
            "--canvas",
            "--profile",
            "--cwd",
            "--permission-mode",
        ],
        "fork" => &[
            "--items-json",
            "--batch-key",
            "--retry-item-key",
            "--retry-item-keys-json",
            "--retry-items-json",
            "--title",
            "--environment-json",
            "--prompt",
            "--submission-key",
        ],
        "remove" => &["--scope"],
        "read" | "history" => &["--lines", "--bytes", "--cursor", "--through"],
        "send" => &["--generation", "--draft-version", "--delivery-id"],
        "commands" => &["--limit"],
        _ => &[],
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if arg == "--json" {
            return true;
        }
        if fields.contains(&arg.as_str()) {
            args.next();
        }
    }
    false
}

fn positional<'a>(arg: Option<&'a String>, message: &str) -> Result<&'a str, CliError> {
    arg.filter(|arg| !arg.is_empty() && !arg.starts_with("--"))
        .map(String::as_str)
        .ok_or_else(|| usage(message))
}

fn normalize_key(raw: &str) -> Result<&'static str, CliError> {
    Ok(match raw.trim().to_ascii_lowercase().as_str() {
        "enter" | "return" => "Enter",
        "tab" => "Tab",
        "escape" | "esc" => "Escape",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "up" | "arrowup" => "ArrowUp",
        "down" | "arrowdown" => "ArrowDown",
        "left" | "arrowleft" => "ArrowLeft",
        "right" | "arrowright" => "ArrowRight",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        "ctrl+c" => "CtrlC",
        "ctrl+d" => "CtrlD",
        "ctrl+l" => "CtrlL",
        "ctrl+u" => "CtrlU",
        "ctrl+z" => "CtrlZ",
        _ => return Err(usage(format!("不支持的按键：{raw}"))),
    })
}

struct Options<'a> {
    values: std::collections::HashMap<&'a str, &'a str>,
    flags: std::collections::HashSet<&'a str>,
    retry_keys: Vec<&'a str>,
}

impl<'a> Options<'a> {
    fn parse(
        args: &'a [String],
        values: &[&str],
        booleans: &[&str],
        repeat_retry: bool,
    ) -> Result<Self, CliError> {
        let mut options = Self {
            values: Default::default(),
            flags: Default::default(),
            retry_keys: Vec::new(),
        };
        let mut args = args.iter().map(String::as_str);
        while let Some(flag) = args.next() {
            if flag == "--" {
                if let Some(extra) = args.next() {
                    return Err(usage(format!("-- 之后存在多余参数：{extra}")));
                }
                break;
            }
            if flag == "--json" || booleans.contains(&flag) {
                if !options.flags.insert(flag) {
                    return Err(usage(format!("{flag} 不得重复")));
                }
                continue;
            }
            if values.contains(&flag) || (repeat_retry && flag == "--retry-item-key") {
                let value = args.next().ok_or_else(|| usage(format!("{flag} 需要值")))?;
                if flag == "--retry-item-key" {
                    options.retry_keys.push(value);
                } else {
                    let key = if flag == "--retry-items-json" {
                        "--retry-item-keys-json"
                    } else {
                        flag
                    };
                    if options.values.insert(key, value).is_some() {
                        return Err(usage(format!("{flag} 不得重复")));
                    }
                }
                continue;
            }
            return Err(usage(if flag.starts_with("--") {
                format!("未知选项：{flag}")
            } else {
                format!("多余参数：{flag}")
            }));
        }
        Ok(options)
    }

    fn require(&self, flag: &str) -> Result<&'a str, CliError> {
        self.values
            .get(flag)
            .copied()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| usage(format!("缺少 {flag}")))
    }

    fn optional(&self, params: &mut Value, fields: &[(&str, &str)], flag: &str, field: &str) {
        for (option, key) in fields {
            if let Some(value) = self.values.get(option) {
                params[key] = json!(value);
            }
        }
        if self.flags.contains(flag) {
            params[field] = json!(true);
        }
    }

    fn key(&self, flag: &str) -> Value {
        self.values
            .get(flag)
            .map_or_else(|| json!(uuid::Uuid::new_v4().to_string()), |key| json!(key))
    }
}

fn structure_request(
    client: &Client<'_>,
    command: &str,
    args: &[String],
) -> Result<(&'static str, Value), CliError> {
    let operation = args.first().map(String::as_str).unwrap_or_default();
    if command == "create" {
        let (method, target_flag, field, entity) = match operation {
            "workspace" => ("structure.create.workspace", "--path", "path", None),
            "task" => (
                "structure.create.task",
                "--workspace",
                "workspace",
                Some("workspace"),
            ),
            "canvas" => ("structure.create.canvas", "--task", "task", Some("task")),
            "session" => (
                "structure.create.session",
                "--canvas",
                "canvas",
                Some("canvas"),
            ),
            _ => return Err(usage("create 需要 workspace、task、canvas 或 session")),
        };
        let mut flags = vec![target_flag, "--title", "--submission-key"];
        if operation == "session" {
            flags.extend(["--profile", "--cwd", "--permission-mode"]);
        }
        let options = Options::parse(&args[1..], &flags, &["--enter"], false)?;
        let target = options.require(target_flag)?;
        let mut params = json!({"submissionKey": options.key("--submission-key")});
        if operation == "session" {
            let profile = options.values.get("--profile").copied().unwrap_or("shell");
            use matou_native_core::pty::LaunchProfile;
            let kind = match profile {
                "shell" => LaunchProfile::Shell,
                "claude-code" => LaunchProfile::ClaudeCode,
                "codex" => LaunchProfile::Codex,
                "antigravity" => LaunchProfile::Antigravity,
                "dsh" => LaunchProfile::Dsh,
                _ => {
                    return Err(usage(
                        "--profile 需要 shell、claude-code、codex、antigravity、dsh",
                    ));
                }
            };
            if options.values.get("--permission-mode").is_some_and(|mode| {
                crate::host::normalize_provider_permission(kind, mode).is_none()
            }) {
                return Err(usage("--permission-mode 与所选 Agent 的权限档位不匹配"));
            }
            params["profile"] = json!(profile);
        }
        params[field] = match entity {
            Some(entity) => client.action_selector(target, Some(entity))?,
            None => json!(target),
        };
        options.optional(
            &mut params,
            &[
                ("--title", "title"),
                ("--cwd", "cwd"),
                ("--permission-mode", "permissionMode"),
            ],
            "--enter",
            "enter",
        );
        return Ok((method, params));
    }
    if command == "fork" {
        let method = match operation {
            "child" => "structure.fork.child",
            "sibling" => "structure.fork.sibling",
            "children" => "structure.fork.children",
            _ => return Err(usage("fork 需要 child、sibling 或 children")),
        };
        let source = positional(args.get(1), &format!("fork {operation} 需要源会话"))?;
        if operation == "children" {
            let options = Options::parse(
                &args[2..],
                &[
                    "--items-json",
                    "--batch-key",
                    "--retry-item-keys-json",
                    "--retry-items-json",
                ],
                &[],
                true,
            )?;
            let input = options.require("--items-json")?;
            let buffer;
            let input = if input == "-" {
                let mut bytes = Vec::new();
                io::stdin()
                    .lock()
                    .take(1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| usage("无法读取标准输入"))?;
                if bytes.len() > 1024 * 1024 {
                    return Err(usage("--items-json 标准输入不能超过 1 MiB"));
                }
                buffer = String::from_utf8(bytes).map_err(|_| usage("--items-json 需要 UTF-8"))?;
                &buffer
            } else {
                input
            };
            let items = parse_json(input, "--items-json", Value::is_array)?;
            let mut retry_keys = options
                .retry_keys
                .iter()
                .map(|key| json!(key))
                .collect::<Vec<_>>();
            let retry_json = options.values.get("--retry-item-keys-json");
            if let Some(array) = retry_json {
                let array = parse_json(array, "--retry-item-keys-json", |value| {
                    value
                        .as_array()
                        .is_some_and(|items| items.iter().all(Value::is_string))
                })?;
                retry_keys.extend(array.as_array().unwrap().iter().cloned());
            }
            let retry = !retry_keys.is_empty() || retry_json.is_some();
            if retry && !options.values.contains_key("--batch-key") {
                return Err(usage("重试失败项时必须显式提供原 --batch-key"));
            }
            let mut params = json!({"source": client.action_selector(source, None)?, "batchKey": options.key("--batch-key"), "items": items});
            if retry {
                params["retryItemKeys"] = json!(retry_keys);
            }
            return Ok((method, params));
        }
        let options = Options::parse(
            &args[2..],
            &[
                "--title",
                "--environment-json",
                "--prompt",
                "--submission-key",
            ],
            &["--start"],
            false,
        )?;
        let environment = parse_json(
            options.require("--environment-json")?,
            "--environment-json",
            Value::is_object,
        )?;
        let title = options.require("--title")?;
        let mut params = json!({
            "source": client.action_selector(source, None)?, "title": title, "environment": environment,
            "submissionKey": options.key("--submission-key"),
        });
        options.optional(&mut params, &[("--prompt", "prompt")], "--start", "start");
        return Ok((method, params));
    }
    let (method, preview, canvas) = match (command, operation) {
        ("remove", "preview") => ("structure.remove.preview", true, false),
        ("remove", "commit") => ("structure.remove.commit", false, false),
        ("close", "canvas-preview") => ("structure.canvas-close.preview", true, true),
        ("close", "canvas-commit") => ("structure.canvas-close.commit", false, true),
        ("remove", _) => return Err(usage("remove 需要 preview 或 commit")),
        _ => return Err(usage("close 需要 canvas-preview 或 canvas-commit")),
    };
    let missing = if !preview {
        "确认引用"
    } else if canvas {
        "画布目标"
    } else {
        "目标"
    };
    let argument = positional(args.get(1), &format!("{command} {operation} 需要{missing}"))?;
    let options = Options::parse(
        &args[2..],
        if preview && !canvas {
            &["--scope"]
        } else {
            &[]
        },
        &[],
        false,
    )?;
    if !preview {
        return Ok((method, json!({"confirmationRef": argument})));
    }
    let scope = if canvas {
        None
    } else {
        let scope = options.require("--scope")?;
        if !matches!(scope, "node" | "subtree") {
            return Err(usage("--scope 需要 node 或 subtree"));
        }
        Some(scope)
    };
    let mut params =
        json!({"target": client.action_selector(argument, canvas.then_some("canvas"))?});
    if let Some(scope) = scope {
        params["scope"] = json!(scope);
    }
    Ok((method, params))
}

fn parse_json(
    input: &str,
    flag: &str,
    shape: impl FnOnce(&Value) -> bool,
) -> Result<Value, CliError> {
    let value =
        serde_json::from_str(input).map_err(|_| usage(format!("{flag} 需要有效的 JSON")))?;
    if !shape(&value) {
        return Err(usage(format!("{flag} 的 JSON 格式无效")));
    }
    Ok(value)
}

fn navigation_request<'a>(
    command: &str,
    args: &'a [String],
) -> Result<(&'static str, &'static str, &'a str), CliError> {
    let (method, entity, args) = if command == "focus" {
        ("navigation.focus.session", "session", args)
    } else {
        match args.first().map(String::as_str) {
            Some("workspace") => ("navigation.switch.workspace", "workspace", &args[1..]),
            Some("task") => ("navigation.switch.task", "task", &args[1..]),
            Some("canvas") => ("navigation.switch.canvas", "canvas", &args[1..]),
            _ => {
                return Err(CliError::new(
                    "INVALID_REQUEST",
                    "switch 需要 workspace、task 或 canvas",
                ));
            }
        }
    };
    let target = args
        .first()
        .filter(|arg| !arg.is_empty() && !arg.starts_with("--"))
        .ok_or_else(|| {
            CliError::new(
                "INVALID_REQUEST",
                if command == "focus" {
                    "focus 需要会话目标".into()
                } else {
                    format!("switch {entity} 需要目标")
                },
            )
        })?;
    let mut flags = args[1..].iter();
    let mut json = false;
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--json" if json => {
                return Err(CliError::new("INVALID_REQUEST", "--json 不得重复"));
            }
            "--json" => json = true,
            "--" => {
                if let Some(extra) = flags.next() {
                    return Err(CliError::new(
                        "INVALID_REQUEST",
                        format!("-- 之后存在多余参数：{extra}"),
                    ));
                }
                break;
            }
            flag if flag.starts_with("--") => {
                return Err(CliError::new(
                    "INVALID_REQUEST",
                    format!("未知选项：{flag}"),
                ));
            }
            extra => {
                return Err(CliError::new(
                    "INVALID_REQUEST",
                    format!("多余参数：{extra}"),
                ));
            }
        }
    }
    Ok((method, entity, target))
}

fn discovery_request(command: &str, args: &[String]) -> Result<(&'static str, Value), CliError> {
    if !matches!(command, "identify" | "list") {
        return Err(CliError::new(
            "INVALID_REQUEST",
            format!("未知命令：{command}"),
        ));
    }
    let mut all = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => {}
            "--all" if command == "list" => all = true,
            "--" => {
                if let Some(extra) = args.next() {
                    return Err(CliError::new(
                        "INVALID_REQUEST",
                        format!("-- 之后存在多余参数：{extra}"),
                    ));
                }
                break;
            }
            flag if flag.starts_with("--") => {
                return Err(CliError::new(
                    "INVALID_REQUEST",
                    format!("未知选项：{flag}"),
                ));
            }
            extra => {
                return Err(CliError::new(
                    "INVALID_REQUEST",
                    format!("多余参数：{extra}"),
                ));
            }
        }
    }
    if command == "identify" {
        Ok(("host.identify", json!({})))
    } else {
        Ok((
            "host.list",
            json!({ "scope": if all { "all" } else { "current-level" } }),
        ))
    }
}

fn terminal_request<'a>(
    command: &str,
    args: &'a [String],
) -> Result<(&'a str, &'static str, Value), CliError> {
    let Some(target) = args
        .first()
        .filter(|arg| !arg.is_empty() && !arg.starts_with("--"))
    else {
        return Err(CliError::new(
            "INVALID_REQUEST",
            format!("{command} 需要目标"),
        ));
    };
    let (method, mut params) = match command {
        "read" => (
            "terminal.read-current",
            json!({"maxLines": 200, "maxBytes": 65_536}),
        ),
        "history" => (
            "terminal.read-history",
            json!({"maxLines": 1000, "maxBytes": 65_536}),
        ),
        "commands" => ("terminal.read-commands", json!({"limit": 100})),
        _ => unreachable!("terminal read command"),
    };
    let mut args = args[1..].iter();
    while let Some(arg) = args.next() {
        let (field, max) = match arg.as_str() {
            "--json" => continue,
            flag @ ("--cursor" | "--through") if command != "commands" => {
                let value = args
                    .next()
                    .and_then(|value| value.split_once(':'))
                    .and_then(|(byte, block)| {
                        Some((byte.parse::<u64>().ok()?, block.parse::<usize>().ok()?))
                    })
                    .ok_or_else(|| usage(format!("{flag} 需要 byte:block 格式的游标")))?;
                let field = if flag == "--cursor" {
                    "conversationFrom"
                } else {
                    "conversationThrough"
                };
                params[field] = json!({"byte": value.0, "block": value.1});
                continue;
            }

            "--lines" if command != "commands" => ("maxLines", 5000),
            "--bytes" if command != "commands" => ("maxBytes", 1024 * 1024),
            "--limit" if command == "commands" => ("limit", 1000),
            "--" => {
                if let Some(extra) = args.next() {
                    return Err(CliError::new(
                        "INVALID_REQUEST",
                        format!("-- 之后存在多余参数：{extra}"),
                    ));
                }
                break;
            }
            flag if flag.starts_with("--") => {
                return Err(CliError::new(
                    "INVALID_REQUEST",
                    format!("未知选项：{flag}"),
                ));
            }
            extra => {
                return Err(CliError::new(
                    "INVALID_REQUEST",
                    format!("多余参数：{extra}"),
                ));
            }
        };
        let value = args
            .next()
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|value| (1.0..=9_007_199_254_740_991.0).contains(value) && value.fract() == 0.0)
            .ok_or_else(|| CliError::new("INVALID_REQUEST", format!("{arg} 需要正整数")))?;
        if value > f64::from(max) {
            return Err(CliError::new(
                "INVALID_REQUEST",
                format!("{arg} 需要 1-{max} 的整数"),
            ));
        }
        params[field] = json!(value as u64);
    }
    Ok((target, method, params))
}

fn format_action(value: &Value) -> String {
    let path = |path: &Value| {
        let mut parts = Vec::new();
        for (key, name) in [
            ("window", "窗口"),
            ("workspace", "工作空间"),
            ("task", "事项"),
            ("canvas", "画布"),
            ("session", "会话"),
        ] {
            if let Some(title) = path[key]["title"].as_str() {
                let directory = path[key]["path"]
                    .as_str()
                    .map(|path| format!("（{path}）"))
                    .unwrap_or_default();
                parts.push(format!("{name} {title}{directory}"));
            }
        }
        parts.join(" / ")
    };
    let location = || {
        let path = path(&value["activePath"]);
        if path.is_empty() {
            "已更新".into()
        } else {
            path
        }
    };
    let fork = |item: &Value| {
        let state = match item["state"].as_str() {
            Some("created") => "已创建",
            Some("ready") => "已就绪",
            Some("started") => "已启动",
            Some("failed") => "失败",
            _ => "未知",
        };
        let branch = item["environment"]["branch"]
            .as_str()
            .unwrap_or("未命名分支");
        let environment = match item["environment"]["mode"].as_str() {
            Some("current") => "当前执行环境".into(),
            Some("new-worktree") => format!("新 Worktree（{branch}）"),
            Some("existing-worktree") => format!("现有 Worktree（{branch}）"),
            _ => "未知环境".into(),
        };
        format!("环境：{environment} | 状态：{state}")
    };
    let number = |value: &Value, key: &str| value[key].as_u64().unwrap_or(0);
    let preserves = "项目文件、Git 分支和 Worktree 保持不变。";
    match value["kind"].as_str() {
        Some("created") => {
            let entity = match value["entity"].as_str() {
                Some("workspace") => "工作空间",
                Some("task") => "事项",
                Some("canvas") => "画布",
                Some("session") => "会话",
                _ => "对象",
            };
            let created = path(&value["path"]);
            let focus = path(&value["focusedPath"]);
            let mut output = format!("已创建{entity}");
            if !created.is_empty() {
                output.push_str(&format!("：{created}"));
            }
            if !focus.is_empty() {
                output.push_str(&format!("\n当前焦点：{focus}"));
            }
            output
        }
        Some("forked") => {
            let target = path(&value["path"]);
            format!(
                "{} | {}",
                if target.is_empty() {
                    "新会话"
                } else {
                    &target
                },
                fork(value)
            )
        }
        Some("fork-batch") => {
            let mut lines = value["items"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(index, item)| {
                    format!(
                        "{}. {} | {}",
                        index + 1,
                        display(&item["title"]),
                        fork(item)
                    )
                })
                .collect::<Vec<_>>();
            lines.push(format!(
                "汇总：成功 {} 项，失败 {} 项。",
                number(value, "succeeded"),
                number(value, "failed")
            ));
            lines.join("\n")
        }
        Some(kind @ ("removal-preview" | "canvas-close-preview")) => {
            let operation = if kind == "canvas-close-preview" {
                "关闭画布"
            } else {
                "移除"
            };
            let impact = &value["impact"];
            let target = path(&impact["target"]);
            let target = if target.is_empty() {
                "已选定对象"
            } else {
                &target
            };
            let scope = if impact["scope"] == "subtree" {
                "当前节点及全部子节点"
            } else {
                "当前节点"
            };
            format!(
                "{operation}预览目标：{target}\n操作范围：{scope}\n影响：事项 {}，画布 {}，会话 {}，子节点 {}\n将结束：运行或等待中会话 {}，终端进程 {}\n{preserves}",
                number(impact, "tasks"),
                number(impact, "canvases"),
                number(impact, "sessions"),
                number(impact, "descendants"),
                number(impact, "liveRuns"),
                number(impact, "terminalProcesses")
            )
        }
        Some("removed") => format!(
            "已移除：事项 {}，画布 {}，会话 {}\n当前位置：{}\n{preserves}",
            number(value, "removedTasks"),
            number(value, "removedCanvases"),
            number(value, "removedSessions"),
            location()
        ),
        Some("canvas-closed") => format!(
            "已关闭画布，结束会话 {} 个。\n当前位置：{}\n{preserves}",
            number(value, "removedSessions"),
            location()
        ),
        _ => "操作已完成".into(),
    }
}

fn format_commands(value: &Value) -> String {
    let Some(items) = value.as_array() else {
        return String::new();
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let text = item.as_str().or_else(|| {
                item.get("command")
                    .filter(|value| !value.is_null())
                    .or_else(|| item.get("text").filter(|value| !value.is_null()))
                    .or_else(|| item.get("input"))
                    .and_then(Value::as_str)
            });
            let display = text.map_or_else(|| item.to_string(), str::to_owned);
            format!("{}. {display}", index + 1)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Serialize)]
pub struct CliError {
    code: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Candidates>,
}

#[derive(Debug, Serialize)]
struct Candidates {
    candidates: Vec<Candidate>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    human_path: String,
}

impl CliError {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    fn from_response(response: &Value) -> Result<Self, Self> {
        let mut error = Self::new(
            response["code"].as_str().ok_or_else(invalid_response)?,
            response["message"].as_str().ok_or_else(invalid_response)?,
        );
        if error.code == "AMBIGUOUS_TARGET" {
            error.details = response["details"]["candidates"]
                .as_array()
                .filter(|items| !items.is_empty())
                .and_then(|items| {
                    items
                        .iter()
                        .map(|item| {
                            let path = item["humanPath"].as_str()?;
                            if path.trim().is_empty() || path.len() > 4096 {
                                return None;
                            }
                            Some(Candidate {
                                human_path: path.into(),
                            })
                        })
                        .collect::<Option<Vec<_>>>()
                })
                .map(|candidates| Candidates { candidates });
        }
        Ok(error)
    }

    pub(crate) fn exit_code(&self) -> i32 {
        match self.code.as_str() {
            "INVALID_REQUEST" => 2,
            "TARGET_NOT_FOUND" | "AMBIGUOUS_TARGET" | "STALE_PROJECTION" | "CONFLICT" => 3,
            "CAPABILITY_DENIED"
            | "TARGET_NOT_READY"
            | "RUNTIME_NOT_READY"
            | "UNSUPPORTED"
            | "CONFIRMATION_REQUIRED"
            | "CONFIRMATION_EXPIRED"
            | "CONFIRMATION_STALE"
            | "PATH_CONFLICT"
            | "BRANCH_CONFLICT"
            | "WORKTREE_CONFLICT"
            | "STORAGE_READ_ONLY" => 4,
            "TIMEOUT" | "CONNECTION_ERROR" | "NAVIGATION_TIMEOUT" => 5,
            "PARTIAL_SUCCESS" => 6,
            _ => 1,
        }
    }

    pub(crate) fn format(&self, json_output: bool) -> String {
        if json_output {
            return pretty_json(self);
        }
        let Some(details) = &self.details else {
            return self.message.clone();
        };
        match details.candidates.len() {
            0 | 1 => self.message.clone(),
            2..=5 => {
                let mut text = format!("{}\n候选项：", self.message);
                for (index, candidate) in details.candidates.iter().enumerate() {
                    use std::fmt::Write;
                    let _ = write!(text, "\n{}. {}", index + 1, candidate.human_path);
                }
                text
            }
            _ => format!(
                "{}\n候选项超过 5 个，请补充筛选条件，例如工作空间、事项、画布、会话标题或路径。",
                self.message
            ),
        }
    }
}

fn pretty_json(value: &impl Serialize) -> String {
    serde_json::to_string_pretty(value).expect("control JSON contains only serializable values")
}

fn display(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "undefined".into(),
        _ => value.to_string(),
    }
}

fn format_identity(result: &Value) -> String {
    let target = &result["target"];
    if target.is_null() {
        return "已识别当前 Matou 会话".into();
    }
    format_target_path(target)
}

fn format_target_path(target: &Value) -> String {
    format!(
        "窗口 {} / 工作空间 {} / 事项 {} / 画布 {} / 会话 {}（{}）",
        display(&target["window"]["ordinal"]),
        display(&target["workspace"]["name"]),
        display(&target["task"]["name"]),
        display(&target["canvas"]["name"]),
        display(&target["session"]["ordinal"]),
        display(&target["title"]),
    )
}

fn format_list(result: &Value) -> String {
    let targets = result["targets"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if targets.is_empty() {
        return "当前范围内没有会话".into();
    }
    targets
        .iter()
        .map(|target| {
            let entry = format!(
                "{}. {} [{}]",
                display(&target["session"]["ordinal"]),
                display(&target["title"]),
                display(&target["profile"])
            );
            let cwd = target["cwd"].as_str().unwrap_or_default();
            let detached = target["session"]["detached"] == true;
            [
                entry.as_str(),
                cwd,
                if detached { "（独立窗口）" } else { "" },
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

const BUDGET: Duration = Duration::from_secs(5);

fn response_budget(method: &str, params: &Value) -> Duration {
    match method {
        "structure.fork.child" | "structure.fork.sibling" if params["start"] == true => {
            Duration::from_secs(75)
        }
        "structure.fork.children" => {
            let Some(items) = params["items"].as_array().filter(|items| !items.is_empty()) else {
                return BUDGET;
            };
            let total = items.len().min(50);
            let starts = items
                .iter()
                .take(total)
                .filter(|item| item["start"] == true)
                .count();
            Duration::from_secs(15 + 60 * starts as u64 + if starts == total { 0 } else { 70 })
        }
        _ => BUDGET,
    }
}

pub struct Client<'a> {
    endpoint: &'a Path,
    token: &'a str,
    runtime: tokio::runtime::Runtime,
}

impl<'a> Client<'a> {
    pub fn new(endpoint: &'a Path, token: &'a str) -> Result<Self, CliError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| CliError::new("CONNECTION_ERROR", NOT_CONNECTED))?;
        Ok(Self {
            endpoint,
            token,
            runtime,
        })
    }

    pub fn request(&self, method: &str, params: Value) -> Result<Option<Value>, CliError> {
        self.runtime.block_on(self.exchange(method, params))
    }

    async fn exchange(&self, method: &str, params: Value) -> Result<Option<Value>, CliError> {
        use crate::host_control::{MAX_FRAME_BYTES, VERSION, now_ms};
        use tokio::time::timeout;

        let response_budget = response_budget(method, &params);
        let request_id = uuid::Uuid::new_v4().to_string();
        let body = serde_json::to_vec(&json!({
            "version": VERSION,
            "requestId": request_id,
            "token": self.token,
            "method": method,
            "params": params,
            "deadlineAt": now_ms() + response_budget.as_millis() as i64,
        }))
        .expect("control request contains only JSON values");
        if body.len() > MAX_FRAME_BYTES {
            return Err(CliError::new(
                "INVALID_REQUEST",
                "Host Control 请求超过大小限制",
            ));
        }
        let socket = timeout(BUDGET, connect(self.endpoint))
            .await
            .map_err(|_| {
                CliError::new(
                    "TIMEOUT",
                    "连接 Matou Host Control 超时；请确认 Matou 仍在运行后重试",
                )
            })?
            .map_err(|_| CliError::new("CONNECTION_ERROR", NOT_CONNECTED))?;
        let response = timeout(response_budget, async {
            write_all(&socket, &(body.len() as u32).to_be_bytes()).await?;
            write_all(&socket, &body).await?;
            let mut length = [0; 4];
            read_exact(&socket, &mut length).await?;
            let length = u32::from_be_bytes(length) as usize;
            if length > MAX_FRAME_BYTES {
                return Err(CliError::new(
                    "INVALID_RESPONSE",
                    "Host Control 响应超过大小限制",
                ));
            }
            let mut bytes = vec![0; length];
            read_exact(&socket, &mut bytes).await?;
            let response = serde_json::from_str(&String::from_utf8_lossy(&bytes))
                .map_err(|_| invalid_response())?;
            parse_response(response, &request_id)
        })
        .await
        .map_err(|_| {
            CliError::new(
                "TIMEOUT",
                "等待 Matou Host Control 响应超时；请确认 Matou 仍在运行后重试",
            )
        })?;
        response
    }

    /// Encode a terminal target for a later action, obtaining its projection
    /// revision when the wire selector requires one.
    pub fn terminal_selector(&self, target: &str) -> Result<Value, CliError> {
        self.selector(target, false)
    }

    fn action_selector(&self, target: &str, current: Option<&str>) -> Result<Value, CliError> {
        if target == "current" {
            let entity = current.ok_or_else(|| usage("current 需要明确的层级"))?;
            return Ok(json!({"kind": "current", "entity": entity}));
        }
        self.selector(target, true)
    }

    fn selector(&self, target: &str, navigation: bool) -> Result<Value, CliError> {
        match target {
            "self" => return Ok(json!({ "kind": "self" })),
            "left" | "right" => {
                return self.positional_selector(
                    json!({"kind": "relative", "direction": target}),
                    navigation,
                );
            }
            "parent" => {
                return self.positional_selector(
                    json!({"kind": "relation", "relation": target}),
                    navigation,
                );
            }
            "child" if !navigation => return Ok(json!({ "kind": "relation", "relation": target })),
            _ => {}
        }
        for kind in ["child", "sibling"] {
            if let Some(suffix) = target
                .strip_prefix(kind)
                .and_then(|rest| rest.strip_prefix(':'))
                && !suffix.is_empty()
                && suffix.bytes().all(|byte| byte.is_ascii_digit())
            {
                let ordinal = suffix
                    .parse::<u64>()
                    .ok()
                    .filter(|value| (1..=9_007_199_254_740_991).contains(value))
                    .ok_or_else(|| {
                        CliError::new("INVALID_REQUEST", format!("{kind} ordinal 需要正整数"))
                    })?;
                if kind == "child" {
                    return self.positional_selector(
                        json!({ "kind": "relation", "relation": "child", "ordinal": ordinal }),
                        navigation,
                    );
                }
                return self
                    .positional_selector(json!({"kind": "sibling", "ordinal": ordinal}), true);
            }
        }
        if !navigation && uuid::Uuid::parse_str(target).is_ok() {
            return Ok(json!({ "sessionId": target }));
        }
        let (targets, revision) = listing(self.request("host.list", json!({ "scope": "all" }))?)?;
        if !navigation && !targets.iter().any(|entry| entry["ref"] == target) {
            return Err(CliError::new(
                "TARGET_NOT_FOUND",
                format!("目标 {target} 不在当前 Matou 拓扑中"),
            ));
        }
        Ok(json!({ "kind": "ref", "ref": target, "projectionRevision": revision }))
    }

    fn positional_selector(
        &self,
        mut selector: Value,
        needs_revision: bool,
    ) -> Result<Value, CliError> {
        if needs_revision {
            let (_, revision) =
                listing(self.request("host.list", json!({ "scope": "current-level" }))?)?;
            selector["projectionRevision"] = json!(revision);
        }
        Ok(selector)
    }

    fn format_navigation(&self, result: Option<&Value>) -> String {
        let Some(result) = result.filter(|value| value["kind"] == "navigated") else {
            return "操作已完成".into();
        };
        let path = &result["finalPath"];
        if let Ok((targets, _)) = self
            .request("host.list", json!({"scope": "all"}))
            .and_then(listing)
            && let Some(target) = targets.iter().find(|target| {
                target["window"]["id"] == path["targetWindowId"]
                    && target["workspaceId"] == path["workspaceId"]
                    && target["taskId"] == path["taskId"]
                    && target["canvas"]["id"] == path["sceneId"]
                    && target["sessionId"] == path["sessionId"]
            })
        {
            return format!("已切换到：{}", format_target_path(target));
        }
        "已切换到目标位置并完成聚焦".into()
    }
}

fn listing(value: Option<Value>) -> Result<(Vec<Value>, String), CliError> {
    let Some(Value::Object(mut value)) = value else {
        return Err(CliError::new(
            "INVALID_RESPONSE",
            "Host Control 列表响应格式错误",
        ));
    };
    let (Some(Value::Array(targets)), Some(Value::String(revision))) =
        (value.remove("targets"), value.remove("projectionRevision"))
    else {
        return Err(CliError::new(
            "INVALID_RESPONSE",
            "Host Control 列表响应缺少投影版本",
        ));
    };
    Ok((targets, revision))
}

fn parse_response(mut value: Value, request_id: &str) -> Result<Option<Value>, CliError> {
    let ok = value["ok"].as_bool().ok_or_else(invalid_response)?;
    let actual = value["requestId"].as_str().ok_or_else(invalid_response)?;
    if value["version"].as_f64() != Some(f64::from(crate::host_control::VERSION)) {
        return Err(invalid_response());
    }
    let error = value
        .get("error")
        .map(CliError::from_response)
        .transpose()?;
    if actual != request_id {
        return Err(CliError::new(
            "INVALID_RESPONSE",
            "Host Control 返回了不匹配的请求标识",
        ));
    }
    if !ok {
        return Err(
            error.unwrap_or_else(|| CliError::new("INTERNAL_ERROR", "Host Control 请求失败"))
        );
    }
    Ok(value
        .as_object_mut()
        .and_then(|value| value.remove("result")))
}

fn invalid_response() -> CliError {
    CliError::new(
        "INVALID_RESPONSE",
        "Matou Host Control 返回了无效响应；请重试",
    )
}

fn connection_lost(_: io::Error) -> CliError {
    CliError::new(
        "CONNECTION_ERROR",
        "与 Matou Host Control 的连接已中断；请重试",
    )
}

async fn read_exact(socket: &ControlStream, mut remaining: &mut [u8]) -> Result<(), CliError> {
    while !remaining.is_empty() {
        socket.readable().await.map_err(connection_lost)?;
        match socket.try_read(remaining) {
            Ok(0) => return Err(invalid_response()),
            Ok(n) => remaining = &mut remaining[n..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(connection_lost(error)),
        }
    }
    Ok(())
}

async fn write_all(socket: &ControlStream, mut remaining: &[u8]) -> Result<(), CliError> {
    while !remaining.is_empty() {
        socket.writable().await.map_err(connection_lost)?;
        match socket.try_write(remaining) {
            Ok(0) => return Err(connection_lost(io::ErrorKind::WriteZero.into())),
            Ok(n) => remaining = &remaining[n..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(connection_lost(error)),
        }
    }
    Ok(())
}

const SKIN_HELP: &str = "Usage: mt skin check <path.matouskin> [--id <slug>] [--json]";

fn run_skin_check(args: &[String], stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    use matou_native_core::skin_pack::{
        ContrastWarning, InterfaceLocale, SKIN_EXTENSION, check_critical_skin_contrast,
        parse_and_validate_skin_pack, read_skin_pack_file,
    };

    #[derive(Default, Serialize)]
    struct Report {
        ok: bool,
        id: Option<String>,
        name: Option<String>,
        compressed_bytes: Option<usize>,
        uncompressed_bytes: Option<usize>,
        total_bitmap_pixels: Option<u64>,
        contrast_warnings: Vec<ContrastWarning>,
        stretch_warnings: Vec<String>,
        unknown_override_paths: Vec<String>,
        error: Option<String>,
    }

    let mut report = Report::default();
    let json_output = args.iter().any(|arg| arg == "--json");
    let mut check = || -> anyhow::Result<()> {
        let [command, rest @ ..] = args else {
            anyhow::bail!("{SKIN_HELP}")
        };
        anyhow::ensure!(command == "check", "{SKIN_HELP}");
        let mut args = rest.iter();
        let mut path = None;
        let mut id = None;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--json" => {}
                "--id" if id.is_none() => {
                    id = Some(
                        args.next()
                            .filter(|id| !id.starts_with("--"))
                            .ok_or_else(|| anyhow::anyhow!("Missing skin ID. {SKIN_HELP}"))?,
                    );
                }
                _ if !arg.starts_with('-') && path.is_none() => path = Some(Path::new(arg)),
                _ => anyhow::bail!("Unexpected argument {arg}. {SKIN_HELP}"),
            }
        }
        let path = path.ok_or_else(|| anyhow::anyhow!("{SKIN_HELP}"))?;
        anyhow::ensure!(
            path.extension().and_then(|ext| ext.to_str()) == Some(SKIN_EXTENSION),
            "Expected a .{SKIN_EXTENSION} file: {}",
            path.display()
        );
        let id = id
            .map(String::as_str)
            .or_else(|| path.file_stem()?.to_str())
            .ok_or_else(|| anyhow::anyhow!("Specify a skin ID with --id. {SKIN_HELP}"))?;
        report.id = Some(id.into());
        let localized = |error: matou_native_core::skin_pack::SkinPackError| {
            anyhow::anyhow!(
                "{}\n{}",
                error.diagnostic(InterfaceLocale::English),
                error.diagnostic(InterfaceLocale::Chinese)
            )
        };
        let bytes = read_skin_pack_file(path).map_err(localized)?;
        report.compressed_bytes = Some(bytes.len());
        let pack = parse_and_validate_skin_pack(id, &bytes).map_err(localized)?;
        report.name = Some(pack.manifest.name.clone());
        report.uncompressed_bytes = Some(pack.audit.uncompressed_bytes);
        report.total_bitmap_pixels = Some(
            pack.audit
                .asset_statuses
                .iter()
                .filter_map(|asset| asset.dimensions)
                .map(|(width, height)| u64::from(width) * u64::from(height))
                .sum(),
        );
        report.contrast_warnings = pack.audit.contrast_warnings;
        report.stretch_warnings = pack.audit.stretch_warnings;
        report.unknown_override_paths = pack.audit.unknown_override_paths;
        check_critical_skin_contrast(&pack.manifest).map_err(localized)
    };
    if matches!(args, [flag] | [_, flag] if flag == "--help" || flag == "-h") {
        return i32::from(writeln!(stdout, "{SKIN_HELP}").is_err());
    }
    match check() {
        Ok(()) => report.ok = true,
        Err(error) => report.error = Some(error.to_string()),
    }
    if json_output {
        return i32::from(
            writeln!(stdout, "{}", pretty_json(&json!(report))).is_err() || !report.ok,
        );
    }
    if let Some(error) = &report.error {
        let _ = writeln!(stderr, "{error}");
        return 1;
    }
    let output = (|| -> io::Result<()> {
        writeln!(
            stdout,
            "{} ({}) passed skin validation",
            report.name.unwrap_or_default(),
            report.id.unwrap_or_default()
        )?;
        writeln!(
            stdout,
            "{} compressed bytes, {} uncompressed bytes, {} bitmap pixels",
            report.compressed_bytes.unwrap_or_default(),
            report.uncompressed_bytes.unwrap_or_default(),
            report.total_bitmap_pixels.unwrap_or_default()
        )?;
        for warning in report.contrast_warnings {
            writeln!(
                stdout,
                "Contrast warning: {} {:.2}:1",
                warning.field_path, warning.ratio
            )?;
        }
        for path in report.stretch_warnings {
            writeln!(stdout, "Stretch warning: {path} uses fit: fill")?;
        }
        for path in report.unknown_override_paths {
            writeln!(stdout, "Unknown override: {path}")?;
        }
        Ok(())
    })();
    i32::from(output.is_err())
}

const HELP: &str = r#"Matou Host Control

Usage:
  mt skin check <path.matouskin> [--id <slug>] [--json]  (local, no host connection)
  mt identify [--json]
  mt list [--all] [--json]
  mt read TARGET [--lines N] [--bytes N] [--cursor BYTE:BLOCK] [--through BYTE:BLOCK] [--json]
  mt history TARGET [--lines N] [--bytes N] [--cursor BYTE:BLOCK] [--through BYTE:BLOCK] [--json]
  mt commands TARGET [--limit N] [--json]
  mt send TARGET TEXT [--enter] [--replace | --append] [--json]
      会话界面可加 --generation ID、--draft-version N、--delivery-id ID
  mt key TARGET KEY [--json]

  mt create workspace --path PATH [--title TITLE] [--submission-key KEY] [--enter] [--json]
  mt create task --workspace TARGET [--title TITLE] [--submission-key KEY] [--enter] [--json]
  mt create canvas --task TARGET [--title TITLE] [--submission-key KEY] [--enter] [--json]
  mt create session --canvas TARGET [--profile shell|claude-code|codex|antigravity|dsh] [--title TITLE] [--submission-key KEY] [--enter] [--json]

  mt fork child SOURCE --title TITLE --environment-json JSON [--prompt TEXT] [--start] [--submission-key KEY] [--json]
  mt fork sibling SOURCE --title TITLE --environment-json JSON [--prompt TEXT] [--start] [--submission-key KEY] [--json]
  mt fork children SOURCE --items-json JSON|- [--batch-key KEY] [--retry-item-key KEY] [--json]

  mt remove preview TARGET --scope node|subtree [--json]
  mt remove commit CONFIRMATION_REF [--json]
  mt close canvas-preview TARGET [--json]
  mt close canvas-commit CONFIRMATION_REF [--json]

  mt focus TARGET [--json]
  mt switch workspace TARGET [--json]
  mt switch task TARGET [--json]
  mt switch canvas TARGET [--json]

Targets: current (where supported), self, left, right, parent, child:N, sibling:N, or a ref from mt list --json

Batch JSON can be read from standard input with --items-json - (maximum 1 MiB).
Retry flags require the original explicit --batch-key.
Option values are consumed verbatim and may begin with '-'; standalone -- ends options with no trailing arguments."#;

#[cfg(test)]
mod mt_cli_skin_tests {
    use super::*;

    // Generate a small stored ZIP so the runtime test uses the real parser
    // without adding an archive writer to the runtime's dependencies.
    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut data = Vec::new();
        let mut directory = Vec::new();
        for &(name, content) in entries {
            let offset = data.len() as u32;
            let mut crc = flate2::Crc::new();
            crc.update(content);
            let mut header = vec![20, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            header.extend(crc.sum().to_le_bytes());
            header.extend((content.len() as u32).to_le_bytes().repeat(2));
            header.extend((name.len() as u16).to_le_bytes());
            header.extend([0; 2]); // extra length
            data.extend(b"PK\x03\x04");
            data.extend(&header);
            data.extend(name.as_bytes());
            data.extend(content);
            directory.extend(b"PK\x01\x02");
            directory.extend([20, 0]); // version made by
            directory.extend(header);
            directory.extend([0; 10]); // comment length, disk number, internal and external attributes
            directory.extend(offset.to_le_bytes());
            directory.extend(name.as_bytes());
        }
        let offset = data.len() as u32;
        let size = directory.len() as u32;
        data.extend(directory);
        data.extend(b"PK\x05\x06");
        data.extend([0; 4]); // disk numbers
        data.extend((entries.len() as u16).to_le_bytes().repeat(2));
        data.extend(size.to_le_bytes());
        data.extend(offset.to_le_bytes());
        data.extend([0; 2]); // comment length
        data
    }

    #[test]
    fn local_skin_check_reports_clean_warning_and_failed_packs_without_host_control() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("skin draft.matouskin");
        let valid = br#"{"schema":"matou-skin/v2","name":"Local art"}"#;
        let warning = br##"{"schema":"matou-skin/v2","name":"Local art","zones":{"terminal":{"foreground":"#959595","background":"#FFFFFF"}},"decorations":{"sidebar":[{"src":"art.svg","fit":"fill"}]},"overrides":{"zones.future.ink":"#FFFFFF"}}"##;
        let unreadable = br##"{"schema":"matou-skin/v2","name":"Local art","zones":{"terminal":{"background":"#000000","foreground":"#000000"}}}"##;
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"/>"#;
        let args = [
            "skin",
            "check",
            path.to_str().unwrap(),
            "--id",
            "local-art",
            "--json",
        ]
        .map(str::to_owned);
        for (bytes, expected_code, warning_count) in [
            (archive(&[("skin.json", valid)]), 0, 0),
            (archive(&[("skin.json", warning), ("art.svg", svg)]), 0, 1),
            (b"not a zip".to_vec(), 1, 0),
            (archive(&[("skin.json", unreadable)]), 1, 0),
        ] {
            std::fs::write(&path, &bytes).unwrap();
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let exit = run_with(
                &args,
                || panic!("requested host control"),
                &mut stdout,
                &mut stderr,
            );
            let report: Value = serde_json::from_slice(&stdout).unwrap();
            assert_eq!(exit, expected_code, "{report}");
            assert!(stderr.is_empty());
            assert_eq!(report["id"], "local-art");
            assert_eq!(report["ok"], exit == 0);
            assert_eq!(report["compressed_bytes"], bytes.len());
            assert_eq!(
                report["stretch_warnings"].as_array().unwrap().len(),
                warning_count
            );
            if exit == 0 {
                assert_eq!(report["name"], "Local art");
                assert_eq!(report["total_bitmap_pixels"], 0);
                let size = if warning_count == 0 {
                    valid.len()
                } else {
                    warning.len() + svg.len()
                };
                assert_eq!(report["uncompressed_bytes"], size);
                assert!(report["error"].is_null());
            } else {
                let error = report["error"].as_str().unwrap();
                if report["name"].is_null() {
                    assert!(error.contains("ZIP"));
                } else {
                    assert!(
                        error.contains("zones.terminal.foreground") && error.contains("1.00:1")
                    );
                }
            }
            if warning_count > 0 {
                assert_eq!(report["stretch_warnings"][0], "decorations.sidebar[0]");
                assert_eq!(report["unknown_override_paths"][0], "zones.future.ink");
                assert_eq!(
                    report["contrast_warnings"][0]["field_path"],
                    "zones.terminal.foreground"
                );
                let mut output = Vec::new();
                assert_eq!(
                    run_with(
                        &args[..5],
                        || panic!("requested host control"),
                        &mut output,
                        &mut stderr
                    ),
                    0
                );
                let text = String::from_utf8(output).unwrap();
                assert!(
                    text.contains("Contrast warning") && text.contains("Stretch warning"),
                    "{text}"
                );
            }
        }
    }
}
