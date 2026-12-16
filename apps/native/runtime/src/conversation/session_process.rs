//! Only stdio children owned by an individual conversation adapter. Never used
//! for terminal shells, managed tasks, or the runtime itself.
use std::{
    io,
    process::{Child, Command},
};

pub(super) struct SessionProcess {
    pub(super) child: Child,
    #[cfg(windows)]
    job: windows::Job,
}

impl SessionProcess {
    pub(super) fn spawn(command: &mut Command) -> io::Result<Self> {
        #[cfg(windows)]
        {
            windows::Job::spawn(command)
        }
        #[cfg(not(windows))]
        {
            Ok(Self {
                child: command.spawn()?,
            })
        }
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
        Ok(())
    }
}

// On Windows the owned job handle provides the drop fallback, including
// pipe setup failure and an already exited wrapper.
#[cfg(not(windows))]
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
            Ok(SessionProcess { child, job })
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
