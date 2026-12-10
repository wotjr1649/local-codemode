//! R6 parent-death containment: the Gateway puts itself in a kill-on-close Job before any child exists.
//!
//! The Job handle is the only one, not inheritable, and is never closed or terminated by the Gateway: process exit
//! closes it and so ends anything left in the Job. Only `serve` assigns a process; doctor and tests use
//! [`probe`] and [`FakeJob`].
#![allow(unsafe_code)]

use std::sync::OnceLock;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobError {
    Create,
    Configure,
    Assign,
}

/// The seam between `serve` and the Job: the real self-Job, or a fake in in-process tests.
pub trait JobProvider {
    /// Puts the current process in a kill-on-close Job, once per process.
    fn contain_self(&self) -> Result<(), JobError>;
}

/// The real Job, for `serve` only.
pub struct SelfJob;

/// The Job handle value, held until process exit and never closed by the Gateway.
static SELF_JOB: OnceLock<Result<usize, JobError>> = OnceLock::new();

impl JobProvider for SelfJob {
    fn contain_self(&self) -> Result<(), JobError> {
        SELF_JOB
            .get_or_init(|| {
                let job = create_kill_on_close()?;
                // SAFETY: job is a valid Job handle created above; the current-process pseudo handle needs no closing.
                let assigned = unsafe { AssignProcessToJobObject(job, GetCurrentProcess()) };
                if assigned.is_err() {
                    close(job);
                    return Err(JobError::Assign);
                }
                Ok(job.0 as usize)
            })
            .map(|_| ())
    }
}

/// A Job provider for tests: returns the configured result and touches no OS object.
#[derive(Clone, Copy, Debug)]
pub struct FakeJob(pub Result<(), JobError>);

impl JobProvider for FakeJob {
    fn contain_self(&self) -> Result<(), JobError> {
        self.0
    }
}

/// doctor's probe: creates and configures a kill-on-close Job without assigning any process, then closes it.
pub fn probe() -> Result<(), JobError> {
    let job = create_kill_on_close()?;
    close(job);
    Ok(())
}

fn create_kill_on_close() -> Result<HANDLE, JobError> {
    // SAFETY: no security attributes (so the handle is not inheritable) and no name; the result is checked.
    let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(|_| JobError::Create)?;
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: info is a live JOBOBJECT_EXTENDED_LIMIT_INFORMATION and the length is its exact size.
    let set = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if set.is_err() {
        close(job);
        return Err(JobError::Configure);
    }
    Ok(job)
}

/// Closes a Job handle that contains no process of ours (a failed setup or the probe).
fn close(job: HANDLE) {
    // SAFETY: job was created by this module, is still open and is closed exactly once here.
    let _ = unsafe { CloseHandle(job) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_creates_and_closes_without_assigning() {
        assert_eq!(probe(), Ok(()));
        assert_eq!(probe(), Ok(()));
    }

    #[test]
    fn fake_returns_its_result() {
        assert_eq!(FakeJob(Ok(())).contain_self(), Ok(()));
        assert_eq!(
            FakeJob(Err(JobError::Assign)).contain_self(),
            Err(JobError::Assign)
        );
    }
}
