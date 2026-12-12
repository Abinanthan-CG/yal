//! The Windows implementation of the platform traits.
//!
//! This is the only crate in the workspace that touches Win32. Everything else
//! reaches Windows through `tc-platform`, so the rules can be tested without a
//! desktop.

pub mod autostart;
pub mod capture;
mod clipboard;
pub mod clipboard_watcher;
pub mod dialog;
pub mod file_watcher;
mod handle;
pub mod hotkey;
pub mod http;
pub mod icons;
pub mod job;
mod launch;
pub mod ocr;
pub mod paste;
mod paths;
mod programs;
pub mod quit;
pub mod secrets;
mod single_instance;
mod system_actions;
pub mod tray;
mod win_helpers;
pub mod window_control;
mod windows;

pub use autostart::{
    format_autostart_command, is_autostart_enabled, parse_autostart_exe, set_autostart_enabled,
};
pub use capture::ScreenSnapshot;
pub use clipboard::{encode_dib_rgba, is_sensitive_clipboard, parse_dib_rgba, WindowsClipboard};
pub use clipboard_watcher::{is_password_manager_title, ClipboardUpdate, ClipboardWatcher};
pub use dialog::pick_file;
pub use file_watcher::FileWatcher;
pub use ocr::{
    available_ocr_languages, open_windows_language_settings, recognize_rgba, OcrError, OcrLanguage,
    OcrRecognition, WinRtLineBox,
};
/// The Windows clipboard, as text.
pub fn clipboard() -> WindowsClipboard {
    WindowsClipboard::new()
}

/// Attach to the parent process's console when a GUI-subsystem binary is
/// invoked with CLI flags (`--version`, `--help`, `--self-test`) from an
/// interactive terminal without redirected stdout.
///
/// Does nothing when stdout is already a valid pipe/file handle (such as CI
/// runners or PowerShell capture) or when launched from Explorer without a
/// parent console.
pub fn attach_parent_console_if_needed() {
    use ::windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use ::windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
    use ::windows::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
    };

    // SAFETY: `GetStdHandle`, `GetFileType`, and `AttachConsole` have no pointer preconditions,
    // and `handle` is validated against `is_invalid()` and `INVALID_HANDLE_VALUE` before use.
    unsafe {
        let needs_attach = match GetStdHandle(STD_OUTPUT_HANDLE) {
            Ok(handle) if !handle.is_invalid() && handle != INVALID_HANDLE_VALUE => {
                GetFileType(handle) == FILE_TYPE_UNKNOWN
            }
            _ => true,
        };
        if needs_attach {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}
pub use hotkey::{
    check_conflict, is_chord_available_in_os, CaptureOutcome, ConflictKind, GlobalHotkeyService,
    HookDecision, HotkeyBinding, HotkeyCapture, HotkeyMatcher, HotkeyModifiers, HotkeyTrigger,
    KeyEvent, ModifierKey, ModifierSide, SnippetExpander, WindowsHotkey, TAP_WINDOW_MS,
};
pub use http::{https_download_to_file, https_get, https_post_json};
pub use icons::{application_icon, extract_icon, shell_item_icon, IconImage};
pub use job::ChildJobGuard;
pub use launch::{open, open_in_terminal, recycle, reveal, run_as_admin, show_properties};
pub use paste::{
    copy_and_paste_async, erase_and_paste_async, has_paste_target, paste_files_async,
    paste_image_async, type_unicode_async,
};
pub use paths::{is_portable, resolve_paths, windows_paths};
pub use programs::programs;
pub use quit::{
    signal_onboarding, signal_quit, signal_show, InstanceSignals, OnboardingWatcher, QuitWatcher,
    ShowWatcher,
};
pub use single_instance::{another_instance_is_running, WindowsSingleInstance};
pub use system_actions::{
    apps_use_dark_theme, is_available, mechanism, run, unavailable_reason, ExitMode, Mechanism,
};
pub use tray::{TrayAction, WindowsTray};
pub use window_control::{
    apply_command, foreground_window, is_foreground_current_process, is_minimized, is_visible,
    list_windows, move_window, screens, set_window_rect, switch_virtual_desktop,
    toggle_always_on_top, toggle_fullscreen, window_rect, ControlError, Outcome, WindowHandle,
    WindowInfo,
};
pub use windows::{
    extended_frame_bounds, foreground_process_exe, own_integrity_level, WindowsWindows,
};

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tc_platform::{Clock, FileSystem, Paths, Settings};

/// The real clock.
#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_millis(&self) -> u64 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// The real file system.
#[derive(Debug)]
pub struct WindowsFileSystem {
    paths: Paths,
}

impl WindowsFileSystem {
    pub fn new() -> WindowsFileSystem {
        WindowsFileSystem {
            paths: windows_paths(),
        }
    }
}

impl Default for WindowsFileSystem {
    fn default() -> Self {
        WindowsFileSystem::new()
    }
}

impl FileSystem for WindowsFileSystem {
    fn paths(&self) -> Paths {
        self.paths.clone()
    }

    fn ensure_dir(&self, path: &std::path::Path) -> Result<(), String> {
        std::fs::create_dir_all(path).map_err(|error| format!("{}: {error}", path.display()))
    }

    fn read_to_string(&self, path: &std::path::Path) -> Result<String, String> {
        std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
    }

    fn write_string(&self, path: &std::path::Path, contents: &str) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            self.ensure_dir(parent)?;
        }
        std::fs::write(path, contents).map_err(|error| format!("{}: {error}", path.display()))
    }

    fn exists(&self, path: &std::path::Path) -> bool {
        path.exists()
    }
}

/// The settings store, held in memory and written to the settings file.
#[derive(Debug)]
pub struct WindowsSettings {
    values: Mutex<BTreeMap<String, String>>,
    file: std::path::PathBuf,
    revision: AtomicU64,
}

fn backup_file_path(file: &std::path::Path) -> std::path::PathBuf {
    let mut os = file.as_os_str().to_os_string();
    os.push(".bak");
    std::path::PathBuf::from(os)
}

fn temp_file_path(file: &std::path::Path) -> std::path::PathBuf {
    let mut os = file.as_os_str().to_os_string();
    os.push(format!(".tmp.{}", std::process::id()));
    std::path::PathBuf::from(os)
}

fn read_settings_map(path: &std::path::Path) -> Option<BTreeMap<String, String>> {
    std::fs::read_to_string(path).ok().and_then(|text| {
        let cleaned = text.strip_prefix('\u{feff}').unwrap_or(&text);
        serde_json::from_str::<BTreeMap<String, String>>(cleaned).ok()
    })
}

impl WindowsSettings {
    fn lock_values(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, String>> {
        win_helpers::lock_or_recover(&self.values)
    }

    /// Load the settings, recovering from sibling `<file>.bak` if the primary file
    /// cannot be read or parsed, or starting empty when neither exists.
    pub fn load(file: std::path::PathBuf) -> WindowsSettings {
        let values = read_settings_map(&file)
            .or_else(|| read_settings_map(&backup_file_path(&file)))
            .unwrap_or_default();
        WindowsSettings {
            values: Mutex::new(values),
            file,
            revision: AtomicU64::new(1),
        }
    }

    /// Monotonic revision counter that increments on every `set`, `set_batch`, and `reload`.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// Return the current revision together with a consistent clone of all settings.
    pub fn all_with_revision(&self) -> (u64, BTreeMap<String, String>) {
        let guard = self.lock_values();
        let rev = self.revision.load(Ordering::Acquire);
        (rev, guard.clone())
    }

    /// Re-read the settings file from disk (falling back to `<file>.bak` if needed).
    pub fn reload(&self) {
        if let Some(fresh) = read_settings_map(&self.file)
            .or_else(|| read_settings_map(&backup_file_path(&self.file)))
        {
            let mut guard = self.lock_values();
            *guard = fresh;
            self.revision.fetch_add(1, Ordering::Release);
        }
    }

    /// Atomically update and persist multiple settings keys under a single lock.
    pub fn set_batch(&self, entries: &[(&str, &str)]) -> Result<(), String> {
        let mut guard = self.lock_values();
        let mut next = guard.clone();
        for &(key, value) in entries {
            next.insert(key.to_string(), value.to_string());
        }

        let text = serde_json::to_string_pretty(&next)
            .map_err(|error| format!("settings could not be encoded: {error}"))?;

        if let Some(parent) = self.file.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|error| format!("{error}"))?;
        }

        let tmp_path = temp_file_path(&self.file);
        let mut tmp_guard = win_helpers::TempFileGuard::new(tmp_path.clone());
        win_helpers::write_file_synced(&tmp_path, text.as_bytes())
            .map_err(|error| format!("{}: {error}", tmp_path.display()))?;

        let bak_path = backup_file_path(&self.file);
        if self.file.exists() && read_settings_map(&self.file).is_some() {
            let _ = std::fs::copy(&self.file, &bak_path);
        }

        win_helpers::replace_file_atomic(&tmp_path, &self.file)
            .map_err(|error| format!("{}: {error}", self.file.display()))?;
        tmp_guard.dismiss();

        if !bak_path.exists() {
            let _ = std::fs::copy(&self.file, &bak_path);
        }

        *guard = next;
        self.revision.fetch_add(1, Ordering::Release);
        Ok(())
    }
}

impl Settings for WindowsSettings {
    fn all(&self) -> BTreeMap<String, String> {
        self.lock_values().clone()
    }

    fn get(&self, key: &str) -> Option<String> {
        self.lock_values().get(key).cloned()
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.set_batch(&[(key, value)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tc_platform::{Clipboard, Hotkey, IntegrityLevel, SingleInstance};

    #[test]
    fn the_paths_are_where_the_brief_says_they_are() {
        let paths = windows_paths();
        assert!(paths.data_dir.is_absolute());
        assert!(paths.cache_dir.is_absolute());
        assert!(paths.home_dir.is_absolute());
        assert!(paths.settings_file.starts_with(&paths.home_dir));
        assert!(paths
            .settings_file
            .ends_with(std::path::Path::new(".config/tinycast/settings.json")));
    }

    #[test]
    fn windows_settings_revision_increments_on_set_set_batch_and_reload() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "yal-win-settings-rev-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("settings.json");

        let settings = WindowsSettings::load(file.clone());
        let r0 = settings.revision();
        assert!(r0 >= 1);

        settings.set("a", "1").expect("set should succeed");
        let r1 = settings.revision();
        assert!(r1 > r0);

        settings
            .set_batch(&[("b", "2"), ("c", "3")])
            .expect("set_batch should succeed");
        let r2 = settings.revision();
        assert!(r2 > r1);

        std::fs::write(&file, r#"{"a":"9"}"#).expect("write updated settings");
        settings.reload();
        let r3 = settings.revision();
        assert!(r3 > r2);
        let (snap_rev, snap_all) = settings.all_with_revision();
        assert_eq!(snap_rev, r3);
        assert_eq!(snap_all.get("a").map(String::as_str), Some("9"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn this_process_reports_its_own_integrity_level() {
        let level = windows::own_integrity_level();
        // A test run is never untrusted.
        assert!(level >= IntegrityLevel::Low);
    }

    #[test]
    fn the_clipboard_round_trips_text() {
        let clipboard = WindowsClipboard::new();
        let original = clipboard.read_text();
        clipboard.write_text("yal round trip").unwrap();
        assert_eq!(clipboard.read_text().as_deref(), Some("yal round trip"));
        assert!(!is_sensitive_clipboard());

        // Private writes must keep the text readable while marking it excluded from
        // clipboard history monitors (`ExcludeClipboardContentFromMonitorProcessing`
        // + `CanIncludeInClipboardHistory = 0`).
        clipboard.write_text_private("🔥").unwrap();
        assert_eq!(clipboard.read_text().as_deref(), Some("🔥"));
        assert!(is_sensitive_clipboard());

        if let Some(original) = original {
            let _ = clipboard.write_text(&original);
        }
    }

    #[test]
    fn the_single_instance_lock_keeps_a_second_instance_out() {
        let instance = WindowsSingleInstance::new();
        assert!(instance.acquire());
        assert!(!instance.acquire());
        instance.release();
        assert!(instance.acquire());
        instance.release();
    }

    #[test]
    fn the_keyboard_hook_can_be_installed_and_removed() {
        let hotkey = WindowsHotkey::new();
        // A hook may be refused on a secure desktop, so this test only
        // asserts that the attempt is well behaved.
        let _ = hotkey.is_available();
        hotkey.uninstall();
    }

    fn unique_settings_test_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "yal-settings-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn windows_settings_set_and_set_batch_persist_atomically() {
        let dir = unique_settings_test_dir("atomic");
        let file = dir.join("settings.json");
        let tmp_file = temp_file_path(&file);
        let bak_file = backup_file_path(&file);

        let store = WindowsSettings::load(file.clone());
        store.set("theme", "dark").expect("set single key");
        assert!(!tmp_file.exists(), "temp file should be moved away");
        assert!(
            bak_file.exists(),
            "backup file should exist after first write"
        );

        store
            .set_batch(&[("hotkey", "Alt+Space"), ("density", "compact")])
            .expect("set batch");
        assert!(
            !tmp_file.exists(),
            "temp file should not remain after batch"
        );

        let reloaded = WindowsSettings::load(file);
        assert_eq!(reloaded.get("theme").as_deref(), Some("dark"));
        assert_eq!(reloaded.get("hotkey").as_deref(), Some("Alt+Space"));
        assert_eq!(reloaded.get("density").as_deref(), Some("compact"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_settings_recovers_from_backup_when_corrupted() {
        let dir = unique_settings_test_dir("backup");
        let file = dir.join("settings.json");

        let store = WindowsSettings::load(file.clone());
        store.set("alpha", "1").expect("first write");
        store.set("beta", "2").expect("second write");
        // At this point `.bak` holds the last known good snapshot before the second write,
        // and a third write guarantees `.bak` has both `alpha` and `beta`.
        store.set("gamma", "3").expect("third write");

        // Corrupt/truncate the primary settings.json.
        std::fs::write(&file, "{corrupt").expect("corrupt primary");

        let recovered = WindowsSettings::load(file.clone());
        assert_eq!(recovered.get("alpha").as_deref(), Some("1"));
        assert_eq!(recovered.get("beta").as_deref(), Some("2"));

        // `reload()` also recovers from `.bak` when primary is corrupt.
        let stale = WindowsSettings::load(dir.join("nonexistent.json"));
        assert!(stale.all().is_empty());
        let live = WindowsSettings {
            values: Mutex::new(BTreeMap::new()),
            file,
            revision: AtomicU64::new(1),
        };
        live.reload();
        assert_eq!(live.get("alpha").as_deref(), Some("1"));
        assert_eq!(live.get("beta").as_deref(), Some("2"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_settings_reads_files_with_utf8_bom() {
        let dir = std::env::temp_dir().join(format!(
            "yal-settings-bom-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("settings.json");
        std::fs::write(&file, "\u{feff}{\"palette.themePreset\": \"nordic\"}").expect("write bom");

        let loaded = WindowsSettings::load(file);
        assert_eq!(loaded.get("palette.themePreset").as_deref(), Some("nordic"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    struct PropTempDir(std::path::PathBuf);

    impl PropTempDir {
        fn new(tag: &str) -> Self {
            Self(unique_settings_test_dir(tag))
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for PropTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    mod prop_tests {
        use super::*;
        use proptest::prelude::*;

        fn settings_string_strategy() -> impl Strategy<Value = String> {
            prop_oneof![
                Just(String::new()),
                Just("\"\\\n\r\t\u{feff}".to_string()),
                "[a-zA-Z0-9._:/\\\"'\n\t -]{0,24}",
                proptest::collection::vec(any::<char>(), 0..=24)
                    .prop_map(|chars| chars.into_iter().collect::<String>()),
            ]
        }

        fn settings_map_strategy() -> impl Strategy<Value = BTreeMap<String, String>> {
            proptest::collection::btree_map(
                settings_string_strategy(),
                settings_string_strategy(),
                0..=14,
            )
        }

        fn non_map_json_bytes() -> impl Strategy<Value = Vec<u8>> {
            prop_oneof![
                Just(b"[1, 2]".to_vec()),
                Just(b"\"str\"".to_vec()),
                Just(b"42".to_vec()),
                Just(b"true".to_vec()),
                Just(b"null".to_vec()),
                Just(b"{\"k\": 1}".to_vec()),
                Just(b"{\"k\": null}".to_vec()),
                Just(b"{\"k\": []}".to_vec()),
                Just(b"{corrupt".to_vec()),
                Just(b"".to_vec()),
                proptest::collection::vec(any::<u8>(), 1..=96).prop_filter(
                    "must not accidentally parse as a settings map",
                    |raw| {
                        std::str::from_utf8(raw)
                            .ok()
                            .and_then(|s| {
                                let cleaned = s.strip_prefix('\u{feff}').unwrap_or(s);
                                serde_json::from_str::<BTreeMap<String, String>>(cleaned).ok()
                            })
                            .is_none()
                    },
                ),
            ]
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                failure_persistence: None,
                cases: 56,
                ..ProptestConfig::default()
            })]

            #[test]
            fn prop_windows_settings_round_trips_batch_and_bom(
                map in settings_map_strategy(),
                with_bom in any::<bool>(),
            ) {
                let dir = PropTempDir::new("prop-rt");
                let file = dir.path().join("settings.json");
                let store = WindowsSettings::load(file.clone());

                let pairs: Vec<(&str, &str)> = map
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                store.set_batch(&pairs).expect("set_batch should succeed");
                prop_assert!(!temp_file_path(&file).exists());
                prop_assert!(backup_file_path(&file).exists());

                let reloaded = WindowsSettings::load(file);
                prop_assert_eq!(&reloaded.all(), &map);

                // Direct JSON serialization with or without UTF-8 BOM also round-trips.
                let bom_file = dir.path().join("settings-bom.json");
                let json = serde_json::to_string_pretty(&map).expect("serialize map");
                let payload = if with_bom {
                    format!("\u{feff}{json}")
                } else {
                    json
                };
                std::fs::write(&bom_file, payload).expect("write json payload");
                let loaded_bom = WindowsSettings::load(bom_file);
                prop_assert_eq!(&loaded_bom.all(), &map);
            }

            #[test]
            fn prop_windows_settings_recovers_bak_when_primary_corrupted(
                bak_map in settings_map_strategy(),
                corrupt in non_map_json_bytes(),
                truncate_valid in any::<bool>(),
                cut_seed in any::<usize>(),
                bak_with_bom in any::<bool>(),
            ) {
                let dir = PropTempDir::new("prop-bak");
                let file = dir.path().join("settings.json");
                let bak = backup_file_path(&file);

                let valid_json = serde_json::to_string_pretty(&bak_map).expect("serialize bak");
                let bak_payload = if bak_with_bom {
                    format!("\u{feff}{valid_json}")
                } else {
                    valid_json.clone()
                };
                std::fs::write(&bak, bak_payload).expect("write bak");

                let primary_bytes = if truncate_valid && valid_json.len() > 1 {
                    let cut = 1 + (cut_seed % (valid_json.len() - 1));
                    valid_json.as_bytes()[..cut].to_vec()
                } else {
                    corrupt
                };
                std::fs::write(&file, primary_bytes).expect("write corrupt primary");

                let loaded = WindowsSettings::load(file.clone());
                prop_assert_eq!(&loaded.all(), &bak_map);

                let live = WindowsSettings {
                    values: Mutex::new(BTreeMap::new()),
                    file,
                    revision: AtomicU64::new(1),
                };
                live.reload();
                prop_assert_eq!(&live.all(), &bak_map);
            }
        }
    }
}
