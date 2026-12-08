//! Native Win32 background clipboard watcher (`AddClipboardFormatListener`).
//!
//! Runs on a dedicated thread with a blocking `GetMessageW` loop (0% idle CPU)
//! and invokes a callback whenever another application updates the clipboard.
//! Cleans up via `RemoveClipboardFormatListener` inside `WM_DESTROY`.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, GetWindowLongPtrW, PostQuitMessage, SetWindowLongPtrW,
    CREATESTRUCTW, GWLP_USERDATA, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WM_NCCREATE,
    WM_NCDESTROY,
};

use tc_platform::{Clipboard, WindowSystem};

use crate::clipboard::{is_sensitive_clipboard, WindowsClipboard};
use crate::win_helpers::{foreground_hwnd, window_title, MessageWindowSpec, MessageWindowThread};
use crate::windows::WindowsWindows;

const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;

const PASSWORD_MANAGER_PATTERNS: &[&str] = &[
    "1password",
    "bitwarden",
    "keepass",
    "dashlane",
    "lastpass",
    "proton pass",
    "enpass",
    "roboform",
    "windows security",
];

/// A rich clipboard payload captured by [`ClipboardWatcher::spawn_rich`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardUpdate {
    Text(String),
    Files(Vec<String>),
    Image {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
}

/// Returns `true` if `title` matches a known password manager or Windows Security window.
pub fn is_password_manager_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    PASSWORD_MANAGER_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
}

type OnCopy = Box<dyn Fn(String, Option<String>) + Send>;
type OnRichUpdate = Box<dyn Fn(ClipboardUpdate) -> bool + Send>;

enum WatcherState {
    Text {
        on_copy: OnCopy,
        last_text: Option<String>,
    },
    Rich {
        on_update: OnRichUpdate,
        last_hash: Option<u64>,
    },
}

/// Live background watcher listening for `WM_CLIPBOARDUPDATE`.
pub struct ClipboardWatcher(MessageWindowThread);

impl ClipboardWatcher {
    /// Start watching the Windows clipboard on a background thread.
    ///
    /// `on_copy` receives `(text, source_window_title)` whenever new text is copied.
    pub fn spawn(
        on_copy: impl Fn(String, Option<String>) + Send + 'static,
    ) -> Result<Self, String> {
        let initial_text = (!is_sensitive_clipboard())
            .then(|| WindowsClipboard::new().read_text())
            .flatten();
        Self::spawn_state(WatcherState::Text {
            on_copy: Box::new(on_copy),
            last_text: initial_text,
        })
    }

    /// Start watching the Windows clipboard for files, images (`CF_DIB`), and text.
    ///
    /// Skips sensitive clipboard payloads and password manager foreground windows,
    /// and deduplicates consecutive identical items by 64-bit FNV-1a fingerprint.
    pub fn spawn_rich(
        on_update: impl Fn(ClipboardUpdate) -> bool + Send + 'static,
    ) -> Option<Self> {
        let last_hash = (!is_sensitive_clipboard())
            .then(|| read_rich_clipboard().as_ref().map(fingerprint_update))
            .flatten();
        Self::spawn_state(WatcherState::Rich {
            on_update: Box::new(on_update),
            last_hash,
        })
        .ok()
    }

    fn spawn_state(state: WatcherState) -> Result<Self, String> {
        MessageWindowThread::spawn_window(
            MessageWindowSpec {
                thread_name: "yal-clipboard-watcher",
                label: "clipboard watcher",
                class_name: "YalClipboardWatcher",
                window_title: None,
                message_only: true,
                cancel_mode_on_stop: false,
                wnd_proc: Some(watcher_wnd_proc),
            },
            move |_| Box::into_raw(Box::new(state)),
            |hwnd, _| unsafe {
                AddClipboardFormatListener(hwnd)
                    .map_err(|_| "AddClipboardFormatListener refused registration".to_string())
            },
            |hwnd| unsafe {
                let _ = RemoveClipboardFormatListener(hwnd);
            },
            |state_ptr| unsafe { drop(Box::from_raw(state_ptr)) },
        )
        .map(Self)
    }

    /// Stop watching and release the hidden message window cleanly.
    pub fn stop(&mut self) {
        self.0.stop();
    }
}

fn foreground_window_title() -> String {
    foreground_hwnd().map(window_title).unwrap_or_default()
}

fn read_rich_clipboard() -> Option<ClipboardUpdate> {
    let clipboard = WindowsClipboard::new();
    if let Some(files) = clipboard.read_files() {
        if !files.is_empty() {
            return Some(ClipboardUpdate::Files(files));
        }
    }
    if let Some((width, height, rgba)) = clipboard.read_dib_rgba() {
        return Some(ClipboardUpdate::Image {
            width,
            height,
            rgba,
        });
    }
    if let Some(text) = clipboard.read_text() {
        if !text.is_empty() {
            return Some(ClipboardUpdate::Text(text));
        }
    }
    None
}

#[inline]
fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_PRIME);
    }
    hash
}

fn fingerprint_update(update: &ClipboardUpdate) -> u64 {
    let mut hash = FNV1A_OFFSET_BASIS;
    match update {
        ClipboardUpdate::Text(text) => {
            hash = fnv1a_update(hash, &[1]);
            hash = fnv1a_update(hash, &(text.len() as u64).to_le_bytes());
            hash = fnv1a_update(hash, text.as_bytes());
        }
        ClipboardUpdate::Files(files) => {
            hash = fnv1a_update(hash, &[2]);
            hash = fnv1a_update(hash, &(files.len() as u64).to_le_bytes());
            for path in files {
                hash = fnv1a_update(hash, &(path.len() as u64).to_le_bytes());
                hash = fnv1a_update(hash, path.as_bytes());
                hash = fnv1a_update(hash, &[0]);
            }
        }
        ClipboardUpdate::Image {
            width,
            height,
            rgba,
        } => {
            hash = fnv1a_update(hash, &[3]);
            hash = fnv1a_update(hash, &width.to_le_bytes());
            hash = fnv1a_update(hash, &height.to_le_bytes());
            hash = fnv1a_update(hash, &(rgba.len() as u64).to_le_bytes());
            hash = fnv1a_update(hash, rgba);
        }
    }
    hash
}

fn handle_clipboard_update(state: &mut WatcherState) {
    if is_sensitive_clipboard() {
        return;
    }
    let fg_title = foreground_window_title();
    if is_password_manager_title(&fg_title) {
        return;
    }

    match state {
        WatcherState::Text { on_copy, last_text } => {
            if let Some(text) = WindowsClipboard::new().read_text() {
                if !text.is_empty() && last_text.as_deref() != Some(text.as_str()) {
                    *last_text = Some(text.clone());
                    let source = WindowsWindows::new()
                        .foreground_window()
                        .map(|w| w.title)
                        .filter(|t| !t.trim().is_empty() && t != "YAL");
                    on_copy(text, source);
                }
            }
        }
        WatcherState::Rich {
            on_update,
            last_hash,
        } => {
            if let Some(update) = read_rich_clipboard() {
                let hash = fingerprint_update(&update);
                if *last_hash != Some(hash) && on_update(update) {
                    *last_hash = Some(hash);
                }
            }
        }
    }
}

unsafe extern "system" fn watcher_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        // SAFETY: Windows passes a valid `*const CREATESTRUCTW` in `lparam` for `WM_NCCREATE`.
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let state = create.lpCreateParams as *mut WatcherState;
        // SAFETY: `hwnd` is the window being created; storing our boxed `WatcherState` pointer.
        unsafe {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
    }

    // SAFETY: `GWLP_USERDATA` holds either null or our valid `*mut WatcherState`.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WatcherState;
    if ptr.is_null() {
        // SAFETY: Forwarding unhandled message when no state is attached.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }

    match message {
        WM_CLIPBOARDUPDATE => {
            // SAFETY: `ptr` is non-null, properly aligned, exclusively accessed on the
            // watcher thread, and remains alive until after the message loop exits.
            let state = unsafe { &mut *ptr };
            handle_clipboard_update(state);
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: `hwnd` is owned by the current thread.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: Unregister clipboard listener and terminate this thread's message loop.
            unsafe {
                let _ = RemoveClipboardFormatListener(hwnd);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            // SAFETY: Detach `GWLP_USERDATA` before the window handle becomes invalid.
            unsafe {
                let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
        // SAFETY: Forwarding all other messages to the default window procedure.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_watcher_spawns_and_stops_cleanly() {
        let mut watcher =
            ClipboardWatcher::spawn(|_, _| {}).expect("clipboard watcher should spawn on Windows");
        watcher.stop();
    }

    #[test]
    fn rich_clipboard_watcher_spawns_and_stops_cleanly() {
        let mut watcher =
            ClipboardWatcher::spawn_rich(|_| true).expect("rich clipboard watcher should spawn");
        watcher.stop();
    }

    #[test]
    fn password_manager_title_detection_is_case_insensitive() {
        assert!(is_password_manager_title("1Password - Personal Vault"));
        assert!(is_password_manager_title("BITWARDEN Desktop"));
        assert!(is_password_manager_title("KeePassXC - database.kdbx"));
        assert!(is_password_manager_title("Dashlane"));
        assert!(is_password_manager_title("LastPass Vault"));
        assert!(is_password_manager_title("Proton Pass"));
        assert!(is_password_manager_title("Enpass Password Manager"));
        assert!(is_password_manager_title("RoboForm Editor"));
        assert!(is_password_manager_title("Windows Security"));

        assert!(!is_password_manager_title("Visual Studio Code"));
        assert!(!is_password_manager_title("Notepad"));
        assert!(!is_password_manager_title(""));
    }

    #[test]
    fn fingerprint_distinguishes_variants_and_dimensions() {
        let t = fingerprint_update(&ClipboardUpdate::Text("hello".into()));
        let f = fingerprint_update(&ClipboardUpdate::Files(vec!["hello".into()]));
        let i1 = fingerprint_update(&ClipboardUpdate::Image {
            width: 1,
            height: 2,
            rgba: vec![0u8; 8],
        });
        let i2 = fingerprint_update(&ClipboardUpdate::Image {
            width: 2,
            height: 1,
            rgba: vec![0u8; 8],
        });
        assert_ne!(t, f);
        assert_ne!(t, i1);
        assert_ne!(i1, i2);
    }
}
