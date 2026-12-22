use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    io::{self, Read},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use encoding_rs::UTF_8;
#[cfg(unix)]
use matou_native_core::pty::ForegroundProcessGroup;
use matou_native_core::{
    durability::{
        DEFAULT_MAX_RETAINED_BYTES, Event as GateEvent, ExecutionPauser, Gate, PendingFrame, State,
    },
    journal::{Frame, Record, SegmentJournal, visit_frames},
    pty::{LaunchProfile, ProcessExit, PtyProcess},
    shell_history::Collector,
};
use matou_native_terminal::{
    GridSelection, InputModes, MouseEncoding, MouseProtocol, Screen, SelectionAction, Terminal,
    TerminalOptions, Theme,
};
use serde::Serialize;

use crate::{
    SessionEvent, SessionOptions, StorageFaultCode,
    checkpoint_sync::{CapturedCheckpoint, CheckpointSync},
    flow::{
        BATCH_DELAY, CREDIT_HIGH_WATERMARK_BYTES, CREDIT_LOW_WATERMARK_BYTES, CreditWindow,
        MAX_CODE_UNITS, OutputBatcher, Utf8Decoder,
    },
    search::{SearchRequest, SearchResult, SessionSearch},
    transcript_backfill::TerminalBackfill,
};

const READ_BYTES: usize = 8 * 1024;
const READ_QUEUE: usize = 128;
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InputOrigin {
    User,
    Agent,
    System,
    /// A recognized startup prompt, never a submitted chat turn.
    StartupConfirmation,
    /// Navigation inside a verified Claude picker, never chat input.
    PickerControl,
    /// Native `/model ...` command for official Antigravity/Codex in-place switching.
    OfficialModelCommand,
}

#[derive(Debug, Serialize)]
pub struct PendingInput {
    pub(crate) text: String,
    pub(crate) origin: InputOrigin,
    pub(crate) reliable: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
    #[serde(skip)]
    pub(crate) char_count: usize,
}

#[derive(Clone, Copy)]
pub enum InputMode {
    Auto,
    Append,
    Replace,
}

pub enum ControlInputCheck {
    None,
    Prepare(InputMode),
    Submit(u64),
}

#[derive(Debug)]
pub(crate) enum InputConflict {
    User(PendingInput),
    Unreliable(PendingInput),
    Changed,
}

impl std::fmt::Display for InputConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::User(_) => "user has pending terminal input",
            Self::Unreliable(_) => "pending terminal input cannot be cleared reliably",
            Self::Changed => "terminal input changed before submission",
        })
    }
}

impl std::error::Error for InputConflict {}

const MAX_PENDING_INPUT_BYTES: usize = 4096;

#[derive(Default)]
struct InputLine {
    preview: VecDeque<char>,
    preview_bytes: usize,
    char_count: usize,
    user: bool,
    uncertain: bool,
    decoder: Utf8Decoder,
    revision: u64,
}

impl InputLine {
    fn observe_write(&mut self, bytes: &[u8], origin: InputOrigin, terminal: &Terminal) {
        // A TUI can enable mouse tracking before the user has touched the
        // keyboard. Only skip one complete report in the negotiated mode.
        // A click inside an existing line may reposition its caret, so keep
        // the conservative erase/replace checks in that case.
        if origin == InputOrigin::User
            && let Some(code) = sgr_mouse_code(bytes)
            && (self.char_count == 0 || code & 32 != 0)
            && terminal.input_modes().is_ok_and(|modes| {
                modes.mouse_protocol != MouseProtocol::None
                    && modes.mouse_encoding != MouseEncoding::Default
            })
        {
            return;
        }
        self.observe(bytes, origin);
    }

    fn observe(&mut self, bytes: &[u8], origin: InputOrigin) {
        if bytes.is_empty() {
            return;
        }
        self.revision += 1;
        for chunk in self.decoder.complete_bytes(bytes).utf8_chunks() {
            for ch in chunk.valid().chars() {
                self.observe_char(ch, origin);
            }
            if !chunk.invalid().is_empty() {
                self.mark_uncertain(origin);
            }
        }
        self.user |= self.decoder.has_pending() && origin == InputOrigin::User;
    }

    fn observe_char(&mut self, ch: char, origin: InputOrigin) {
        if matches!(ch, '\r' | '\n' | '\x03' | '\x15') {
            self.preview.clear();
            self.preview_bytes = 0;
            self.char_count = 0;
            self.user = false;
            self.uncertain = false;
            return;
        }
        self.user |= origin == InputOrigin::User;
        if self.uncertain {
            return;
        }
        match ch {
            '\x08' | '\x7f' => {
                self.char_count = self.char_count.saturating_sub(1);
                if let Some(ch) = self.preview.pop_back() {
                    self.preview_bytes -= ch.len_utf8();
                }
                if self.char_count == 0 {
                    self.user = false;
                }
            }
            ch if !ch.is_control() => {
                self.char_count += 1;
                self.preview.push_back(ch);
                self.preview_bytes += ch.len_utf8();
                while self.preview_bytes > MAX_PENDING_INPUT_BYTES {
                    self.preview_bytes -= self.preview.pop_front().unwrap().len_utf8();
                }
            }
            _ => self.mark_uncertain(origin),
        }
    }

    fn mark_uncertain(&mut self, origin: InputOrigin) {
        self.uncertain = true;
        self.user |= origin == InputOrigin::User;
    }

    fn snapshot(&self) -> Option<PendingInput> {
        let reliable = !self.uncertain && !self.decoder.has_pending();
        (self.char_count != 0 || !reliable).then(|| PendingInput {
            text: self.preview.iter().collect(),
            origin: if self.user {
                InputOrigin::User
            } else {
                InputOrigin::Agent
            },
            reliable,
            truncated: self.char_count > self.preview.len(),
            char_count: self.char_count,
        })
    }

    fn erase_count(&self, mode: InputMode) -> Result<usize> {
        if matches!(mode, InputMode::Append) {
            return Ok(0);
        }
        let Some(pending) = self.snapshot() else {
            return Ok(0);
        };
        if !pending.reliable {
            return Err(InputConflict::Unreliable(pending).into());
        }
        if matches!(mode, InputMode::Auto) && pending.origin == InputOrigin::User {
            return Err(InputConflict::User(pending).into());
        }
        Ok(pending.char_count)
    }
}

fn sgr_mouse_code(bytes: &[u8]) -> Option<u8> {
    let [0x1b, b'[', b'<', fields @ .., b'M' | b'm'] = bytes else {
        return None;
    };
    let mut parts = fields.split(|b| *b == b';');
    let code = parts.next()?;
    for number in [code, parts.next()?, parts.next()?] {
        if number.is_empty() || !number.iter().all(u8::is_ascii_digit) {
            return None;
        }
    }
    if parts.next().is_some() {
        return None;
    }
    std::str::from_utf8(code).ok()?.parse().ok()
}

#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct PtyShutdownIncomplete;

#[cfg(unix)]
impl std::fmt::Display for PtyShutdownIncomplete {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("could not confirm that the Shell and its PTY foreground group exited")
    }
}

#[cfg(unix)]
impl std::error::Error for PtyShutdownIncomplete {}

enum ReaderEvent {
    Data(Vec<u8>),
    Eof,
    Error(io::Error),
    Wake,
}

/// A cross-thread wake for the session owner. It carries no terminal state.
#[derive(Clone)]
pub struct SessionWaker(mpsc::SyncSender<ReaderEvent>);

impl SessionWaker {
    pub fn wake(&self) {
        let _ = self.0.try_send(ReaderEvent::Wake);
    }
}

#[derive(Default)]
struct ReadControl {
    state: Mutex<ReadState>,
    changed: Condvar,
}

#[derive(Default)]
struct ReadState {
    paused: bool,
    stopped: bool,
}

impl ReadControl {
    fn wait_to_read(&self) -> bool {
        let state = self.state.lock().unwrap();
        let state = self
            .changed
            .wait_while(state, |state| state.paused && !state.stopped)
            .unwrap();
        !state.stopped
    }

    fn pause(&self, paused: bool) {
        self.state.lock().unwrap().paused = paused;
        if !paused {
            self.changed.notify_all();
        }
    }

    fn stop(&self) {
        self.state.lock().unwrap().stopped = true;
        self.changed.notify_all();
    }
}

fn start_reader(
    mut reader: Box<dyn Read + Send>,
    control: Arc<ReadControl>,
) -> Result<(mpsc::Receiver<ReaderEvent>, SessionWaker)> {
    let (send, receive) = mpsc::sync_channel(READ_QUEUE);
    let wake = SessionWaker(send.clone());
    thread::Builder::new()
        .name("matou-shell-read".into())
        .spawn(move || {
            let mut buffer = [0; READ_BYTES];
            while control.wait_to_read() {
                let event = match reader.read(&mut buffer) {
                    Ok(0) => ReaderEvent::Eof,
                    Ok(count) => ReaderEvent::Data(buffer[..count].to_vec()),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => ReaderEvent::Error(error),
                };
                let finished = !matches!(event, ReaderEvent::Data(_));
                if send.send(event).is_err() || finished {
                    break;
                }
            }
        })
        .context("start Shell PTY reader")?;
    Ok((receive, wake))
}

#[derive(Default)]
struct PauseReasons {
    durability: bool,
    egress: bool,
}

struct Pauser<'a> {
    reasons: &'a mut PauseReasons,
    control: &'a ReadControl,
    process: Option<&'a PtyProcess>,
    diagnostics: &'a mut Vec<SessionEvent>,
}

impl Pauser<'_> {
    fn change(&mut self, durability: bool, frozen: bool) -> Result<()> {
        let was_paused = self.reasons.durability || self.reasons.egress;
        let (reason, other) = if durability {
            (&mut self.reasons.durability, self.reasons.egress)
        } else {
            (&mut self.reasons.egress, self.reasons.durability)
        };
        if *reason == frozen {
            return Ok(());
        }
        if !was_paused && frozen {
            self.control.pause(true);
            // Keep read admission stopped even if an OS process-control operation fails.
            *reason = frozen;
            if let Some(process) = self.process {
                process.pause_execution()?;
            }
        } else if was_paused && !other && !frozen {
            if let Some(process) = self.process {
                process.resume_execution()?;
            }
            self.control.pause(false);
        }
        *reason = frozen;
        Ok(())
    }
}

impl ExecutionPauser for Pauser<'_> {
    fn pause(&mut self) -> Result<()> {
        let result = self.change(true, true);
        if let Err(error) = &result {
            self.diagnostics
                .push(diagnostic(format!("pause Shell for storage: {error:#}")));
        }
        result
    }

    fn resume(&mut self) -> Result<()> {
        let result = self.change(true, false);
        if let Err(error) = &result {
            self.diagnostics
                .push(diagnostic(format!("resume Shell after storage: {error:#}")));
        }
        result
    }
}

struct Delivery {
    credit: CreditWindow,
    replay_from: Option<u64>,
}

impl Delivery {
    fn output(
        &mut self,
        events: &mut Vec<SessionEvent>,
        sequence: u64,
        data: Vec<u8>,
    ) -> Result<()> {
        self.credit.record_sent(sequence, data.len())?;
        events.push(SessionEvent::Output { sequence, data });
        Ok(())
    }

    fn publish_output(
        &mut self,
        events: &mut Vec<SessionEvent>,
        sequence: u64,
        data: &[u8],
    ) -> Result<()> {
        if self.credit.is_paused() || self.replay_from.is_some() {
            self.replay_from.get_or_insert(sequence);
        } else {
            self.output(events, sequence, data.to_vec())?;
        }
        Ok(())
    }

    fn publish_exit(&mut self, events: &mut Vec<SessionEvent>, sequence: u64, status: ProcessExit) {
        if self.credit.is_paused() || self.replay_from.is_some() {
            self.replay_from.get_or_insert(sequence);
        } else {
            events.push(SessionEvent::Exited { sequence, status });
        }
    }
}

/// Owns the live terminal state on its caller's thread. Raw reads use one bounded worker.
pub struct Session {
    data_root: PathBuf,
    session_id: String,
    journal: SegmentJournal,
    checkpoint: Option<CheckpointSync>,
    screen_epoch: u64,
    gate: Gate,
    protocol_terminal: Terminal,
    display_terminal: Terminal,
    search: SessionSearch,
    visible_screen: Screen,
    geometry: (u16, u16, u32, u32),
    display_grid: (u16, u16),
    process: Option<PtyProcess>,
    pid: u32,
    reader: Option<mpsc::Receiver<ReaderEvent>>,
    waker: SessionWaker,
    read_control: Arc<ReadControl>,
    pauses: PauseReasons,
    child_exit: Option<ProcessExit>,
    child_exit_observed_at: Option<Instant>,
    reader_finished: bool,
    decoder: Utf8Decoder,
    input_line: InputLine,
    batcher: OutputBatcher,
    collector: Option<Collector>,
    delivery: Delivery,
    events: Vec<SessionEvent>,
    recovery_history_gap: Option<crate::history::HistoryGapCode>,
    conversation_backfill_status: matou_native_runtime::conversation::switching::BackfillStatus,
    ended_after_storage_fault: bool,
    exit_enqueued: bool,
    disposed: bool,
    closed: bool,
}

impl Session {
    pub fn launch(options: SessionOptions) -> Result<Self> {
        Self::launch_with_backfill(options, None)
    }

    pub(crate) fn launch_with_backfill(
        mut options: SessionOptions,
        backfill: Option<TerminalBackfill>,
    ) -> Result<Self> {
        let checkpoint = CheckpointSync::for_session(&options);
        let mut journal = SegmentJournal::open(
            &options.launch.data_root,
            &options.session_id,
            std::mem::take(&mut options.journal),
        )?;
        let batcher = OutputBatcher::new(BATCH_DELAY, MAX_CODE_UNITS)?;
        let credit = CreditWindow::new(CREDIT_HIGH_WATERMARK_BYTES, CREDIT_LOW_WATERMARK_BYTES)?;
        let geometry = (
            options.terminal.cols,
            options.terminal.rows,
            options.terminal.cell_width_px,
            options.terminal.cell_height_px,
        );
        ensure!(
            (geometry.0, geometry.1) == (options.launch.cols, options.launch.rows),
            "initial Shell PTY and terminal geometry differ"
        );
        let mut recovery_diagnostic = None;
        use matou_native_runtime::conversation::switching::BackfillStatus;
        let mut conversation_backfill_status = BackfillStatus::NotNeeded;
        let mut recovery_history_gap = None;
        let mut screen_epoch = 0;
        let mut terminals = if options.launch.profile != LaunchProfile::Shell {
            let (mut terminals, mut has_history, resized) = if journal.last_sequence() > 0 {
                let recovered = recover_screen(&options, &journal)?;
                recovery_diagnostic = recovered.diagnostic;
                recovery_history_gap = recovered.history_gap;
                screen_epoch = recovered.screen_epoch;
                (
                    recovered.terminals,
                    recovered.has_history,
                    recovered.resized,
                )
            } else {
                (
                    [
                        Terminal::new(options.terminal)?,
                        Terminal::new(options.terminal)?,
                    ],
                    false,
                    false,
                )
            };
            if resized {
                journal
                    .append(&Record {
                        timestamp: unix_millis(),
                        frame: Frame::Resize {
                            sequence: journal.last_sequence() + 1,
                            cols: geometry.0.into(),
                            rows: geometry.1.into(),
                        },
                    })
                    .context("persist terminal startup resize")?;
            }
            let needs_backfill = backfill.is_none()
                && options.launch.profile == LaunchProfile::ClaudeCode
                && terminals[1]
                    .screen()
                    .map(|screen| {
                        screen.history_lines
                            < crate::transcript_backfill::MIN_EXISTING_HISTORY_LINES
                    })
                    .unwrap_or(false);
            if needs_backfill
                && let Some(path) = options
                    .screen_recovery
                    .as_ref()
                    .and_then(|recovery| recovery.transcript_path.as_deref())
                && let Some(backfill) = crate::transcript_backfill::format_claude_transcript(path)
            {
                feed_recovered(&mut terminals, &backfill);
                journal
                    .append(&Record {
                        timestamp: unix_millis(),
                        frame: Frame::Output {
                            sequence: journal.last_sequence() + 1,
                            data: backfill,
                        },
                    })
                    .context("persist transcript history backfill")?;
                has_history = true;
            }
            if has_history {
                let data = terminal_run_boundary(geometry.1);
                feed_recovered(&mut terminals, &data);
                journal
                    .append(&Record {
                        timestamp: unix_millis(),
                        frame: Frame::Output {
                            sequence: journal.last_sequence() + 1,
                            data,
                        },
                    })
                    .context("persist terminal run boundary")?;
            }
            if resized || has_history {
                journal.flush().context("flush terminal startup frames")?;
            }
            terminals
        } else {
            let mut terminals = [
                Terminal::new(options.terminal)?,
                Terminal::new(options.terminal)?,
            ];
            // D01 display history is seeded without replaying its side effects.
            feed_recovered(&mut terminals, &options.restored_history);
            terminals
        };
        if let Some(backfill) = backfill {
            use crate::history::HistoryGapCode;
            use matou_native_runtime::conversation::history::HistoryGapKind;

            if let Some(gap) = backfill.gap {
                recovery_history_gap.get_or_insert(match gap {
                    HistoryGapKind::MissingTranscript => HistoryGapCode::MissingSegment,
                    _ => HistoryGapCode::CorruptSegment,
                });
                conversation_backfill_status = BackfillStatus::HistoryAvailable;
                eprintln!("[conversation] history backfill: {gap:?}");
            }
            if !backfill.buffer.is_empty() {
                let apply = (|| -> Result<()> {
                    let through = journal.last_sequence();
                    let mut exists = false;
                    if through > 0 {
                        visit_frames(
                            &options.launch.data_root,
                            &options.session_id,
                            1,
                            Some(through),
                            |record| {
                                exists = matches!(record.frame, Frame::Output { data, .. } if data.starts_with(&backfill.marker));
                                Ok(!exists)
                            },
                        )?;
                    }
                    if !exists {
                        journal.append(&Record {
                            timestamp: unix_millis(),
                            frame: Frame::Output {
                                sequence: through + 1,
                                data: backfill.buffer.clone(),
                            },
                        })?;
                        feed_recovered(&mut terminals, &backfill.buffer);
                        journal.flush()?;
                    }
                    Ok(())
                })();
                if let Err(error) = apply {
                    recovery_history_gap.get_or_insert(HistoryGapCode::CorruptSegment);
                    conversation_backfill_status = BackfillStatus::HistoryAvailable;
                    eprintln!("[conversation] persist history backfill: {error:#}");
                } else if backfill.gap.is_none() {
                    conversation_backfill_status = BackfillStatus::Applied;
                }
            }
        }
        let [protocol_terminal, mut display_terminal] = terminals;
        let visible_screen = display_terminal.screen()?;
        let sequence = journal.last_sequence();
        let gate = Gate::new(sequence, DEFAULT_MAX_RETAINED_BYTES)?;
        let (process, reader) = PtyProcess::spawn(&options.launch)?;
        let pid = process
            .process_id()
            .context("the Shell PTY did not report a process ID")?;
        let read_control = Arc::new(ReadControl::default());
        let (reader, waker) = start_reader(reader, read_control.clone())?;
        let mut events = vec![SessionEvent::Started { pid, sequence }];
        events.extend(recovery_diagnostic);
        Ok(Self {
            data_root: options.launch.data_root,
            session_id: options.session_id,
            journal,
            checkpoint,
            screen_epoch,
            gate,
            protocol_terminal,
            display_terminal,
            search: SessionSearch::default(),
            visible_screen,
            geometry,
            display_grid: (geometry.0, geometry.1),
            process: Some(process),
            pid,
            reader: Some(reader),
            waker,
            read_control,
            pauses: PauseReasons::default(),
            child_exit: None,
            child_exit_observed_at: None,
            reader_finished: false,
            decoder: Utf8Decoder::new(),
            input_line: InputLine::default(),
            batcher,
            collector: options.collect_history.then(Collector::new),
            delivery: Delivery {
                credit,
                replay_from: None,
            },
            events,
            recovery_history_gap,
            conversation_backfill_status,
            ended_after_storage_fault: false,
            exit_enqueued: false,
            disposed: false,
            closed: false,
        })
    }

    pub fn waker(&self) -> SessionWaker {
        self.waker.clone()
    }

    pub(crate) fn recovery_history_gap(&self) -> Option<crate::history::HistoryGapCode> {
        self.recovery_history_gap
    }

    pub(crate) fn conversation_backfill_status(
        &self,
    ) -> matou_native_runtime::conversation::switching::BackfillStatus {
        self.conversation_backfill_status
    }

    pub fn poll(&mut self, max_wait: Duration) -> Result<Vec<SessionEvent>> {
        self.advance(
            if self.events.is_empty() {
                max_wait
            } else {
                Duration::ZERO
            },
            true,
        )?;
        Ok(std::mem::take(&mut self.events))
    }

    pub(crate) fn ensure_writable(&self) -> Result<()> {
        ensure!(
            !self.disposed && !self.closed && self.child_exit.is_none(),
            "Shell session is closed"
        );
        ensure!(
            self.gate.state() == State::Healthy,
            "session storage is paused"
        );
        ensure!(!self.pauses.egress, "session output is frozen");
        self.process
            .as_ref()
            .context("Shell process not available")?;
        Ok(())
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.write_with_origin(bytes, InputOrigin::System)
    }

    pub fn write_with_origin(&mut self, bytes: &[u8], origin: InputOrigin) -> Result<()> {
        self.ensure_writable()?;
        let process = self
            .process
            .as_mut()
            .context("Shell process not available")?;
        // Do not mutate the user's selection, line decoder, submission clock or
        // draft reliability for menu navigation (including a failed write).
        if origin == InputOrigin::PickerControl {
            ensure!(matches!(bytes, b"\x1bp" | b"\x1b[A" | b"\x1b[B" | b"\x1b[C" | b"\x1b[D" | b"s" | b"\x1b"),
                "Invalid model picker input");
            return process.write(bytes);
        }
        if origin == InputOrigin::OfficialModelCommand {
            let valid = bytes == b"\r"
                || (bytes.starts_with(b"/model ")
                    && bytes.len() <= 160
                    && bytes.iter().all(|b| {
                        b.is_ascii_alphanumeric()
                            || matches!(b, b' ' | b'/' | b'-' | b'_' | b'.' | b'=')
                    }));
            ensure!(valid, "Invalid official model command input");
            return process.write(bytes);
        }
        self.display_terminal
            .selection_action(SelectionAction::Clear)?;
        // A startup dialog also accepts Enter. Reporting that as a user turn
        // leaves the card running forever because no turn will complete it.
        if origin != InputOrigin::StartupConfirmation
            && bytes.iter().any(|byte| matches!(byte, b'\r' | b'\n'))
        {
            self.events
                .push(SessionEvent::InputSubmitted(Instant::now()));
        }
        let result = process.write(bytes);
        if let Err(error) = &result {
            // write_all can fail after some bytes have reached the terminal.
            self.input_line.revision += 1;
            self.input_line.mark_uncertain(origin);
            self.events
                .push(diagnostic(format!("write to Shell PTY: {error:#}")));
        } else {
            self.input_line.observe_write(bytes, origin, &self.display_terminal);
        }
        result
    }

    pub(crate) fn pending_input(&self) -> Option<PendingInput> {
        self.input_line.snapshot()
    }

    // Mode switches only need a revision, never a copy of terminal input.
    pub(crate) fn pending_input_revision(&self) -> Option<u64> {
        let line = &self.input_line;
        (line.char_count != 0 || line.uncertain || line.decoder.has_pending())
            .then_some(line.revision)
    }

    pub(crate) fn write_control_input(
        &mut self,
        bytes: &[u8],
        origin: InputOrigin,
        check: ControlInputCheck,
    ) -> Result<u64> {
        self.ensure_writable()?;
        match check {
            ControlInputCheck::None => {}
            ControlInputCheck::Prepare(mode) => {
                let mut count = self.input_line.erase_count(mode)?;
                let backspaces = [0x7f; MAX_PENDING_INPUT_BYTES];
                while count != 0 {
                    let size = count.min(backspaces.len());
                    self.write_with_origin(&backspaces[..size], origin)?;
                    count -= size;
                }
            }
            ControlInputCheck::Submit(revision) if self.input_line.revision != revision => {
                let conflict = match self.pending_input() {
                    Some(pending) if !pending.reliable => InputConflict::Unreliable(pending),
                    Some(pending) if pending.origin == InputOrigin::User => {
                        InputConflict::User(pending)
                    }
                    _ => InputConflict::Changed,
                };
                return Err(conflict.into());
            }
            ControlInputCheck::Submit(_) => {}
        }
        self.write_with_origin(bytes, origin)?;
        Ok(self.input_line.revision)
    }

    pub fn resize(
        &mut self,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> Result<()> {
        ensure!(
            !self.disposed && !self.closed && self.child_exit.is_none(),
            "Shell session is closed"
        );
        let geometry = (cols, rows, cell_width_px, cell_height_px);
        if self.geometry == geometry {
            return Ok(());
        }
        ensure!(
            cols >= 2
                && rows > 0
                && cell_width_px > 0
                && cell_height_px > 0
                && cell_width_px.checked_mul(u32::from(cols)).is_some()
                && cell_height_px.checked_mul(u32::from(rows)).is_some(),
            "invalid Shell terminal geometry",
        );
        self.flush_output()?;
        let grid_changed = (self.geometry.0, self.geometry.1) != (cols, rows);
        let result = (|| {
            if grid_changed {
                self.process
                    .as_ref()
                    .context("Shell process not available")?
                    .resize(cols, rows)?;
            }
            self.protocol_terminal
                .resize(cols, rows, cell_width_px, cell_height_px)
        })();
        if let Err(error) = result {
            self.events
                .push(diagnostic(format!("resize Shell terminal: {error:#}")));
            return Err(error);
        }
        self.send_terminal_replies();
        if !grid_changed {
            let (display_cols, display_rows) = self.display_grid;
            self.display_terminal
                .resize(display_cols, display_rows, cell_width_px, cell_height_px)
                .inspect_err(|error| {
                    self.events
                        .push(diagnostic(format!("resize saved Shell view: {error:#}")));
                })?;
            self.display_terminal.drain_responses();
        }
        self.geometry = geometry;
        if grid_changed {
            self.admit(
                Frame::Resize {
                    sequence: self.last_sequence() + 1,
                    cols: cols.into(),
                    rows: rows.into(),
                },
                format!("{cols}:{rows}").len(),
            )?;
        }
        Ok(())
    }

    pub fn acknowledge(&mut self, through: u64) -> Result<()> {
        self.delivery.credit.acknowledge(through)?;
        let Some(from) = self
            .delivery
            .replay_from
            .filter(|_| !self.delivery.credit.is_paused())
        else {
            return Ok(());
        };
        let through = self.gate.last_persisted_sequence();
        let result = visit_frames(
            &self.data_root,
            &self.session_id,
            from,
            Some(through),
            |record| {
                let sequence = record.frame.sequence();
                match record.frame {
                    Frame::Output { data, .. } => {
                        self.delivery.output(&mut self.events, sequence, data)?
                    }
                    Frame::Exit {
                        exit_code, signal, ..
                    } => self.events.push(SessionEvent::Exited {
                        sequence,
                        status: ProcessExit { exit_code, signal },
                    }),
                    _ => {}
                }
                self.delivery.replay_from = (sequence < through).then_some(sequence + 1);
                Ok(!self.delivery.credit.is_paused())
            },
        );
        if let Err(error) = &result {
            self.events
                .push(diagnostic(format!("replay saved Shell output: {error:#}")));
        }
        result
    }

    pub fn retry_storage(&mut self) -> Result<()> {
        ensure!(!self.closed, "Shell session is closed");
        self.flush_output()?;
        self.drive_gate(true)
    }

    pub(crate) fn request_storage_end(&mut self) {
        let result = self
            .end_after_storage_fault()
            .map_err(|error| error.to_string());
        self.events.push(SessionEvent::StorageEndResult {
            result,
            observed_at: Instant::now(),
        });
    }

    fn end_after_storage_fault(&mut self) -> Result<()> {
        if self.ended_after_storage_fault {
            return Ok(());
        }
        ensure!(
            !self.closed && self.gate.state() == State::Paused,
            "Terminal storage is not faulted"
        );
        self.dispose()?;
        self.ended_after_storage_fault = true;
        Ok(())
    }

    pub fn set_egress_frozen(&mut self, frozen: bool) -> Result<()> {
        if self.closed || (self.disposed && frozen) {
            return Ok(());
        }
        self.flush_output()?;
        self.change_egress(frozen)
    }

    pub fn dispose(&mut self) -> Result<()> {
        if self.closed || self.disposed {
            return Ok(());
        }
        self.flush_output()?;
        self.disposed = true;
        if self.gate.state() != State::Healthy {
            self.end_storage();
            return Ok(());
        }
        let thawed = self.change_egress(false);
        let terminated = self.process.as_mut().map(PtyProcess::terminate).transpose();
        if let Err(error) = &terminated {
            self.events
                .push(diagnostic(format!("terminate Shell: {error:#}")));
        }
        thawed?;
        terminated?;
        Ok(())
    }

    pub fn shutdown(&mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        #[cfg(unix)]
        let foreground = self
            .process
            .as_ref()
            .and_then(PtyProcess::foreground_process_group);
        let disposal = self.dispose();
        if !self.disposed {
            return disposal;
        }
        #[cfg(unix)]
        if let Some(group) = &foreground
            && let Err(error) = group.hang_up()
        {
            self.events.push(diagnostic(format!(
                "hang up Shell foreground group: {error}"
            )));
        }
        // A termination request can partly succeed (the PTY child received
        // SIGHUP, but the process-group signal failed). Drain its real exit
        // even in that case so the owner can finish and retire the run.
        let complete = self.await_shutdown(
            Duration::from_millis(1_500),
            #[cfg(unix)]
            foreground.as_ref(),
        )?;
        if !complete {
            self.force_kill();
            #[cfg(unix)]
            if let Some(group) = foreground.as_ref()
                && let Err(error) = group.force_kill()
            {
                self.events.push(diagnostic(format!(
                    "force termination of Shell foreground group: {error}"
                )));
            }
            #[cfg_attr(windows, allow(unused_variables))]
            let complete = self.await_shutdown(
                Duration::from_millis(1_000),
                #[cfg(unix)]
                foreground.as_ref(),
            )?;
            #[cfg(unix)]
            if !complete
                && foreground
                    .as_ref()
                    .is_some_and(|group| group.is_running().unwrap_or(true))
            {
                self.end_storage();
                return Err(PtyShutdownIncomplete.into());
            }
        }
        if !self.closed {
            // Drain the already queued chunks before giving up on the backend closing.
            self.advance(Duration::ZERO, false)?;
            self.finish_decoder()?;
            if !self.closed {
                self.events.push(diagnostic(
                    "Shell did not close before the shutdown deadline",
                ));
                self.end_storage();
            }
        }
        #[cfg(unix)]
        ensure!(self.child_exit.is_some(), PtyShutdownIncomplete);
        disposal
    }

    pub fn screen(&mut self) -> Result<Screen> {
        self.expire_sync();
        if !self.display_terminal.render_held() {
            self.visible_screen = self.display_terminal.screen()?;
        }
        Ok(self.visible_screen.clone())
    }

    pub(crate) fn read_current_screen(&mut self) -> Result<Screen> {
        // The protocol buffer follows the live bottom independently of the UI
        // viewport. Capturing it must not expire sync or send PTY replies.
        self.protocol_terminal.screen()
    }

    pub fn view(&mut self) -> Result<(Screen, InputModes)> {
        Ok((self.screen()?, self.display_terminal.input_modes()?))
    }

    pub fn search(&mut self, request: SearchRequest) -> Result<SearchResult> {
        self.search.search(&mut self.display_terminal, request)
    }

    pub fn clear_search(&mut self) {
        self.search.clear();
    }

    pub fn selection_action(&mut self, action: SelectionAction) -> Result<()> {
        self.display_terminal.selection_action(action)
    }

    pub fn selection_range(&mut self) -> Result<Option<GridSelection>> {
        self.display_terminal.selection_range()
    }

    pub fn selected_text(&mut self) -> Result<String> {
        self.display_terminal.selected_text()
    }

    pub fn scroll(&mut self, lines: i32) -> Result<()> {
        self.display_terminal.scroll(lines)
    }

    pub fn scroll_to(&mut self, row: u64, pixel_target: bool) -> Result<()> {
        self.display_terminal.scroll_to(row, pixel_target)
    }

    pub fn scroll_selection(&mut self, lines: i32) -> Result<()> {
        self.display_terminal
            .selection_action(SelectionAction::Scroll { lines })
    }

    pub fn set_theme(&mut self, theme: Theme) -> Result<()> {
        self.protocol_terminal.set_theme(theme)?;
        self.display_terminal.set_theme(theme)
    }

    pub fn screen_deadline(&self) -> Option<Instant> {
        [
            self.protocol_terminal.sync_deadline(),
            self.display_terminal.sync_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(crate) fn poll_deadline(&self) -> Option<Instant> {
        [
            self.screen_deadline(),
            self.search.deadline(),
            self.checkpoint.as_ref().and_then(CheckpointSync::deadline),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub(crate) fn check_process(&mut self) -> Result<()> {
        self.observe_exit()?;
        if let Some(exit) = self.child_exit {
            anyhow::bail!("process exited with code {}", exit.exit_code);
        }
        ensure!(
            !self.closed && self.process.is_some(),
            "PTY process is unavailable"
        );
        Ok(())
    }

    pub fn durability_state(&self) -> State {
        self.gate.state()
    }
    pub fn last_sequence(&self) -> u64 {
        self.gate.last_accepted_sequence()
    }
    pub fn process_id(&self) -> u32 {
        self.pid
    }
    #[cfg(unix)]
    pub(crate) fn has_foreground_job(&self) -> bool {
        self.process
            .as_ref()
            .and_then(PtyProcess::foreground_process_group)
            .is_some_and(|group| !group.is_shell_group())
    }

    pub fn unacked_bytes(&self) -> usize {
        self.delivery.credit.unacked_bytes()
    }

    fn await_shutdown(
        &mut self,
        max_wait: Duration,
        #[cfg(unix)] foreground: Option<&ForegroundProcessGroup>,
    ) -> Result<bool> {
        let deadline = Instant::now() + max_wait;
        loop {
            #[cfg(unix)]
            let group_running = foreground
                .map(ForegroundProcessGroup::is_running)
                .transpose()
                .context(PtyShutdownIncomplete)?
                .unwrap_or(false);
            #[cfg(windows)]
            let group_running = false;
            if self.closed && !group_running {
                return Ok(true);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            let poll = remaining.min(EXIT_POLL_INTERVAL);
            let next = Instant::now() + poll;
            self.advance(poll, false)?;
            if !self.closed && self.gate.state() != State::Healthy {
                self.end_storage();
            }
            if group_running && (self.closed || self.reader_finished) {
                thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        }
    }

    fn advance(&mut self, max_wait: Duration, wake_on_events: bool) -> Result<()> {
        self.expire_sync();
        self.refresh_search();
        if self.closed {
            return Ok(());
        }
        self.flush_due()?;
        self.observe_exit()?;
        self.enqueue_exit_if_ready()?;
        if self.closed {
            return Ok(());
        }

        let now = Instant::now();
        let wait = [self.batcher.deadline(), self.poll_deadline()]
            .into_iter()
            .flatten()
            .map(|deadline| deadline.saturating_duration_since(now))
            .fold(max_wait, Duration::min);
        let wait = if wake_on_events && !self.events.is_empty() {
            Duration::ZERO
        } else if self.reader_finished && self.child_exit.is_none() {
            wait.min(EXIT_POLL_INTERVAL)
        } else {
            wait
        };

        for index in 0..READ_QUEUE {
            let Some(receiver) = self.reader.as_ref() else {
                break;
            };
            let event = if index == 0 && !wait.is_zero() {
                receiver.recv_timeout(wait).ok()
            } else {
                receiver.try_recv().ok()
            };
            let Some(event) = event else {
                break;
            };
            match event {
                ReaderEvent::Wake => break,
                ReaderEvent::Data(data) => {
                    let decoded = self.decoder.feed(&data);
                    self.offer_output(&decoded)?;
                }
                ReaderEvent::Eof => {
                    self.reader_finished = true;
                    self.finish_decoder()?;
                    break;
                }
                ReaderEvent::Error(error) => {
                    self.events
                        .push(diagnostic(format!("read Shell PTY: {error}")));
                    self.reader_finished = true;
                    self.finish_decoder()?;
                    self.dispose()?;
                    break;
                }
            }
        }
        self.expire_sync();
        self.flush_due()?;
        self.observe_exit()?;
        self.enqueue_exit_if_ready()?;
        self.refresh_search();
        self.sync_checkpoint(false);
        Ok(())
    }

    fn capture_checkpoint_snapshot(&mut self) -> Result<Option<CapturedCheckpoint>> {
        let Some(checkpoint) = &self.checkpoint else {
            return Ok(None);
        };
        let sequence = self.journal.last_sequence();
        let (cols, rows) = self.display_grid;
        if sequence <= checkpoint.last_checkpoint_sequence
            || self.gate.state() != State::Healthy
            || cols < 2
            || rows == 0
            || !self.display_terminal.can_format_vt_snapshot()?
        {
            return Ok(None);
        }
        Ok(Some(CapturedCheckpoint {
            terminal_sequence: sequence,
            screen_epoch: self.screen_epoch,
            cols,
            rows,
            snapshot: self.display_terminal.format_vt_snapshot()?,
        }))
    }

    fn sync_checkpoint(&mut self, closing: bool) {
        if self.closed {
            return;
        }
        let now = Instant::now();
        let Some(deadline) = self.checkpoint.as_ref().and_then(CheckpointSync::deadline) else {
            return;
        };
        if !closing && now < deadline {
            return;
        }
        self.checkpoint.as_mut().unwrap().attempted(now);
        let result = self.capture_checkpoint_snapshot().and_then(|captured| {
            if let Some(captured) = captured {
                self.checkpoint.as_mut().unwrap().persist(
                    &self.data_root,
                    &self.session_id,
                    &mut self.journal,
                    captured,
                )?;
            }
            Ok(())
        });
        if let Err(error) = result
            && !crate::checkpoint_sync::is_lock_contention(&error)
        {
            self.events
                .push(diagnostic(format!("write terminal checkpoint: {error:#}")));
        }
    }

    fn refresh_search(&mut self) {
        if let Some(result) = self.search.refresh_due(&mut self.display_terminal) {
            match result {
                Ok(result) => self.events.push(SessionEvent::SearchUpdated { result }),
                Err(error) => self
                    .events
                    .push(diagnostic(format!("refresh Shell search: {error:#}"))),
            }
        }
    }

    fn flush_due(&mut self) -> Result<()> {
        if let Some(data) = self.batcher.take_due(Instant::now()) {
            self.enqueue_output(data)?;
        }
        Ok(())
    }

    fn offer_output(&mut self, data: &str) -> Result<()> {
        if let Some(batch) = self.batcher.offer(data, Instant::now()) {
            self.enqueue_output(batch)?;
        }
        Ok(())
    }

    fn flush_output(&mut self) -> Result<()> {
        if let Some(data) = self.batcher.flush() {
            self.enqueue_output(data)?;
        }
        Ok(())
    }

    fn finish_decoder(&mut self) -> Result<()> {
        let decoded = self.decoder.finish();
        self.offer_output(&decoded)?;
        self.flush_output()
    }

    fn enqueue_output(&mut self, data: String) -> Result<()> {
        let bytes = data.into_bytes();
        self.protocol_terminal.feed(&bytes);
        self.protocol_terminal.drain_clipboard();
        self.send_terminal_replies();
        let len = bytes.len();
        self.admit(
            Frame::Output {
                sequence: self.last_sequence() + 1,
                data: bytes,
            },
            len,
        )
    }

    fn expire_sync(&mut self) {
        if let Err(error) = self.protocol_terminal.expire_sync() {
            self.events.push(diagnostic(format!(
                "end Shell protocol synchronized output: {error:#}"
            )));
        }
        self.send_terminal_replies();
        let held = self.display_terminal.render_held();
        if let Err(error) = self.display_terminal.expire_sync() {
            self.events.push(diagnostic(format!(
                "end Shell display synchronized output: {error:#}"
            )));
        } else if held && !self.display_terminal.render_held() {
            self.events.push(SessionEvent::ScreenInvalidated);
        }
        self.display_terminal.drain_responses();
    }

    fn send_terminal_replies(&mut self) {
        let replies = self.protocol_terminal.drain_responses();
        if !replies.is_empty()
            && self.child_exit.is_none()
            && let Some(process) = self.process.as_mut()
            && let Err(error) = process.write(&replies)
        {
            self.events
                .push(diagnostic(format!("reply to Shell PTY: {error:#}")));
        }
    }

    fn observe_exit(&mut self) -> Result<()> {
        if self.child_exit.is_none()
            && let Some(process) = self.process.as_mut()
        {
            self.child_exit = process.try_wait().inspect_err(|error| {
                self.events
                    .push(diagnostic(format!("poll Shell process: {error:#}")));
            })?;
            if self.child_exit.is_some() {
                self.child_exit_observed_at = Some(Instant::now());
                #[cfg(windows)]
                {
                    // ConPTY keeps the output pipe open after its child exits.
                    // Close it while the reader drains the last output and emits EOF.
                    let process = self.process.take();
                    thread::Builder::new()
                        .name("matou-conpty-close".into())
                        .spawn(move || drop(process))
                        .context("close exited Shell pseudoconsole")?;
                }
            }
        }
        Ok(())
    }

    fn enqueue_exit_if_ready(&mut self) -> Result<()> {
        if self.closed || self.exit_enqueued || !self.reader_finished {
            return Ok(());
        }
        if let Some(ProcessExit { exit_code, signal }) = self.child_exit {
            let retained = format!(
                "{exit_code}:{}",
                signal.map_or_else(String::new, |signal| signal.to_string())
            )
            .len();
            self.exit_enqueued = true;
            self.admit(
                Frame::Exit {
                    sequence: self.last_sequence() + 1,
                    exit_code,
                    signal,
                },
                retained,
            )?;
            if self.disposed && self.gate.state() != State::Healthy {
                self.end_storage();
            }
        }
        Ok(())
    }

    fn admit(&mut self, frame: Frame, retained_bytes: usize) -> Result<()> {
        let mut diagnostics = Vec::new();
        let mut pauser = Pauser {
            reasons: &mut self.pauses,
            control: &self.read_control,
            process: self.process.as_ref(),
            diagnostics: &mut diagnostics,
        };
        let admitted = self.gate.append(
            PendingFrame {
                record: Record {
                    timestamp: unix_millis(),
                    frame,
                },
                retained_bytes,
            },
            &mut pauser,
        );
        self.events.extend(diagnostics);
        if let Err(error) = admitted {
            self.events
                .push(diagnostic(format!("admit Shell frame: {error:#}")));
            self.end_storage();
            return Err(error);
        }
        self.drive_gate(false)
    }

    fn drive_gate(&mut self, retry: bool) -> Result<()> {
        let mut diagnostics = Vec::new();
        let mut exit = None;
        let fault_code = Cell::new(StorageFaultCode::WriteFailed);
        let result = {
            let mut pauser = Pauser {
                reasons: &mut self.pauses,
                control: &self.read_control,
                process: self.process.as_ref(),
                diagnostics: &mut diagnostics,
            };
            let delivery = &mut self.delivery;
            let collector = &mut self.collector;
            let display_terminal = &mut self.display_terminal;
            let search = &mut self.search;
            let display_grid = &mut self.display_grid;
            let checkpoint = &mut self.checkpoint;
            let (_, _, cell_width_px, cell_height_px) = self.geometry;
            let events = RefCell::new(&mut self.events);
            let mut persist = |record: &Record| {
                self.journal.append(record).inspect_err(|error| {
                    fault_code.set(storage_fault_code(error));
                })
            };
            let mut after = |record: &Record| -> Result<()> {
                let mut events = events.borrow_mut();
                match &record.frame {
                    Frame::Output { sequence, data } => {
                        let decoded = std::str::from_utf8(data)?;
                        display_terminal.feed(data);
                        if let Some(checkpoint) = checkpoint {
                            checkpoint.record_output(data.len());
                        }
                        search.buffer_changed();
                        display_terminal.drain_responses();
                        let clipboard = display_terminal.drain_clipboard();
                        events.push(SessionEvent::SavedOutput {
                            sequence: *sequence,
                            data: decoded.to_owned(),
                            completed_blocks: collector
                                .as_mut()
                                .map(|collector| collector.ingest(decoded, record.timestamp))
                                .unwrap_or_default(),
                        });
                        delivery.publish_output(&mut events, *sequence, data)?;
                        events.extend(
                            clipboard
                                .into_iter()
                                .map(|text| SessionEvent::ClipboardWrite { text }),
                        );
                    }
                    Frame::Resize {
                        sequence,
                        cols,
                        rows,
                    } => {
                        let cols = (*cols).try_into()?;
                        let rows = (*rows).try_into()?;
                        events.push(SessionEvent::Resized {
                            sequence: *sequence,
                            cols,
                            rows,
                        });
                        display_terminal.resize(cols, rows, cell_width_px, cell_height_px)?;
                        display_terminal.drain_responses();
                        *display_grid = (cols, rows);
                        search.buffer_changed();
                    }
                    Frame::Exit {
                        sequence,
                        exit_code,
                        signal,
                    } => {
                        exit = Some((
                            *sequence,
                            ProcessExit {
                                exit_code: *exit_code,
                                signal: *signal,
                            },
                        ));
                    }
                    _ => {}
                }
                Ok(())
            };
            let mut emit = |event| {
                events.borrow_mut().push(match event {
                    GateEvent::Fault {
                        failed_sequence,
                        retained_bytes,
                        error,
                    } => SessionEvent::StorageFault {
                        sequence: failed_sequence,
                        retained_bytes,
                        code: fault_code.get(),
                        message: error,
                    },
                    GateEvent::Recovered { through_sequence } => SessionEvent::StorageRecovered {
                        sequence: through_sequence,
                    },
                    GateEvent::SideEffectError { sequence, error } => {
                        diagnostic(format!("apply saved Shell frame {sequence}: {error}"))
                    }
                })
            };
            if retry {
                self.gate
                    .retry(&mut pauser, &mut persist, &mut after, &mut emit)
            } else {
                self.gate
                    .drain(&mut pauser, &mut persist, &mut after, &mut emit)
            }
        };
        self.events.extend(diagnostics);
        if retry
            && self.gate.state() == State::Paused
            && let Err(error) = &result
        {
            self.events.push(SessionEvent::StorageFault {
                sequence: self.gate.last_persisted_sequence() + 1,
                retained_bytes: self.gate.retained_bytes(),
                code: fault_code.get(),
                message: error.to_string(),
            });
        }
        if let Some((sequence, status)) = exit {
            let disposed = self.disposed;
            self.sync_checkpoint(true);
            self.close_resources();
            self.events.push(SessionEvent::SavedExit {
                sequence,
                status,
                disposed,
                observed_at: self.child_exit_observed_at.expect("observed process exit"),
            });
            self.delivery
                .publish_exit(&mut self.events, sequence, status);
        }
        result
    }

    fn change_egress(&mut self, frozen: bool) -> Result<()> {
        let mut pauser = Pauser {
            reasons: &mut self.pauses,
            control: &self.read_control,
            process: self.process.as_ref(),
            diagnostics: &mut self.events,
        };
        pauser.change(false, frozen).inspect_err(|error| {
            self.events
                .push(diagnostic(format!("change Shell output pause: {error:#}")));
        })
    }

    fn force_kill(&mut self) {
        if let Some(process) = self.process.as_mut()
            && let Err(error) = process.force_kill()
        {
            self.events
                .push(diagnostic(format!("force termination of Shell: {error:#}")));
        }
    }

    fn end_storage(&mut self) {
        self.disposed = true;
        let _ = self.change_egress(false);
        let mut pauser = Pauser {
            reasons: &mut self.pauses,
            control: &self.read_control,
            process: self.process.as_ref(),
            diagnostics: &mut self.events,
        };
        let _ = self.gate.end(&mut pauser);
        self.force_kill();
        self.close_resources();
    }

    fn close_resources(&mut self) {
        self.closed = true;
        self.disposed = true;
        self.read_control.stop();
        self.reader.take();
        self.process.take();
        if let Err(error) = self.journal.close() {
            if self.gate.state() == State::Ended {
                // An explicitly discarded queue cannot make its failing
                // journal writable. The end result is about the run.
                eprintln!(
                    "close faulted terminal journal for {}: {error:#}",
                    self.session_id
                );
            } else {
                self.events
                    .push(diagnostic(format!("close Shell journal: {error:#}")));
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.read_control.stop();
        self.reader.take();
        // PtyProcess owns bounded termination and deferred reaping.
        self.process.take();
    }
}

struct RecoveredScreen {
    terminals: [Terminal; 2],
    screen_epoch: u64,
    has_history: bool,
    resized: bool,
    diagnostic: Option<SessionEvent>,
    history_gap: Option<crate::history::HistoryGapCode>,
}

fn recover_screen(options: &SessionOptions, journal: &SegmentJournal) -> Result<RecoveredScreen> {
    use crate::history::HistoryGapCode;

    let through = journal.last_sequence();
    let domain_watermark = journal.domain_event_sequence_at_or_before(through);
    let target = options.terminal;
    let recovery = options.screen_recovery.as_ref();
    let checkpoint = recovery.and_then(|recovery| {
        recovery.checkpoints.iter().find_map(|candidate| {
            if candidate.session_id != options.session_id
                || candidate.terminal_sequence > through
                || candidate.domain_event_sequence > domain_watermark
            {
                return None;
            }
            let checkpoint = candidate.read().ok()?;
            Some((
                candidate.terminal_sequence,
                candidate.screen_epoch,
                checkpoint,
            ))
        })
    });
    // A readable checkpoint without a grid requires replay from the beginning.
    let checkpoint = checkpoint.and_then(|(sequence, epoch, checkpoint)| {
        Some((sequence, epoch, checkpoint.grid?, checkpoint))
    });
    let mut grid = checkpoint
        .as_ref()
        .map(|(_, _, grid, _)| *grid)
        .or_else(|| recovery.and_then(|recovery| recovery.initial_grid))
        .unwrap_or((target.cols, target.rows));
    let terminals_at = |(cols, rows)| {
        let options = TerminalOptions {
            cols,
            rows,
            ..target
        };
        Ok::<_, anyhow::Error>([Terminal::new(options)?, Terminal::new(options)?])
    };
    let mut terminals = terminals_at(grid)?;
    let mut has_history = false;
    let mut from = 1;
    let mut screen_epoch = 0;
    if let Some((sequence, epoch, _, checkpoint)) = checkpoint {
        from = sequence + 1;
        screen_epoch = epoch;
        let snapshot = checkpoint.snapshot();
        has_history = !snapshot.is_empty();
        feed_recovered(
            &mut terminals,
            UTF_8.decode_with_bom_removal(snapshot).0.as_bytes(),
        );
    }

    // Like the reference's streaming TextDecoder, retain a split UTF-8
    // character across output frames and resizes, and discard it on reset.
    let mut decoder = UTF_8.new_decoder_with_bom_removal();
    let mut decoded = String::new();
    let mut feed_output =
        |terminals: &mut [Terminal; 2], decoder: &mut encoding_rs::Decoder, bytes: &[u8], last| {
            decoded.clear();
            decoded.reserve(
                decoder
                    .max_utf8_buffer_length(bytes.len())
                    .context("recovery output too large")?,
            );
            let (status, read, _) = decoder.decode_to_string(bytes, &mut decoded, last);
            debug_assert_eq!(status, encoding_rs::CoderResult::InputEmpty);
            debug_assert_eq!(read, bytes.len());
            feed_recovered(terminals, decoded.as_bytes());
            Ok::<_, anyhow::Error>(())
        };
    let mut replay_diagnostic = None;
    let mut history_gap = None;
    if from <= through {
        let mut next_sequence = from;
        let replay = visit_frames(
            &options.launch.data_root,
            &options.session_id,
            from,
            Some(through),
            |record| {
                let sequence = record.frame.sequence();
                if sequence > next_sequence {
                    history_gap = Some(HistoryGapCode::MissingSegment);
                }
                next_sequence = sequence + 1;
                match record.frame {
                    Frame::Output { data, .. } => {
                        has_history |= !data.is_empty();
                        feed_output(&mut terminals, &mut decoder, &data, false)?;
                    }
                    Frame::Resize { cols, rows, .. } => {
                        let next = (cols.try_into()?, rows.try_into()?);
                        resize_recovered(&mut terminals, next, target)?;
                        grid = next;
                    }
                    Frame::Reset {
                        screen_epoch: epoch,
                        ..
                    } => {
                        terminals = terminals_at(grid)?;
                        screen_epoch = epoch;
                        decoder = UTF_8.new_decoder_with_bom_removal();
                        has_history = false;
                    }
                    _ => {}
                }
                Ok(true)
            },
        );
        if let Err(error) = replay {
            history_gap = Some(HistoryGapCode::CorruptSegment);
            replay_diagnostic = Some(diagnostic(format!("recover terminal screen: {error:#}")));
        } else if next_sequence <= through {
            history_gap = Some(HistoryGapCode::MissingSegment);
        }
        feed_output(&mut terminals, &mut decoder, &[], true)?;
    }

    let launch_grid = (target.cols, target.rows);
    let resized = grid != launch_grid;
    if resized {
        resize_recovered(&mut terminals, launch_grid, target)?;
    }
    Ok(RecoveredScreen {
        terminals,
        screen_epoch,
        has_history,
        resized,
        diagnostic: replay_diagnostic,
        history_gap,
    })
}

fn feed_recovered(terminals: &mut [Terminal; 2], data: &[u8]) {
    for terminal in terminals {
        terminal.feed(data);
        terminal.drain_responses();
        terminal.drain_clipboard();
    }
}

fn resize_recovered(
    terminals: &mut [Terminal; 2],
    (cols, rows): (u16, u16),
    options: TerminalOptions,
) -> Result<()> {
    for terminal in terminals {
        terminal.resize(cols, rows, options.cell_width_px, options.cell_height_px)?;
        terminal.drain_responses();
        terminal.drain_clipboard();
    }
    Ok(())
}

fn terminal_run_boundary(rows: u16) -> Vec<u8> {
    let mut boundary = concat!(
        "\x18\x1b[?1049l\x1b[!p",
        "\x1b[?9;1000;1002;1003;1004;1005;1006;1015;1007;2004;2026l\x1b[?25h",
        "\x1b[?6l\x1b[r\x1b[0m\x1b[9999;1H",
    )
    .as_bytes()
    .to_vec();
    for _ in 0..rows {
        boundary.extend_from_slice(b"\r\n");
    }
    boundary.extend_from_slice(b"\x1b[H");
    boundary
}

fn diagnostic(message: impl Into<String>) -> SessionEvent {
    SessionEvent::Diagnostic {
        message: message.into(),
    }
}

fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn storage_fault_code(error: &anyhow::Error) -> StorageFaultCode {
    match error
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>())
        .map(io::Error::kind)
    {
        Some(io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded) => {
            StorageFaultCode::QuotaExceeded
        }
        Some(io::ErrorKind::ReadOnlyFilesystem | io::ErrorKind::PermissionDenied) => {
            StorageFaultCode::ReadOnly
        }
        _ => StorageFaultCode::WriteFailed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::HistoryGapCode;
    use matou_native_core::{journal::JournalOptions, pty::ShellLaunch};

    #[test]
    fn pending_input_ignores_reported_mouse_motion_but_keeps_actual_edits() -> Result<()> {
        let mut terminal = Terminal::new(TerminalOptions::new(80, 24, 8, 16))?;
        let mut line = InputLine::default();
        let motion = b"\x1b[<35;12;4M";
        terminal.feed(b"\x1b[?1003h\x1b[?1006h");
        for report in [motion.as_slice(), b"\x1b[<0;1;4M", b"\x1b[<0;1;4m", b"\x1b[<64;5;1M"] {
            line.observe_write(report, InputOrigin::User, &terminal);
        }
        assert!(line.snapshot().is_none(), "moving over the empty prompt is not typing");
        line.observe_write(b"x", InputOrigin::User, &terminal);
        line.observe_write(motion, InputOrigin::User, &terminal);
        assert_eq!(line.snapshot().unwrap().text, "x");
        line.observe_write(b"\x7f", InputOrigin::User, &terminal);
        assert!(line.snapshot().is_none());
        for bytes in [
            b"\x1b[<0;1;4Mtext".as_slice(),
            b"\x1b[<35;;4M",
            b"\x1b[<+35;1;4M",
            b"\x1b[200~\x1b[<0;1;4M\x1b[201~",
        ] {
            line.observe_write(bytes, InputOrigin::User, &terminal);
            assert!(!line.snapshot().unwrap().reliable);
            line.observe_write(b"\x15", InputOrigin::User, &terminal);
        }
        line.observe_write(b"x", InputOrigin::User, &terminal);
        line.observe_write(b"\x1b[<0;1;4M", InputOrigin::User, &terminal);
        assert!(!line.snapshot().unwrap().reliable);
        line.observe_write(b"\x15", InputOrigin::User, &terminal);
        terminal.feed(b"\x1b[?1003l");
        line.observe_write(motion, InputOrigin::User, &terminal);
        assert!(!line.snapshot().unwrap().reliable);
        Ok(())
    }

    #[test]
    fn pending_input_tracks_utf8_origin_and_line_edits() {
        let mut line = InputLine::default();
        line.observe(b"a", InputOrigin::System);
        assert_eq!(line.snapshot().unwrap().origin, InputOrigin::Agent);
        line.observe(&"中".as_bytes()[..1], InputOrigin::User);
        assert!(!line.snapshot().unwrap().reliable);
        line.observe(&"中".as_bytes()[1..], InputOrigin::Agent);
        line.observe("文".as_bytes(), InputOrigin::Agent);
        let pending = line.snapshot().unwrap();
        assert_eq!(pending.text, "a中文");
        assert_eq!(pending.char_count, 3);
        assert_eq!(pending.origin, InputOrigin::User);
        assert!(pending.reliable);
        line.observe(b"\x7f\x08", InputOrigin::Agent);
        let pending = line.snapshot().unwrap();
        assert_eq!(pending.text, "a");
        assert_eq!(pending.origin, InputOrigin::User);
        line.observe(b"\x7f", InputOrigin::User);
        assert!(line.snapshot().is_none());

        for clear in [b'\r', b'\n', 0x03, 0x15] {
            line.observe(b"abc", InputOrigin::User);
            line.observe(&[clear], InputOrigin::System);
            assert!(line.snapshot().is_none(), "clear byte {clear:#x}");
        }
        line.observe(b"abc\rdef", InputOrigin::Agent);
        assert_eq!(line.snapshot().unwrap().text, "def");
    }

    #[test]
    fn pending_input_truncates_preview_without_losing_erase_count() {
        let mut line = InputLine::default();
        let suffix = "中".repeat(1365);
        line.observe(format!("aa{suffix}").as_bytes(), InputOrigin::Agent);
        let pending = line.snapshot().unwrap();
        assert_eq!(pending.text, format!("a{suffix}"));
        assert_eq!(pending.text.len(), MAX_PENDING_INPUT_BYTES);
        assert_eq!(pending.char_count, 1367);
        assert!(pending.truncated && pending.reliable);
        assert_eq!(line.erase_count(InputMode::Auto).unwrap(), 1367);
        line.observe(&[0x7f; 1366], InputOrigin::Agent);
        assert_eq!(line.erase_count(InputMode::Replace).unwrap(), 1);
        line.observe(b"\x7f", InputOrigin::Agent);
        assert!(line.snapshot().is_none());
    }

    #[test]
    fn pending_input_stays_unreliable_after_controls_and_invalid_utf8() {
        let mut line = InputLine::default();
        line.observe("�".as_bytes(), InputOrigin::Agent);
        assert!(line.snapshot().unwrap().reliable);
        line.observe(b"\r", InputOrigin::Agent);
        for input in [&b"\x1b[D"[..], b"\t", b"\xff"] {
            line.observe(b"abc", InputOrigin::User);
            line.observe(input, InputOrigin::User);
            line.observe(b"def\x7f", InputOrigin::Agent);
            let pending = line.snapshot().unwrap();
            assert_eq!(pending.text, "abc");
            assert!(!pending.reliable);
            for mode in [InputMode::Auto, InputMode::Replace] {
                assert!(matches!(
                    line.erase_count(mode).unwrap_err().downcast_ref(),
                    Some(InputConflict::Unreliable(_))
                ));
            }
            assert_eq!(line.erase_count(InputMode::Append).unwrap(), 0);
            line.observe(b"\x15", InputOrigin::System);
            assert!(line.snapshot().is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn conversation_recovery_backfills_a_busy_scrollback_once_and_keeps_startup_on_a_gap()
    -> Result<()> {
        use crate::transcript_backfill::TerminalBackfill;
        use matou_native_runtime::conversation::history::{ClaudeHistory, ConversationHistory};
        use std::io::Write as _;

        let root = tempfile::tempdir()?;
        let transcript = root.path().join("local-fixture.jsonl");
        let mut log = std::fs::File::create(&transcript)?;
        writeln!(
            log,
            r#"{{"type":"user","message":{{"content":"already in terminal"}}}}"#
        )?;
        let history = ClaudeHistory::new(&transcript);
        let start = history.tail_offset()?;
        writeln!(
            log,
            r#"{{"type":"assistant","message":{{"content":"conversation only"}}}}"#
        )?;

        let options = || SessionOptions {
            session_id: "backfill-window".into(),
            launch: ShellLaunch {
                profile: LaunchProfile::ClaudeCode,
                argv: vec!["-c".into(), "exit 0".into()],
                executable: "/bin/sh".into(),
                cwd: root.path().into(),
                data_root: root.path().into(),
                inherited_env: Default::default(),
                env: Default::default(),
                cols: 64,
                rows: 5,
            },
            terminal: TerminalOptions::new(64, 5, 8, 16),
            journal: JournalOptions::default(),
            restored_history: Vec::new(),
            screen_recovery: None,
            collect_history: false,
        };
        let mut journal =
            SegmentJournal::open(root.path(), "backfill-window", JournalOptions::default())?;
        journal.append(&Record {
            timestamp: 0,
            frame: Frame::Output {
                sequence: 1,
                data: b"terminal scrollback\r\n".repeat(40),
            },
        })?;
        journal.close()?;

        let end = history.tail_offset()?;
        let view = || TerminalBackfill::conversation(&history, "window-1", start, end);
        let mut first = Session::launch_with_backfill(options(), Some(view()))?;
        assert_eq!(first.recovery_history_gap(), None);
        first.close_resources();

        let mut retry = Session::launch_with_backfill(options(), Some(view()))?;
        retry.close_resources();

        let mut raw = Vec::new();
        visit_frames(root.path(), "backfill-window", 1, None, |record| {
            if let Frame::Output { data, .. } = record.frame {
                raw.extend(data);
            }
            Ok(true)
        })?;
        let raw = String::from_utf8(raw)?;
        assert_eq!(raw.matches("conversation only").count(), 1);
        assert!(!raw.contains("already in terminal"));
        assert!(raw.matches("terminal scrollback").count() > 20);

        // A bad cursor/file is an optional recovery failure. The existing
        // transcript can be read independently after terminal startup.
        let missing = ClaudeHistory::new(root.path().join("missing.jsonl"));
        let mut failed = Session::launch_with_backfill(
            options(),
            Some(TerminalBackfill::conversation(
                &missing, "window-2", start, end,
            )),
        )?;
        assert_eq!(
            failed.recovery_history_gap(),
            Some(HistoryGapCode::MissingSegment)
        );
        assert!(failed.process_id() > 0);
        assert_eq!(
            history.read_range(start, end, 5).items[0].payload,
            "conversation only"
        );
        failed.close_resources();

        let mut ordinary = options();
        ordinary.session_id = "ordinary-restoration".into();
        ordinary.screen_recovery = Some(Default::default());
        ordinary.screen_recovery.as_mut().unwrap().transcript_path = Some(transcript);
        let mut legacy = Session::launch(ordinary)?;
        legacy.close_resources();
        let mut raw = Vec::new();
        visit_frames(root.path(), "ordinary-restoration", 1, None, |record| {
            if let Frame::Output { data, .. } = record.frame {
                raw.extend(data);
            }
            Ok(true)
        })?;
        let raw = String::from_utf8(raw)?;
        assert!(raw.contains("already in terminal"));
        assert!(raw.contains("conversation only"));
        Ok(())
    }

    #[test]
    fn screen_recovery_preserves_readable_output_and_reports_gaps() -> Result<()> {
        let root = tempfile::tempdir()?;
        let options = SessionOptions {
            session_id: "history-gap".into(),
            launch: ShellLaunch {
                profile: LaunchProfile::Codex,
                argv: Vec::new(),
                executable: PathBuf::new(),
                cwd: root.path().into(),
                data_root: root.path().into(),
                inherited_env: Default::default(),
                env: Default::default(),
                cols: 32,
                rows: 5,
            },
            terminal: TerminalOptions::new(32, 5, 8, 16),
            journal: JournalOptions::default(),
            restored_history: Vec::new(),
            screen_recovery: None,
            collect_history: false,
        };
        let mut journal =
            SegmentJournal::open(root.path(), &options.session_id, options.journal.clone())?;
        let append = |journal: &mut SegmentJournal, sequence, data: &[u8]| {
            journal.append(&Record {
                timestamp: 0,
                frame: Frame::Output {
                    sequence,
                    data: data.to_vec(),
                },
            })?;
            journal.flush()
        };
        append(&mut journal, 1, b"first\r\n")?;
        assert_eq!(recover_screen(&options, &journal)?.history_gap, None);
        append(&mut journal, 3, b"last\r\n")?;
        let mut recovered = recover_screen(&options, &journal)?;
        assert_eq!(recovered.history_gap, Some(HistoryGapCode::MissingSegment));
        let screen = recovered.terminals[1].screen()?;
        let rows: Vec<String> = screen
            .cells
            .chunks(screen.cols)
            .take(2)
            .map(|row| {
                row.iter()
                    .map(|cell| cell.text.as_str())
                    .collect::<String>()
                    .trim()
                    .into()
            })
            .collect();
        assert_eq!(rows, ["first", "last"]);

        append(&mut journal, 4, b"trailing\r\n")?;
        let path = journal.directory().join("segment-000001.mtj");
        let bytes = std::fs::read(&path)?;
        let mut corrupted = bytes.clone();
        let middle_payload = corrupted
            .windows(b"last\r\n".len())
            .position(|bytes| bytes == b"last\r\n")
            .context("middle frame payload")?;
        corrupted[middle_payload] ^= 1;
        std::fs::write(&path, corrupted)?;
        let result = recover_screen(&options, &journal);
        std::fs::write(path, bytes)?;
        assert_eq!(result?.history_gap, Some(HistoryGapCode::CorruptSegment));
        Ok(())
    }
}
