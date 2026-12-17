//! For short-lived Antigravity commands. A wrapper must not be able to
//! launch its CLI between spawn and assignment to the kill-on-close job.
use anyhow::{Result, bail, ensure};
use std::{
    io::{self, Read},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Child, ChildStdout, Command},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_BROKEN_PIPE, HANDLE, INVALID_HANDLE_VALUE},
    System::{Diagnostics::ToolHelp::*, JobObjects::*, Pipes::PeekNamedPipe, Threading::*},
};

pub(super) struct Job(OwnedHandle);

// Only called with newly created, caller-owned kernel handles.
fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

impl Job {
    pub(super) fn prepare(cmd: &mut Command) -> Result<Self> {
        let job = owned(unsafe { CreateJobObjectW(ptr::null(), ptr::null()) })?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                ptr::from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        Ok(Self(job))
    }

    pub(super) fn start(&self, child: &Child) -> Result<()> {
        // Stable std doesn't expose the primary thread handle. Require a single
        // suspended thread and verify the opened handle's owner before resume.
        unsafe {
            if AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) == 0 {
                return Err(io::Error::last_os_error().into());
            }
            let snapshot = owned(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0))?;
            let mut entry = THREADENTRY32 {
                dwSize: size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut thread = None;
            let mut more = Thread32First(snapshot.as_raw_handle(), &mut entry);
            while more != 0 {
                if entry.th32OwnerProcessID == child.id() {
                    ensure!(thread.is_none(), "Ambiguous probe thread");
                    thread = Some(owned(OpenThread(
                        THREAD_QUERY_LIMITED_INFORMATION | THREAD_SUSPEND_RESUME,
                        0,
                        entry.th32ThreadID,
                    ))?);
                }
                more = Thread32Next(snapshot.as_raw_handle(), &mut entry);
            }
            let Some(thread) = thread else {
                bail!("Missing probe thread")
            };
            ensure!(
                GetProcessIdOfThread(thread.as_raw_handle()) == child.id()
                    && ResumeThread(thread.as_raw_handle()) == 1,
                "Cannot start probe thread"
            );
        }
        Ok(())
    }
}

// A temporarily empty pipe is not EOF, even after the wrapper has exited.
pub(super) fn drain(pipe: &mut ChildStdout, output: &mut Vec<u8>, limit: usize) -> Result<bool> {
    let mut available = 0;
    if unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            &mut available,
            ptr::null_mut(),
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
            return Ok(true);
        }
        return Err(error.into());
    }
    let count = (available as usize).min(limit + 1 - output.len());
    if count != 0 {
        pipe.take(count as u64).read_to_end(output)?;
        ensure!(output.len() <= limit, "Antigravity output too long");
    }
    Ok(false)
}
