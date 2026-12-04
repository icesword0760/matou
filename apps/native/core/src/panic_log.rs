use std::{
    any::Any,
    backtrace::Backtrace,
    fs::{self, OpenOptions},
    io::{self, Write},
    panic::{self, Location},
    path::Path,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_LOG_BYTES: usize = 1024 * 1024;
const TRUNCATED: &str = "\n[truncated]\n";

/// Write panics to the data root before invoking the existing hook.
pub fn install(data_root: &Path) {
    let path = data_root.join("logs/panic.log");
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let timestamp = timestamp(SystemTime::now());
        let thread = thread::current();
        let backtrace = Backtrace::force_capture();
        let record = format_record(
            &timestamp,
            std::process::id(),
            thread.name(),
            panic_message(info.payload()),
            info.location(),
            &backtrace,
        );
        let _ = append_record(&path, &record);
        previous(info);
    }));
}

fn panic_message(payload: &(dyn Any + Send)) -> &str {
    if let Some(message) = payload.downcast_ref::<&str>() {
        message
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message
    } else {
        "<non-string payload>"
    }
}

fn format_record(
    timestamp: &str,
    pid: u32,
    thread_name: Option<&str>,
    message: &str,
    location: Option<&Location<'_>>,
    backtrace: &impl std::fmt::Display,
) -> String {
    let thread_name = thread_name.unwrap_or("<unnamed>");
    let location = location.map_or_else(|| "<unknown>".into(), ToString::to_string);
    let field = |value: &str| {
        // Leave space for the other fields and stack even with a very large payload.
        const MAX_FIELD_BYTES: usize = MAX_LOG_BYTES / 4;
        if value.len() > MAX_FIELD_BYTES {
            format!(
                "{} [truncated]",
                &value[..value.floor_char_boundary(MAX_FIELD_BYTES)]
            )
        } else {
            value.to_owned()
        }
    };
    format!(
        "=== panic {timestamp} ===\npid: {pid}\nthread: {}\nlocation: {}\nmessage: {}\nbacktrace:\n{backtrace}\n\n",
        field(thread_name),
        field(&location),
        field(message),
    )
}

fn append_record(path: &Path, record: &str) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    fs::create_dir_all(directory)?;

    // A separate file keeps the same lock across rotations. Independent opens
    // serialize writers from both threads and the two processes sharing a root.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;

    let shortened;
    let record = if record.len() > MAX_LOG_BYTES {
        let end = record.floor_char_boundary(MAX_LOG_BYTES - TRUNCATED.len());
        shortened = format!("{}{TRUNCATED}", &record[..end]);
        shortened.as_str()
    } else {
        record
    };
    match fs::metadata(path) {
        Ok(metadata)
            if metadata.len().saturating_add(record.len() as u64) > MAX_LOG_BYTES as u64 =>
        {
            fs::rename(path, path.with_extension("log.1"))?;
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(record.as_bytes())
}

fn timestamp(now: SystemTime) -> String {
    match now.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => local_timestamp(elapsed)
            .unwrap_or_else(|| format!("unix:{} (UTC+00:00)", elapsed.as_secs())),
        Err(error) => format!("unix:-{} (UTC+00:00)", error.duration().as_secs()),
    }
}

fn format_offset(seconds: i64) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let minutes = seconds.unsigned_abs() / 60;
    format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

#[cfg(all(
    any(target_os = "macos", target_os = "linux"),
    target_pointer_width = "64"
))]
fn local_timestamp(elapsed: Duration) -> Option<String> {
    use std::{
        ffi::{c_char, c_int, c_long},
        mem::MaybeUninit,
    };

    #[repr(C)]
    struct Tm {
        second: c_int,
        minute: c_int,
        hour: c_int,
        day: c_int,
        month: c_int,
        year: c_int,
        weekday: c_int,
        year_day: c_int,
        is_dst: c_int,
        utc_offset: c_long,
        zone: *const c_char,
    }
    unsafe extern "C" {
        fn localtime_r(seconds: *const c_long, output: *mut Tm) -> *mut Tm;
    }

    let seconds = c_long::try_from(elapsed.as_secs()).ok()?;
    let mut local = MaybeUninit::uninit();
    // SAFETY: Tm matches struct tm on these targets. A non-null return means
    // localtime_r initialized the caller-owned buffer.
    let local = unsafe {
        if localtime_r(&seconds, local.as_mut_ptr()).is_null() {
            return None;
        }
        local.assume_init()
    };
    let offset = format_offset(local.utc_offset);
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{offset}",
        i64::from(local.year) + 1900,
        i64::from(local.month) + 1,
        local.day,
        local.hour,
        local.minute,
        local.second,
    ))
}

#[cfg(windows)]
fn local_timestamp(elapsed: Duration) -> Option<String> {
    use std::{ffi::c_void, ptr};

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct CalendarTime {
        year: u16,
        month: u16,
        weekday: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FileTimeToSystemTime(input: *const FileTime, output: *mut CalendarTime) -> i32;
        fn SystemTimeToTzSpecificLocalTimeEx(
            zone: *const c_void,
            utc: *const CalendarTime,
            local: *mut CalendarTime,
        ) -> i32;
        fn SystemTimeToFileTime(input: *const CalendarTime, output: *mut FileTime) -> i32;
    }

    const TICKS_PER_SECOND: u64 = 10_000_000;
    let ticks = elapsed
        .as_secs()
        .checked_add(11_644_473_600)?
        .checked_mul(TICKS_PER_SECOND)?;
    let input = FileTime {
        low: ticks as u32,
        high: (ticks >> 32) as u32,
    };
    let mut utc = CalendarTime::default();
    let mut local = CalendarTime::default();
    let mut local_as_utc = FileTime { low: 0, high: 0 };
    // SAFETY: the structs match FILETIME and SYSTEMTIME, with separate input
    // and output buffers. A null zone selects the system's dynamic time zone.
    // Reinterpreting the local calendar as UTC gives the offset at this instant,
    // including DST and changes of calendar day or year.
    unsafe {
        if FileTimeToSystemTime(&input, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTimeEx(ptr::null(), &utc, &mut local) == 0
            || SystemTimeToFileTime(&local, &mut local_as_utc) == 0
        {
            return None;
        }
    }
    let local_ticks = (u64::from(local_as_utc.high) << 32) | u64::from(local_as_utc.low);
    let offset = format_offset(
        i64::try_from(local_ticks / TICKS_PER_SECOND).ok()?
            - i64::try_from(ticks / TICKS_PER_SECOND).ok()?,
    );
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{offset}",
        local.year, local.month, local.day, local.hour, local.minute, local.second,
    ))
}

#[cfg(not(any(
    windows,
    all(
        any(target_os = "macos", target_os = "linux"),
        target_pointer_width = "64"
    ),
)))]
fn local_timestamp(_: Duration) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_record_with_location_and_backtrace() {
        let location = Location::caller();
        let record = format_record(
            "2026-12-04T16:30:00+08:00",
            123,
            Some("worker"),
            "failed",
            Some(location),
            &"   0: sample_frame",
        );
        assert_eq!(
            record,
            format!(
                "=== panic 2026-12-04T16:30:00+08:00 ===\npid: 123\nthread: worker\nlocation: {location}\nmessage: failed\nbacktrace:\n   0: sample_frame\n\n",
            ),
        );
        assert_eq!(format_offset(-12_600), "-03:30");
        assert_eq!(format_offset(20_700), "+05:45");
    }

    #[test]
    fn reads_all_payload_types() {
        assert_eq!(panic_message(&"borrowed"), "borrowed");
        assert_eq!(panic_message(&String::from("owned")), "owned");
        assert_eq!(panic_message(&42), "<non-string payload>");
    }

    #[test]
    fn appends_and_replaces_one_archive() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("logs/panic.log");
        let archived = path.with_extension("log.1");

        append_record(&path, "first\n")?;
        append_record(&path, "second\n")?;
        assert_eq!(fs::read_to_string(&path)?, "first\nsecond\n");
        assert!(!archived.exists());

        let full = "a".repeat(MAX_LOG_BYTES - 1);
        fs::write(&path, &full)?;
        append_record(&path, "b")?;
        assert!(!archived.exists());
        append_record(&path, "next\n")?;
        assert_eq!(fs::read_to_string(&path)?, "next\n");
        assert_eq!(fs::read_to_string(&archived)?, full + "b");

        let already_oversized = "c".repeat(MAX_LOG_BYTES + 1);
        fs::write(&path, &already_oversized)?;
        append_record(&path, "last\n")?;
        assert_eq!(fs::read_to_string(&path)?, "last\n");
        assert_eq!(fs::read_to_string(&archived)?, already_oversized);
        Ok(())
    }

    #[test]
    fn caps_oversized_records_at_a_utf8_boundary() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("logs/panic.log");
        let stack = "栈".repeat(MAX_LOG_BYTES / 3 + 1);
        let message = "错".repeat(MAX_LOG_BYTES / 3 + 1);
        let record = format_record("time", 123, None, &message, None, &stack);
        append_record(&path, &record)?;
        let logged = fs::read_to_string(&path)?;
        assert!(logged.len() <= MAX_LOG_BYTES);
        assert!(logged.contains("thread: <unnamed>\nlocation: <unknown>"));
        assert!(logged.contains("[truncated]\nbacktrace:\n栈"));
        assert!(logged.ends_with(TRUNCATED));
        Ok(())
    }

    #[test]
    fn concurrent_threads_append_whole_records() -> io::Result<()> {
        const WRITERS: usize = 8;
        let root = tempfile::tempdir()?;
        let path = root.path().join("logs/panic.log");
        let start = std::sync::Barrier::new(WRITERS);
        let records: Vec<_> = (0..WRITERS)
            .map(|index| format!("{index}:{}", "message".repeat(4096)))
            .collect();

        thread::scope(|scope| {
            for record in &records {
                let (path, start) = (&path, &start);
                scope.spawn(move || {
                    start.wait();
                    append_record(path, &format!("{record}\n")).unwrap();
                });
            }
        });
        let log = fs::read_to_string(&path)?;
        let mut written: Vec<_> = log.lines().collect();
        written.sort_unstable();
        assert_eq!(written, records);
        Ok(())
    }

    #[test]
    fn installed_hook_writes_before_preserving_stderr() -> io::Result<()> {
        use std::{env, process::Command};

        const CHILD_ROOT: &str = "MATOU_PANIC_LOG_TEST_ROOT";
        const MESSAGE: &str = "panic log hook fixture";
        const WRITE_FAILURE: &str = "panic log blocked destination fixture";
        if let Some(root) = env::var_os(CHILD_ROOT) {
            let root = Path::new(&root);
            let original = panic::take_hook();
            install(root);
            let result = panic::catch_unwind(|| panic!("{MESSAGE}"));
            panic::set_hook(original);
            assert!(result.is_err());

            let blocked = root.join("blocked");
            fs::write(&blocked, "not a directory")?;
            let original = panic::take_hook();
            install(&blocked);
            let result = panic::catch_unwind(|| panic!("{WRITE_FAILURE}"));
            panic::set_hook(original);
            assert!(result.is_err());
            return Ok(());
        }

        // Isolate the process-global hook from other tests.
        let root = tempfile::tempdir()?;
        let child = Command::new(env::current_exe()?)
            .args([
                "--exact",
                "panic_log::tests::installed_hook_writes_before_preserving_stderr",
                "--nocapture",
            ])
            .env(CHILD_ROOT, root.path())
            .env("RUST_BACKTRACE", "0")
            .output()?;
        let stderr = String::from_utf8_lossy(&child.stderr);
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{stdout}\n{stderr}");
        assert!(stderr.contains(MESSAGE), "{stderr}");
        assert!(stderr.contains(WRITE_FAILURE), "{stderr}");
        assert!(
            !stdout.contains(MESSAGE) && !stdout.contains(WRITE_FAILURE),
            "{stdout}"
        );

        let record = fs::read_to_string(root.path().join("logs/panic.log"))?;
        let header = record.lines().next().unwrap();
        assert!(header.starts_with("=== panic "), "{record}");
        let time = header.trim_end_matches(" ===").as_bytes();
        assert!(
            matches!(time.get(time.len() - 6), Some(b'+' | b'-')),
            "{header}"
        );
        assert_eq!(time[time.len() - 3], b':', "{header}");
        assert!(
            record.contains(
                "thread: panic_log::tests::installed_hook_writes_before_preserving_stderr"
            )
        );
        assert!(record.contains("panic_log.rs:"));
        assert!(record.contains(&format!("message: {MESSAGE}\nbacktrace:\n   0:")));
        assert!(!record.contains(WRITE_FAILURE));
        Ok(())
    }
}
