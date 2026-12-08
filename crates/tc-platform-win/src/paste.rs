//! Copy-and-paste delivery back to the application the user came from.
//!
//! When the user chooses a Clipboard History entry, an Emoji, or a Snippet,
//! YAL hides its palette, writes the chosen text to the clipboard, returns
//! focus to the previously active window, and — only if Windows actually
//! restored focus to that exact window — injects `Ctrl+V` (or `Ctrl+Shift+V`
//! when targeting terminal emulators like Windows Terminal, Alacritty, or
//! WezTerm) via `SendInput`.

use std::ffi::c_void;
use std::time::Duration;

use tc_platform::Clipboard;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY,
    VK_BACK, VK_CONTROL, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsIconic, IsWindow, IsWindowVisible, SetForegroundWindow,
};

use crate::clipboard::WindowsClipboard;
use crate::win_helpers::{key_input, process_exe_path, send_inputs, window_class, window_pid};
use crate::window_control;

/// Returns `true` when there is a valid, visible, non-shell target window
/// previously focused before YAL opened that can receive a `Ctrl+V` paste.
///
/// Returns `false` when the user was on the Desktop, Taskbar, Start Menu,
/// System Tray, or when the previous window was closed/minimized — letting
/// Clipboard History fall back to an active clipboard copy instead of
/// blindly firing `Ctrl+V` into nothing.
pub fn has_paste_target() -> bool {
    let Some(handle) = window_control::last_foreground() else {
        return false;
    };
    let hwnd = HWND(handle as *mut c_void);
    if hwnd.0.is_null() {
        return false;
    }
    // SAFETY: `hwnd` is non-null and validated via `IsWindow` inside `is_pasteable_window`.
    unsafe { is_pasteable_window(hwnd) }
}

/// Check whether `hwnd` is a real, visible, non-minimized application window
/// (excluding YAL itself and non-pasteable Windows shell chrome such as
/// Desktop, Taskbar, Start Menu, Search, and System Tray).
unsafe fn is_pasteable_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null()
        || !IsWindow(Some(hwnd)).as_bool()
        || !IsWindowVisible(hwnd).as_bool()
        || IsIconic(hwnd).as_bool()
    {
        return false;
    }
    let pid = window_pid(hwnd);
    if pid == 0 || pid == std::process::id() {
        return false;
    }

    let class = window_class(hwnd);
    if matches!(
        class.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "Shell_InputSwitchTopLevelWindow"
            | "TaskListThumbnailWnd"
            | "TaskSwitcherWnd"
            | "MultitaskingViewFrame"
            | "TrayNotifyWnd"
    ) {
        return false;
    }
    if class == "Windows.UI.Core.CoreWindow" {
        if let Some(exe) = process_exe_path(pid) {
            let lower = exe.to_ascii_lowercase();
            if lower.ends_with("startmenuexperiencehost.exe")
                || lower.ends_with("searchhost.exe")
                || lower.ends_with("searchapp.exe")
                || lower.ends_with("shellexperiencehost.exe")
            {
                return false;
            }
        }
    }
    true
}

/// Restore focus to the previous foreground window on a background thread and invoke
/// `action(hwnd)` only if Windows genuinely returned focus to that exact window.
fn spawn_foreground_paste(action: impl FnOnce(HWND) + Send + 'static) -> Result<(), String> {
    let Some(handle) = window_control::last_foreground() else {
        return Ok(());
    };
    std::thread::spawn(move || {
        // Give YAL a brief moment to hide before restoring focus to the target app.
        std::thread::sleep(Duration::from_millis(45));
        let hwnd = HWND(handle as *mut c_void);
        if hwnd.0.is_null() {
            return;
        }
        // SAFETY: `hwnd` is non-null and validated with `is_pasteable_window` before restoring focus.
        unsafe {
            if !is_pasteable_window(hwnd) {
                return;
            }
            if GetForegroundWindow() != hwnd {
                let _ = SetForegroundWindow(hwnd);
            }
        }
        std::thread::sleep(Duration::from_millis(35));
        // SAFETY: `hwnd` is re-validated and verified as the active foreground window.
        if unsafe { is_pasteable_window(hwnd) && GetForegroundWindow() == hwnd } {
            action(hwnd);
        }
    });
    Ok(())
}

/// Asynchronously restore focus to the previous foreground window and inject
/// `text` directly as Unicode keyboard events (`SendInput` with
/// `KEYEVENTF_UNICODE`) without touching or overwriting the Windows clipboard.
pub fn type_unicode_async(text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let inputs = unicode_key_inputs(text);
    if inputs.is_empty() {
        return Ok(());
    }
    spawn_foreground_paste(move |_| {
        let _ = send_inputs(&inputs);
    })
}

/// Write `text` to the clipboard immediately, then asynchronously restore the
/// previous foreground window and send `Ctrl+V` (or `Ctrl+Shift+V` for
/// terminals) only if focus genuinely returned to that window.
pub fn copy_and_paste_async(text: &str) -> Result<(), String> {
    WindowsClipboard::new().write_text(text)?;
    spawn_foreground_paste(|hwnd| send_paste(is_terminal_window(hwnd)))
}

/// Asynchronously erase `backspaces` characters in the currently focused window
/// and paste `text` via the clipboard (`Ctrl+Shift+V` for terminals, `Ctrl+V`
/// otherwise). Used by global snippet keyword auto-expansion.
pub fn erase_and_paste_async(backspaces: usize, text: String) -> Result<(), String> {
    std::thread::Builder::new()
        .name("yal-snippet-paste".to_string())
        .spawn(move || {
            // Brief settle delay so the trigger Space/Tab finishes processing in the target app.
            std::thread::sleep(Duration::from_millis(10));
            if WindowsClipboard::new().write_text(&text).is_err() {
                return;
            }
            let count = backspaces.min(256);
            if count > 0 {
                send_backspaces(count);
            }
            std::thread::sleep(Duration::from_millis(20));
            // SAFETY: `GetForegroundWindow` returns null or a valid window handle; `IsWindow`
            // verifies the handle before inspecting its class name or injecting paste keys.
            unsafe {
                let hwnd = GetForegroundWindow();
                if !hwnd.0.is_null() && IsWindow(Some(hwnd)).as_bool() {
                    send_paste(is_terminal_window(hwnd));
                }
            }
        })
        .map(|_| ())
        .map_err(|error| format!("the snippet paste thread could not be started: {error}"))
}

/// Write an RGBA image to the Windows clipboard as a DIB immediately, then
/// asynchronously restore focus to the previous foreground window and paste
/// with `Ctrl+V`.
pub fn paste_image_async(width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    WindowsClipboard::new().write_dib_rgba(width, height, rgba)?;
    spawn_foreground_paste(|_| send_paste(false))
}

/// Write a list of file paths to the Windows clipboard as `CF_HDROP` immediately,
/// then asynchronously restore focus to the previous foreground window and paste
/// with `Ctrl+V`.
pub fn paste_files_async(paths: &[String]) -> Result<(), String> {
    WindowsClipboard::new().write_files(paths)?;
    spawn_foreground_paste(|_| send_paste(false))
}

/// Detect common Windows terminal emulators that expect `Ctrl+Shift+V`.
fn is_terminal_window(hwnd: HWND) -> bool {
    let class = window_class(hwnd).to_ascii_lowercase();
    if class.is_empty() {
        return false;
    }
    matches!(
        class.as_str(),
        "cascadia_hosting_window_class"
            | "consolewindowclass"
            | "mintty"
            | "org.wezfurlong.wezterm"
            | "alacritty"
            | "ghostty"
    ) || class.contains("terminal")
}

fn send_backspaces(count: usize) {
    let mut inputs = Vec::with_capacity(count * 2);
    for _ in 0..count {
        inputs.push(key_input(VK_BACK, false));
        inputs.push(key_input(VK_BACK, true));
    }
    let _ = send_inputs(&inputs);
}

fn send_paste(with_shift: bool) {
    let mut inputs = Vec::with_capacity(6);
    inputs.push(key_input(VK_CONTROL, false));
    if with_shift {
        inputs.push(key_input(VK_SHIFT, false));
    }
    inputs.push(key_input(VK_V, false));
    inputs.push(key_input(VK_V, true));
    if with_shift {
        inputs.push(key_input(VK_SHIFT, true));
    }
    inputs.push(key_input(VK_CONTROL, true));
    let _ = send_inputs(&inputs);
}

fn unicode_key_inputs(text: &str) -> Vec<INPUT> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut inputs = Vec::with_capacity(units.len() * 2);
    for unit in units {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    ..Default::default()
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        });
    }
    inputs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_key_inputs_encode_surrogate_pairs_and_zwj_sequences() {
        // Fire emoji (U+1F525 -> surrogate pair 0xD83D, 0xDD25): 2 code units => 4 INPUT events.
        let fire = unicode_key_inputs("🔥");
        assert_eq!(fire.len(), 4);
        let units: Vec<(u16, u16, bool)> = fire
            .iter()
            .map(|inp| {
                // SAFETY: Every element returned by `unicode_key_inputs` is `INPUT_KEYBOARD`.
                let ki = unsafe { inp.Anonymous.ki };
                (ki.wVk.0, ki.wScan, (ki.dwFlags.0 & KEYEVENTF_KEYUP.0) != 0)
            })
            .collect();
        assert_eq!(
            units,
            vec![
                (0, 0xD83D, false),
                (0, 0xD83D, true),
                (0, 0xDD25, false),
                (0, 0xDD25, true),
            ]
        );

        // Multi-codepoint ZWJ emoji (👨‍💻 = U+1F468 U+200D U+1F4BB -> 5 UTF-16 code units => 10 events).
        let dev = unicode_key_inputs("👨‍💻");
        assert_eq!(dev.len(), 10);
    }
}
