//! Pure Win32 single-thread multiplexed overlapped directory watcher (`ReadDirectoryChangesW`).
//!
//! Multiplexes up to 63 watched directory roots plus an inline 500ms debounce
//! deadline onto a **single** lightweight OS thread using `WaitForMultipleObjects`
//! (0% idle CPU, instant cancellation on drop, zero extra debouncer or per-root
//! threads).

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    ERROR_IO_PENDING, HANDLE, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, INFINITE,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::handle::{OwnedHandle, SharedHandle};

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(500);
const CHANGE_BUFFER_DWORDS: usize = 4096;
/// `MAXIMUM_WAIT_OBJECTS` (64) minus 1 slot reserved for the private stop event.
const MAX_WATCHED_ROOTS: usize = 63;

struct WatchSlot {
    dir_handle: OwnedHandle,
    io_event: OwnedHandle,
    /// Heap-boxed buffer & overlapped control block keep stable memory addresses
    /// even if unrelated slots are removed via `swap_remove`.
    buf: Box<[u32; CHANGE_BUFFER_DWORDS]>,
    overlapped: Box<OVERLAPPED>,
    pending: bool,
}

impl WatchSlot {
    fn new(dir_handle: OwnedHandle, io_event: OwnedHandle) -> Self {
        Self {
            dir_handle,
            io_event,
            buf: vec![0u32; CHANGE_BUFFER_DWORDS]
                .into_boxed_slice()
                .try_into()
                .expect("exact CHANGE_BUFFER_DWORDS length"),
            overlapped: Box::new(OVERLAPPED::default()),
            pending: false,
        }
    }

    /// Arm one asynchronous `ReadDirectoryChangesW` on this slot.
    fn arm(&mut self) -> bool {
        // SAFETY: `io_event` is an owned valid manual-reset event.
        if unsafe { ResetEvent(self.io_event.raw()) }.is_err() {
            return false;
        }
        *self.overlapped = OVERLAPPED {
            hEvent: self.io_event.raw(),
            ..Default::default()
        };
        let notify_filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_LAST_WRITE;
        let buf_byte_len = (self.buf.len() * std::mem::size_of::<u32>()) as u32;

        // SAFETY: `dir_handle` was opened with `FILE_FLAG_OVERLAPPED`; `buf` and
        // `overlapped` live at stable heap addresses until `GetOverlappedResult`
        // completes or cancels and awaits below.
        let issue_result = unsafe {
            ReadDirectoryChangesW(
                self.dir_handle.raw(),
                self.buf.as_mut_ptr() as *mut c_void,
                buf_byte_len,
                true,
                notify_filter,
                None,
                Some(&mut *self.overlapped),
                None,
            )
        };
        let queued = match issue_result {
            Ok(()) => true,
            Err(error) => error.code() == ERROR_IO_PENDING.to_hresult(),
        };
        self.pending = queued;
        queued
    }

    /// Cancel any in-flight overlapped read and wait until the kernel releases
    /// references to `buf` and `overlapped`.
    fn cancel_and_wait(&mut self) {
        if !self.pending {
            return;
        }
        let mut transferred = 0u32;
        // SAFETY: `dir_handle`, `overlapped`, and `buf` remain alive until
        // `GetOverlappedResult(..., true)` returns, preventing any kernel use-after-free.
        unsafe {
            let _ = CancelIoEx(self.dir_handle.raw(), Some(&*self.overlapped));
            let _ = GetOverlappedResult(
                self.dir_handle.raw(),
                &*self.overlapped,
                &mut transferred,
                true,
            );
        }
        self.pending = false;
    }
}

/// Watches one or more directory trees for changes and invokes a debounced callback.
pub struct FileWatcher {
    stop_event: OwnedHandle,
    watcher_thread: Option<JoinHandle<()>>,
}

impl FileWatcher {
    /// Start watching each existing directory in `roots` recursively on a single
    /// multiplexed overlapped I/O thread.
    ///
    /// `on_changed` is called after a quiet window of 500 ms following file or
    /// directory creations, renames, deletions, or writes.
    pub fn start(
        roots: Vec<PathBuf>,
        on_changed: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        // SAFETY: Creating an unnamed manual-reset, initially non-signaled Win32 event.
        let raw_stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|error| format!("file watcher stop event could not be created: {error}"))?;
        if raw_stop.is_invalid() {
            return Err("file watcher stop event handle was invalid".to_string());
        }
        let stop_event = OwnedHandle(raw_stop);

        let mut handles = Vec::new();
        for root in roots.into_iter().take(MAX_WATCHED_ROOTS) {
            if !root.is_dir() {
                continue;
            }
            let Ok(dir_handle) = open_directory_overlapped(&root) else {
                continue;
            };
            // SAFETY: Creating a per-slot unnamed manual-reset Win32 event for overlapped I/O.
            let raw_io = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
                Ok(handle) if !handle.is_invalid() => handle,
                _ => continue,
            };
            handles.push((dir_handle, OwnedHandle(raw_io)));
        }

        if handles.is_empty() {
            return Ok(Self {
                stop_event,
                watcher_thread: None,
            });
        }

        let stop_shared = SharedHandle(stop_event.raw());
        let (ready_tx, ready_rx) = mpsc::channel::<()>();

        let watcher_thread = std::thread::Builder::new()
            .name("yal-file-watcher".to_string())
            .spawn(move || {
                let slots: Vec<WatchSlot> = handles
                    .into_iter()
                    .map(|(dir, io)| WatchSlot::new(dir, io))
                    .collect();
                run_multiplexed_watcher(slots, stop_shared, on_changed, &ready_tx);
            })
            .map_err(|error| format!("file watcher thread could not start: {error}"))?;

        let _ = ready_rx.recv();

        Ok(Self {
            stop_event,
            watcher_thread: Some(watcher_thread),
        })
    }

    /// Stop the directory watcher thread cleanly.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        // SAFETY: `self.stop_event` is a valid manual-reset event kept alive until
        // after `self.watcher_thread` joins below.
        unsafe {
            let _ = SetEvent(self.stop_event.raw());
        }
        if let Some(handle) = self.watcher_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for FileWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn open_directory_overlapped(path: &Path) -> Result<OwnedHandle, String> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a valid null-terminated UTF-16 path. Opening a directory
    // with `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED` is required for
    // asynchronous `ReadDirectoryChangesW`.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .map_err(|error| {
        format!(
            "could not open watched directory {}: {error}",
            path.display()
        )
    })?;
    if handle.is_invalid() {
        return Err(format!(
            "opened directory handle was invalid: {}",
            path.display()
        ));
    }
    Ok(OwnedHandle(handle))
}

fn run_multiplexed_watcher(
    mut slots: Vec<WatchSlot>,
    stop_event: SharedHandle,
    on_changed: impl Fn() + Send + Sync + 'static,
    ready_tx: &mpsc::Sender<()>,
) {
    slots.retain_mut(WatchSlot::arm);
    let _ = ready_tx.send(());

    let mut wait_handles: Vec<HANDLE> = Vec::with_capacity(slots.len() + 1);
    let mut debounce_deadline: Option<Instant> = None;

    while !slots.is_empty() {
        wait_handles.clear();
        wait_handles.push(stop_event.raw());
        for slot in &slots {
            wait_handles.push(slot.io_event.raw());
        }

        let timeout_ms = match debounce_deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                remaining.as_millis().min(u32::MAX as u128) as u32
            }
            None => INFINITE,
        };

        // SAFETY: Every handle in `wait_handles` is a valid kernel event alive for
        // the full duration of `WaitForMultipleObjects`; `stop_event` stays open
        // until `FileWatcher::shutdown` joins this thread.
        let wait = unsafe { WaitForMultipleObjects(&wait_handles, false, timeout_ms) };

        if wait == WAIT_OBJECT_0 {
            break;
        }
        if wait == WAIT_TIMEOUT {
            debounce_deadline = None;
            on_changed();
            continue;
        }

        let first_slot = WAIT_OBJECT_0.0 + 1;
        let last_slot = first_slot + slots.len() as u32;
        if wait.0 >= first_slot && wait.0 < last_slot {
            let idx = (wait.0 - first_slot) as usize;
            let mut transferred = 0u32;
            // SAFETY: `slots[idx].io_event` was signaled so the overlapped read
            // completed while `overlapped` and `buf` are still alive.
            let completed = unsafe {
                GetOverlappedResult(
                    slots[idx].dir_handle.raw(),
                    &*slots[idx].overlapped,
                    &mut transferred,
                    false,
                )
            };
            slots[idx].pending = false;

            if completed.is_ok() {
                debounce_deadline = Some(Instant::now() + DEBOUNCE_WINDOW);
                if !slots[idx].arm() {
                    slots.swap_remove(idx);
                }
            } else {
                slots.swap_remove(idx);
            }
            continue;
        }

        // Unexpected wait failure (`WAIT_FAILED` / abandoned).
        let _ = WAIT_EVENT(wait.0);
        break;
    }

    for slot in &mut slots {
        slot.cancel_and_wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn file_watcher_detects_new_file_and_stops_cleanly() {
        let unique = format!(
            "yal-file-watcher-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).expect("create temp test directory");

        let fired = Arc::new(AtomicUsize::new(0));
        let fired_cb = Arc::clone(&fired);
        let watcher = FileWatcher::start(vec![dir.clone()], move || {
            fired_cb.fetch_add(1, Ordering::SeqCst);
        })
        .expect("file watcher should start");

        let file_path = dir.join("probe.txt");
        std::fs::write(&file_path, b"hello").expect("write probe file");

        let deadline = Instant::now() + Duration::from_secs(3);
        while fired.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            fired.load(Ordering::SeqCst) >= 1,
            "file watcher callback did not fire within 3 seconds"
        );

        watcher.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_watcher_multiplexes_multiple_roots_on_single_thread() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir_a = std::env::temp_dir().join(format!("yal-fw-a-{}-{stamp}", std::process::id()));
        let dir_b = std::env::temp_dir().join(format!("yal-fw-b-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir_a).expect("create temp dir A");
        std::fs::create_dir_all(&dir_b).expect("create temp dir B");

        let fired = Arc::new(AtomicUsize::new(0));
        let fired_cb = Arc::clone(&fired);
        let watcher = FileWatcher::start(vec![dir_a.clone(), dir_b.clone()], move || {
            fired_cb.fetch_add(1, Ordering::SeqCst);
        })
        .expect("multi-root file watcher should start");

        // Trigger change in root A, wait for debounced fire.
        std::fs::write(dir_a.join("a.txt"), b"first").expect("write A");
        let deadline_a = Instant::now() + Duration::from_secs(3);
        while fired.load(Ordering::SeqCst) < 1 && Instant::now() < deadline_a {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(fired.load(Ordering::SeqCst) >= 1, "root A should fire");

        // Trigger change in root B, verify second debounced fire.
        let before_b = fired.load(Ordering::SeqCst);
        std::fs::write(dir_b.join("b.txt"), b"second").expect("write B");
        let deadline_b = Instant::now() + Duration::from_secs(3);
        while fired.load(Ordering::SeqCst) <= before_b && Instant::now() < deadline_b {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            fired.load(Ordering::SeqCst) > before_b,
            "root B should fire"
        );

        watcher.stop();
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }
}
