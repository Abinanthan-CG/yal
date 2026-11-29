//! Shared RAII wrappers for Win32 kernel `HANDLE`s.

use windows::Win32::Foundation::{CloseHandle, HANDLE};

/// Owning wrapper for a Win32 kernel `HANDLE` that guarantees `CloseHandle` on drop.
#[derive(Debug)]
pub(crate) struct OwnedHandle(pub(crate) HANDLE);

// SAFETY: Win32 kernel event, file, and synchronization handles are process-wide
// object references safe to transfer between threads.
unsafe impl Send for OwnedHandle {}

// SAFETY: Concurrent Win32 wait/signal calls (`WaitForMultipleObjects`, `SetEvent`)
// on a shared kernel handle are thread-safe.
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned valid kernel handle not closed elsewhere.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Non-owning handle reference transferred across threads when lifetime is guaranteed
/// by joining the worker thread before the owning `OwnedHandle` is dropped.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SharedHandle(pub(crate) HANDLE);

// SAFETY: See `OwnedHandle` Send/Sync invariants above; callers guarantee the
// owning `OwnedHandle` outlives all uses of `SharedHandle`.
unsafe impl Send for SharedHandle {}
// SAFETY: See above.
unsafe impl Sync for SharedHandle {}

impl SharedHandle {
    pub(crate) fn raw(self) -> HANDLE {
        self.0
    }
}
