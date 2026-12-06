use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use super::{
    Adapter, AdapterError, ApprovalDecision, ControllerError, ConversationEvent, EngineState,
    EventEnvelope, EventMeta, ProviderId, QuestionAnswer, RequestOutcome, SendInput, SendReceipt,
    StartSpec, SwitchTarget, controller::SessionController,
};

const POLL_WAIT: Duration = Duration::from_millis(50);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum WorkerCommand {
    Start(StartSpec),
    Send(SendInput),
    AnswerApproval {
        meta: EventMeta,
        request_id: String,
        decision: ApprovalDecision,
    },
    AnswerQuestion {
        meta: EventMeta,
        request_id: String,
        answers: Vec<QuestionAnswer>,
    },
    CancelQuestion {
        meta: EventMeta,
        request_id: String,
    },
    Stop,
    Switch(SwitchTarget),
    Shutdown,
    Poll,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WorkerEvent {
    Envelope(EventEnvelope),
    State(EngineState),
    Receipt(SendReceipt),
    Error(ControllerError),
}

enum WorkerRequest {
    Local(WorkerCommand),
    CheckedSend {
        generation: u64,
        command: WorkerCommand,
        reply: Sender<Result<SendReceipt, ControllerError>>,
    },
}

pub struct WorkerHandle {
    commands: Sender<WorkerRequest>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl WorkerHandle {
    pub fn send_command(&self, command: WorkerCommand) -> Result<(), ControllerError> {
        self.commands
            .send(WorkerRequest::Local(command))
            .map_err(|_| ControllerError::WorkerGone)
    }

    pub(crate) fn send_checked(
        &self,
        generation: u64,
        input: SendInput,
    ) -> Result<Receiver<Result<SendReceipt, ControllerError>>, ControllerError> {
        let (reply, result) = mpsc::channel();
        self.commands
            .send(WorkerRequest::CheckedSend {
                generation,
                command: WorkerCommand::Send(input),
                reply,
            })
            .map_err(|_| ControllerError::WorkerGone)?;
        Ok(result)
    }

    pub fn shutdown(&self) -> Result<(), ControllerError> {
        let mut slot = self.thread.lock().unwrap();
        let thread = slot.take().ok_or(ControllerError::WorkerGone)?;
        let sent = self.send_command(WorkerCommand::Shutdown);
        thread.join().map_err(|_| ControllerError::WorkerGone)?;
        sent
    }
}

pub struct ConversationWorker {
    controller: SessionController,
    commands: Receiver<WorkerRequest>,
    events: Sender<WorkerEvent>,
    card: Arc<CardOwner>,
    published_state: Option<EngineState>,
    stop: Option<PendingStop>,
    closing: bool,
}

impl ConversationWorker {
    pub fn spawn(
        card_id: String,
        provider: ProviderId,
        adapter: Box<dyn Adapter>,
    ) -> (WorkerHandle, Receiver<WorkerEvent>) {
        let (command_tx, commands) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();

        let result = if let Some(card) = CardOwner::claim(&card_id) {
            let worker = Self {
                controller: SessionController::new(card_id, provider, adapter),
                commands,
                events: event_tx.clone(),
                card: Arc::new(card),
                published_state: None,
                stop: None,
                closing: false,
            };
            thread::Builder::new()
                .name("matou-conversation".into())
                .spawn(move || worker.run())
                .map_err(|error| ControllerError::WorkerStartFailed(error.to_string()))
        } else {
            drop(commands);
            Err(ControllerError::CardAlreadyOwned)
        };

        let thread = match result {
            Ok(thread) => Some(thread),
            Err(error) => {
                let _ = event_tx.send(WorkerEvent::Error(error));
                None
            }
        };
        (
            WorkerHandle {
                commands: command_tx,
                thread: Mutex::new(thread),
            },
            events,
        )
    }

    fn run(mut self) {
        self.publish_state();
        loop {
            self.advance_stop(false);
            if self.closing {
                if matches!(
                    self.controller.state(),
                    EngineState::Starting | EngineState::Ready { .. }
                ) {
                    self.begin_stop();
                }
                if self.stop.as_ref().is_none_or(|stop| stop.timed_out) {
                    break;
                }
                self.advance_stop(true);
                continue;
            }

            match self.commands.try_recv() {
                Ok(command) => self.dispatch_request(command),
                Err(TryRecvError::Disconnected) => self.close(),
                Err(TryRecvError::Empty) if self.controller.can_poll() => {
                    let deadline = Instant::now() + POLL_WAIT;
                    if !self.poll(POLL_WAIT) && !self.closing {
                        self.wait_for_command(deadline.saturating_duration_since(Instant::now()));
                    }
                }
                Err(TryRecvError::Empty) if self.stop.is_some() => {
                    self.wait_for_command(self.command_wait());
                }
                Err(TryRecvError::Empty) => match self.commands.recv() {
                    Ok(command) => self.dispatch_request(command),
                    Err(_) => self.close(),
                },
            }
        }
    }

    fn dispatch_request(&mut self, request: WorkerRequest) {
        match request {
            WorkerRequest::Local(command) => self.dispatch(command),
            WorkerRequest::CheckedSend {
                generation,
                command: WorkerCommand::Send(input),
                reply,
            } => {
                // A permission request can arrive after the owner last saw a
                // ready state. Drain provider events before admitting the write.
                if self.controller.can_poll() {
                    self.poll(Duration::ZERO);
                }
                let state = *self.controller.state();
                let result = if generation != self.controller.generation() {
                    Err(ControllerError::StaleGeneration)
                } else if !matches!(
                    state,
                    EngineState::Ready {
                        waiting: false,
                        root_running: false,
                        ..
                    }
                ) {
                    Err(ControllerError::NotReady(state))
                } else {
                    self.controller.send(input)
                };
                let _ = reply.send(result);
                self.publish_state();
            }
            WorkerRequest::CheckedSend { .. } => {
                unreachable!("only Send is dispatched as a checked write")
            }
        }
    }

    fn dispatch(&mut self, command: WorkerCommand) {
        let result = match command {
            WorkerCommand::Start(spec) => self.controller.start(spec),
            WorkerCommand::Send(input) => match self.controller.send(input) {
                Ok(receipt) => {
                    self.publish(WorkerEvent::Receipt(receipt));
                    Ok(())
                }
                Err(error) => Err(error),
            },
            WorkerCommand::AnswerApproval {
                meta,
                request_id,
                decision,
            } => {
                let outcome = if decision == ApprovalDecision::Cancel {
                    RequestOutcome::Cancelled
                } else {
                    RequestOutcome::Answered
                };
                let result = self
                    .controller
                    .answer_approval(&meta, &request_id, decision);
                self.publish_answer(meta, request_id, &result, outcome, true);
                result
            }
            WorkerCommand::AnswerQuestion {
                meta,
                request_id,
                answers,
            } => {
                let result = self.controller.answer_question(&meta, &request_id, answers);
                self.publish_answer(meta, request_id, &result, RequestOutcome::Answered, true);
                result
            }
            WorkerCommand::CancelQuestion { meta, request_id } => {
                let result = self.controller.cancel_question(&meta, &request_id);
                self.publish_answer(meta, request_id, &result, RequestOutcome::Cancelled, false);
                result
            }
            WorkerCommand::Stop => {
                self.begin_stop();
                return;
            }
            WorkerCommand::Switch(target) => self.controller.set_mode(target),
            WorkerCommand::Shutdown => {
                self.close();
                return;
            }
            WorkerCommand::Poll => {
                self.poll(POLL_WAIT);
                return;
            }
        };
        if let Err(error) = result {
            self.publish(WorkerEvent::Error(error));
        }
        self.publish_state();
        // A busy command queue must still let the provider's events through.
        if !self.closing && self.controller.can_poll() {
            self.poll(Duration::ZERO);
        }
    }

    fn publish_answer(
        &mut self,
        meta: EventMeta,
        request_id: String,
        result: &Result<(), ControllerError>,
        outcome: RequestOutcome,
        uncertain_on_error: bool,
    ) {
        match result {
            Ok(()) => self.publish_resolution(meta, request_id, outcome),
            Err(ControllerError::Adapter(_)) if uncertain_on_error => {
                self.publish_resolution(meta, request_id, RequestOutcome::DeliveryUnknown)
            }
            _ => {}
        }
    }

    fn publish_resolution(&mut self, meta: EventMeta, request_id: String, outcome: RequestOutcome) {
        // This update belongs to the original request and retains its source identity.
        // It does not consume a sequence number from the adapter's event stream.
        self.publish(WorkerEvent::Envelope(EventEnvelope {
            meta,
            event: ConversationEvent::RequestResolved {
                request_id,
                outcome,
            },
        }));
    }

    fn wait_for_command(&mut self, timeout: Duration) {
        match self.commands.recv_timeout(timeout) {
            Ok(command) => self.dispatch_request(command),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => self.close(),
        }
    }

    fn poll(&mut self, timeout: Duration) -> bool {
        match self.controller.poll(timeout) {
            Ok(envelopes) => {
                let had_events = !envelopes.is_empty();
                for envelope in envelopes {
                    self.publish(WorkerEvent::Envelope(envelope));
                }
                self.publish_state();
                had_events
            }
            Err(error) => {
                self.publish(WorkerEvent::Error(error));
                self.begin_stop();
                false
            }
        }
    }

    fn begin_stop(&mut self) {
        if self.stop.is_some() || *self.controller.state() == EngineState::Stopped {
            return;
        }
        let pending = self.controller.pending_requests();
        let mut adapter = match self.controller.stop() {
            Ok(adapter) => adapter,
            Err(error) => {
                self.publish(WorkerEvent::Error(error));
                return;
            }
        };
        for (request_id, meta) in pending {
            self.publish_resolution(meta, request_id, RequestOutcome::Expired);
        }
        self.publish_state();

        let (completion_tx, completion) = mpsc::channel();
        let deadline = Instant::now() + STOP_TIMEOUT;
        // Only the adapter is moved. The worker remains the sole owner of session state.
        let card = Arc::clone(&self.card);
        let cleanup = thread::Builder::new()
            .name("matou-conversation-stop".into())
            .spawn(move || {
                let interrupt = adapter.interrupt();
                let shutdown = adapter.shutdown();
                let _ = completion_tx.send(StopResult {
                    adapter,
                    interrupt,
                    shutdown,
                    finished: Instant::now(),
                    _card: card,
                });
            });
        match cleanup {
            Ok(_) => {
                self.stop = Some(PendingStop {
                    completion,
                    deadline,
                    timed_out: false,
                });
            }
            Err(error) => {
                self.controller.miss_stop_deadline();
                self.publish_state();
                self.publish(WorkerEvent::Error(ControllerError::WorkerStartFailed(
                    error.to_string(),
                )));
            }
        }
    }

    fn advance_stop(&mut self, wait: bool) {
        let Some(stop) = &mut self.stop else {
            return;
        };
        let remaining = stop.deadline.saturating_duration_since(Instant::now());
        let result = stop
            .completion
            .recv_timeout(if wait { remaining } else { Duration::ZERO });
        let timed_out = match &result {
            Ok(result) => result.finished > stop.deadline || result.shutdown.is_err(),
            Err(mpsc::RecvTimeoutError::Disconnected) => true,
            Err(mpsc::RecvTimeoutError::Timeout) => Instant::now() >= stop.deadline,
        };
        if timed_out && !stop.timed_out {
            stop.timed_out = true;
            self.controller.miss_stop_deadline();
            self.publish_state();
        }
        match result {
            Ok(result) => {
                self.stop = None;
                self.controller.restore_adapter(result.adapter);
                if result.shutdown.is_ok() {
                    self.controller.confirm_stop();
                    self.publish_state();
                }
                for error in [result.interrupt, result.shutdown]
                    .into_iter()
                    .filter_map(Result::err)
                {
                    self.publish(WorkerEvent::Error(error.into()));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => self.stop = None,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }

    fn close(&mut self) {
        self.closing = true;
        self.begin_stop();
    }

    fn command_wait(&self) -> Duration {
        match &self.stop {
            Some(stop) if !stop.timed_out => {
                POLL_WAIT.min(stop.deadline.saturating_duration_since(Instant::now()))
            }
            _ => POLL_WAIT,
        }
    }

    fn publish_state(&mut self) {
        let state = *self.controller.state();
        if self.published_state != Some(state) {
            self.published_state = Some(state);
            self.publish(WorkerEvent::State(state));
        }
    }

    fn publish(&mut self, event: WorkerEvent) {
        if self.events.send(event).is_err() {
            self.closing = true;
        }
    }
}

struct PendingStop {
    completion: Receiver<StopResult>,
    deadline: Instant,
    timed_out: bool,
}

struct StopResult {
    adapter: Box<dyn Adapter>,
    interrupt: Result<(), AdapterError>,
    shutdown: Result<(), AdapterError>,
    finished: Instant,
    _card: Arc<CardOwner>,
}

static ACTIVE_CARDS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

struct CardOwner(String);

impl CardOwner {
    fn claim(card_id: &str) -> Option<Self> {
        let cards = ACTIVE_CARDS.get_or_init(Mutex::default);
        cards
            .lock()
            .unwrap()
            .insert(card_id.to_owned())
            .then(|| Self(card_id.to_owned()))
    }
}

impl Drop for CardOwner {
    fn drop(&mut self) {
        ACTIVE_CARDS.get().unwrap().lock().unwrap().remove(&self.0);
    }
}
