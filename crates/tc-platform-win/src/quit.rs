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

use std::sync::{mpsc, Mutex};
use std::thread::JoinHandle;

use windows::core::PCWSTR;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::{
    OpenEventW, SetEvent, WaitForMultipleObjects, EVENT_MODIFY_STATE, INFINITE,
};

use crate::handle::{OwnedHandle, SharedHandle};
use crate::win_helpers::{create_event, lock_or_recover, to_wide};

const QUIT_EVENT_NAME: &str = r"Local\YAL-quit";
const SHOW_EVENT_NAME: &str = r"Local\YAL-show";
const ONBOARDING_EVENT_NAME: &str = r"Local\YAL-onboarding";

/// Shared background event-loop runner with clean stop-event signaling and thread join on drop.
#[derive(Debug)]
struct EventWatcher {
    stop_event: Mutex<Option<OwnedHandle>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl EventWatcher {
    /// Wait on `events` alongside a private stop event on a dedicated OS thread.
    /// `on_signal(index)` receives the 0-based index into `events` and returns `true`
    /// to continue waiting or `false` to exit.
    fn spawn_wait(
        thread_name: &str,
        label: &str,
        events: Vec<OwnedHandle>,
        mut on_signal: impl FnMut(usize) -> bool + Send + 'static,
    ) -> Result<Self, String> {
        let stop_event = create_event(None, true, false, &format!("{label} stop event"))?;
        let stop_shared = SharedHandle(stop_event.raw());
        let (ready_tx, ready_rx) = mpsc::channel::<()>();

        let thread = std::thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                let mut handles = Vec::with_capacity(events.len() + 1);
                handles.push(stop_shared.raw());
                handles.extend(events.iter().map(OwnedHandle::raw));
                let _ = ready_tx.send(());
                loop {
                    // SAFETY: All handles are valid kernel events; `stop_shared` remains open
                    // until `EventWatcher::drop` joins this thread.
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    match wait.0.checked_sub(WAIT_OBJECT_0.0) {
                        Some(idx) if idx >= 1 && (idx as usize) <= events.len() => {
                            if !on_signal((idx - 1) as usize) {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
                drop(events);
            })
            .map_err(|error| format!("the {label} thread could not be started: {error}"))?;

        let _ = ready_rx.recv();
        Ok(Self {
            stop_event: Mutex::new(Some(stop_event)),
            thread: Mutex::new(Some(thread)),
        })
    }

    fn spawn_single(
        name: &str,
        thread_name: &str,
        label: &str,
        one_shot: bool,
        on_signal: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let signal_event =
            create_event(Some(name), one_shot, one_shot, &format!("{label} signal"))?;
        Self::spawn_wait(
            thread_name,
            &format!("{label} watcher"),
            vec![signal_event],
            move |_| {
                on_signal();
                !one_shot
            },
        )
    }
}

impl Drop for EventWatcher {
    fn drop(&mut self) {
        if let Some(stop) = lock_or_recover(&self.stop_event).take() {
            // SAFETY: `stop` is a valid event handle owned by this watcher.
            unsafe {
                let _ = SetEvent(stop.raw());
            }
            if let Some(thread) = lock_or_recover(&self.thread).take() {
                let _ = thread.join();
            }
            drop(stop);
        }
    }
}

/// Multiplexes `Local\YAL-quit`, `Local\YAL-show`, and `Local\YAL-onboarding`
/// onto a **single** OS thread using `WaitForMultipleObjects` (0% idle CPU).
#[derive(Debug)]
pub struct InstanceSignals(#[allow(dead_code)] EventWatcher);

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
        let events = vec![
            create_event(Some(quit_name), true, true, "quit signal")?,
            create_event(Some(show_name), false, false, "show signal")?,
            create_event(Some(onboarding_name), false, false, "onboarding signal")?,
        ];
        EventWatcher::spawn_wait(
            "yal-instance-signals",
            "instance signals",
            events,
            move |idx| match idx {
                0 => {
                    on_quit();
                    false
                }
                1 => {
                    on_show();
                    true
                }
                _ => {
                    on_onboarding();
                    true
                }
            },
        )
        .map(Self)
    }
}

/// Watches a named event and invokes a callback once when signaled.
#[derive(Debug)]
pub struct QuitWatcher(#[allow(dead_code)] EventWatcher);

impl QuitWatcher {
    /// Create the `Local\YAL-quit` event and watch for a quit request.
    pub fn spawn(on_quit: impl Fn() + Send + 'static) -> Result<Self, String> {
        Self::spawn_named(QUIT_EVENT_NAME, on_quit)
    }

    fn spawn_named(name: &str, on_quit: impl Fn() + Send + 'static) -> Result<Self, String> {
        EventWatcher::spawn_single(name, "yal-quit-watcher", "quit", true, on_quit).map(Self)
    }
}

/// Watches `Local\YAL-show` (auto-reset) and calls `on_show` every time a second instance launches.
#[derive(Debug)]
pub struct ShowWatcher(#[allow(dead_code)] EventWatcher);

impl ShowWatcher {
    /// Create the `Local\YAL-show` event and invoke `on_show` on every signal.
    pub fn spawn(on_show: impl Fn() + Send + 'static) -> Result<Self, String> {
        Self::spawn_named(SHOW_EVENT_NAME, on_show)
    }

    fn spawn_named(name: &str, on_show: impl Fn() + Send + 'static) -> Result<Self, String> {
        EventWatcher::spawn_single(name, "yal-show-watcher", "show", false, on_show).map(Self)
    }
}

/// Watches `Local\YAL-onboarding` (auto-reset) and calls `on_onboarding` on every signal.
#[derive(Debug)]
pub struct OnboardingWatcher(#[allow(dead_code)] EventWatcher);

impl OnboardingWatcher {
    /// Create the `Local\YAL-onboarding` event and invoke `on_onboarding` on every signal.
    pub fn spawn(on_onboarding: impl Fn() + Send + 'static) -> Result<Self, String> {
        Self::spawn_named(ONBOARDING_EVENT_NAME, on_onboarding)
    }

    fn spawn_named(name: &str, on_onboarding: impl Fn() + Send + 'static) -> Result<Self, String> {
        EventWatcher::spawn_single(
            name,
            "yal-onboarding-watcher",
            "onboarding",
            false,
            on_onboarding,
        )
        .map(Self)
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
    let wide = to_wide(name);
    // SAFETY: `wide` is a NUL-terminated UTF-16 event name valid for the duration of `OpenEventW`.
    let raw_event = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide.as_ptr())) }
        .map_err(|error| format!("could not open event '{name}': {error}"))?;
    if raw_event.is_invalid() {
        return Err(format!("could not open event '{name}': invalid handle"));
    }
    let event = OwnedHandle(raw_event);
    // SAFETY: `event` is a valid event handle opened with `EVENT_MODIFY_STATE`.
    unsafe { SetEvent(event.raw()) }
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
