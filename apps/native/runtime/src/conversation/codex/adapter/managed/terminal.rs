//! One relay per native terminal. Only the relay owns the service client;
//! the owner polls receipts and never waits on a socket or provider RPC.
use super::*;
use std::{io::BufReader, sync::{mpsc, atomic::{AtomicBool, Ordering}}, thread};
use crate::conversation::codex::protocol::decode_inbound;
use rendezvous::Wire;

type Checked<T> = Result<T, AdapterError>;
type Freeze = (mpsc::Sender<RestoreFacts>, mpsc::Receiver<bool>);

// One mailbox per admitted PTY. Neither the owner nor the relay holds its
// lock across I/O. A completion only retires its own observed start.
#[derive(Default)]
struct TerminalWork {
    // The relay owns the live server while the terminal is attached.
    // Only it can attest an untouched, non-durable thread on clean quit.
    reserved: bool,
    pending_writes: usize,
    submissions: VecDeque<Instant>,
    receipts: VecDeque<Instant>,
    awaiting_start: usize,
    active: HashSet<String>,
    finished: HashSet<String>,
    approval: bool,
    outcome: Option<&'static str>,
}

impl TerminalWork {
    // The worker timestamps Enter before writing to the PTY, but its event
    // can arrive after the entire RPC. Pair each write with at most one RPC.
    fn submit(&mut self, at: Instant) {
        self.pending_writes = self.pending_writes.saturating_sub(1);
        while self.receipts.front().is_some_and(|receipt| *receipt < at) {
            self.receipts.pop_front();
        }
        if self.receipts.pop_front().is_none() {
            self.submissions.push_back(at);
        }
    }

    fn request(&mut self, method: &str, at: Instant) {
        self.reserved = false;
        if method == "turn/start" { self.awaiting_start += 1; }
        if self.submissions.front().is_some_and(|submitted| *submitted <= at) {
            self.submissions.pop_front();
        } else {
            self.receipts.push_back(at);
        }
    }

    fn turn(&mut self, thread: &str, method: &str, params: &Value) {
        self.reserved = false;
        if params["threadId"] != thread { return; }
        let turn = &params["turn"];
        let Some(id) = turn["id"].as_str().filter(|id| !id.trim().is_empty()) else { return; };
        if method == "turn/started" {
            if turn.get("status").is_some_and(|status| status != "inProgress") { return; }
            if !self.finished.contains(id) && self.active.insert(id.into()) {
                self.awaiting_start = self.awaiting_start.saturating_sub(1);
            }
        } else if method == "turn/completed" {
            let status = match turn["status"].as_str() {
                Some("completed") => "idle",
                Some("failed") => "error",
                Some("interrupted") => "interrupted",
                _ => return,
            };
            if self.active.remove(id) {
                self.finished.insert(id.into());
                self.outcome = Some(status);
            }
        }
    }

    fn idle(&self) -> bool {
        !self.approval && self.pending_writes == 0 && self.submissions.is_empty() && self.awaiting_start == 0 && self.active.is_empty()
    }

    fn status(&self) -> Option<&'static str> {
        if self.approval { Some("needs-input") }
        else if !self.idle() { Some("running") }
        else { self.outcome }
    }
}

pub(crate) struct Terminal {
    pub(crate) card: Arc<ManagedCodex>,
    pub(crate) source: RestoreFacts,
    pub(crate) pid: u32,
    run_id: String,
    work: Arc<Mutex<TerminalWork>>,
    persisted: Option<&'static str>,
    pub(crate) ready: mpsc::Receiver<RestoreFacts>,
    pub(crate) released: mpsc::Receiver<bool>,
    freeze: mpsc::Sender<Freeze>,
    decision: mpsc::Sender<bool>,
    live: Arc<AtomicBool>,
}

impl Terminal {
    pub(crate) fn live(&self) -> bool { self.live.load(Ordering::Acquire) }

    pub(crate) fn owns(&self, card: &str, run: &str, pid: u32) -> bool {
        self.card.spec.card_id == card && self.run_id == run && self.pid == pid && self.live()
    }

    pub(crate) fn queued_write(&self) {
        if let Ok(mut work) = self.work.lock() { work.pending_writes += 1; }
    }

    pub(crate) fn submitted(&self, at: Instant) {
        if let Ok(mut work) = self.work.lock() { work.submit(at); }
    }

    pub(crate) fn changed_status(&self) -> Option<&'static str> {
        self.work.lock().ok()?.status().filter(|status| Some(*status) != self.persisted)
    }

    pub(crate) fn persisted(&mut self, status: &'static str) { self.persisted = Some(status); }

    pub(crate) fn verified_idle(&self) -> bool {
        self.live() && self.work.lock().is_ok_and(|work| work.idle())
    }

    pub(crate) fn unused_reservation(&self) -> bool {
        self.live() && self.work.lock().is_ok_and(|work| work.reserved && work.idle())
    }

    pub(crate) fn admit(&self, admit: bool) {
        let _ = self.decision.send(admit);
    }

    pub(crate) fn freeze(&self) -> Option<(mpsc::Receiver<RestoreFacts>, mpsc::Sender<bool>)> {
        let (tx, facts) = mpsc::channel();
        let (stop, decision) = mpsc::channel();
        self.freeze.send((tx, decision)).ok()?;
        Some((facts, stop))
    }
}

impl ManagedCodex {
    pub(crate) fn prepared(&self, generation: u64, id: &str) -> bool {
        self.state.try_lock().is_ok_and(|s| s.generation == Some(generation)
            && s.id.as_deref() == Some(id) && !s.proxy_stopped && s.prepared.is_some())
    }

    pub(crate) fn released(&self, facts: &RestoreFacts) -> bool {
        self.state.try_lock().is_ok_and(|s| s.proxy_stopped && s.service.is_some()
            && s.released.as_ref().is_some_and(|e| e.readback.facts == *facts))
    }

    // Only the same live server can attest that a CLI has not started
    // its first turn. Capture this before attach consumes the reservation.
    pub(crate) fn reserved_thread(&self, id: &str) -> bool {
        self.state.try_lock().is_ok_and(|s| {
            s.id.as_deref() == Some(id)
                && s.reservation
                    .as_ref()
                    .and_then(AppServer::reservation)
                    .is_some_and(|(_, start)| start["thread"]["id"] == id)
        })
    }

    pub(crate) fn launch(&self) -> &CodexLaunch {
        &self.launch
    }

    pub(crate) fn resume_plan(&self, id: &str) -> crate::conversation::launch::ConversationLaunchPlan {
        crate::conversation::launch::ConversationLaunchPlan::Codex {
            launch: self.launch.clone(), resume_id: Some(id.into()), reservation: None,
        }
    }

    pub(crate) fn terminal_launch(&self, facts: &RestoreFacts) -> Option<matou_native_core::pty::ShellLaunch> {
        if !self.released(facts) { return None; }
        let guard = self.state.try_lock().ok()?;
        let endpoint = guard.prepared.as_ref()?;
        let mut env = self.launch.env.clone();
        if let Some(identity_path) =
            crate::host_control::codex_identity_path_from_args(&self.launch.args)
        {
            env.insert(
                "MATOU_MANAGED_CODEX_IDENTITY_FILE".into(),
                identity_path.into_os_string(),
            );
        }
        Some(matou_native_core::pty::ShellLaunch {
            profile: matou_native_core::pty::LaunchProfile::Codex,
            executable: self.launch.executable.clone(),
            argv: vec!["resume".into(), "--remote".into(), endpoint.address().into(), facts.id.clone()],
            cwd: self.spec.cwd.clone(), data_root: self.root.clone(),
            inherited_env: Default::default(), env, cols: 0, rows: 0,
        })
    }

    pub(crate) fn connect_terminal(self: &Arc<Self>, pid: u32, run_id: String, facts: RestoreFacts) -> Checked<Terminal> {
        if pid == 0 || !self.released(&facts) { return Err(unverified()); }
        let (announce, ready) = mpsc::channel();
        let (done, released) = mpsc::channel();
        let (freeze, requests) = mpsc::channel();
        let (decision, admission) = mpsc::channel();
        let live = Arc::new(AtomicBool::new(true));
        let work = Arc::new(Mutex::new(TerminalWork::default()));
        let mailbox = work.clone();
        let running = live.clone();
        let card = self.clone();
        let source = facts.clone();
        thread::Builder::new().name("matou-codex-terminal".into()).spawn(move || {
            let result = card.serve(pid, &source, announce, requests, admission, mailbox);
            running.store(false, Ordering::Release);
            let _ = done.send(result.is_ok() || card.released(&source));
        }).map_err(|_| unverified())?;
        Ok(Terminal { card: self.clone(), pid, run_id, work, persisted: None, source: facts, ready, released, freeze, live, decision })
    }

    fn serve(&self, pid: u32, facts: &RestoreFacts, ready: mpsc::Sender<RestoreFacts>, requests: mpsc::Receiver<Freeze>, admission: mpsc::Receiver<bool>, work: Arc<Mutex<TerminalWork>>) -> Checked<()> {
        let end = Instant::now() + Duration::from_secs(20);
        let (endpoint, source, spec) = {
            let mut state = self.state.lock().map_err(|_| unverified())?;
            let mut spec = self.spec.clone();
            spec.generation = state.generation.ok_or_else(unverified)?;
            (state.prepared.take().ok_or_else(unverified)?, state.released.clone().ok_or_else(unverified)?, spec)
        };
        if source.readback.facts != *facts { return Err(unverified()); }
        let (mut input, output) = endpoint.accept(pid, end).and_then(Wire::upgrade).map_err(|_| unverified())?;
        let server = self.attach(&spec, Some(&facts.id), Duration::from_secs(5), None)?.ok_or_else(unverified)?;
        self.state.lock().map_err(|_| unverified())?.released = None;
        work.lock().map_err(|_| unverified())?.reserved = server.reservation()
            .is_some_and(|(_, start)| start["thread"]["id"] == facts.id);
        let mut relay = Relay { work, server, output, card: self, spec: &spec, evidence: source.clone(),
            pending: HashSet::new(), approvals: RelayApprovals::default(), uncertain: false };
        // The TUI cannot submit any write until the owner commits the mode.
        // Startup failure may roll back only after both sockets have closed;
        // attach_card will independently check the original evidence again.
        let verified = relay.handshake(&mut input, end).is_ok()
            && ready.send(relay.evidence.readback.facts.clone()).is_ok();
        drop(ready);
        let result = if verified && admission.recv_timeout(Duration::from_secs(30)) == Ok(true) {
            relay.run(&mut input, requests)
        } else if relay.idle() && relay.evidence == source {
            Ok(source)
        } else { Err(unverified()) };
        drop(input);
        let reservation = if result.is_ok() && relay.server.reservation().is_some() {
            Some(relay.server)
        } else {
            relay.server.shutdown()?;
            None
        };
        let mut state = self.state.lock().map_err(|_| unverified())?;
        state.reservation = reservation;
        state.proxy_stopped = true;
        // An unverified or busy exit is never a release receipt.
        state.released = result.as_ref().ok().cloned();
        result.map(|_| ())
    }
}

fn existing_hooks(result: &mut Value) -> Checked<()> {
    let entries = result["data"].as_array_mut().ok_or_else(unverified)?;
    for entry in entries {
        let hooks = entry["hooks"].as_array_mut().ok_or_else(unverified)?;
        hooks.retain(|h| h["trustStatus"] == "trusted" || h["enabled"] == false);
    }
    Ok(())
}

#[derive(Default)]
struct RelayApprovals {
    pending: HashSet<RequestId>,
    retired: HashSet<RequestId>,
}

impl RelayApprovals {
    fn open(&mut self, id: RequestId) -> bool {
        !self.retired.contains(&id) && self.pending.insert(id)
    }

    fn resolve(&mut self, params: &Value, thread: &str) -> Checked<()> {
        if params["threadId"] == thread {
            let id = RequestId::from_wire(&params["requestId"]).map_err(|_| unverified())?;
            self.pending.remove(&id);
            self.retired.insert(id);
        }
        Ok(())
    }

    fn answer(&mut self, id: &RequestId) -> Checked<bool> {
        if self.retired.contains(id) { return Ok(false); }
        if !self.pending.remove(id) { return Err(unverified()); }
        self.retired.insert(id.clone());
        Ok(true)
    }
}

#[test]
fn quit15_only_current_resolution_retires_request_and_late_answers_are_dropped() {
    let mut requests = RelayApprovals::default();
    let id = RequestId::Number(1);
    let other = RequestId::Text("1".into());
    requests.open(id.clone());
    requests.open(other.clone());
    requests.resolve(&json!({"threadId":"other","requestId":1}), "t").unwrap();
    assert_eq!(requests.pending.len(), 2);
    for _ in 0..2 {
        requests.resolve(&json!({"threadId":"t","requestId":1}), "t").unwrap();
    }
    assert_eq!(requests.pending.len(), 1);
    assert!(!requests.open(id.clone()));
    assert!(!requests.answer(&id).unwrap());
    assert!(requests.answer(&other).unwrap());
    assert!(!requests.answer(&other).unwrap());
    assert!(requests.answer(&RequestId::Number(2)).is_err());
    assert!(requests.pending.is_empty());
}

struct Relay<'a> {
    work: Arc<Mutex<TerminalWork>>,
    server: AppServer,
    output: Wire,
    card: &'a ManagedCodex,
    spec: &'a StartSpec,
    evidence: Evidence,
    pending: HashSet<RequestId>,
    approvals: RelayApprovals,
    uncertain: bool,
}

fn envelope(frame: &CodexInbound) -> Value {
    match frame {
        CodexInbound::Notification { method, params } => json!({"method":method,"params":params}),
        CodexInbound::ServerRequest { id, method, params } => json!({"id":id.wire(),"method":method,"params":params}),
        CodexInbound::Response { id, result: Some(result), .. } => json!({"id":id.wire(),"result":result}),
        CodexInbound::Response { id, error, .. } => json!({"id":id.wire(),"error":error}),
    }
}

impl Relay<'_> {
    fn send(&mut self, value: Value) -> Checked<()> {
        self.output.renew();
        self.output.send(1, value.to_string().as_bytes()).map_err(|_| unverified())
    }

    fn forward(&mut self, frame: CodexInbound) -> Checked<()> {
        match &frame {
            CodexInbound::ServerRequest { id, params, .. } => {
                if params["threadId"].as_str().is_some_and(|t| t != self.evidence.readback.facts.id) {
                    self.uncertain = true;
                }
                if !self.approvals.open(id.clone()) { return Ok(()); }
                self.work.lock().map_err(|_| unverified())?.approval = true;
            }
            CodexInbound::Response { id, .. } => { self.pending.remove(id); }
            CodexInbound::Notification { method, params } => match method.as_str() {
                "serverRequest/resolved" => {
                    self.approvals.resolve(params, &self.evidence.readback.facts.id)?;
                    self.work.lock().map_err(|_| unverified())?.approval = !self.approvals.pending.is_empty();
                }
                "turn/started" | "turn/completed" => self.work.lock().map_err(|_| unverified())?
                    .turn(&self.evidence.readback.facts.id, method, params),
                "thread/settings/updated" => {
                    if let Some(next) = Readback::updated(params, &self.evidence.readback.facts.id, &self.spec.cwd) {
                        self.evidence.readback = next;
                    } else { self.uncertain = true; }
                }
                // A subscription can announce itself during resume. Admission
                // and release both read its identity twice against the pinned
                // route, with a revision fence covering subsequent changes.
                "account/updated" if !matches!(self.evidence.route, Route::Subscription(_)) => {
                    self.uncertain = true
                }
                _ => (),
            }
        }
        self.send(envelope(&frame))
    }

    // Internal queries never consume a native request or notification.
    fn rpc(&mut self, id: RequestId, method: &str, params: Value, end: Instant) -> Checked<Value> {
        self.server.write(&CodexOutbound::Request { id: id.clone(), method: method.into(), params })?;
        while Instant::now() < end {
            match self.server.read(end.saturating_duration_since(Instant::now()))? {
                Some(CodexInbound::Response { id: got, result, .. }) if got == id => return result.ok_or_else(unverified),
                Some(frame) => self.forward(frame)?,
                None => break,
            }
        }
        Err(unverified())
    }

    fn idle(&self) -> bool {
        !self.uncertain && self.work.lock().is_ok_and(|work| work.idle()) && self.pending.is_empty() && self.approvals.pending.is_empty()
    }

    fn verify(&mut self) -> Checked<Evidence> {
        if !self.idle() { return Err(unverified()); }
        let revision = self.server.observations().ok_or_else(unverified)?.revision;
        let end = Instant::now() + Duration::from_secs(4);
        let id = self.evidence.readback.facts.id.clone();
        let cwd = self.spec.cwd.clone();
        let subscription = matches!(self.evidence.route, Route::Subscription(_));
        let mut read = |method: &str, params| {
            self.rpc(RequestId::Text(uuid::Uuid::new_v4().to_string()), method, params, end)
        };
        if read("thread/goal/get", json!({"threadId":id}))?.get("goal") != Some(&Value::Null)
            || !empty_page(&read("thread/queue/list", json!({"threadId":id,"limit":1}))?) { return Err(unverified()); }
        let reply = read("thread/read", json!({"threadId":id,"includeTurns":false}))?;
        let account = read("account/read", json!({"refreshToken":false}))?;
        let check = if subscription {
            read("account/read", json!({"refreshToken":false}))?
        } else {
            read("config/read", json!({"cwd":cwd,"includeLayers":false}))?
        };
        let page = json!({"threadId":id,"limit":1});
        if !empty_page(&read("thread/queue/list", page.clone())?) { return Err(unverified()); }
        let background = read("thread/backgroundTerminals/list", page)?;
        let route = if subscription {
            let first = Route::subscription(&account).ok_or_else(unverified)?;
            if Route::subscription(&check).as_ref() != Some(&first) {
                return Err(unverified());
            }
            first
        } else {
            Route::Api(
                self.card
                    .api_route(
                        &account,
                        &check["config"],
                        &reply["thread"],
                        self.spec,
                        Some(self.spec.generation),
                    )
                    .ok_or_else(unverified)?,
            )
        };
        if !self.idle() || !empty_page(&background) || self.server.observations().ok_or_else(unverified)?.revision != revision
            || !self.evidence.readback.matches_idle(&reply["thread"], &self.spec.cwd) || self.evidence.route != route {
            return Err(unverified());
        }
        Ok(self.evidence.clone())
    }

    fn handshake(&mut self, input: &mut BufReader<Wire>, end: Instant) -> Checked<()> {
        let source = self.evidence.clone();
        let mut step = 0;
        while Instant::now() < end && step < 64 {
            let Some(line) = rendezvous::next(input, &mut self.output).map_err(|_| unverified())? else {
                if let Some(frame) = self.server.read(Duration::from_millis(5))? { self.forward(frame)?; }
                continue;
            };
            let frame = decode_inbound(&line).map_err(|_| unverified())?;
            if step == 1 {
                if !matches!(frame, CodexInbound::Notification { method, params } if method == "initialized" && (params.is_null() || params == json!({}))) {
                    return Err(unverified());
                }
                if self.server.reservation().is_none() {
                    self.server.write(&CodexOutbound::Notification {
                        method: "initialized".into(),
                    })?;
                }
                step += 1;
                continue;
            }
            let CodexInbound::ServerRequest { id, method, mut params } = frame else { return Err(unverified()); };
            let expected = &source.readback.facts.id;
            if step == 0 {
                if method != "initialize"
                    || !params["clientInfo"]["version"]
                        .as_str()
                        .is_some_and(crate::owner::codex_model::compatible_version)
                    || params["clientInfo"]["name"].as_str().is_none_or(str::is_empty)
                {
                    return Err(unverified());
                }
            } else {
                if method == "thread/resume" {
                    // The native TUI fills these two defaults from its own
                    // config even with a bare resume. Never reapply them to
                    // a running thread. The original server owns its policy.
                    if let Some(fields) = params.as_object_mut() {
                        fields.remove("config");
                        fields.remove("serviceTier");
                    }
                }
                if !rendezvous::permitted(&method, &params, expected, &self.spec.cwd) {
                    return Err(unverified());
                }
            }
            if method == "thread/resume" {
                // Omitted and explicit null are not interchangeable for every
                // setting. Only carry the observed identity and read options.
                params.as_object_mut().ok_or_else(unverified)?.retain(|_, value| !value.is_null());
            }
            let mut result = match (self.server.reservation(), method.as_str()) {
                (Some((init, _)), "initialize") => init.clone(),
                (Some((_, start)), "thread/resume") if start["thread"]["id"] == *expected => {
                    // There is nothing on disk to resume. This is the very
                    // connection that opened this ID, still subscribed to it.
                    // The readback and idle checks below still gate admission.
                    let mut live = start.clone();
                    let current = self.rpc(
                        RequestId::Text(uuid::Uuid::new_v4().to_string()),
                        "thread/read",
                        json!({"threadId":expected,"includeTurns":false}),
                        end,
                    )?;
                    live["thread"] = current["thread"].clone();
                    live
                }
                _ => self.rpc(id.clone(), &method, params, end)?,
            };
            if method == "hooks/list" {
                // This is a second view of an existing server, not a grant
                // to run new plugin hooks. Its startup can only use hooks
                // already trusted on that server. Keep the native /hooks
                // command and all account/project settings untouched.
                existing_hooks(&mut result)?;
            }
            if method == "thread/resume" {
                let actual = Readback::parse(&result, expected, &self.spec.cwd).ok_or_else(unverified)?;
                if actual != source.readback { return Err(unverified()); }
                // Codex emits the initial goal snapshot (including goal/cleared)
                // after the resume reply. Fence those events with a read before
                // taking the revision used by the complete admission check.
                let goal = self.rpc(RequestId::Text(uuid::Uuid::new_v4().to_string()),
                    "thread/goal/get", json!({"threadId":expected}), end)?;
                if goal.get("goal") != Some(&Value::Null) || self.verify()? != source
                    || rendezvous::pending_data(input).map_err(|_| unverified())? {
                    return Err(unverified());
                }
                self.send(json!({"id":id.wire(),"result":result}))?;
                return Ok(());
            }
            self.send(json!({"id":id.wire(),"result":result}))?;
            step += 1;
        }
        Err(unverified())
    }

    fn run(&mut self, input: &mut BufReader<Wire>, requests: mpsc::Receiver<Freeze>) -> Checked<Evidence> {
        loop {
            // Drain bursts without sleeping between notifications, but yield
            // to user answers and mode-switch requests at a bounded interval.
            for index in 0..64 {
                let wait = if index == 0 { Duration::from_millis(4) } else { Duration::ZERO };
                let Some(frame) = self.server.read(wait)? else { break; };
                self.forward(frame)?;
            }
            if let Some(line) = rendezvous::next(input, &mut self.output).map_err(|_| unverified())? {
                match decode_inbound(&line).map_err(|_| unverified())? {
                    CodexInbound::ServerRequest { id, method, params } => {
                        if self.pending.contains(&id) { return Err(unverified()); }
                        if let Some(error) = reject_other_thread(&id, &method, &params, &self.evidence.readback.facts.id) {
                            // Refuse this request, not the existing turn's channel. An
                            // unrelated request can arrive before the reply is drawn.
                            self.send(error)?;
                            continue;
                        }
                        // The native history pager reads from disk. Before the
                        // first turn its only valid page is the empty array
                        // from the still-live thread/start response.
                        if matches!(method.as_str(), "thread/turns/list" | "thread/items/list")
                            && params["cursor"].is_null()
                            && params["turnId"].is_null()
                            && let Some((_, start)) = self.server.reservation()
                            && params["threadId"] == start["thread"]["id"]
                        {
                            self.send(
                                json!({"id":id.wire(),"result":{"data":start["thread"]["turns"],
                                "nextCursor":null,"backwardsCursor":null}}),
                            )?;
                            continue;
                        }
                        if matches!(method.as_str(), "turn/start" | "turn/steer")
                            && params["threadId"] == self.evidence.readback.facts.id {
                            self.work.lock().map_err(|_| unverified())?.request(&method, Instant::now());
                        }
                        self.pending.insert(id);
                    }
                    CodexInbound::Response { id, .. } => {
                        if !self.approvals.answer(&id)? { continue; }
                        let mut work = self.work.lock().map_err(|_| unverified())?;
                        work.approval = !self.approvals.pending.is_empty();
                        work.request("answer", Instant::now());
                    }
                    CodexInbound::Notification { .. } => (),
                }
                self.server.write_line(line)?;
                continue;
            }
            match requests.try_recv() {
                Ok((reply, stop)) => {
                    let Ok(source) = self.verify() else { continue; };
                    if rendezvous::pending_data(input).map_err(|_| unverified())? { continue; }
                    if reply.send(source.readback.facts.clone()).is_ok() && stop.recv() == Ok(true) {
                        // No local requests are forwarded past the freeze. A
                        // provider-side change during owner persistence must
                        // invalidate the receipt before the client disconnects.
                        if self.verify()? != source { return Err(unverified()); }
                        return Ok(source);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => return Err(unverified()),
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
    }
}

fn reject_other_thread(id: &RequestId, method: &str, params: &Value, thread: &str) -> Option<Value> {
    let reopen = matches!(method, "thread/start" | "thread/resume" | "thread/fork" | "initialize");
    let other = params.get("threadId").is_some_and(|t| !t.is_null() && t != thread);
    (reopen || other).then(|| json!({
        "id": id.wire(),
        "error": {"code": -32600, "message": "This terminal is limited to the current Matou conversation."}
    }))
}

#[cfg(test)]
impl Terminal {
    pub(crate) fn offline(card_id: &str, run_id: String, pid: u32, root: &Path) -> Self {
        let spec = StartSpec {
            provider: ProviderId::Codex, generation: 1, card_id: card_id.into(), cwd: root.into(),
        };
        let (_, card) = CodexAdapter::managed(CodexLaunch::default(), spec, root.into());
        Self {
            card, run_id, pid, source: RestoreFacts::launch(ProviderId::Codex, "t".into(), None, None),
            ready: mpsc::channel().1, released: mpsc::channel().1, freeze: mpsc::channel().0,
            decision: mpsc::channel().0, live: Arc::new(AtomicBool::new(true)),
            work: Default::default(), persisted: None,
        }
    }

    pub(crate) fn offline_turn(&self, method: &str, params: Value) {
        let mut work = self.work.lock().unwrap();
        if method == "turn/start" { work.request(method, Instant::now()); }
        else { work.turn(&self.source.id, method, &params); }
    }

    pub(crate) fn offline_disconnect(&self) { self.live.store(false, Ordering::Release); }
}

#[test]
fn managed_work_completed_turn_accepts_late_submit_but_not_a_queued_one() {
    let mut work = TerminalWork { reserved: true, ..Default::default() };
    let now = Instant::now();
    let start = json!({"threadId":"t","turn":{"id":"a","status":"inProgress"}});
    let end = json!({"threadId":"t","turn":{"id":"a","status":"completed"}});
    work.pending_writes = 1;
    work.request("turn/start", now);
    work.turn("t", "turn/started", &start);
    assert_eq!(work.status(), Some("running"));
    work.turn("t", "turn/completed", &end);
    work.submit(now);
    assert!(!work.reserved, "a completed turn is idle but has history");
    assert_eq!(work.status(), Some("idle"));
    let next = now + Duration::from_secs(1);
    work.submit(next);
    work.turn("t", "turn/completed", &end);
    assert_eq!(work.status(), Some("running"));
    work.request("turn/start", next);
    work.turn("t", "turn/started", &json!({"threadId":"t","turn":{"id":"b"}}));
    work.turn("t", "turn/completed", &end);
    for bad in [json!({"threadId":"other","turn":{"id":"b","status":"completed"}}),
                json!({"threadId":"t","turn":{"id":"b","status":"inProgress"}})] {
        work.turn("t", "turn/completed", &bad);
        assert_eq!(work.status(), Some("running"));
    }
    work.approval = true;
    work.turn("t", "turn/completed", &json!({"threadId":"t","turn":{"id":"b","status":"interrupted"}}));
    assert_eq!(work.status(), Some("needs-input"));
    work.approval = false;
    assert_eq!(work.status(), Some("interrupted"));
}

#[test]
fn managed_work_two_submits_before_first_start_need_two_receipts() {
    let mut work = TerminalWork::default();
    let now = Instant::now();
    work.submit(now);
    work.submit(now);
    for id in ["a", "b"] {
        work.request("turn/start", now);
        work.turn("t", "turn/started", &json!({"threadId":"t","turn":{"id":id}}));
        work.turn("t", "turn/completed", &json!({"threadId":"t","turn":{"id":id,"status":"completed"}}));
        assert_eq!(work.idle(), id == "b");
    }
}

#[test]
fn managed_work_invalid_start_does_not_authorize_completion() {
    let mut work = TerminalWork::default();
    work.request("turn/start", Instant::now());
    let replay = json!({"threadId":"t","turn":{"id":"old","status":"completed"}});
    work.turn("t", "turn/started", &replay);
    work.turn("t", "turn/completed", &replay);
    assert!(!work.idle());
}

#[test]
fn managed_work_overlapping_starts_and_unmatched_completions_block_freeze() {
    let mut work = TerminalWork::default();
    for id in ["a", "b"] {
        work.turn("t", "turn/started", &json!({"threadId":"t","turn":{"id":id}}));
    }
    work.turn("t", "turn/completed", &json!({"threadId":"t","turn":{"id":"a","status":"completed"}}));
    assert!(!work.idle());
    work.request("turn/start", Instant::now());
    work.turn("t", "turn/completed", &json!({"threadId":"t","turn":{"id":"b","status":"completed"}}));
    assert!(!work.idle());
    work.turn("t", "turn/started", &json!({"threadId":"t","turn":{"id":"c"}}));
    work.turn("t", "turn/completed", &json!({"threadId":"t","turn":{"id":"c","status":"failed"}}));
    assert!(work.idle());
    assert_eq!(work.status(), Some("error"));
}

#[test]
fn terminal_rejects_reopening_without_dropping_current_turn() {
    let id = RequestId::Number(7);
    for method in ["thread/start", "thread/resume", "thread/fork", "initialize"] {
        let denied = reject_other_thread(&id, method, &json!({"threadId":"t"}), "t").unwrap();
        assert_eq!(denied["id"], 7);
        assert_eq!(denied["error"]["code"], -32600);
    }
    assert!(reject_other_thread(&id, "turn/start", &json!({"threadId":"other"}), "t").is_some());
    assert!(reject_other_thread(&id, "turn/start", &json!({"threadId":"t"}), "t").is_none());
}

#[test]
fn relay_preserves_native_request_notification_response_and_error_payloads() {
    for frame in [
        json!({"method":"item/commandExecution/requestApproval", "id":"native", "params":{"threadId":"t","items":[1,2]}}),
        json!({"method":"thread/settings/updated", "params":{"threadId":"t","threadSettings":{"effort":"high"}}}),
        json!({"id":3,"result":null}),
        json!({"id":"x","error":{"code":-1,"message":"busy","data":{"retry":true}}}),
    ] {
        let actual = envelope(&decode_inbound(&frame.to_string()).unwrap());
        assert_eq!(actual, frame);
    }
}

#[cfg(test)]
type Check<T> = Result<T, &'static str>;

#[cfg(test)]
impl ManagedCodex {
    pub(crate) fn isolated_seed(card_id: &str) -> Check<(tempfile::TempDir, Arc<Self>, RestoreFacts, String)> {
        let (mut launch, home, _) = crate::conversation::codex::process::isolated_launch();
        let root = home.path().to_owned();
        let cwd = root.join("workspace");
        std::fs::create_dir(&cwd).map_err(|_| "workspace")?;
        launch.env.remove(std::ffi::OsStr::new("PATH"));
        launch
            .env
            .insert("PATH".into(), home.path().as_os_str().to_owned());
        // No account or model request: use a disposable local provider. Otherwise the
        // unauthenticated native TUI stops at sign-in and never requests a resume.
        let config = toml::to_string(&json!({
            "check_for_update_on_startup":false, "model":"deepseek-chat",
            "model_provider":"local-only", "model_providers":{"local-only":{
                "name":"Local test", "env_key":"EXAMPLE_API_KEY", "base_url":"http://127.0.0.1:1/v1", "wire_api":"responses"
            }},
            "model_reasoning_effort":"medium", "sandbox_mode":"read-only",
            "approval_policy":"on-request", "analytics":{"enabled":false},
            "projects":{(cwd.to_str().ok_or("home")?):{"trust_level":"trusted"}}
        })).map_err(|_|"config")?;
        std::fs::write(home.path().join("config.toml"), config).map_err(|_| "config")?;
        launch.env.insert("EXAMPLE_API_KEY".into(), "synthetic".into());
        let spec = StartSpec { provider: ProviderId::Codex, card_id: card_id.into(), generation: 0, cwd };
        let (mut client, card) = CodexAdapter::managed(launch, spec.clone(), root);
        client.set_generation(7);
        let id = client.start(StartSpec { generation: 7, ..spec }).map_err(|_| "start")?;
        let marker = uuid::Uuid::new_v4().to_string();
        client.rpc("thread/inject_items", json!({"threadId":id,"items":[{
            "type":"message","role":"user","content":[{"type":"input_text","text":marker}]
        }]}), Duration::from_secs(3), "seed_timeout").map_err(|_| "seed")?;
        let before = client.preflight_detach().ok_or("probe")?;
        assert!(card.prepared(7, &id) && !card.prepared(8, &id));
        assert!(card.terminal_launch(&before).is_none());
        client.shutdown().map_err(|_| "release")?;
        Ok((home, card, before, marker))
    }
}

#[test]
#[ignore = "requires isolated native CLI, empty test root and network isolation"]
fn managed_native_rollback_rechecks_after_failed_initialize() -> Check<()> {
    let (_home, card, before, _) = ManagedCodex::isolated_seed("rollback")?;
    let spent = card.state.lock().unwrap().prepared.take().ok_or("endpoint")?;
    let old_address = spent.address().to_owned();
    drop(spent);
    let mut target = CodexAdapter::attach_card(card.clone());
    target.set_generation(8);
    target.process = Some(target.open_client(Some(&before.id)).map_err(|_| "attach")?);
    assert!(!card.prepare_rollback(&before));
    // Abort before initialization. Only the actual proxy shutdown may permit
    // a new read-only check; it must not restore the old admission receipt.
    target.shutdown().map_err(|_| "close target")?;
    assert!(!card.released(&before) && card.terminal_launch(&before).is_none());
    assert!(card.prepare_rollback(&before));
    let plan = card.terminal_launch(&before).ok_or("fresh endpoint")?;
    assert!(plan.argv[2] != old_address);
    assert!(plan.argv[3] == before.id);
    Ok(())
}

#[test]
#[ignore = "requires offline sandbox, MATOU_TEST_CODEX_NATIVE and empty MATOU_TEST_CODEX_ROOT on Windows"]
fn managed_native_terminal_roundtrip_no_keys() -> Check<()> {
    use std::{io, thread};
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    let (_home, card, before, marker) = ManagedCodex::isolated_seed("isolated")?;
    let id = before.id.clone();
    let plan = card.terminal_launch(&before).ok_or("plan")?;
    let mut cmd = CommandBuilder::new(&plan.executable);
    cmd.cwd(plan.cwd);
    cmd.env_clear();
    for (k,v) in plan.env { cmd.env(k,v); }
    cmd.env("TERM", "xterm-256color");
    cmd.args(plan.argv);
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 32,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|_| "pty")?;
    let mut drain = pair.master.try_clone_reader().map_err(|_| "drain")?;
    let mut terminal = pair.master.take_writer().map_err(|_| "pty output")?;
    let drain = thread::Builder::new()
        .spawn(move || {
            // A headless PTY has no emulator to answer the cursor-position query.
            // Respond only to DSR, never with a keystroke or command.
            let mut buf = [0u8; 4096];
            let mut matched = 0;
            while let Ok(n) = io::Read::read(&mut drain, &mut buf) {
                if n == 0 { break; }
                for &byte in &buf[..n] {
                    if byte == b"\x1b[6n"[matched] { matched += 1; }
                    else { matched = usize::from(byte == 27); }
                    if matched == 4 {
                        matched = 0;
                        let _ = io::Write::write_all(&mut terminal, b"\x1b[1;1R");
                    }
                }
            }
        })
        .map_err(|_| "drain")?;
    let mut child = pair.slave.spawn_command(cmd).map_err(|_| "spawn")?;
    drop(pair.slave);
    let outcome = (|| {
        let terminal = card.connect_terminal(child.process_id().ok_or("pid")?, "test".into(), before.clone()).map_err(|_| "connect")?;
        let actual = terminal.ready.recv_timeout(Duration::from_secs(25)).map_err(|_| "no verified response")?;
        assert_eq!(actual, before);
        terminal.admit(true);
        assert!(!card.released(&before));
        assert!(card.connect_terminal(1, "other".into(), before.clone()).is_err());
        let limit = Instant::now() + Duration::from_secs(8);
        loop {
            if child.try_wait().map_err(|_| "status")?.is_some() { return Err("early exit"); }
            let (reply, decision) = terminal.freeze().ok_or("relay disconnected")?;
            if let Ok(last) = reply.recv_timeout(Duration::from_secs(5)) {
                assert_eq!(last, before);
                decision.send(true).map_err(|_| "freeze")?;
                return Ok(terminal);
            }
            if Instant::now() >= limit { return Err("busy"); }
            thread::sleep(Duration::from_millis(50));
        }
    })();
    // Disposable, never interactive. Stop the TUI before releasing its sole upstream.
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_secs(3);
    while child.try_wait().map_err(|_| "exit")?.is_none() {
        if Instant::now() >= deadline {
            return Err("exit timeout");
        }
        thread::sleep(Duration::from_millis(10));
    }
    drop(pair.master);
    while !drain.is_finished() {
        if Instant::now() >= deadline {
            return Err("drain timeout");
        }
        thread::sleep(Duration::from_millis(10));
    }
    drain.join().map_err(|_| "drain panic")?;
    let terminal = outcome?;
    assert!(terminal.released.recv_timeout(Duration::from_secs(5)).map_err(|_| "relay release")?);
    assert!(card.released(&before));
    let mut next = CodexAdapter::attach_card(card);
    next.set_generation(8);
    assert_eq!(next.resume(id.clone()).map_err(|_| "reattach")?, id);
    assert_eq!(next.restore_facts(), Some(before));
    let history = next.rpc("thread/read", json!({"threadId":id,"includeTurns":true}), Duration::from_secs(3), "read_timeout").map_err(|_| "history")?;
    // thread/inject_items writes a model-input item, not a completed turn.
    // Match the marker in the returned thread's own disposable rollout and
    // independently ensure that reconnecting did not submit a user turn.
    assert!(history["thread"]["id"] == id);
    assert_eq!(history["thread"]["turns"], json!([]));
    let path = Path::new(history["thread"]["path"].as_str().ok_or("rollout path")?)
        .canonicalize().map_err(|_| "rollout path")?;
    let home = _home.path().canonicalize().map_err(|_| "test home")?;
    if !path.starts_with(&home) || path.extension() != Some(std::ffi::OsStr::new("jsonl")) {
        return Err("rollout outside isolated home");
    }
    let rollout = std::fs::read_to_string(path).map_err(|_| "isolated rollout")?;
    assert_eq!(rollout.matches(&marker).count(), 1);
    next.shutdown().map_err(|_| "close")
}
