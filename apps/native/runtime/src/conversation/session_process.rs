//! Only stdio children owned by an individual conversation adapter. Never used
//! for terminal shells, managed tasks, or the runtime itself.
use std::{
    io,
    process::{Child, Command},
    sync::{Arc, Mutex},
};

#[cfg(any(unix, test))]
use std::time::{Duration, Instant};

/// Independent OS resources; this never locks the adapter or worker join.
#[derive(Default)]
pub(super) struct ReclaimRegistry {
    resources: Mutex<Vec<ReclaimHandle>>,
    closed: std::sync::atomic::AtomicBool,
}

#[derive(Clone)]
pub(super) struct ReclaimHandle {
    operation: Arc<dyn Fn() -> io::Result<()> + Send + Sync>,
    // 0 = connected/unverified, 1 = disconnected and stopped, 2 = stop_unconfirmed.
    remote: Option<Arc<std::sync::atomic::AtomicU8>>,
}

impl ReclaimRegistry {
    pub(super) fn register(&self, handle: ReclaimHandle) -> io::Result<()> {
        let mut resources = self.resources.lock().unwrap();
        // A child racing force close must be reclaimed before it can escape.
        resources.push(handle);
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            // Keep the handle even on failure so the next forced retry still
            // owns the child created concurrently with shutdown.
            (resources.last().unwrap().operation)()?;
        }
        Ok(())
    }

    pub(super) fn force_reclaim(&self) -> anyhow::Result<()> {
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
        let resources = self.resources.lock().unwrap();
        anyhow::ensure!(
            !resources.is_empty(),
            "No independent resource handle registered; shutdown remains unconfirmed"
        );
        let mut failures = Vec::new();
        for handle in resources.iter() {
            if let Err(error) = (handle.operation)() {
                failures.push(error.to_string());
            }
        }
        anyhow::ensure!(failures.is_empty(), "{}", failures.join("; "));
        Ok(())
    }

    pub(super) fn can_abandon_remote(&self) -> bool {
        let resources = self.resources.lock().unwrap();
        let status = |handle: &ReclaimHandle| {
            handle
                .remote
                .as_ref()
                .map(|state| state.load(std::sync::atomic::Ordering::Acquire))
        };
        !resources.is_empty()
            && resources
                .iter()
                .all(|handle| matches!(status(handle), Some(1 | 2)))
            && resources.iter().any(|handle| status(handle) == Some(2))
    }

    /// Install only for a connection without an owned local provider process.
    /// Disconnect and the fresh stop probe are independent of adapter polling.
    pub(super) fn register_remote(
        self: &Arc<Self>,
        disconnect: impl Fn() -> io::Result<()> + Send + Sync + 'static,
        probe_stopped: impl Fn() -> io::Result<bool> + Send + Sync + 'static,
    ) -> io::Result<()> {
        let state = Arc::new(std::sync::atomic::AtomicU8::new(0));
        self.register(ReclaimHandle { remote: Some(state.clone()), operation: Arc::new(move || {
            state.store(0, std::sync::atomic::Ordering::Release);
            disconnect()?;
            match probe_stopped() {
                Ok(true) => {
                    state.store(1, std::sync::atomic::Ordering::Release);
                    Ok(())
                },
                Ok(false) => {
                    state.store(2, std::sync::atomic::Ordering::Release);
                    Err(io::Error::other("stop_unconfirmed: local connection disconnected; remote stop not confirmed"))
                }
                Err(error) => Err(error),
            }
        }) })
    }
}

#[cfg(unix)]
struct UnixReclaim(Mutex<Option<UnixGroup>>);

#[cfg(unix)]
#[derive(Clone, Copy)]
struct UnixGroup {
    id: i32,
    birth: Option<(u64, u64)>,
}

#[cfg(target_os = "macos")]
fn process_birth(pid: i32) -> io::Result<Option<(u64, u64)>> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>();
    let read = unsafe {
        libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size as i32)
    };
    if read == size as i32 {
        let info = unsafe { info.assume_init() };
        return Ok(Some((info.pbi_start_tvsec, info.pbi_start_tvusec)));
    }
    let error = io::Error::last_os_error();
    if matches!(error.raw_os_error(), Some(libc::ESRCH | libc::ENOENT)) {
        Ok(None)
    } else { Err(error) }
}

#[cfg(target_os = "linux")]
fn process_birth(pid: i32) -> io::Result<Option<(u64, u64)>> {
    let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let start = stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(19))
        .and_then(|start| start.parse().ok())
        .ok_or_else(|| io::Error::other("process birth identity unavailable"))?;
    Ok(Some((start, 0)))
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn process_birth(_pid: i32) -> io::Result<Option<(u64, u64)>> {
    Err(io::Error::other("independent process identity unsupported"))
}

#[cfg(unix)]
impl UnixReclaim {
    fn exists(group: i32) -> io::Result<bool> {
        if unsafe { libc::killpg(group, 0) } == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(false)
        } else {
            Err(error)
        }
    }

    fn confirm_gone(&self) -> io::Result<()> {
        let mut group = self.0.lock().unwrap();
        if let Some(owner) = *group
            && !Self::exists(owner.id)?
        {
            *group = None;
        }
        Ok(())
    }

    fn force(&self) -> io::Result<()> {
        let mut slot = self.0.lock().unwrap();
        let Some(owner) = *slot else {
            return Ok(());
        };
        let group = owner.id;
        // A normally reaped group may later have its numerical ID recycled.
        // Never signal a replacement group leader with a different birth time.
        if let Some(current) = process_birth(group)? {
            match owner.birth {
                Some(original) if original != current => { *slot = None; return Ok(()); }
                None => return Err(io::Error::other("cannot verify conversation process ownership")),
                _ => (),
            }
        }
        if unsafe { libc::killpg(group, libc::SIGKILL) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            // Reap only our own group leader if its worker is stuck. Child::wait
            // may subsequently report ECHILD; its cached graceful result remains
            // separate from this verified OS reclamation result.
            unsafe {
                libc::waitpid(group, std::ptr::null_mut(), libc::WNOHANG);
            }
            // On macOS a dying child can briefly report EPERM to killpg(0)
            // until reaped. Only ESRCH proves that all group members exited.
            match Self::exists(group) {
                Ok(false) => break,
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied
                    && Instant::now() < deadline => {}
                Err(error) => return Err(error),
                Ok(true) if Instant::now() >= deadline => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "conversation process group still exists",
                    ));
                }
                Ok(true) => {}
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        *slot = None;
        Ok(())
    }
}

pub(super) struct SessionProcess {
    pub(super) child: Child,
    #[cfg(unix)]
    reclaim: Arc<UnixReclaim>,
    #[cfg(windows)]
    job: Arc<windows::Job>,
}

impl SessionProcess {
    pub(super) fn spawn(command: &mut Command) -> io::Result<Self> {
        #[cfg(windows)]
        {
            windows::Job::spawn(command)
        }
        #[cfg(not(windows))]
        {
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                command.process_group(0);
            }
            let child = command.spawn()?;
            Ok(Self {
                #[cfg(unix)]
                reclaim: Arc::new(UnixReclaim(Mutex::new(Some(UnixGroup {
                    id: child.id() as i32,
                    birth: process_birth(child.id() as i32).ok().flatten(),
                })))),
                child,
            })
        }
    }

    pub(super) fn register_reclaim(&self, signal: &super::ShutdownSignal) -> io::Result<()> {
        #[cfg(unix)]
        let handle = {
            let group = self.reclaim.clone();
            ReclaimHandle {
                remote: None,
                operation: Arc::new(move || group.force()),
            }
        };
        #[cfg(windows)]
        let handle = {
            let job = self.job.clone();
            ReclaimHandle {
                remote: None,
                operation: Arc::new(move || job.terminate()),
            }
        };
        signal.1.register(handle)
    }

    pub(super) fn terminate(&mut self) -> io::Result<()> {
        #[cfg(windows)]
        self.job.terminate()?;
        if self.child.try_wait()?.is_none() {
            #[cfg(not(windows))]
            if let Err(error) = self.child.kill()
                && self.child.try_wait()?.is_none()
            {
                return Err(error);
            }
            self.child.wait()?;
        }
        #[cfg(unix)]
        let _ = self.reclaim.confirm_gone();
        Ok(())
    }
}

// The registry retains an independent job handle on Windows. The original
// process owner must still stop its job on drop rather than postponing the
// existing pipe-setup-failure fallback until the registry is dropped.
impl Drop for SessionProcess {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

#[cfg(any(windows, test))]
fn job_process_ids(
    mut query: impl FnMut(&mut [usize]) -> io::Result<()>,
) -> io::Result<Vec<usize>> {
    // JOBOBJECT_BASIC_PROCESS_ID_LIST: two DWORD counts, then ULONG_PTR IDs.
    const HEADER: usize = 8 / size_of::<usize>();
    let mut buffer = vec![0; HEADER + 16];
    loop {
        match query(&mut buffer) {
            Ok(()) => {
                // The initialized usize storage has room and alignment for both DWORDs.
                let [assigned, listed] = unsafe { *buffer.as_ptr().cast::<[u32; 2]>() };
                if assigned == listed {
                    return Ok(buffer[HEADER..HEADER + listed as usize].to_vec());
                }
            }
            Err(error) if error.raw_os_error() == Some(234) => {} // ERROR_MORE_DATA
            Err(error) => return Err(error),
        }
        if buffer.len() >= 1 << 20 {
            return Err(io::Error::other("conversation job process list incomplete"));
        }
        buffer.resize(buffer.len() * 2, 0);
    }
}

#[cfg(test)]
#[test]
fn job_process_ids_retries_truncated_snapshots_and_skips_header_and_padding() {
    let mut calls = 0;
    let ids = job_process_ids(|buffer| {
        calls += 1;
        let header = 8 / size_of::<usize>();
        let listed = if calls == 1 { 1u32 } else { 2 };
        let bytes = [2u32.to_ne_bytes(), listed.to_ne_bytes()].concat();
        for (word, chunk) in buffer
            .iter_mut()
            .zip(bytes.chunks_exact(size_of::<usize>()))
        {
            *word = usize::from_ne_bytes(chunk.try_into().unwrap());
        }
        buffer[header..header + 2].copy_from_slice(&[41, 73]);
        Ok(())
    })
    .unwrap();
    assert_eq!(ids, [41, 73]);
    assert_eq!(calls, 2);
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{
        ffi::c_void,
        os::windows::{
            io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
            process::CommandExt,
        },
        ptr,
        time::{Duration, Instant},
    };

    const CREATE_SUSPENDED: u32 = 0x4;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION: i32 = 1;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        process_time: i64,
        job_time: i64,
        flags: u32,
        min_working_set: usize,
        max_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io_counters: [u64; 6],
        memory_limits_and_peaks: [usize; 4],
    }

    #[repr(C)]
    #[derive(Default)]
    struct Accounting {
        times: [i64; 4],
        page_faults: u32,
        total_processes: u32,
        active_processes: u32,
        terminated_processes: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleA(name: *const std::ffi::c_char) -> RawHandle;
        fn GetProcAddress(
            module: RawHandle,
            name: *const std::ffi::c_char,
        ) -> Option<ResumeProcess>;
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> RawHandle;
        fn SetInformationJobObject(
            job: RawHandle,
            class: i32,
            data: *const ExtendedLimits,
            size: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
        fn TerminateJobObject(job: RawHandle, code: u32) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
        fn IsProcessInJob(process: RawHandle, job: RawHandle, member: *mut i32) -> i32;
        fn WaitForSingleObject(handle: RawHandle, milliseconds: u32) -> u32;
        fn QueryInformationJobObject(
            job: RawHandle,
            class: i32,
            data: *mut c_void,
            size: u32,
            written: *mut u32,
        ) -> i32;
    }

    // Stable std::process::Child exposes the process handle, not its initial
    // thread. Resume only this newly created suspended process, never by PID.
    type ResumeProcess = unsafe extern "system" fn(RawHandle) -> i32;

    fn resume_function() -> io::Result<ResumeProcess> {
        // Resolve before spawning. If the native API is unavailable, fail the
        // launch rather than loading a runtime with a hard import or racing a shim.
        let module = unsafe { GetModuleHandleA(c"ntdll.dll".as_ptr()) };
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        // NtResumeProcess(HANDLE) returns NTSTATUS. ntdll stays loaded for
        // the lifetime of this process; no module reference is acquired here.
        unsafe { GetProcAddress(module, c"NtResumeProcess".as_ptr()) }
            .ok_or_else(io::Error::last_os_error)
    }

    #[cfg(test)]
    pub(super) fn exit_signaled(handle: &OwnedHandle) -> bool {
        match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
            0 => true,
            258 => false,
            _ => panic!("probe leaf exit: {}", io::Error::last_os_error()),
        }
    }

    pub(super) struct Job(OwnedHandle);

    impl Job {
        pub(super) fn spawn(command: &mut Command) -> io::Result<SessionProcess> {
            let resume = resume_function()?;
            // Unnamed and non-inheritable: only this adapter holds a job handle.
            let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self(unsafe { OwnedHandle::from_raw_handle(raw) });
            let mut limits = ExtendedLimits::default();
            limits.basic.flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if unsafe {
                SetInformationJobObject(
                    raw,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    &limits,
                    size_of::<ExtendedLimits>() as u32,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            // Even a .cmd shim must not execute before assignment. Keep std's
            // argument escaping, environment, cwd and pipe inheritance intact.
            let mut child = command
                .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
                .spawn()?;
            let process = child.as_raw_handle();
            if unsafe { AssignProcessToJobObject(raw, process) } == 0 {
                let error = io::Error::last_os_error();
                // No job owns it yet; never leave a suspended wrapper behind.
                child.kill()?;
                child.wait()?;
                return Err(error);
            }
            let status = unsafe { resume(process) };
            if status < 0 {
                drop(job);
                child.wait()?;
                return Err(io::Error::other(format!(
                    "resume conversation process: NTSTATUS {status:#x}"
                )));
            }
            Ok(SessionProcess {
                child,
                job: Arc::new(job),
            })
        }

        fn active(&self) -> io::Result<bool> {
            let mut info = Accounting::default();
            if unsafe {
                QueryInformationJobObject(
                    self.0.as_raw_handle(),
                    JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION,
                    ptr::from_mut(&mut info).cast(),
                    size_of::<Accounting>() as u32,
                    ptr::null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(info.active_processes != 0)
        }

        pub(super) fn members(&self) -> io::Result<Vec<(u32, OwnedHandle)>> {
            const JOB_OBJECT_BASIC_PROCESS_ID_LIST: i32 = 3;
            const SYNCHRONIZE: u32 = 0x00100000;
            const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
            let job = self.0.as_raw_handle();
            let ids = job_process_ids(|buffer| {
                if unsafe {
                    QueryInformationJobObject(
                        job,
                        JOB_OBJECT_BASIC_PROCESS_ID_LIST,
                        buffer.as_mut_ptr().cast(),
                        std::mem::size_of_val(buffer) as u32,
                        ptr::null_mut(),
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            })?;
            let mut handles = Vec::with_capacity(ids.len());
            for id in ids {
                let pid = id as u32;
                let raw =
                    unsafe { OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
                if raw.is_null() {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() == Some(87) {
                        // PID already gone
                        continue;
                    }
                    return Err(error);
                }
                let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
                // A PID can be recycled between listing and opening. Never wait
                // on a replacement outside this job, or terminate by PID.
                let mut member = 0;
                if unsafe { IsProcessInJob(raw, job, &mut member) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                if member != 0 {
                    handles.push((pid, handle));
                }
            }
            Ok(handles)
        }

        pub(super) fn terminate(&self) -> io::Result<()> {
            // Keep process handles before termination removes IDs from the job.
            // Even a failed snapshot must not prevent the job-wide stop.
            let members = self.members();
            if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let deadline = Instant::now() + Duration::from_secs(1);
            for (pid, handle) in members? {
                let remaining = deadline.saturating_duration_since(Instant::now());
                match unsafe {
                    WaitForSingleObject(handle.as_raw_handle(), remaining.as_millis() as u32)
                } {
                    0 => (),
                    258 => {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("conversation job process {pid} did not exit"),
                        ));
                    }
                    _ => return Err(io::Error::last_os_error()),
                }
            }
            // Also check for members created between the snapshot and termination.
            while self.active()? {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "conversation job still active",
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }
    }
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;
    use std::{
        fs,
        os::windows::fs::OpenOptionsExt,
        process::Stdio,
        time::{Duration, Instant},
    };

    #[test]
    fn conversation_job_leaf() {
        let Some(path) = std::env::var_os("MATOU_TEST_JOB_LEAF") else {
            return;
        };
        let path = std::path::PathBuf::from(path);
        fs::write(path.with_extension("pid"), std::process::id().to_string()).unwrap();
        let _lock = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(path)
            .unwrap();
        std::thread::sleep(Duration::from_secs(15));
    }

    #[test]
    fn conversation_job_reaps_only_its_own_descendants_after_cmd_exits() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let wrapper = dir.path().join("private wrapper.cmd");
        fs::write(
            &wrapper,
            "@start \"\" /b \"%MATOU_TEST_EXE%\" conversation_job_leaf\r\n",
        )?;
        let start = |name: &str| -> io::Result<_> {
            let lock = dir.path().join(name);
            let mut process = SessionProcess::spawn(
                Command::new(&wrapper)
                    .env("MATOU_TEST_EXE", std::env::current_exe()?)
                    .env("MATOU_TEST_JOB_LEAF", &lock)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null()),
            )
            .unwrap_or_else(|e| panic!("{name}: spawn wrapper: {e:?}"));
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let status = process
                    .child
                    .try_wait()
                    .unwrap_or_else(|e| panic!("{name}: poll wrapper: {e:?}"));
                if let Some(status) = status {
                    assert!(status.success(), "{name}: wrapper failed: {status}");
                    match fs::File::open(&lock) {
                        Err(e) if e.raw_os_error() == Some(32) => break,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                        result => panic!("{name}: expected exclusive leaf lock, got {result:?}"),
                    }
                }
                assert!(
                    Instant::now() < deadline,
                    "{name}: wrapper={status:?}, leaf lock exists={}",
                    lock.exists()
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            // Windows may also attach a console host. Identify the test child
            // by its own PID rather than assuming it is the only job member.
            let expected: u32 = fs::read_to_string(lock.with_extension("pid"))?.parse().unwrap();
            let (pid, leaf) = process
                .job
                .members()
                .unwrap_or_else(|e| panic!("{name}: snapshot: {e:?}"))
                .into_iter()
                .find(|(pid, _)| *pid == expected)
                .unwrap_or_else(|| panic!("{name}: leaf {expected} not in its own job"));
            assert!(
                !windows::exit_signaled(&leaf),
                "{name}: leaf {pid} exited before termination"
            );
            Ok((process, lock, leaf))
        };
        let (mut first, a, first_leaf) = start("first")?;
        let (other, b, other_leaf) = start("other")?;
        assert!(
            !windows::exit_signaled(&first_leaf),
            "first leaf exited while starting other wrapper"
        );
        first.terminate().expect("terminate first conversation job");
        let released = fs::File::open(a);
        let exited = windows::exit_signaled(&first_leaf);
        released.unwrap_or_else(|e| {
            panic!("first lock immediately after terminate: {e:?}; leaf exit signaled={exited}")
        });
        assert!(exited, "first leaf still running after terminate");
        assert_eq!(
            fs::File::open(&b)
                .expect_err("other lock lost after first termination")
                .raw_os_error(),
            Some(32),
            "other lock lost after first termination"
        );
        assert!(
            !windows::exit_signaled(&other_leaf),
            "other leaf terminated with first job"
        );
        // Simulate loss of the last handle without calling TerminateJobObject.
        drop(other);
        let deadline = Instant::now() + Duration::from_secs(3);
        while fs::File::open(&b).is_err() {
            assert!(
                Instant::now() < deadline,
                "kill-on-close did not release the leaf"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}

#[cfg(test)]
mod reclaim_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn remote_abandon_requires_actual_disconnect_and_fresh_unconfirmed_probe() {
        use std::io::Read;
        use std::net::Shutdown;
        #[cfg(unix)]
        let (transport, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        #[cfg(windows)]
        let (transport, mut peer) = {
            use std::net::{TcpListener, TcpStream};
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let transport = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (peer, _) = listener.accept().unwrap();
            (transport, peer)
        };
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let registry = Arc::new(ReclaimRegistry::default());
        let disconnect_fails = Arc::new(AtomicBool::new(false));
        let confirmed = Arc::new(AtomicBool::new(false));
        let probes = Arc::new(AtomicUsize::new(0));
        registry
            .register_remote(
                {
                    let fails = disconnect_fails.clone();
                    move || {
                        if fails.load(Ordering::Acquire) {
                            return Err(io::Error::other("disconnect failed"));
                        }
                        match transport.shutdown(Shutdown::Both) {
                            Ok(()) => Ok(()),
                            Err(error) if error.kind() == io::ErrorKind::NotConnected => Ok(()),
                            Err(error) => Err(error),
                        }
                    }
                },
                {
                    let confirmed = confirmed.clone();
                    let probes = probes.clone();
                    move || {
                        probes.fetch_add(1, Ordering::Relaxed);
                        Ok(confirmed.load(Ordering::Acquire))
                    }
                },
            )
            .unwrap();
        assert!(!registry.can_abandon_remote());
        assert!(registry.force_reclaim().is_err());
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        assert_eq!(probes.load(Ordering::Relaxed), 1);
        assert!(registry.can_abandon_remote());
        disconnect_fails.store(true, Ordering::Release);
        assert!(registry.force_reclaim().is_err());
        assert!(!registry.can_abandon_remote());
        assert_eq!(probes.load(Ordering::Relaxed), 1);
        disconnect_fails.store(false, Ordering::Release);
        confirmed.store(true, Ordering::Release);
        registry.force_reclaim().unwrap();
        assert!(!registry.can_abandon_remote());
        assert_eq!(probes.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn reclaim_attempts_every_resource_and_retains_failure_for_retry() {
        let registry = ReclaimRegistry::default();
        let failed = Arc::new(AtomicBool::new(true));
        let first_calls = Arc::new(AtomicUsize::new(0));
        let second_calls = Arc::new(AtomicUsize::new(0));
        for (calls, failure) in [
            (first_calls.clone(), Some(failed.clone())),
            (second_calls.clone(), None),
        ] {
            registry
                .register(ReclaimHandle {
                    remote: None,
                    operation: Arc::new(move || {
                        calls.fetch_add(1, Ordering::Relaxed);
                        if failure.as_ref().is_some_and(|f| f.load(Ordering::Acquire)) {
                            Err(io::Error::other("still alive"))
                        } else {
                            Ok(())
                        }
                    }),
                })
                .unwrap();
        }
        assert!(registry.force_reclaim().is_err());
        assert_eq!(first_calls.load(Ordering::Relaxed), 1);
        assert_eq!(second_calls.load(Ordering::Relaxed), 1);
        assert!(!registry.can_abandon_remote());
        failed.store(false, Ordering::Release);
        registry.force_reclaim().unwrap();
        assert_eq!(first_calls.load(Ordering::Relaxed), 2);
        assert_eq!(second_calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn failed_late_registration_retains_independent_control_for_retry() {
        let registry = ReclaimRegistry::default();
        assert!(registry.force_reclaim().is_err());
        let fail = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(AtomicUsize::new(0));
        let handle = ReclaimHandle { remote: None, operation: Arc::new({
            let fail = fail.clone();
            let calls = calls.clone();
            move || {
                calls.fetch_add(1, Ordering::Relaxed);
                if fail.load(Ordering::Acquire) { Err(io::Error::other("not yet stopped")) }
                else { Ok(()) }
            }
        }) };
        assert!(registry.register(handle).is_err());
        fail.store(false, Ordering::Release);
        registry.force_reclaim().unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[cfg(unix)]
    #[test]
    fn recycled_group_leader_is_never_signaled() {
        let mut replacement = SessionProcess::spawn(
            Command::new("/bin/sh").args(["-c", "exec sleep 60"]),
        ).unwrap();
        let id = replacement.child.id() as i32;
        let (seconds, fractional) = process_birth(id).unwrap().unwrap();
        let stale = UnixReclaim(Mutex::new(Some(UnixGroup {
            id,
            birth: Some((seconds.wrapping_add(1), fractional)),
        })));
        stale.force().unwrap();
        assert!(stale.0.lock().unwrap().is_none());
        assert!(replacement.child.try_wait().unwrap().is_none());
        replacement.terminate().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn independent_handle_kills_only_owned_group_and_confirms_exit() {
        let signal = super::super::ShutdownSignal::default();
        let mut owned = SessionProcess::spawn(
            Command::new("/bin/sh").args(["-c", "sleep 60 & echo $!; wait"])
                .stdout(std::process::Stdio::piped()),
        ).unwrap();
        let mut descendant = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(owned.child.stdout.take().unwrap()),
            &mut descendant,
        ).unwrap();
        let descendant: i32 = descendant.trim().parse().unwrap();
        assert!(descendant > 0);
        let mut other =
            SessionProcess::spawn(Command::new("/bin/sh").args(["-c", "exec sleep 60"])).unwrap();
        let group = owned.child.id() as i32;
        assert_eq!(unsafe { libc::getpgid(group) }, group);
        owned.register_reclaim(&signal).unwrap();
        signal.1.force_reclaim().unwrap();
        assert!(!UnixReclaim::exists(group).unwrap());
        assert!(other.child.try_wait().unwrap().is_none());
        signal.1.force_reclaim().unwrap();
        assert!(!signal.1.can_abandon_remote());
        let _ = owned.terminate();
        other.terminate().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn process_registered_after_force_close_cannot_escape() {
        let signal = super::super::ShutdownSignal::default();
        assert!(signal.1.force_reclaim().is_err());
        let mut late =
            SessionProcess::spawn(Command::new("/bin/sh").args(["-c", "exec sleep 60"])).unwrap();
        late.register_reclaim(&signal).unwrap();
        assert!(!UnixReclaim::exists(late.child.id() as i32).unwrap());
        signal.1.force_reclaim().unwrap();
        let _ = late.terminate();
    }
}
