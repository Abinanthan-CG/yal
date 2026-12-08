//! The headless check of every subsystem (`yal.exe --self-test`).

use serde_json::{json, Value};
use std::process::ExitCode;
use tc_platform::{Clock, Hotkey, SingleInstance, WindowSystem};

struct Check {
    subsystem: &'static str,
    ok: bool,
    detail: String,
}

impl Check {
    fn new(subsystem: &'static str, ok: bool, detail: impl Into<String>) -> Self {
        Self {
            subsystem,
            ok,
            detail: detail.into(),
        }
    }

    fn pass(subsystem: &'static str, detail: impl Into<String>) -> Self {
        Self::new(subsystem, true, detail)
    }

    fn fail(subsystem: &'static str, detail: impl Into<String>) -> Self {
        Self::new(subsystem, false, detail)
    }

    fn to_json(&self) -> Value {
        json!({ "subsystem": self.subsystem, "ok": self.ok, "detail": self.detail })
    }
}

pub fn run() -> ExitCode {
    let mut checks = Vec::new();
    checks.extend(check_core());
    checks.extend(check_platform());
    checks.extend(check_windows());
    checks.extend(check_launcher());
    checks.extend(check_window_commands());
    checks.extend(check_capture_and_ocr());

    let failed = checks.iter().filter(|c| !c.ok).count();
    let report: Vec<Value> = checks.iter().map(Check::to_json).collect();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "ok": failed == 0,
            "failed": failed,
            "checks": report,
        }))
        .unwrap_or_else(|_| "{\"ok\":false}".to_string())
    );
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn check_capture_and_ocr() -> Vec<Check> {
    let capture = match tc_platform_win::ScreenSnapshot::capture_virtual_desktop() {
        Ok(snap) if snap.width > 0 && snap.height > 0 => Check::pass(
            "capture.virtual_desktop",
            format!(
                "{}x{} at ({}, {})",
                snap.width, snap.height, snap.origin_x, snap.origin_y
            ),
        ),
        Ok(snap) => Check::fail(
            "capture.virtual_desktop",
            format!(
                "empty virtual desktop capture ({}x{})",
                snap.width, snap.height
            ),
        ),
        Err(error) => Check::fail("capture.virtual_desktop", error),
    };
    let langs = tc_platform_win::available_ocr_languages();
    let ocr_detail = if langs.is_empty() {
        "0 language packs installed (optional)".to_string()
    } else {
        let tags: Vec<&str> = langs.iter().map(|lang| lang.tag.as_str()).collect();
        format!("{} language pack(s): {}", langs.len(), tags.join(", "))
    };
    vec![capture, Check::pass("ocr.engine", ocr_detail)]
}

fn check_window_commands() -> Vec<Check> {
    let commands = tc_windows::command::WindowCommandCatalog::all();
    let expected = tc_windows::command::WindowCommandId::ALL.len();
    let cmd_check = Check::new(
        "window.commands",
        commands.len() == expected && expected >= 39,
        format!("{} commands", commands.len()),
    );
    let displays = tc_platform_win::window_control::screens();
    let disp_check = Check::new(
        "window.displays",
        !displays.is_empty(),
        format!("{} displays", displays.len()),
    );
    let mover = match tc_platform_win::window_control::foreground_window() {
        Some(handle) => {
            let state = tc_platform_win::window_control::WindowCommands::new(
                0.0,
                tc_windows::geometry::WindowCycle::Off,
            );
            match state.run(handle, tc_windows::command::WindowCommandId::LeftHalf) {
                Ok(outcome) => Check::pass(
                    "window.mover",
                    format!("the window is now at {:?}", outcome.frame),
                ),
                Err(error) => Check::fail("window.mover", error.to_string()),
            }
        }
        None => Check::pass("window.mover", "there was no window to move"),
    };
    vec![cmd_check, disp_check, mover]
}

fn check_launcher() -> Vec<Check> {
    let programs = tc_platform_win::programs();
    let count = programs.len();
    let prog_check = Check::new(
        "launcher.programs",
        count > 0,
        format!("{count} programs on this machine"),
    );
    let ranking = std::env::temp_dir().join("yal-self-test-ranking.json");
    let launcher = crate::launcher::LauncherState::from_programs(programs, ranking);
    let idx_check = Check::new(
        "launcher.index",
        launcher.program_count() == count,
        format!("{count} entries in the index"),
    );
    let search_check = match tc_platform_win::programs()
        .into_iter()
        .find(|p| !p.name.trim().is_empty())
    {
        Some(program) => {
            let found = launcher
                .search(&program.name)
                .iter()
                .any(|r| r.name == program.name);
            Check::new(
                "launcher.search",
                found,
                format!("`{}` search ok={found}", program.name),
            )
        }
        None => Check::fail("launcher.search", "there was no program to search for"),
    };
    vec![prog_check, idx_check, search_check]
}

fn check_core() -> Vec<Check> {
    let commands = tc_core::CommandId::ALL.len();
    let actions = tc_core::SystemActionId::ALL.len();
    let link = tc_core::DeepLink::parse("tinycast://command/clipboard-history", "tinycast");
    let broken = tc_core::DeepLink::parse("tinycast://command/not-a-command", "tinycast");
    vec![
        Check::new(
            "core.commands",
            commands == 46,
            format!("{commands} built-in commands"),
        ),
        Check::new(
            "core.system-actions",
            actions == 32,
            format!("{actions} system actions"),
        ),
        match link {
            Some(tc_core::DeepLink::Entry { ref entry_id, .. }) => {
                Check::pass("core.deeplinks", format!("parsed {entry_id}"))
            }
            _ => Check::fail("core.deeplinks", "a known deeplink did not parse"),
        },
        Check::new(
            "core.deeplinks.rejects-unknown",
            broken.is_none(),
            "an unknown row is refused",
        ),
    ]
}

fn check_platform() -> Vec<Check> {
    let paths = tc_platform_win::windows_paths();
    let clock = tc_platform_win::SystemClock;
    let start = clock.now_millis();
    let end = clock.now_millis();
    vec![
        Check::new(
            "platform.paths",
            paths.data_dir.is_absolute() && paths.home_dir.is_absolute(),
            format!("data folder {}", paths.data_dir.display()),
        ),
        Check::new(
            "platform.settings-path",
            paths.settings_file.starts_with(&paths.home_dir),
            format!("settings file {}", paths.settings_file.display()),
        ),
        Check::new(
            "platform.clock",
            end >= start,
            format!("{start} ms since the epoch"),
        ),
    ]
}

fn check_windows() -> Vec<Check> {
    let integrity = tc_platform_win::own_integrity_level();
    let windows = tc_platform_win::WindowsWindows::new();
    let fg_detail = windows.foreground_window().map_or_else(
        || "no foreground window".to_string(),
        |w| format!("{} (pid {})", w.title, w.process_id),
    );
    let count = windows.switchable_windows().len();
    let hotkey = tc_platform_win::WindowsHotkey::new();
    let hk_check = if hotkey.is_available() {
        Check::pass("windows.keyboard-hook", "the hook installs and removes")
    } else {
        Check::fail(
            "windows.keyboard-hook",
            hotkey
                .unavailable_reason()
                .unwrap_or_else(|| "the hook could not be installed".to_string()),
        )
    };
    let instance = tc_platform_win::WindowsSingleInstance::new();
    let first = instance.acquire();
    let second = instance.acquire();
    instance.release();
    vec![
        Check::pass(
            "windows.integrity",
            format!("this process runs at {integrity:?} integrity"),
        ),
        Check::pass("windows.foreground-window", fg_detail),
        Check::new(
            "windows.window-enumeration",
            count > 0,
            format!("{count} windows"),
        ),
        hk_check,
        Check::new(
            "windows.single-instance",
            first && !second,
            "the lock keeps one instance",
        ),
    ]
}
