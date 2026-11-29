//! Cross-process named event signals for a running YAL instance.
//!
//! - `Local\YAL-quit` (`QuitWatcher` / `signal_quit`): lets `yal.exe --quit-running`
//!   and the installer ask a running instance to exit cleanly.
//! - `Local\YAL-show` (`ShowWatcher` / `signal_show`): lets a second launch of
//!   `yal.exe` wake and toggle the already-running instance's native palette.
//! - `Local\YAL-onboarding` (`OnboardingWatcher` / `signal_onboarding`): lets a
//!   CLI invocation ask a running instance to open the onboarding flow.
//!
//! All watchers block in `WaitForMultipleObjects` with `INFINITE` timeout plus
//! a private stop event (0% idle CPU, immediate clean shutdown on drop).

use std::sync::mpsc;
use std::sync::Mutex;
use std::thread::JoinHandle;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, OpenEventW, ResetEvent, SetEvent, WaitForMultipleObjects, EVENT_MODIFY_STATE,
    INFINITE,
};

use crate::handle::{OwnedHandle, SharedHandle};

/// The name of the event that asks the running instance to quit.
const QUIT_EVENT_NAME: &str = r"Local\YAL-quit";

/// The name of the event that asks the running instance to toggle its palette.
const SHOW_EVENT_NAME: &str = r"Local\YAL-show";

/// The name of the event that asks the running instance to show onboarding.
const ONBOARDING_EVENT_NAME: &str = r"Local\YAL-onboarding";

/// Multiplexes `Local\YAL-quit`, `Local\YAL-show`, and `Local\YAL-onboarding`
/// onto a **single** OS thread using `WaitForMultipleObjects` (0% idle CPU,
/// 2 fewer OS threads and 2 fewer kernel event handles than running 3 separate watchers).
#[derive(Debug)]
pub struct InstanceSignals {
    stop_event: Mutex<Option<OwnedHandle>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl InstanceSignals {
    /// Create all three named cross-process events and watch them on one thread.
    pub fn spawn(
        on_quit: impl Fn() + Send + 'static,
        on_show: impl Fn() + Send + 'static,
        on_onboarding: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        Self::spawn_named(
            QUIT_EVENT_NAME,
            SHOW_EVENT_NAME,
            ONBOARDING_EVENT_NAME,
            on_quit,
            on_show,
            on_onboarding,
        )
    }

    fn spawn_named(
        quit_name: &str,
        show_name: &str,
        onboarding_name: &str,
        on_quit: impl Fn() + Send + 'static,
        on_show: impl Fn() + Send + 'static,
        on_onboarding: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let quit_event = create_named_event(quit_name, true, true, "quit")?;
        let show_event = create_named_event(show_name, false, false, "show")?;
        let onboarding_event = create_named_event(onboarding_name, false, false, "onboarding")?;

        // SAFETY: Creating an unnamed manual-reset event has no pointer preconditions.
        let raw_stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|error| format!("instance signal stop event could not be created: {error}"))?;
        let stop_event = OwnedHandle(raw_stop);
        let stop_shared = SharedHandle(stop_event.raw());

        let (ready_tx, ready_rx) = mpsc::channel::<()>();

        let thread = std::thread::Builder::new()
            .name("yal-instance-signals".to_string())
            .spawn(move || {
                let handles = [
                    stop_shared.raw(),
                    quit_event.raw(),
                    show_event.raw(),
                    onboarding_event.raw(),
                ];
                let _ = ready_tx.send(());
                loop {
                    // SAFETY: All four handles are valid kernel event handles;
                    // `stop_shared` remains open until `InstanceSignals::drop` joins this thread.
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    match wait.0.checked_sub(WAIT_OBJECT_0.0) {
                        Some(0) => break,
                        Some(1) => {
                            on_quit();
                            break;
                        }
                        Some(2) => on_show(),
                        Some(3) => on_onboarding(),
                        _ => break,
                    }
                }
                drop((quit_event, show_event, onboarding_event));
            })
            .map_err(|error| format!("instance signals thread could not be started: {error}"))?;

        let _ = ready_rx.recv();
        Ok(Self {
            stop_event: Mutex::new(Some(stop_event)),
            thread: Mutex::new(Some(thread)),
        })
    }
}

impl Drop for InstanceSignals {
    fn drop(&mut self) {
        let stop = self
            .stop_event
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(stop) = stop {
            // SAFETY: `stop` is a valid event handle owned by this watcher.
            unsafe {
                let _ = SetEvent(stop.raw());
            }
            let thread = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(thread) = thread {
                let _ = thread.join();
            }
            drop(stop);
        }
    }
}

fn create_named_event(
    name: &str,
    manual_reset: bool,
    reset_if_existing: bool,
    label: &str,
) -> Result<OwnedHandle, String> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 event name valid for the duration of `CreateEventW`.
    let raw = unsafe { CreateEventW(None, manual_reset, false, PCWSTR(wide.as_ptr())) }
        .map_err(|error| format!("the {label} signal could not be created: {error}"))?;
    if raw.is_invalid() {
        return Err(format!("the {label} signal could not be created"));
    }
    if reset_if_existing {
        // SAFETY: `GetLastError` reads this thread's last Win32 error immediately after `CreateEventW`.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: `raw` is a valid event handle returned by `CreateEventW` above.
            unsafe {
                let _ = ResetEvent(raw);
            }
        }
    }
    Ok(OwnedHandle(raw))
}

/// Watches a named event and invokes a callback once when signaled.
#[derive(Debug)]
pub struct QuitWatcher {
    stop_event: Mutex<Option<OwnedHandle>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl QuitWatcher {
    /// Create the `Local\YAL-quit` event and watch for a quit request.
    pub fn spawn(on_quit: impl Fn() + Send + 'static) -> Result<QuitWatcher, String> {
        Self::spawn_named(QUIT_EVENT_NAME, on_quit)
    }

    fn spawn_named(name: &str, on_quit: impl Fn() + Send + 'static) -> Result<QuitWatcher, String> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 event name valid for the duration of `CreateEventW`.
        let raw_signal = unsafe { CreateEventW(None, true, false, PCWSTR(wide.as_ptr())) }
            .map_err(|error| format!("the quit signal could not be created: {error}"))?;
        if raw_signal.is_invalid() {
            return Err("the quit signal could not be created".to_string());
        }
        // If a rapid restart attached to an already-signaled event, reset it so
        // the new instance does not immediately self-terminate.
        // SAFETY: `GetLastError` reads this thread's last Win32 error code immediately after `CreateEventW`.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: `raw_signal` is a valid event handle returned by `CreateEventW` above.
            unsafe {
                let _ = ResetEvent(raw_signal);
            }
        }
        let signal_event = OwnedHandle(raw_signal);

        // SAFETY: Creating an unnamed manual-reset event has no pointer preconditions.
        let raw_stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|error| format!("the watcher stop event could not be created: {error}"))?;
        let stop_event = OwnedHandle(raw_stop);
        let stop_shared = SharedHandle(stop_event.0);

        let (ready_tx, ready_rx) = mpsc::channel::<()>();

        let thread = std::thread::Builder::new()
            .name("yal-quit-watcher".to_string())
            .spawn(move || {
                let signal_event = signal_event;
                let stop_shared = stop_shared;
                let handles = [signal_event.0, stop_shared.0];
                let _ = ready_tx.send(());
                // SAFETY: Both handles are valid event handles; `stop_shared` remains open until
                // `QuitWatcher::drop` joins this thread.
                let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                if wait == WAIT_OBJECT_0 {
                    on_quit();
                }
                drop(signal_event);
            })
            .map_err(|error| format!("the quit watcher thread could not be started: {error}"))?;

        let _ = ready_rx.recv();
        Ok(QuitWatcher {
            stop_event: Mutex::new(Some(stop_event)),
            thread: Mutex::new(Some(thread)),
        })
    }
}

impl Drop for QuitWatcher {
    fn drop(&mut self) {
        let stop = self
            .stop_event
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(stop) = stop {
            // SAFETY: `stop.0` is a valid event handle owned by this watcher.
            unsafe {
                let _ = SetEvent(stop.0);
            }
            let thread = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(thread) = thread {
                let _ = thread.join();
            }
            drop(stop);
        }
    }
}

/// Watches `Local\YAL-show` (auto-reset) and calls `on_show` every time a
/// second instance launches.
#[derive(Debug)]
pub struct ShowWatcher {
    stop_event: Mutex<Option<OwnedHandle>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl ShowWatcher {
    /// Create the `Local\YAL-show` event and invoke `on_show` on every signal.
    pub fn spawn(on_show: impl Fn() + Send + 'static) -> Result<ShowWatcher, String> {
        Self::spawn_named(SHOW_EVENT_NAME, on_show)
    }

    fn spawn_named(name: &str, on_show: impl Fn() + Send + 'static) -> Result<ShowWatcher, String> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // Auto-reset event (`false`) so repeated second launches each fire cleanly.
        // SAFETY: `wide` is a NUL-terminated UTF-16 event name valid for the duration of `CreateEventW`.
        let raw_signal = unsafe { CreateEventW(None, false, false, PCWSTR(wide.as_ptr())) }
            .map_err(|error| format!("the show signal could not be created: {error}"))?;
        if raw_signal.is_invalid() {
            return Err("the show signal could not be created".to_string());
        }
        let signal_event = OwnedHandle(raw_signal);

        // SAFETY: Creating an unnamed manual-reset event has no pointer preconditions.
        let raw_stop =
            unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(|error| {
                format!("the show watcher stop event could not be created: {error}")
            })?;
        let stop_event = OwnedHandle(raw_stop);
        let stop_shared = SharedHandle(stop_event.0);

        let (ready_tx, ready_rx) = mpsc::channel::<()>();

        let thread = std::thread::Builder::new()
            .name("yal-show-watcher".to_string())
            .spawn(move || {
                let signal_event = signal_event;
                let stop_shared = stop_shared;
                let handles = [signal_event.0, stop_shared.0];
                let _ = ready_tx.send(());
                loop {
                    // SAFETY: Both handles are valid event handles; `stop_shared` remains open
                    // until `ShowWatcher::drop` joins this thread.
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if wait == WAIT_OBJECT_0 {
                        on_show();
                    } else {
                        break;
                    }
                }
                drop(signal_event);
            })
            .map_err(|error| format!("the show watcher thread could not be started: {error}"))?;

        let _ = ready_rx.recv();
        Ok(ShowWatcher {
            stop_event: Mutex::new(Some(stop_event)),
            thread: Mutex::new(Some(thread)),
        })
    }
}

impl Drop for ShowWatcher {
    fn drop(&mut self) {
        let stop = self
            .stop_event
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(stop) = stop {
            // SAFETY: `stop.0` is a valid event handle owned by this watcher.
            unsafe {
                let _ = SetEvent(stop.0);
            }
            let thread = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(thread) = thread {
                let _ = thread.join();
            }
            drop(stop);
        }
    }
}

/// Watches `Local\YAL-onboarding` (auto-reset) and calls `on_onboarding` every
/// time a signal requests the onboarding flow.
#[derive(Debug)]
pub struct OnboardingWatcher {
    stop_event: Mutex<Option<OwnedHandle>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl OnboardingWatcher {
    /// Create the `Local\YAL-onboarding` event and invoke `on_onboarding` on every signal.
    pub fn spawn(on_onboarding: impl Fn() + Send + 'static) -> Result<OnboardingWatcher, String> {
        Self::spawn_named(ONBOARDING_EVENT_NAME, on_onboarding)
    }

    fn spawn_named(
        name: &str,
        on_onboarding: impl Fn() + Send + 'static,
    ) -> Result<OnboardingWatcher, String> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // Auto-reset event (`false`) so repeated onboarding requests each fire cleanly.
        // SAFETY: `wide` is a NUL-terminated UTF-16 event name valid for the duration of `CreateEventW`.
        let raw_signal = unsafe { CreateEventW(None, false, false, PCWSTR(wide.as_ptr())) }
            .map_err(|error| format!("the onboarding signal could not be created: {error}"))?;
        if raw_signal.is_invalid() {
            return Err("the onboarding signal could not be created".to_string());
        }
        let signal_event = OwnedHandle(raw_signal);

        // SAFETY: Creating an unnamed manual-reset event has no pointer preconditions.
        let raw_stop =
            unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(|error| {
                format!("the onboarding watcher stop event could not be created: {error}")
            })?;
        let stop_event = OwnedHandle(raw_stop);
        let stop_shared = SharedHandle(stop_event.0);

        let (ready_tx, ready_rx) = mpsc::channel::<()>();

        let thread = std::thread::Builder::new()
            .name("yal-onboarding-watcher".to_string())
            .spawn(move || {
                let signal_event = signal_event;
                let stop_shared = stop_shared;
                let handles = [signal_event.0, stop_shared.0];
                let _ = ready_tx.send(());
                loop {
                    // SAFETY: Both handles are valid event handles; `stop_shared` remains open
                    // until `OnboardingWatcher::drop` joins this thread.
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if wait == WAIT_OBJECT_0 {
                        on_onboarding();
                    } else {
                        break;
                    }
                }
                drop(signal_event);
            })
            .map_err(|error| {
                format!("the onboarding watcher thread could not be started: {error}")
            })?;

        let _ = ready_rx.recv();
        Ok(OnboardingWatcher {
            stop_event: Mutex::new(Some(stop_event)),
            thread: Mutex::new(Some(thread)),
        })
    }
}

impl Drop for OnboardingWatcher {
    fn drop(&mut self) {
        let stop = self
            .stop_event
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(stop) = stop {
            // SAFETY: `stop.0` is a valid event handle owned by this watcher.
            unsafe {
                let _ = SetEvent(stop.0);
            }
            let thread = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(thread) = thread {
                let _ = thread.join();
            }
            drop(stop);
        }
    }
}

/// Ask a running instance to quit.
pub fn signal_quit() -> bool {
    signal_named(QUIT_EVENT_NAME)
}

/// Ask a running instance to show/toggle its palette.
pub fn signal_show() -> bool {
    signal_named(SHOW_EVENT_NAME)
}

/// Ask a running instance to open the onboarding flow.
pub fn signal_onboarding() -> Result<(), String> {
    signal_named_result(ONBOARDING_EVENT_NAME)
}

fn signal_named(name: &str) -> bool {
    signal_named_result(name).is_ok()
}

fn signal_named_result(name: &str) -> Result<(), String> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 event name valid for the duration of `OpenEventW`.
    let raw_event = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) }
        .map_err(|error| format!("could not open event '{name}': {error}"))?;
    if raw_event.is_invalid() {
        return Err(format!("could not open event '{name}': invalid handle"));
    }
    let event = OwnedHandle(raw_event);
    // SAFETY: `event.0` is a valid event handle opened with `EVENT_MODIFY_STATE`.
    unsafe { SetEvent(event.0) }
        .map_err(|error| format!("could not signal event '{name}': {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::time::Duration;
    use windows::Win32::Foundation::CloseHandle;

    static NEXT_EVENT: AtomicU64 = AtomicU64::new(0);

    fn private_event_name(kind: &str) -> String {
        let number = NEXT_EVENT.fetch_add(1, Ordering::SeqCst);
        format!(r"Local\YAL-{kind}-test-{}-{number}", std::process::id())
    }

    fn event_exists(name: &str) -> bool {
        let name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr()))
                .map(|handle| {
                    let _ = CloseHandle(handle);
                    true
                })
                .unwrap_or(false)
        }
    }

    #[test]
    fn a_signal_reaches_the_watcher_and_stops_when_nobody_listens() {
        let name = private_event_name("quit");
        let fired = std::sync::Arc::new(AtomicBool::new(false));
        let seen = fired.clone();
        let watcher = QuitWatcher::spawn_named(&name, move || {
            seen.store(true, Ordering::SeqCst);
        })
        .expect("the quit signal could not be created");

        assert!(
            signal_named(&name),
            "the running instance was not signalled"
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !fired.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(fired.load(Ordering::SeqCst), "the watcher did not fire");

        drop(watcher);
        assert!(!event_exists(&name), "a quit event was left behind");
        assert!(
            !signal_named(&name),
            "a signal was reported with no listener"
        );
    }

    #[test]
    fn the_watcher_keeps_the_event_alive_while_it_exists() {
        let name = private_event_name("quit");
        let watcher =
            QuitWatcher::spawn_named(&name, || {}).expect("the quit signal could not be created");
        assert!(event_exists(&name), "the event was taken away too early");
        drop(watcher);
        assert!(!event_exists(&name), "the event stayed open after drop");
    }

    #[test]
    fn show_watcher_fires_multiple_times_and_cleans_up_on_drop() {
        let name = private_event_name("show");
        let count = std::sync::Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let watcher = ShowWatcher::spawn_named(&name, move || {
            seen.fetch_add(1, Ordering::SeqCst);
        })
        .expect("the show signal could not be created");

        assert!(signal_named(&name));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while count.load(Ordering::SeqCst) < 1 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);

        assert!(signal_named(&name));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while count.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(count.load(Ordering::SeqCst), 2);

        drop(watcher);
        assert!(!event_exists(&name));
    }

    #[test]
    fn onboarding_watcher_fires_multiple_times_and_cleans_up_on_drop() {
        let name = private_event_name("onboarding");
        let count = std::sync::Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let watcher = OnboardingWatcher::spawn_named(&name, move || {
            seen.fetch_add(1, Ordering::SeqCst);
        })
        .expect("the onboarding signal could not be created");

        assert!(signal_named_result(&name).is_ok());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while count.load(Ordering::SeqCst) < 1 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);

        assert!(signal_named_result(&name).is_ok());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while count.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(count.load(Ordering::SeqCst), 2);

        drop(watcher);
        assert!(!event_exists(&name));
        assert!(signal_named_result(&name).is_err());
    }

    #[test]
    fn instance_signals_multiplexes_show_onboarding_and_quit_on_one_thread() {
        let quit_name = private_event_name("mux-quit");
        let show_name = private_event_name("mux-show");
        let onb_name = private_event_name("mux-onb");

        let quit_fired = std::sync::Arc::new(AtomicBool::new(false));
        let show_count = std::sync::Arc::new(AtomicUsize::new(0));
        let onb_count = std::sync::Arc::new(AtomicUsize::new(0));

        let q = std::sync::Arc::clone(&quit_fired);
        let s = std::sync::Arc::clone(&show_count);
        let o = std::sync::Arc::clone(&onb_count);

        let signals = InstanceSignals::spawn_named(
            &quit_name,
            &show_name,
            &onb_name,
            move || q.store(true, Ordering::SeqCst),
            move || {
                s.fetch_add(1, Ordering::SeqCst);
            },
            move || {
                o.fetch_add(1, Ordering::SeqCst);
            },
        )
        .expect("multiplexed instance signals should start");

        assert!(signal_named(&show_name));
        assert!(signal_named_result(&onb_name).is_ok());

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while (show_count.load(Ordering::SeqCst) < 1 || onb_count.load(Ordering::SeqCst) < 1)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(show_count.load(Ordering::SeqCst), 1);
        assert_eq!(onb_count.load(Ordering::SeqCst), 1);
        assert!(!quit_fired.load(Ordering::SeqCst));

        assert!(signal_named(&quit_name));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !quit_fired.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(quit_fired.load(Ordering::SeqCst));

        drop(signals);
        assert!(!event_exists(&quit_name));
        assert!(!event_exists(&show_name));
        assert!(!event_exists(&onb_name));
    }
}
