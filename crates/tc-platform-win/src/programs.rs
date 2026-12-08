//! The installed programs the launcher can open.
//!
//! Windows has no application bundle, so the same three questions upstream
//! asks of LaunchServices are asked of three places here:
//!
//! - the **Start Menu**, whose shortcuts carry the names Windows shows;
//! - the registry's **uninstall** key, which names every installed program;
//! - the registry's **App Paths**, which says how Windows starts one.
//!
//! A shortcut is launched as it is: Windows opens a `.lnk` file perfectly
//! well, so nothing has to resolve it to an executable first.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegEnumKeyW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY,
    KEY_WOW64_64KEY,
};

use tc_apps::{deduplicate, Program, Source};

use crate::win_helpers::{open_reg_key, read_reg_sz, RoMtaGuard};

/// The registry keys that list installed programs.
const UNINSTALL_KEYS: [&str; 2] = [
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
    r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
];

const REG_VIEWS: [(HKEY, windows::Win32::System::Registry::REG_SAM_FLAGS); 3] = [
    (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
    (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
    (HKEY_CURRENT_USER, KEY_WOW64_64KEY),
];

/// The registry key that says how Windows starts a program.
const APP_PATHS_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";

/// Every program the machine can open.
pub fn programs() -> Vec<Program> {
    // Run Store / MSIX WinRT discovery concurrently on an MTA helper thread so
    // it never collides with the UI thread's STA COM apartment and adds near-zero latency.
    let store_handle = std::thread::spawn(store_programs);

    let mut found = Vec::new();
    found.extend(start_menu_programs());
    found.extend(registry_programs());
    found.extend(app_path_programs());
    if let Ok(store) = store_handle.join() {
        found.extend(store);
    }
    deduplicate(found)
}

/// Microsoft Store / MSIX packaged applications enumerated via WinRT
/// `PackageManager::FindPackagesByUserSecurityId` -> `GetAppListEntries`.
fn store_programs() -> Vec<Program> {
    use windows::core::HSTRING;
    use windows::Management::Deployment::PackageManager;

    let _ro_guard = RoMtaGuard::init();
    let Ok(manager) = PackageManager::new() else {
        return Vec::new();
    };
    let Ok(packages) = manager.FindPackagesByUserSecurityId(&HSTRING::new()) else {
        return Vec::new();
    };

    let mut found = Vec::new();
    for package in packages {
        if package.IsFramework().unwrap_or(true) || package.IsResourcePackage().unwrap_or(true) {
            continue;
        }
        let publisher = package
            .PublisherDisplayName()
            .ok()
            .map(|p| p.to_string())
            .filter(|p| !p.trim().is_empty());

        let Ok(entries) = package.GetAppListEntries() else {
            continue;
        };
        for entry in entries {
            let Ok(aumid) = entry.AppUserModelId() else {
                continue;
            };
            let aumid = aumid.to_string();
            if aumid.trim().is_empty() {
                continue;
            }
            let name = entry
                .DisplayInfo()
                .ok()
                .and_then(|info| info.DisplayName().ok())
                .map(|d| d.to_string())
                .unwrap_or_default();
            let trimmed = name.trim();
            if trimmed.is_empty() || trimmed.contains("${") || trimmed.starts_with('@') {
                continue;
            }
            let target = format!(r"shell:AppsFolder\{aumid}");
            found.push(
                Program::new(trimmed.to_string(), target, Source::Store)
                    .with_publisher(publisher.clone()),
            );
        }
    }
    found
}

/// The programs in the Start Menu, per user and per machine.
fn start_menu_programs() -> Vec<Program> {
    let mut found = Vec::new();
    for folder in start_menu_folders() {
        collect_shortcuts(&folder, &mut found, 0);
    }
    found
}

/// The two Start Menu folders Windows keeps.
fn start_menu_folders() -> Vec<PathBuf> {
    ["ProgramData", "APPDATA"]
        .into_iter()
        .filter_map(|var| std::env::var(var).ok())
        .map(|base| {
            PathBuf::from(base)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
        })
        .collect()
}

/// Walk a Start Menu folder, and the folders one level under it.
fn collect_shortcuts(folder: &Path, found: &mut Vec<Program>, depth: usize) {
    if depth > 2 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_shortcuts(&path, found, depth + 1);
            continue;
        }
        let extension = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if extension != "lnk" && extension != "url" {
            continue;
        }
        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else {
            continue;
        };
        if stem.trim().is_empty() {
            continue;
        }
        // The folder a shortcut sits in names its publisher often enough:
        // "Microsoft Office" holds Word, Excel and PowerPoint.
        let publisher = path
            .parent()
            .and_then(|p| p.file_name())
            .map(|f| f.to_string_lossy().to_string())
            .filter(|folder| {
                !folder.eq_ignore_ascii_case("Programs")
                    && !folder.eq_ignore_ascii_case("Start Menu")
            });
        found.push(
            Program::new(stem, path.to_string_lossy().to_string(), Source::StartMenu)
                .with_publisher(publisher),
        );
    }
}

/// The programs the registry's uninstall keys list.
fn registry_programs() -> Vec<Program> {
    let mut found = Vec::new();
    for key in UNINSTALL_KEYS {
        for (root, view) in REG_VIEWS {
            collect_uninstall_key(root, key, view, &mut found);
        }
    }
    found
}

/// Read one uninstall key, and every subkey under it.
fn collect_uninstall_key(
    root: HKEY,
    path: &str,
    view: windows::Win32::System::Registry::REG_SAM_FLAGS,
    found: &mut Vec<Program>,
) {
    let Some(key) = open_reg_key(root, path, KEY_READ | view) else {
        return;
    };
    for name in subkey_names(key.0) {
        let Some(subkey) = open_reg_key(key.0, &name, KEY_READ | view) else {
            continue;
        };
        // A Windows update or a driver is not something the user opens.
        if string_value(subkey.0, "SystemComponent").as_deref() == Some("1")
            || string_value(subkey.0, "ParentKeyName").is_some()
        {
            continue;
        }
        let Some(display_name) = string_value(subkey.0, "DisplayName") else {
            continue;
        };
        let trimmed_name = display_name.trim();
        if trimmed_name.is_empty() || trimmed_name.contains("${") || trimmed_name.starts_with('@') {
            continue;
        }

        let publisher = string_value(subkey.0, "Publisher");
        let version = string_value(subkey.0, "DisplayVersion").filter(|v| !v.trim().is_empty());
        let icon = string_value(subkey.0, "DisplayIcon");
        let install = string_value(subkey.0, "InstallLocation").filter(|v| !v.trim().is_empty());
        let uninstall = string_value(subkey.0, "UninstallString").filter(|v| !v.trim().is_empty());
        drop(subkey);

        // The icon's path is the executable, with a ",0" index behind it.
        let target = icon
            .as_deref()
            .map(|icon| icon.split(',').next().unwrap_or(icon).trim().to_string())
            .filter(|icon| !icon.is_empty())
            .or_else(|| install.clone())
            .or(uninstall)
            .unwrap_or_default();
        if target.is_empty() {
            continue;
        }

        let alternates = version.into_iter().collect::<Vec<_>>();
        found.push(
            Program::new(display_name, target, Source::Registry)
                .with_alternates(alternates)
                .with_publisher(publisher),
        );
    }
}

/// The programs the registry's App Paths keys name.
fn app_path_programs() -> Vec<Program> {
    let mut found = Vec::new();
    for (root, view) in REG_VIEWS {
        let Some(key) = open_reg_key(root, APP_PATHS_KEY, KEY_READ | view) else {
            continue;
        };
        for name in subkey_names(key.0) {
            let Some(subkey) = open_reg_key(key.0, &name, KEY_READ | view) else {
                continue;
            };
            let target = string_value(subkey.0, "").or_else(|| string_value(subkey.0, "Path"));
            let Some(target) = target else { continue };
            if target.trim().is_empty() {
                continue;
            }
            let display = name.trim_end_matches(".exe").trim().to_string();
            if display.is_empty() {
                continue;
            }
            found.push(Program::new(display, target, Source::AppPath));
        }
    }
    found
}

/// The names of a key's subkeys.
fn subkey_names(key: HKEY) -> Vec<String> {
    let mut names = Vec::new();
    let mut index = 0u32;
    loop {
        let mut buffer = [0u16; 256];
        // SAFETY: the buffer holds 256 wide characters, and the name is written and NUL-terminated.
        if unsafe { RegEnumKeyW(key, index, Some(&mut buffer)) } != ERROR_SUCCESS {
            break;
        }
        let length = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
        names.push(String::from_utf16_lossy(&buffer[..length]));
        index += 1;
    }
    names
}

fn string_value(key: HKEY, name: &str) -> Option<String> {
    read_reg_sz(key, name).filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_machine_has_programs_to_open() {
        let found = programs();
        assert!(!found.is_empty(), "no programs were found at all");
    }

    #[test]
    fn every_program_has_a_name_and_something_to_open() {
        for program in programs() {
            assert!(!program.name.trim().is_empty(), "{program:?}");
            assert!(!program.target.trim().is_empty(), "{program:?}");
        }
    }

    #[test]
    fn the_start_menu_holds_the_names_windows_shows() {
        let found = start_menu_programs();
        assert!(!found.is_empty(), "the Start Menu was empty");
        assert!(found
            .iter()
            .all(|program| program.source == Source::StartMenu));
    }

    #[test]
    fn the_registry_names_the_installed_programs() {
        let found = registry_programs();
        assert!(!found.is_empty(), "no installed programs were found");
        assert!(found
            .iter()
            .all(|program| program.source == Source::Registry));
    }

    #[test]
    fn a_program_every_windows_has_is_found() {
        // Notepad is on every Windows 10 and 11, in the Start Menu.
        let found = programs();
        assert!(
            found
                .iter()
                .any(|program| program.name.eq_ignore_ascii_case("notepad")),
            "notepad was not found among {} programs",
            found.len()
        );
    }

    #[test]
    fn discovers_windows_store_msix_applications() {
        let store = std::thread::spawn(store_programs)
            .join()
            .expect("mta thread");
        assert!(
            !store.is_empty(),
            "expected at least one Microsoft Store / MSIX app on Windows 11"
        );
        assert!(store
            .iter()
            .all(|p| p.source == Source::Store && p.target.starts_with(r"shell:AppsFolder\")));
    }

    #[test]
    fn a_wide_string_is_null_terminated() {
        assert_eq!(crate::win_helpers::to_wide("ab"), vec![0x61, 0x62, 0]);
    }
}
