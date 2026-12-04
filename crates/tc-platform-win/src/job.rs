//! RAII Win32 Job Object guard (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) for helper child processes.
//!
//! Attaching a long-lived or warm-cached helper child (such as `yal.exe --ocr-worker`)
//! to a kill-on-close Job Object guarantees Windows immediately reaps the helper if the
//! parent `yal.exe` exits or crashes, leaving zero orphaned processes behind.

use std::ffi::c_void;

use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

use crate::handle::OwnedHandle;

/// Owns a Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
/// Dropping the guard closes the job handle and terminates every process assigned to it.
pub struct ChildJobGuard {
    _job: OwnedHandle,
}

// SAFETY: Win32 Job Object `HANDLE`s are process-wide kernel handles safe to send across threads.
unsafe impl Send for ChildJobGuard {}

impl ChildJobGuard {
    /// Create a kill-on-close Job Object and assign the child process handle `raw_process_handle`
    /// (from `std::os::windows::io::AsRawHandle::as_raw_handle`) to it.
    pub fn attach(raw_process_handle: *mut c_void) -> Option<Self> {
        if raw_process_handle.is_null() {
            return None;
        }
        // SAFETY: `CreateJobObjectW(None, null)` creates an anonymous Job Object with no preconditions.
        let raw_job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.ok()?;
        if raw_job.is_invalid() {
            return None;
        }
        let job = OwnedHandle(raw_job);

        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `job.raw()` is a valid Job Object handle and `info` matches `JobObjectExtendedLimitInformation`.
        let configured = unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured.is_err() {
            return None;
        }

        // SAFETY: `job.raw()` is a valid Job Object and `raw_process_handle` is a live child process handle.
        if unsafe { AssignProcessToJobObject(job.raw(), HANDLE(raw_process_handle)) }.is_err() {
            return None;
        }

        Some(Self { _job: job })
    }
}
