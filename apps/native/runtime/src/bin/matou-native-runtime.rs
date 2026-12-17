//! Private native child. Only protocol messages go to stdout.
use std::{io, sync::mpsc, thread};

use anyhow::{Context, Result, bail};
use matou_native_runtime::{
    host::{Command, Event, LaunchOptions, RuntimeHost},
    protocol::{
        ClientMessage, Features, ServerMessage, VERSION, accept_hello, read_messages, write_message,
    },
};

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1).peekable();
    if args
        .peek()
        .is_some_and(|arg| arg == matou_native_runtime::model_router::WATCHDOG_MODE)
    {
        args.next();
        let directory = args.next().context("Expected model router directory")?;
        if args.next().is_some() {
            bail!("Unexpected model router watchdog arguments");
        }
        return matou_native_runtime::model_router::run_watchdog(std::path::Path::new(&directory));
    }
    let options = LaunchOptions::from_args(args)?;
    if std::env::var_os("MATOU_FOURCARDS").is_some() || std::env::var_os("MATOU_FOURCARDS_RUN").is_some() {
        #[cfg(all(unix, debug_assertions, feature="conversation-fake"))]
        check_private_run(&options)?;
        #[cfg(not(all(unix, debug_assertions, feature="conversation-fake")))]
        bail!("four-card fixture unavailable");
    }
    matou_native_core::panic_log::install(&options.data_root);
    // Move this same persistent parser to the reader thread after Hello. Creating
    // another parser would lose any commands already buffered alongside Hello.
    let mut messages = read_messages::<ClientMessage>(io::stdin());
    let features = match messages.next().context("expected native runtime Hello")?? {
        ClientMessage::Hello { version, features } => {
            accept_hello(version, Features::local(), features)?
        }
        ClientMessage::Command(_) => bail!("first native runtime message must be Hello"),
    };
    let mut stdout = io::stdout().lock();
    write_message(
        &mut stdout,
        &ServerMessage::Hello {
            version: VERSION,
            features,
        },
    )?;

    #[cfg(target_os = "macos")]
    if let Err(error) = raise_session_file_limit() {
        eprintln!("could not raise the runtime open-file limit: {error}");
    }

    // No runtime, database or PTY exists before valid Hello above. Ready from the
    // real owner, not the protocol Hello, signals successful domain initialization.
    let mut host = RuntimeHost::start_negotiated(options,features)?;
    let commands = host.commands.clone();
    let request_shutdown = host.shutdown_request();
    let (input_result, receive_input_result) = mpsc::channel();
    let pump_result = (|| -> Result<()> {
        thread::Builder::new()
            .name("matou-runtime-input".into())
            .spawn(move || {
                let result = (|| -> Result<bool> {
                    for message in messages {
                        match message.context("decode native runtime command")? {
                            ClientMessage::Command(Command::Conversation {action,..}) if action.requires_composer() && !features.composer_v1 => bail!("unnegotiated composer"),
                            ClientMessage::Command(Command::Shutdown) => return Ok(true),
                            ClientMessage::Command(command) => commands
                                .send(command)
                                .context("forward native runtime command")?,
                            ClientMessage::Hello { .. } => {
                                bail!("native runtime Hello must not be repeated");
                            }
                        }
                    }
                    Ok(false)
                })();
                let clean_exit = matches!(result, Ok(true));
                // Publish the decode/EOF outcome before the owner can close, so
                // Event::Closed cannot race ahead and hide an input error.
                let _ = input_result.send(result.map(|_| ()));
                request_shutdown(clean_exit);
            })
            .context("start native runtime input reader")?;
        loop {
            let event = host
                .events
                .recv_blocking()
                .context("native runtime event stream ended without Closed")?;
            if !features.permits_event(&event) {
                continue;
            }
            let closed = matches!(&event, Event::Closed);
            write_message(&mut stdout, &ServerMessage::Event(event))?;
            if closed {
                return Ok(());
            }
        }
    })();
    // Always join the domain owner, including pipe-write or reader-start failure.
    // Its actual error takes precedence over input-forwarding/pipe symptoms.
    host.shutdown()?;
    pump_result?;
    match receive_input_result.try_recv() {
        Ok(result) => result,
        Err(mpsc::TryRecvError::Empty) => Ok(()),
        Err(mpsc::TryRecvError::Disconnected) => {
            bail!("native runtime input reader ended without an outcome")
        }
    }
    // Do not join the stdin reader: the host may finish while it is blocked in
    // stdin. Returning exits this dedicated child and ends that I/O thread.
}
include!("fourcards_guard.inc");

// A Finder-launched runtime commonly inherits 256 slots shared by every terminal,
// journal and agent connection. Increase the soft limit before opening any of them.
#[cfg(target_os = "macos")]
fn raise_session_file_limit() -> io::Result<()> {
    const TARGET: libc::rlim_t = 10_240;
    let mut limits = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let target = TARGET.min(limits.rlim_max);
    if limits.rlim_cur >= target {
        return Ok(());
    }
    // Darwin can report an unlimited hard limit even when the kernel enforces
    // a smaller per-process ceiling.
    let mut mib = [libc::CTL_KERN, libc::KERN_MAXFILESPERPROC];
    let mut ceiling: libc::c_int = 0;
    let mut len = std::mem::size_of_val(&ceiling);
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            (&raw mut ceiling).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let target = target.min(ceiling as libc::rlim_t);
    if target > limits.rlim_cur {
        limits.rlim_cur = target;
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limits) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
