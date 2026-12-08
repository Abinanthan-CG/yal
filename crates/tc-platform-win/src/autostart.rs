//! Windows Launch-at-Login management via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//!
//! Mirrors the NSIS installer (`installer/yal.nsi`), storing the value `"YAL"`
//! with the command format `"<exe>" --autostart`.

use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
};

use crate::win_helpers::{open_reg_key, read_reg_sz, to_wide, OwnedHkey};

const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "YAL";

fn normalize_exe_path(path: &str) -> String {
    let trimmed = path.trim();
    let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    stripped.replace('/', "\\").to_ascii_lowercase()
}

/// Format the registry command line `"<exe>" --autostart` for `exe_path`,
/// stripping stray quotes and any leading `\\?\` verbatim prefix.
pub fn format_autostart_command(exe_path: &Path) -> String {
    let raw = exe_path.to_string_lossy();
    let trimmed = raw.trim().trim_matches('"');
    let cleaned = trimmed
        .strip_prefix(r"\\?\")
        .unwrap_or(trimmed)
        .trim_matches('"')
        .trim();
    format!("\"{cleaned}\" --autostart")
}

/// Extract the executable path from a Windows `Run` registry command string.
pub fn parse_autostart_exe(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw_exe = if let Some(after_open) = trimmed.strip_prefix('"') {
        after_open[..after_open.find('"')?].trim()
    } else {
        let lower = trimmed.to_ascii_lowercase();
        let mut search_from = 0usize;
        let mut exe_candidate = None;
        while let Some(rel) = lower[search_from..].find(".exe") {
            let end = search_from + rel + 4;
            if trimmed[end..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
            {
                exe_candidate = Some(trimmed[..end].trim());
                break;
            }
            search_from = end;
        }
        exe_candidate.or_else(|| trimmed.split_whitespace().next())?
    };
    let cleaned = raw_exe.strip_prefix(r"\\?\").unwrap_or(raw_exe).trim();
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

/// Check whether `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\YAL` is configured
/// to launch YAL at login.
pub fn is_autostart_enabled() -> bool {
    let Some(parsed) = open_reg_key(HKEY_CURRENT_USER, RUN_KEY_PATH, KEY_QUERY_VALUE)
        .and_then(|key| read_reg_sz(key.0, RUN_VALUE_NAME))
        .and_then(|raw| parse_autostart_exe(&raw))
    else {
        return false;
    };
    let normalized = normalize_exe_path(&parsed);
    normalized == "yal.exe"
        || normalized.ends_with(r"\yal.exe")
        || std::env::current_exe()
            .ok()
            .is_some_and(|exe| normalize_exe_path(&exe.to_string_lossy()) == normalized)
}

/// Enable or disable Launch at Login in the current user's `Run` registry key.
pub fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    if enabled && crate::is_portable() {
        return Err("Launch at login is disabled in portable mode".to_string());
    }

    let wide_path = to_wide(RUN_KEY_PATH);
    let wide_name = to_wide(RUN_VALUE_NAME);

    if enabled {
        let exe = std::env::current_exe()
            .map_err(|e| format!("current_exe could not be resolved: {e}"))?;
        let wide_cmd = to_wide(&format_autostart_command(&exe));
        let mut raw_key = HKEY::default();
        // SAFETY: `wide_path` is NUL-terminated UTF-16 and `raw_key` is a valid out-slot.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(wide_path.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut raw_key,
                None,
            )
        };
        if status != ERROR_SUCCESS || raw_key.is_invalid() {
            return Err(format!(
                "could not open Run registry key for writing (Win32 error {})",
                status.0
            ));
        }
        let key = OwnedHkey(raw_key);
        // SAFETY: Viewing initialized `Vec<u16>` elements as `[u8]` is aligned and valid.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                wide_cmd.as_ptr().cast::<u8>(),
                wide_cmd.len() * std::mem::size_of::<u16>(),
            )
        };
        // SAFETY: `key.0` is writable and `wide_name`/`bytes` are valid NUL-terminated UTF-16.
        let status =
            unsafe { RegSetValueExW(key.0, PCWSTR(wide_name.as_ptr()), None, REG_SZ, Some(bytes)) };
        return (status == ERROR_SUCCESS).then_some(()).ok_or_else(|| {
            format!(
                "could not write YAL autostart value (Win32 error {})",
                status.0
            )
        });
    }

    let mut raw_key = HKEY::default();
    // SAFETY: `wide_path` is NUL-terminated UTF-16 and `raw_key` is a valid out-slot.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide_path.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut raw_key,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    if status != ERROR_SUCCESS || raw_key.is_invalid() {
        return Err(format!(
            "could not open Run registry key for removal (Win32 error {})",
            status.0
        ));
    }
    let key = OwnedHkey(raw_key);
    // SAFETY: `key.0` is an open writable registry key and `wide_name` is NUL-terminated UTF-16.
    let status = unsafe { RegDeleteValueW(key.0, PCWSTR(wide_name.as_ptr())) };
    if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!(
            "could not remove YAL autostart value (Win32 error {})",
            status.0
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_autostart_command_handles_spaces_verbatim_prefix_and_stray_quotes() {
        assert_eq!(
            format_autostart_command(Path::new(r"C:\Program Files\YAL\yal.exe")),
            r#""C:\Program Files\YAL\yal.exe" --autostart"#
        );
        assert_eq!(
            format_autostart_command(Path::new(
                r"\\?\C:\Users\me\AppData\Local\Programs\yal\yal.exe"
            )),
            r#""C:\Users\me\AppData\Local\Programs\yal\yal.exe" --autostart"#
        );
        assert_eq!(
            format_autostart_command(Path::new(r#""\\?\C:\Program Files\YAL\yal.exe""#)),
            r#""C:\Program Files\YAL\yal.exe" --autostart"#
        );
        assert_eq!(
            format_autostart_command(Path::new(r#"  "C:\YAL\yal.exe"  "#)),
            r#""C:\YAL\yal.exe" --autostart"#
        );
    }

    #[test]
    fn parse_autostart_exe_handles_quoted_unquoted_and_empty_inputs() {
        assert_eq!(
            parse_autostart_exe(r#""C:\Program Files\YAL\yal.exe" --autostart"#).as_deref(),
            Some(r"C:\Program Files\YAL\yal.exe")
        );
        assert_eq!(
            parse_autostart_exe(r#""\\?\C:\Program Files\YAL\yal.exe" --autostart"#).as_deref(),
            Some(r"C:\Program Files\YAL\yal.exe")
        );
        assert_eq!(
            parse_autostart_exe(r"C:\Program Files\yal\yal.exe --autostart").as_deref(),
            Some(r"C:\Program Files\yal\yal.exe")
        );
        assert_eq!(
            parse_autostart_exe(r"C:\Tools\YAL\yal.exe --autostart").as_deref(),
            Some(r"C:\Tools\YAL\yal.exe")
        );
        assert_eq!(
            parse_autostart_exe(r"C:\Tools\YAL\yal.exe").as_deref(),
            Some(r"C:\Tools\YAL\yal.exe")
        );
        assert_eq!(parse_autostart_exe(""), None);
        assert_eq!(parse_autostart_exe("   \t  "), None);
        assert_eq!(parse_autostart_exe(r#""""#), None);
        assert_eq!(parse_autostart_exe(r#""   " --autostart"#), None);
    }
}
