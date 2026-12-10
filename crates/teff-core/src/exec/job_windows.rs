//! Windows process trees through Job Objects. Each child gets its own job with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`: closing the handle (the owner dropped, or teff
//! killed) kills the tree, and killing one child's tree leaves the owner's other children
//! alone. This file holds the only `unsafe` code in the workspace.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::time::Duration;

use tokio::process::{Child, Command};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows::core::PCWSTR;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn prepare(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// A child's job. The handle is kept as an integer so the type is `Send + Sync`.
pub struct Group {
    job: Option<isize>,
    pid: Option<u32>,
}

fn handle(raw: isize) -> HANDLE {
    HANDLE(raw as *mut c_void)
}

fn create_job() -> Option<isize> {
    // SAFETY: no pointers are passed (no security attributes, no name); the returned handle
    // is owned by the caller and closed in `Group::drop` or on the error paths below.
    let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.ok()?;
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: `job` is the valid handle created above; `info` is a live, correctly sized
    // JOBOBJECT_EXTENDED_LIMIT_INFORMATION for the information class passed with it.
    let set = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast::<c_void>(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if set.is_err() {
        // SAFETY: `job` is valid and not used again.
        let _ = unsafe { CloseHandle(job) };
        return None;
    }
    Some(job.0 as isize)
}

impl Group {
    /// Puts a just-spawned child in a new job. When that fails (the process is in a job that
    /// forbids nesting), the group falls back to `taskkill /T` for kills.
    pub fn attach(child: &Child) -> Group {
        let job = create_job().and_then(|job| {
            let assigned = child.raw_handle().is_some_and(|process| {
                // SAFETY: `job` is a valid job handle owned here; `process` is the handle of
                // the child, which `child` keeps open for the duration of this call.
                unsafe { AssignProcessToJobObject(handle(job), HANDLE(process)) }.is_ok()
            });
            if assigned {
                Some(job)
            } else {
                // SAFETY: `job` is valid and not used again.
                let _ = unsafe { CloseHandle(handle(job)) };
                None
            }
        });
        Group {
            job,
            pid: child.id(),
        }
    }

    /// Kills every process in the tree. Returns once the kill is issued.
    pub fn terminate(&self) {
        match self.job {
            Some(job) => {
                // SAFETY: `job` is the valid handle this group owns until it is dropped.
                let _ = unsafe { TerminateJobObject(handle(job), 1) };
            }
            None => self.taskkill(),
        }
    }

    fn taskkill(&self) {
        use std::os::windows::process::CommandExt;
        let Some(pid) = self.pid else { return };
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }

    /// True when nothing in the job is running any more.
    pub fn gone(&self) -> bool {
        let Some(job) = self.job else { return true };
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: `job` is the valid handle this group owns; `info` is a live, correctly sized
        // JOBOBJECT_BASIC_ACCOUNTING_INFORMATION for the information class passed with it.
        let queried = unsafe {
            QueryInformationJobObject(
                Some(handle(job)),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast::<c_void>(),
                std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )
        };
        queried.is_ok() && info.ActiveProcesses == 0
    }

    pub fn note_exit(&self) {}
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(job) = self.job {
            // SAFETY: `job` is valid, owned by this group and closed exactly once, here.
            // KILL_ON_JOB_CLOSE ends whatever is still in the job.
            let _ = unsafe { CloseHandle(handle(job)) };
        }
    }
}

pub async fn kill_tree(group: &Group, child: &mut Child) {
    group.terminate();
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}
