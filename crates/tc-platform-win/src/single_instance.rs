use tc_platform::SingleInstance;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_ACCESS_RIGHTS,
};

use crate::handle::OwnedHandle;
use crate::win_helpers::{lock_or_recover, to_wide};

/// The name of the mutex that keeps one instance running.
const MUTEX_NAME: &str = r"Local\YAL-single-instance";

/// A lock backed by a named mutex.
#[derive(Debug, Default)]
pub struct WindowsSingleInstance {
    handle: std::sync::Mutex<Option<OwnedHandle>>,
}

impl WindowsSingleInstance {
    pub fn new() -> WindowsSingleInstance {
        Self::default()
    }
}

impl SingleInstance for WindowsSingleInstance {
    fn acquire(&self) -> bool {
        let name = to_wide(MUTEX_NAME);
        // A mutex that already exists is how the second instance finds the first one.
        let Ok(created) = (unsafe { CreateMutexW(None, true, PCWSTR(name.as_ptr())) }) else {
            return false;
        };
        if created.is_invalid() {
            return false;
        }
        let handle = OwnedHandle(created);
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            return false;
        }
        *lock_or_recover(&self.handle) = Some(handle);
        true
    }

    fn release(&self) {
        if let Some(handle) = lock_or_recover(&self.handle).take() {
            unsafe {
                let _ = ReleaseMutex(handle.raw());
            }
        }
    }
}

impl Drop for WindowsSingleInstance {
    fn drop(&mut self) {
        self.release();
    }
}

/// Whether another instance already holds the lock, without taking it.
pub fn another_instance_is_running() -> bool {
    let name = to_wide(MUTEX_NAME);
    let Ok(existing) = (unsafe {
        OpenMutexW(
            SYNCHRONIZATION_ACCESS_RIGHTS(0x00100000),
            false,
            PCWSTR(name.as_ptr()),
        )
    }) else {
        return false;
    };
    if existing.is_invalid() {
        return false;
    }
    let _guard = OwnedHandle(existing);
    true
}
