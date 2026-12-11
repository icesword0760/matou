//! Account-scoped readings for the visible Claude card. Reading a snapshot never
//! waits for the network. Only a foreground HUD request can schedule new work.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use http_body_util::Empty;
use hyper::{Request, body::Bytes};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{
    agent_hud_projection::timestamp_ms,
    subscription_service::{SubscriptionService, TargetBinding},
};

#[derive(Clone)]
pub(crate) enum Source {
    Pending,
    AccountApi {
        url: &'static str,
        key: String,
    },
    Router {
        service: Arc<SubscriptionService>,
        binding: Arc<TargetBinding>,
        model: String,
    },
}

impl Source {
    pub fn direct(launch: &matou_native_core::pty::ShellLaunch) -> Option<Self> {
        let env = |name| {
            matou_native_core::pty::get_var(&launch.env, name)
                .or_else(|| matou_native_core::pty::get_var(&launch.inherited_env, name))
                .and_then(|s| s.to_str())
        };
        let url = Url::parse(env("ANTHROPIC_BASE_URL")?).ok()?;
        Self::for_endpoint(
            &url,
            env("ANTHROPIC_AUTH_TOKEN")
                .filter(|v| !v.is_empty())
                .or_else(|| env("ANTHROPIC_API_KEY"))?,
        )
    }

    pub fn for_endpoint(endpoint: &Url, key: &str) -> Option<Self> {
        if endpoint.scheme() != "https"
            || endpoint.port().is_some()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || key.is_empty()
        {
            return None;
        }
        let url = match (endpoint.host_str()?, endpoint.path().trim_end_matches('/')) {
            ("api.minimax.cn" | "api.minimaxi.com", "/anthropic") if key.starts_with("sk-cp") => {
                "https://www.minimax.cn/v1/token_plan/remains"
            }
            ("api.minimax.io", "/anthropic") if key.starts_with("sk-cp") => {
                "https://www.minimax.io/v1/token_plan/remains"
            }
            ("opencode.ai", "/inference/go/anthropic" | "/zen/go") => {
                "https://opencode.ai/inference/go/v1/usage"
            }
            _ => return None,
        };
        Some(Self::AccountApi {
            url,
            key: key.to_owned(),
        })
    }

    fn cache_key(&self) -> String {
        match self {
            Self::Pending => String::new(),
            Self::AccountApi { url, key } => format!("{url}:{:x}", Sha256::digest(key.as_bytes())),
            Self::Router { binding, .. } => binding.footer_key(),
        }
    }

    fn fetch(&self) -> Result<Vec<Value>> {
        match self {
            Self::Pending => Err(anyhow!("Account not bound")),
            Self::Router {
                service, binding, ..
            } => service.footer_windows(binding),
            Self::AccountApi { url, key } => {
                let req = Request::get(*url)
                    .header("user-agent", concat!("Matou/", env!("CARGO_PKG_VERSION")))
                    .header("accept", "application/json")
                    .header("authorization", format!("Bearer {key}"))
                    .body(Empty::<Bytes>::new())?;
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                let body = rt
                    .block_on(async {
                        tokio::time::timeout(
                            Duration::from_secs(10),
                            crate::host::provider_model_discovery::read_json(req),
                        )
                        .await
                    })?
                    .map_err(|_| anyhow!("Usage unavailable"))?;
                let windows = if url.ends_with("/remains") {
                    minimax_windows(&body)
                } else {
                    go_windows(&body)
                };
                anyhow::ensure!(!windows.is_empty(), "Missing usage windows");
                Ok(windows)
            }
        }
    }
}

pub(crate) fn window(label: &str, remaining: f64, reset: Option<f64>) -> Option<Value> {
    (0.0..=100.0)
        .contains(&remaining)
        .then(|| json!({"label":label,"remaining":remaining,"resetsAt":reset}))
}

fn minimax_windows(body: &Value) -> Vec<Value> {
    let Some(row) = body["model_remains"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["model_name"] == "general"))
    else {
        return vec![];
    };
    [
        ("5h", "current_interval_remaining_percent", "end_time"),
        (
            "Weekly",
            "current_weekly_remaining_percent",
            "weekly_end_time",
        ),
    ]
    .into_iter()
    .filter_map(|(label, percent, reset)| {
        window(label, row[percent].as_f64()?, timestamp_ms(&row[reset]))
    })
    .collect()
}

fn go_windows(body: &Value) -> Vec<Value> {
    [("5h", "rolling"), ("Weekly", "weekly")]
        .into_iter()
        .filter_map(|(label, key)| {
            let row = &body["usage"][key];
            window(
                label,
                100. - row["percent"].as_f64()?,
                timestamp_ms(&row["resetsAt"]),
            )
        })
        .collect()
}

struct Reading {
    next: Instant,
    last_foreground: Option<Instant>,
    checked: Option<Instant>,
    pending: bool,
    remote: bool,
    visible_since: Instant,
    failures: u32,
    account_mismatch: bool,
    windows: Vec<Value>,
}

#[derive(Default)]
pub(crate) struct Cache(Arc<Mutex<HashMap<String, Reading>>>);

impl Cache {
    pub fn read(&self, source: Source, foreground: bool) -> Value {
        if matches!(source, Source::Pending) {
            return json!({"windows":[]});
        }
        let key = source.cache_key();
        let now = Instant::now();
        let mut entries = self.0.lock().unwrap();
        entries.retain(|_, r| {
            r.pending || now.saturating_duration_since(r.next) < Duration::from_secs(3600)
        });
        let remote =
            !matches!(&source, Source::Router { binding, .. } if !binding.is_antigravity());
        let remote_busy = remote && entries.values().any(|r| r.remote && r.pending);
        let reading = entries.entry(key.clone()).or_insert_with(|| Reading {
            next: now,
            last_foreground: None,
            checked: None,
            pending: false,
            remote,
            visible_since: now,
            failures: 0,
            account_mismatch: false,
            windows: vec![],
        });
        let now_ms = crate::host_control::now_ms() as f64;
        let selected = match &source {
            Source::Router { binding, model, .. } if binding.is_antigravity() => {
                select_antigravity(&reading.windows, model)
            }
            _ => reading.windows.clone(),
        };
        let windows = selected
            .iter()
            .filter(|w| w["resetsAt"].as_f64().is_none_or(|t| t > now_ms))
            .cloned()
            .collect::<Vec<_>>();
        // HUD ticks arrive every two seconds. On a return from another window
        // or card, a successful reading older than five minutes may refresh early.
        if foreground {
            let returned = reading
                .last_foreground
                .replace(now)
                .is_none_or(|last| now.duration_since(last) > Duration::from_secs(8));
            if returned {
                reading.visible_since = now;
                if reading.failures == 0
                    && reading
                        .checked
                        .is_some_and(|read| now.duration_since(read) >= Duration::from_secs(300))
                {
                    reading.next = now;
                }
            }
        }
        let settled =
            !remote || now.duration_since(reading.visible_since) >= Duration::from_secs(2);
        if foreground && settled && !remote_busy && !reading.pending && now >= reading.next {
            reading.pending = true;
            let shared = self.0.clone();
            let spawn = std::thread::Builder::new()
                .name("subscription-footer".into())
                .spawn(move || {
                    let result = source.fetch();
                    let mut entries = shared.lock().unwrap();
                    let Some(r) = entries.get_mut(&key) else {
                        return;
                    };
                    r.pending = false;
                    let delay = match result {
                        Ok(windows) => {
                            r.windows = windows;
                            r.checked = Some(Instant::now());
                            r.failures = 0;
                            r.account_mismatch = false;
                            if remote {
                                remote_delay(&r.windows, crate::host_control::now_ms() as f64)
                            } else {
                                15
                            }
                        }
                        Err(error) => {
                            r.account_mismatch = error.is::<DifferentAccount>();
                            r.failures = r.failures.saturating_add(1);
                            (if remote { 900 } else { 30 })
                                * (1u64 << r.failures.saturating_sub(1).min(3))
                        }
                    };
                    r.next = Instant::now() + Duration::from_secs(delay);
                });
            if spawn.is_err() {
                reading.pending = false;
                reading.next = now + Duration::from_secs(60);
            }
        }
        json!({"windows":windows,"ageSeconds":reading.checked.map(|t|t.elapsed().as_secs()),"pending":reading.pending,"accountMismatch":reading.account_mismatch})
    }
}

// Recheck once a known window resets. Ignore past resets from stale provider snapshots.
fn remote_delay(windows: &[Value], now_ms: f64) -> u64 {
    let running_low = windows.iter().any(|row| {
        row["resetsAt"].as_f64().is_none_or(|end| end > now_ms)
            && row["remaining"].as_f64().is_some_and(|p| p > 0. && p <= 20.)
    });
    let interval = if running_low { 300 } else { 900 };
    windows
        .iter()
        .filter_map(|row| row["resetsAt"].as_f64())
        .filter(|end| *end > now_ms)
        .map(|end| ((end - now_ms) / 1000.).ceil() as u64)
        .min()
        .unwrap_or(interval)
        .clamp(60, interval)
}

fn select_antigravity(rows: &[Value], model: &str) -> Vec<Value> {
    use crate::agent_hud_projection::{UsageWindow, match_antigravity_quota};
    let candidates = rows
        .iter()
        .filter_map(|r| {
            Some(UsageWindow {
                id: r["bucket"].as_str()?.into(),
                label: String::new(),
                used_percent: 100. - r["remaining"].as_f64()?,
                reset_text: None,
            })
        })
        .collect::<Vec<_>>();
    match_antigravity_quota(&candidates, Some(model))
        .into_iter()
        .filter_map(|w| {
            if w.label.is_empty() {
                return None;
            }
            let mut row = rows.iter().find(|r| r["bucket"] == w.id)?.clone();
            row["label"] = json!(w.label);
            Some(row)
        })
        .collect()
}

#[derive(Debug)]
struct DifferentAccount;
impl std::fmt::Display for DifferentAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Different CLI account")
    }
}
impl std::error::Error for DifferentAccount {}

/// The official CLI identifies its own login. Check both sides of the quota
/// read so a concurrent account switch cannot label another account’s result.
pub(crate) fn antigravity_windows(
    email: &str,
    env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
) -> Result<Vec<Value>> {
    use std::{
        io::{Read, Seek},
        path::Path,
        process::{Command, Stdio},
    };
    let path =
        crate::codex_launch::resolve_executable(Path::new("agy"), &std::env::current_dir()?, env)
            .ok_or_else(|| anyhow!("CLI unavailable"))?;
    let run = |args: &[&str]| -> Result<String> {
        let mut output = tempfile::tempfile()?;
        let mut command = Command::new(&path);
        command
            .args(args)
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(output.try_clone()?);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command.spawn()?;
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                anyhow::ensure!(status.success(), "CLI unavailable");
                break;
            }
            if start.elapsed() > Duration::from_secs(12) || output.metadata()?.len() > 512 * 1024 {
                let _ = child.kill();
                let _ = child.wait();
                return Err(anyhow!("CLI read timed out"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        output.rewind()?;
        let mut text = String::new();
        output.take(512 * 1024).read_to_string(&mut text)?;
        Ok(text)
    };
    let version = run(&["--version"])?;
    let numbers = version
        .trim()
        .trim_start_matches('v')
        .split('.')
        .map(str::parse::<u32>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    anyhow::ensure!(
        numbers.as_slice() >= [1, 5, 22].as_slice(),
        "CLI lacks structured usage"
    );
    let verify = || -> Result<()> {
        let status = run(&["login", "--status"])?;
        let active = status
            .trim()
            .strip_prefix("Signed in as ")
            .and_then(|s| s.strip_suffix(" (Google OAuth)."));
        anyhow::ensure!(
            active.is_some_and(|s| s.eq_ignore_ascii_case(email)),
            DifferentAccount
        );
        Ok(())
    };
    verify()?;
    let body: Value = serde_json::from_str(&run(&["usage", "--json"])?)?;
    verify()?;
    anyhow::ensure!(
        body["num_turns"] == 0 && body["command"]["data"]["groups"].is_array(),
        "Missing CLI quota"
    );
    let windows = body["command"]["data"]["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|g| g["buckets"].as_array().into_iter().flatten())
        .filter_map(|b| {
            let id = b["id"].as_str()?;
            let mut row = window(
                "",
                100. * b["remaining_fraction"].as_f64()?,
                timestamp_ms(&b["reset_time"]),
            )?;
            row["bucket"] = json!(id);
            Some(row)
        })
        .collect();
    Ok(windows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_and_minimax_report_opposite_percentages() {
        let go = go_windows(
            &json!({"usage":{"rolling":{"percent":81},"weekly":{"percent":0},"monthly":{"percent":28}}}),
        );
        let mm = minimax_windows(
            &json!({"model_remains":[{"model_name":"general","current_interval_remaining_percent":19,"current_weekly_remaining_percent":100}]}),
        );
        assert_eq!(go, mm);
        assert_eq!(go.len(), 2);
        assert_eq!(go[0]["remaining"], 19.);
        assert_eq!(go[1]["remaining"], 100.);
    }

    #[test]
    fn ordinary_keys_and_non_go_routes_do_not_request_subscription_usage() {
        for (url, key) in [
            ("https://api.minimax.cn/anthropic", "sk-api-test"),
            ("https://opencode.ai/zen", "go-key"),
            ("https://other.invalid/anthropic", "sk-cp-test"),
        ] {
            assert!(Source::for_endpoint(&Url::parse(url).unwrap(), key).is_none());
        }
    }

    #[test]
    fn reset_shortens_the_delay_without_a_retry_loop() {
        let now = 10_000.;
        let delay = |reset| remote_delay(&[window("5h", 25., Some(reset)).unwrap()], now);
        assert_eq!(remote_delay(&[window("5h", 10., None).unwrap()], now), 300);
        assert_eq!(delay(now - 1.), 900);
        assert_eq!(delay(now + 1.), 60);
        assert_eq!(delay(now + 120_000.), 120);
        assert_eq!(delay(now + 3_600_000.), 900);
    }

    #[test]
    fn new_foreground_accounts_wait_for_focus_and_share_a_remote_slot() {
        let endpoint = Url::parse("https://opencode.ai/inference/go/anthropic").unwrap();
        let source = |key| Source::for_endpoint(&endpoint, key).unwrap();
        let cache = Cache::default();
        for key in ["a", "b"] {
            assert_eq!(cache.read(source(key), true)["pending"], false);
        }
        {
            let mut entries = cache.0.lock().unwrap();
            entries.get_mut(&source("a").cache_key()).unwrap().pending = true;
            entries.get_mut(&source("b").cache_key()).unwrap().visible_since =
                Instant::now() - Duration::from_secs(3);
        }
        assert_eq!(cache.read(source("b"), true)["pending"], false);
    }

    #[test]
    fn background_card_reads_only_its_own_unexpired_cache() {
        let endpoint = Url::parse("https://opencode.ai/inference/go/anthropic").unwrap();
        let source = |key| Source::for_endpoint(&endpoint, key).unwrap();
        let cache = Cache::default();
        cache.0.lock().unwrap().insert(
            source("first").cache_key(),
            Reading {
                next: Instant::now(),
                last_foreground: None,
                checked: Some(Instant::now()),
                pending: false,
                remote: true,
                visible_since: Instant::now(),
                failures: 0,
                account_mismatch: false,
                windows: vec![
                    window("Weekly", 17., Some(1.)).unwrap(),
                    window("5h", 85., None).unwrap(),
                ],
            },
        );
        let cached = cache.read(source("first"), false);
        assert_eq!(cached["pending"], false);
        assert_eq!(cached["windows"].as_array().unwrap().len(), 1);
        assert_eq!(cached["windows"][0]["remaining"], 85.);
        assert_eq!(cache.read(source("other"), false)["windows"], json!([]));
    }
}
