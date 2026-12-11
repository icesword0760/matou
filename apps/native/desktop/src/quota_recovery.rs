use super::*;
use matou_native_core::claude_role_budget::{CLAUDE_ROLE_LABELS, CLAUDE_ROLES};

// Windows may show the same card at different times during one app run.
#[derive(Default, Clone)]
struct RetryAttempts(Rc<std::cell::RefCell<HashSet<(String, i64)>>>);
impl Global for RetryAttempts {}

#[derive(Default)]
pub(super) struct QuotaRecovery {
    panels: HashMap<String, Panel>,
    deadlines: Vec<(String, i64)>,
    tried: RetryAttempts,
    ticker: Option<gpui::Task<()>>,
    pub(super) zone: Option<String>,
    requested_zone: bool,
}

struct Panel {
    issue: Value,
    result: Value,
    read: Option<(u64, gpui::Task<()>)>,
    apply: Option<(u64, String)>,
    error: Option<String>,
    rows: Vec<(usize, FocusHandle)>,
    selected: usize,
    retry_focus: FocusHandle,
}

impl QuotaRecovery {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            tried: cx.default_global::<RetryAttempts>().clone(),
            ..Self::default()
        }
    }
    pub(super) fn record_attempt(&self, id: &str, at: i64) {
        self.tried.0.borrow_mut().insert((id.to_owned(), at));
    }
    fn needs_tick(&self, now: i64) -> bool {
        self.deadlines
            .iter()
            .any(|key| key.1 > now || !self.tried.0.borrow().contains(key))
    }
    fn due(&self, now: i64) -> Vec<(String, i64)> {
        self.deadlines
            .iter()
            .filter(|key| key.1 <= now && !self.tried.0.borrow().contains(*key))
            .cloned()
            .collect()
    }
    pub(super) fn applying(&self, id: &str) -> bool {
        self.panels.get(id).is_some_and(|p| p.apply.is_some())
    }
    pub(super) fn busy(&self, id: &str) -> bool {
        self.panels
            .get(id)
            .is_some_and(|p| p.read.is_some() || p.apply.is_some())
    }
    pub(super) fn discard_card(&mut self, id: &str) {
        self.panels.remove(id);
        self.deadlines.retain(|(session, _)| session != id);
    }
    pub(super) fn disconnected(&mut self) {
        self.panels.clear();
        self.deadlines.clear();
        self.ticker = None;
        self.requested_zone = false;
    }
}

fn next_request() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1 << 48);
    NEXT.fetch_add(1, Ordering::Relaxed)
}
fn issue(node: &Value) -> Option<&Value> {
    let issue = &node["providerRestoreIssue"];
    (node["currentMode"] == "claude-code"
        && node["providerRestoreState"] == "failed"
        && node["archivedAt"].is_null()
        && issue["account"].is_string()
        && matches!(
            issue["kind"].as_str(),
            Some("quota" | "sign-in" | "disabled" | "unavailable")
        ))
    .then_some(issue)
}
fn role(issue: &Value) -> Option<&'static str> {
    CLAUDE_ROLES
        .iter()
        .position(|r| Some(*r) == issue["role"].as_str())
        .map(|i| CLAUDE_ROLE_LABELS[i])
}
fn timestamp(value: &Value) -> Option<i64> {
    value.as_i64().filter(|v| (1..253402300800000).contains(v))
}
pub(super) fn deadline(node: &Value) -> Option<i64> {
    let issue = issue(node)?;
    role(issue)?;
    timestamp(&issue["retryAt"])
}
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

// The two desktop OSes ship ICU. Use its Gregorian calendar so relative days
// work across DST transitions without changing the terminal process's time zone.
#[cfg_attr(target_os = "macos", link(name = "icucore"))]
#[cfg_attr(windows, link(name = "icu.dll", kind = "raw-dylib"))]
unsafe extern "C" {
    fn ucal_open(
        zone: *const u16,
        len: i32,
        locale: *const std::ffi::c_char,
        kind: i32,
        status: *mut i32,
    ) -> *mut std::ffi::c_void;
    fn ucal_setMillis(cal: *mut std::ffi::c_void, ms: f64, status: *mut i32);
    fn ucal_get(cal: *const std::ffi::c_void, field: i32, status: *mut i32) -> i32;
    fn ucal_close(cal: *mut std::ffi::c_void);
}
fn time_label(at: i64, now: i64, zone: Option<&str>, locale: InterfaceLocale) -> Option<String> {
    let zone = zone.map(|s| s.encode_utf16().collect::<Vec<_>>());
    let (ptr, len) = zone
        .as_ref()
        .map_or((std::ptr::null(), 0), |z| (z.as_ptr(), z.len() as i32));
    let mut status = 0;
    // The zone slice lives through open. Calendar fields below are ICU's stable
    // UCalendarDateFields (month, date, hour-of-day, minute, Julian day).
    let (diff, month, day, hour, minute) = unsafe {
        let cal = ucal_open(ptr, len, c"en_US".as_ptr(), 1, &mut status);
        if cal.is_null() {
            return None;
        }
        ucal_setMillis(cal, now as f64, &mut status);
        let today = ucal_get(cal, 20, &mut status);
        ucal_setMillis(cal, at as f64, &mut status);
        let fields = (
            ucal_get(cal, 20, &mut status) - today,
            ucal_get(cal, 2, &mut status) + 1,
            ucal_get(cal, 5, &mut status),
            ucal_get(cal, 11, &mut status),
            ucal_get(cal, 12, &mut status),
        );
        ucal_close(cal);
        fields
    };
    if status > 0 {
        return None;
    }
    let prefix = match diff {
        0 if hour >= 18 => locale.text("今晚", "tonight").to_owned(),
        0 => locale.text("今天", "today").to_owned(),
        1 => locale.text("明天", "tomorrow").to_owned(),
        _ if locale == InterfaceLocale::English => {
            let name = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ]
            .get((month - 1) as usize)?;
            format!("{name} {day},")
        }
        _ => format!("{month}月{day}日"),
    };
    Some(format!("{prefix} {hour:02}:{minute:02}"))
}
fn countdown(at: i64, now: i64, attempted: bool, locale: InterfaceLocale) -> String {
    if at <= now {
        return locale.text("已到恢复时间", "Recovery time reached").into();
    }
    let seconds = (at - now + 999) / 1000;
    let duration = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    match (locale, attempted) {
        (InterfaceLocale::English, false) => format!("Auto-retry in {duration}"),
        (InterfaceLocale::English, true) => format!("Recovery in {duration}"),
        (InterfaceLocale::Chinese, false) => format!("{duration} 后自动重试"),
        (InterfaceLocale::Chinese, true) => format!("距恢复还有 {duration}"),
    }
}
fn banner_title(issue: &Value, time: Option<&str>, locale: InterfaceLocale) -> String {
    let account = issue["account"].as_str().unwrap_or_default();
    let english = locale == InterfaceLocale::English;
    let subject = match role(issue) {
        Some(r) if english => format!("{r} tier's {account}"),
        Some(r) => format!("{r} 档的 {account}"),
        None => account.into(),
    };
    let status = match issue["kind"].as_str() {
        Some("quota") => locale.text("额度用尽", "is out of quota"),
        Some("sign-in") => locale.text("需要重新登录", "needs to sign in again"),
        Some("disabled") => locale.text("已禁用", "is disabled"),
        _ => locale.text("暂时不可用", "is temporarily unavailable"),
    };
    let mut title = format!("{subject} {status}");
    if issue["kind"] == "quota"
        && let Some(time) = time
    {
        title.push_str(&if english {
            format!(" until {time}")
        } else {
            format!("，{time} 恢复")
        });
    }
    title
}

impl Workspace {
    pub(super) fn quota_issue_for_banner<'a>(
        &'a self,
        id: &str,
        node: Option<&'a Value>,
    ) -> Option<&'a Value> {
        let panel = self.quota.panels.get(id);
        panel
            .filter(|p| p.apply.is_some())
            .map(|p| &p.issue)
            .or_else(|| issue(node?))
    }
    pub(super) fn sync_quota_cards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let nodes = session_levels::nodes(&self.graph);
        self.quota.deadlines = nodes
            .iter()
            .filter_map(|node| {
                let at = deadline(node)?;
                let id = node["sessionId"].as_str()?;
                (self.order.iter().any(|session| session == id)
                    && !self.is_deferred(id)
                    && !self.wiring.is_detached(id))
                .then(|| (id.to_owned(), at))
            })
            .collect();
        self.quota.panels.retain(|id, p| {
            self.order.contains(id)
                && session_levels::node(nodes, id).is_some_and(|node| {
                    node["archivedAt"].is_null()
                        && node["currentMode"] == "claude-code"
                        && issue(node).map_or(p.apply.is_some(), |i| role(i).is_some())
                })
        });
        let stale: Vec<_> = self
            .quota
            .panels
            .iter()
            .filter_map(|(id, p)| {
                let current = issue(self.graph_node(id)?)?;
                (p.apply.is_none() && p.issue != *current).then(|| id.clone())
            })
            .collect();
        if !self.quota.requested_zone && nodes.iter().any(|node| issue(node).is_some()) {
            self.quota.requested_zone = self
                .commands
                .send_at(
                    self.runtime_generation,
                    Command::GetTimeZoneSettings {
                        request_id: next_request(),
                    },
                )
                .is_ok();
        }
        for id in stale {
            self.read_quota(&id, cx);
        }
        if !self.quota.needs_tick(now_ms()) {
            self.quota.ticker = None;
            return;
        }
        if self.quota.ticker.is_some() {
            return;
        }
        self.quota.ticker = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = cx.update(|window, cx| {
                    this.update(cx, |this, cx| {
                        let now = now_ms();
                        for (id, _) in this.quota.due(now) {
                            this.send_provider_restore(&id, false, false, window, cx);
                        }
                        cx.notify();
                        let keep = this.quota.needs_tick(now);
                        if !keep {
                            this.quota.ticker = None;
                        }
                        keep
                    })
                });
                if !matches!(keep, Ok(Ok(true))) {
                    break;
                }
            }
        }));
    }
    fn read_quota(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(issue) = self
            .graph_node(id)
            .and_then(issue)
            .filter(|i| role(i).is_some())
            .cloned()
        else {
            return;
        };
        let request = next_request();
        let sent = self
            .commands
            .send_at(
                self.runtime_generation,
                Command::GetClaudeQuotaRecovery {
                    session_id: id.into(),
                    request_id: request,
                },
            )
            .is_ok();
        let session = id.to_owned();
        let read = sent.then(|| {
            (
                request,
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(12))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if let Some(p) = this.quota.panels.get_mut(&session)
                            && p.read.as_ref().is_some_and(|(id, _)| *id == request)
                        {
                            p.read = None;
                            p.error = Some(
                                this.locale
                                    .text(
                                        "读取账号超时，请重试",
                                        "Loading accounts timed out. Try again.",
                                    )
                                    .into(),
                            );
                            cx.notify();
                        }
                    });
                }),
            )
        });
        self.quota.panels.insert(
            id.into(),
            Panel {
                issue,
                result: Value::Null,
                read,
                apply: None,
                error: (!sent).then(|| {
                    self.locale
                        .text(
                            "无法读取账号，请重试",
                            "Could not load accounts. Try again.",
                        )
                        .into()
                }),
                rows: Vec::new(),
                selected: 0,
                retry_focus: cx.focus_handle().tab_stop(true),
            },
        );
        cx.notify();
    }
    fn switch_quota(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.quota.busy(id) {
            return;
        }
        if self.quota.panels.remove(id).is_none() {
            self.read_quota(id, cx);
        } else if let Some(f) = self.provider_restore_controls.get(id) {
            window.focus(&f[1]);
        }
        cx.notify();
    }
    fn apply_quota(&mut self, id: &str, index: usize, cx: &mut Context<Self>) {
        if self.quota.busy(id) || self.pending_provider_restores.contains_key(id) {
            return;
        }
        let Some(p) = self.quota.panels.get_mut(id) else {
            return;
        };
        if !p.rows.iter().any(|(i, _)| *i == index) {
            return;
        }
        let row = &p.result["options"][index];
        let (Some(role), Some(provider), Some(model), Some(effort)) = (
            p.result["role"].as_str(),
            row["providerId"].as_str(),
            row["model"].as_str(),
            row["effort"].as_str(),
        ) else {
            return;
        };
        let request_id = next_request();
        p.selected = index;
        p.error = None;
        match self.commands.send_at(
            self.runtime_generation,
            Command::ApplyClaudeQuotaRecovery {
                session_id: id.into(),
                request_id,
                role: role.into(),
                provider_id: provider.into(),
                model: model.into(),
                effort: effort.into(),
            },
        ) {
            Ok(()) => {
                p.apply = Some((
                    request_id,
                    row["providerName"].as_str().unwrap_or(provider).into(),
                ))
            }
            Err(_) => {
                p.error = Some(
                    self.locale
                        .text(
                            "换账号失败，请重试",
                            "Could not switch accounts. Try again.",
                        )
                        .into(),
                )
            }
        }
        cx.notify();
    }
    pub(super) fn receive_quota_reply(
        &mut self,
        kind: &str,
        request: u64,
        graph: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reading = kind == "claudeQuotaRecoveryResult";
        if !reading && kind != "applyClaudeQuotaRecoveryResult" {
            return;
        }
        let Some((id, p)) = self.quota.panels.iter_mut().find(|(_, p)| {
            if reading {
                p.read.as_ref().is_some_and(|(id, _)| *id == request)
            } else {
                p.apply.as_ref().is_some_and(|a| a.0 == request)
            }
        }) else {
            return;
        };
        let id = id.clone();
        let result = &graph["result"];
        p.read = None;
        p.apply = None;
        if let Some(error) = graph["error"].as_str() {
            p.error = Some(
                if self.locale == InterfaceLocale::English {
                    if reading {
                        "Could not load accounts. Try again."
                    } else {
                        "Could not switch accounts. Choose again."
                    }
                } else {
                    error
                }
                .into(),
            );
        } else if reading {
            p.result = result.clone();
            p.rows = result["options"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .filter(|(_, row)| {
                    result["applyAllowed"] == true
                        && row["available"] == true
                        && row["providerId"] != result["currentProviderId"]
                })
                .map(|(i, _)| (i, cx.focus_handle().tab_stop(true)))
                .collect();
            let default_row = p
                .rows
                .iter()
                .find(|(index, _)| result["options"][*index]["recommended"] == true)
                .or_else(|| p.rows.first());
            if let Some((index, focus)) = default_row {
                p.selected = *index;
                if self
                    .provider_restore_controls
                    .get(&id)
                    .is_some_and(|f| f[1].is_focused(window))
                {
                    window.focus(focus);
                }
            }
        } else {
            if let Some(new_node) = session_levels::node(session_levels::nodes(graph), &id)
                && let Some(node) = self.graph["nodes"]
                    .as_array_mut()
                    .and_then(|nodes| nodes.iter_mut().find(|n| n["sessionId"] == id))
            {
                for field in [
                    "providerRestoreState",
                    "providerRestoreIssue",
                    "providerRestoreError",
                ] {
                    node[field] = new_node[field].clone();
                }
            }
            if result["restored"] != true && self.graph_node(&id).and_then(issue).is_some() {
                self.read_quota(&id, cx);
            } else {
                self.quota.panels.remove(&id);
            }
            self.sync_quota_cards(window, cx);
        }
        cx.notify();
    }
}

fn marked(key: String) -> Stateful<Div> {
    div()
        .id(SharedString::from(key.clone()))
        .relative()
        .children(workspace_wiring::wiring_probe_bounds(key))
}
impl Workspace {
    pub(super) fn render_quota_banner(
        &self,
        id: &str,
        issue: &Value,
        width: f32,
        actions: &CardActionBounds,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let dark = self.skin().terminal_is_dark();
        let (bg, ink, line, surface, accent, warning) = if dark {
            (0x2a1e17, 0xf1cba9, 0x684b37, 0x33271f, 0x92ccaf, 0xf2a86e)
        } else {
            (0xfff7eb, 0x774317, 0xe4c6a4, 0xfffcf7, 0x227756, 0xad5015)
        };
        let locale = self.locale;
        let english = locale == InterfaceLocale::English;
        let now = now_ms();
        let at = timestamp(&issue["retryAt"]);
        let label = at.and_then(|at| time_label(at, now, self.quota.zone.as_deref(), locale));
        let title = banner_title(issue, label.as_deref(), locale);
        let tier = role(issue);
        let account = issue["account"].as_str().unwrap_or_default();
        let panel = self.quota.panels.get(id);
        let controls = &self.provider_restore_controls[id];
        let busy = self.quota.busy(id) || self.pending_provider_restores.contains_key(id);
        let blocked = self
            .graph_node(id)
            .and_then(|n| self.launch_action_blocked_reason(id, n))
            .is_some();
        let button = |name: &str,
                      label: &'static str,
                      focus: &FocusHandle,
                      act: fn(&mut Workspace, &str, &mut Window, &mut Context<Workspace>),
                      cx: &mut Context<Self>| {
            let el = marked(format!("{name}-{id}"))
                .px(px(9.))
                .py(px(4.))
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(line))
                .bg(rgb(surface))
                .when(name == "quota-switch", |button| {
                    button
                        .bg(rgb(if dark { 0xe2ae80 } else { 0x904a18 }))
                        .text_color(rgb(if dark { 0x352316 } else { 0xffffff }))
                        .font_weight(FontWeight::BOLD)
                })
                .whitespace_nowrap()
                .child(label);
            let el = measure_card_action(el, actions);
            if busy || blocked {
                el.track_focus(focus).opacity(0.55)
            } else {
                let session = id.to_owned();
                self.button(
                    el.cursor_pointer(),
                    focus,
                    move |this, w, cx| act(this, &session, w, cx),
                    cx,
                )
            }
        };
        let mut bar = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .when(width < 500., |bar| bar.flex_col().items_start());
        let mut copy = div()
            .flex_1()
            .min_w_0()
            .when(width < 500., |copy| copy.flex_none().w_full())
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(13.))
                    .child(title),
            );
        if let Some(r) = tier {
            let subtitle = if english {
                format!(
                    "The {r} tier points to {account}. Switch accounts to recover every card on this tier."
                )
            } else {
                format!("{r} 档现在指向 {account}。换一个账号，所有用这个档位的卡都会恢复。")
            };
            copy = copy.child(subtitle);
        } else {
            copy = copy.child(ui_text(locale.text(
                "这张卡不能直接换档位账号，可以立即重试或新开会话。",
                "This card can't switch tier accounts directly. Retry now or start a new session.",
            )));
        }
        let mut actions_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(button(
                "retry-provider-restore",
                locale.text("立即重试", "Retry now"),
                &controls[0],
                |this, id, w, cx| this.run_provider_restore(id, false, w, cx),
                cx,
            ))
            .child(if tier.is_some() {
                button(
                    "quota-switch",
                    locale.text("换账号", "Switch account"),
                    &controls[1],
                    Self::switch_quota,
                    cx,
                )
            } else {
                button(
                    "start-fresh-provider",
                    locale.text("新开 Claude Code", "Start new Claude Code"),
                    &controls[1],
                    |this, id, w, cx| this.run_provider_restore(id, true, w, cx),
                    cx,
                )
            });
        if let Some(at) = at
            && tier.is_some()
        {
            actions_row =
                actions_row.child(marked(format!("quota-countdown-{id}")).child(format!(
                    "◷  {}",
                    countdown(
                        at,
                        now,
                        self.quota.tried.0.borrow().contains(&(id.to_owned(), at)),
                        locale
                    )
                )));
        }
        bar = bar.child(copy).child(actions_row);
        let root = marked(format!("provider-restore-banner-{id}"))
            .flex_initial()
            .min_h_0()
            .overflow_y_scroll()
            .w_full()
            .flex()
            .flex_col()
            .px(px(10.))
            .py(px(7.))
            .gap(px(5.))
            .border_y_1()
            .border_color(rgb(line))
            .bg(rgb(bg))
            .text_color(rgb(ink))
            .text_size(px(11.))
            .line_height(relative(1.3))
            .child(bar);
        let Some(p) = panel else {
            return root;
        };
        let Some(r) = tier else {
            return root;
        };
        let mut picker = marked(format!("quota-panel-{id}"))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(5.))
            .w_full()
            .border_t_1()
            .border_color(rgb(line))
            .pt(px(7.))
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(13.))
                    .child(if english {
                        format!("Which account should the {r} tier use?")
                    } else {
                        format!("把 {r} 档换成哪个账号？")
                    }),
            )
            .child(if english {
                format!("Changing the tier table immediately affects every {r} session.")
            } else {
                format!("这是一次档位表修改，会立即作用于所有 {r} 会话。")
            });
        if p.read.is_some() {
            picker = picker.child(locale.text("正在读取账号…", "Loading accounts…"));
        }
        if let Some(error) = &p.error {
            let session = id.to_owned();
            let retry = measure_card_action(
                marked(format!("quota-reload-{id}"))
                    .px(px(8.))
                    .border_1()
                    .border_color(rgb(line))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .child(locale.text("重试", "Retry")),
                actions,
            );
            picker = picker.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(error.clone())
                    .child(self.button(
                        retry,
                        &p.retry_focus,
                        move |this, window, cx| {
                            if let Some(controls) = this.provider_restore_controls.get(&session) {
                                window.focus(&controls[1]);
                            }
                            this.read_quota(&session, cx);
                        },
                        cx,
                    )),
            );
        }
        let options = p.result["options"].as_array();
        let selected = p
            .rows
            .iter()
            .find(|(_, f)| f.is_focused(window))
            .map_or(p.selected, |(i, _)| *i);
        for (index, option) in options.into_iter().flatten().enumerate() {
            let provider = option["providerId"].as_str().unwrap_or_default();
            let current = option["providerId"] == p.result["currentProviderId"];
            let focus = p.rows.iter().find(|(i, _)| *i == index).map(|(_, f)| f);
            let name = option["providerName"].as_str().unwrap_or(provider);
            let sub = option["kind"] == "subscription";
            let kind = if sub {
                locale.text("订阅", "Subscription")
            } else {
                "API"
            };
            let status = match option["status"].as_str() {
                Some("available") if sub => locale.text("可用", "Available"),
                Some("available") => locale.text("无额度限制", "No quota limit"),
                Some("sign-in") => locale.text("需要重新登录", "Sign-in required"),
                Some("disabled") => locale.text("已禁用", "Disabled"),
                Some("quota") => locale.text("额度用尽", "Out of quota"),
                _ => locale.text("不可用", "Unavailable"),
            };
            let status = if option["status"] == "quota"
                && let Some(time) = timestamp(&option["retryAt"])
                    .and_then(|at| time_label(at, now, self.quota.zone.as_deref(), locale))
            {
                format!("{status} · {time}")
            } else {
                status.into()
            };
            let mut head = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .child(if current { "●" } else { "○" })
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .child(format!("{name} · {kind}")),
                )
                .child(
                    div()
                        .rounded(px(4.))
                        .px(px(5.))
                        .bg(rgb(if dark { 0x46372a } else { 0xf3e7d7 }))
                        .child(status),
                );
            if option["recommended"] == true && focus.is_some() {
                head = head.child(
                    div()
                        .rounded(px(4.))
                        .px(px(5.))
                        .bg(rgb(if dark { 0x233d31 } else { 0xe5f2e9 }))
                        .text_color(rgb(accent))
                        .font_weight(FontWeight::BOLD)
                        .child(locale.text("推荐", "Recommended")),
                );
            }
            if current {
                head = head.child(div().ml_auto().child(locale.text("当前", "Current")));
            }
            if p.apply.is_some() && index == p.selected {
                head = head.child("…");
            }
            let mut row = marked(format!("quota-option-{id}-{provider}"))
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(2.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(line))
                .bg(rgb(surface))
                .child(head)
                .child(
                    div()
                        .pl(px(15.))
                        .child(option["model"].as_str().unwrap_or_default().to_owned()),
                );
            if width >= 340. {
                let mut bars = div().flex().flex_wrap().gap(px(12.)).pl(px(15.));
                let mut any = false;
                for (key, label) in [
                    ("fiveHour", locale.text("5 小时", "5 hours")),
                    ("weekly", locale.text("每周", "Weekly")),
                ] {
                    if let Some(used) = option["usage"][key]["used"].as_f64() {
                        let color = rgb(if used >= 90. { warning } else { accent });
                        bars = bars.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(label)
                                .child(
                                    div()
                                        .w(px(48.))
                                        .h(px(4.))
                                        .rounded_full()
                                        .bg(rgb(line))
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative((used / 100.).clamp(0., 1.) as f32))
                                                .rounded_full()
                                                .bg(color),
                                        ),
                                )
                                .child(format!("{used:.0}%")),
                        );
                        any = true;
                    }
                }
                if any {
                    row = row.child(bars);
                }
            }
            row = measure_card_action(row, actions);
            if let Some(focus) = focus
                && !busy
                && !blocked
            {
                let session = id.to_owned();
                row = self.button(
                    row.cursor_pointer()
                        .hover(|row| row.border_color(rgb(accent))),
                    focus,
                    move |this, _, cx| this.apply_quota(&session, index, cx),
                    cx,
                );
            } else {
                row = row.opacity(0.67);
            }
            picker = picker.child(row);
        }
        if let Some((_, name)) = &p.apply {
            picker = picker.child(
                marked(format!("quota-feedback-{id}"))
                    .font_weight(FontWeight::BOLD)
                    .child(if english {
                        format!("Retrying with {name}…")
                    } else {
                        format!("正在用 {name} 重试…")
                    }),
            );
        } else if let Some(name) = options
            .and_then(|o| o.get(selected))
            .and_then(|row| row["providerName"].as_str())
            .filter(|_| !p.rows.is_empty())
        {
            picker = picker.child(ui_text(if english {
                format!("Tier table change: {r} → {name}. Applies to every {r} session.")
            } else {
                format!("将修改档位表：{r} 档 → {name}。所有 {r} 会话同步生效。")
            }));
        } else if options.is_some() {
            picker = picker.child(locale.text(
                "没有可用账号，请打开设置",
                "No accounts are available. Open Settings.",
            ));
        }
        let session = id.to_owned();
        root.on_key_down(cx.listener(move |this, event: &KeyDownEvent, w, cx| {
            if event.keystroke.modifiers.modified() {
                return;
            }
            let Some(p) = this.quota.panels.get_mut(&session) else {
                return;
            };
            match event.keystroke.key.as_str() {
                "escape" if p.apply.is_none() => {
                    this.quota.panels.remove(&session);
                    if let Some(f) = this.provider_restore_controls.get(&session) {
                        w.focus(&f[1]);
                    }
                }
                key @ ("up" | "down") if !p.rows.is_empty() && p.apply.is_none() => {
                    let pos = p
                        .rows
                        .iter()
                        .position(|(_, f)| f.is_focused(w))
                        .unwrap_or(0);
                    let next = if key == "down" {
                        (pos + 1) % p.rows.len()
                    } else {
                        (pos + p.rows.len() - 1) % p.rows.len()
                    };
                    p.selected = p.rows[next].0;
                    w.focus(&p.rows[next].1);
                }
                _ => return,
            }
            cx.stop_propagation();
            cx.notify();
        }))
        .child(picker)
    }
}

#[cfg(test)]
mod tests {
    use super::{InterfaceLocale, Value, banner_title, countdown, deadline, time_label};
    use serde_json::json;
    #[test]
    fn retry_deadlines_are_independent_and_attempted_times_stay_consumed() {
        let first = ("one".to_owned(), 100);
        let second = ("two".to_owned(), 100);
        let later = ("one".to_owned(), 200);
        let mut quota = super::QuotaRecovery::default();
        quota.deadlines = vec![first.clone(), second.clone()];
        assert!(quota.due(99).is_empty());
        quota.record_attempt(&first.0, first.1); // manual retry before the deadline
        assert_eq!(quota.due(100), vec![second.clone()]);
        quota.record_attempt(&second.0, second.1); // failed automatic retry with unchanged time
        assert!(quota.due(101).is_empty());
        assert!(!quota.needs_tick(101));
        quota.deadlines = vec![later.clone()];
        assert!(quota.needs_tick(101));
        assert_eq!(quota.due(201), vec![later]);
        quota.discard_card("one");
        assert!(!quota.needs_tick(201));
    }

    #[test]
    fn quota_banner_uses_only_typed_fields_in_both_languages() {
        let mut issue =
            json!({"role":"haiku","account":"ChatGPT","kind":"quota","message":"internal"});
        assert_eq!(
            banner_title(&issue, Some("今晚 20:23"), InterfaceLocale::Chinese),
            "Haiku 档的 ChatGPT 额度用尽，今晚 20:23 恢复"
        );
        assert_eq!(
            banner_title(&issue, Some("tonight 20:23"), InterfaceLocale::English),
            "Haiku tier's ChatGPT is out of quota until tonight 20:23"
        );
        issue["role"] = Value::Null;
        for (kind, label) in [
            ("sign-in", "需要重新登录"),
            ("disabled", "已禁用"),
            ("unavailable", "暂时不可用"),
        ] {
            issue["kind"] = json!(kind);
            assert_eq!(
                banner_title(&issue, None, InterfaceLocale::Chinese),
                format!("ChatGPT {label}")
            );
        }
    }
    #[test]
    fn calendar_uses_the_requested_zone_and_local_day_across_year_boundaries() {
        let midnight_utc = 1_767_225_600_000; // 2026-01-01 00:00 UTC
        let zh = InterfaceLocale::Chinese;
        let en = InterfaceLocale::English;
        assert_eq!(
            time_label(midnight_utc, midnight_utc - 1, Some("UTC"), zh).as_deref(),
            Some("明天 00:00")
        );
        assert_eq!(
            time_label(midnight_utc, midnight_utc - 1, Some("Asia/Singapore"), en).as_deref(),
            Some("today 08:00")
        );
        assert_eq!(
            time_label(midnight_utc, midnight_utc - 1, Some("America/New_York"), en).as_deref(),
            Some("tonight 19:00")
        );
        assert_eq!(
            time_label(midnight_utc, midnight_utc - 172800000, Some("UTC"), en).as_deref(),
            Some("Jan 1, 00:00")
        );
        assert_eq!(countdown(29792000, 0, false, zh), "08:16:32 后自动重试");
        assert_eq!(countdown(29792000, 0, true, zh), "距恢复还有 08:16:32");
        assert_eq!(countdown(29792000, 0, false, en), "Auto-retry in 08:16:32");
        assert_eq!(countdown(29792000, 0, true, en), "Recovery in 08:16:32");
        assert_eq!(countdown(1, 1, true, zh), "已到恢复时间");
    }
    #[test]
    fn deadline_requires_failed_tier_card_and_valid_epoch_millis() {
        let mut card = json!({"currentMode":"claude-code","providerRestoreState":"failed","providerRestoreIssue":{"role":"haiku","account":"A","kind":"quota","retryAt":100}});
        assert_eq!(deadline(&card), Some(100));
        for value in [Value::Null, json!("100"), json!(-1), json!(i64::MAX)] {
            card["providerRestoreIssue"]["retryAt"] = value;
            assert_eq!(deadline(&card), None);
        }
        card["providerRestoreIssue"]["retryAt"] = json!(100);
        card["providerRestoreIssue"]["role"] = Value::Null;
        assert_eq!(deadline(&card), None);
        card["providerRestoreIssue"]["role"] = json!("haiku");
        card["providerRestoreState"] = json!("restoring");
        assert_eq!(deadline(&card), None);
    }
}
