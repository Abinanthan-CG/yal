//! Windows Settings (`ms-settings:`) and classic Control Panel / Admin Tools
//! search provider for YAL.

pub const WIN_SETTING_PREFIX: &str = "win-setting:";
pub const WIN_SETTING_SECTION: &str = "Windows Settings";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WinSettingItem {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub target: &'static str,
    pub keywords: &'static [&'static str],
}

macro_rules! win_settings {
    ($($id:literal => $name:literal, $cat:literal, $target:literal: [$($kw:literal),*]);* $(;)?) => {
        &[$(WinSettingItem { id: $id, name: $name, category: $cat, target: $target, keywords: &[$($kw),*] }),*]
    };
}

const CATALOGUE: &[WinSettingItem] = win_settings! {
    // System
    "display" => "Display", "System", "ms-settings:display": ["monitor", "screen", "resolution", "scale", "dpi", "hdr", "refresh rate", "brightness"];
    "sound" => "Sound", "System", "ms-settings:sound": ["audio", "volume", "speaker", "speakers", "headphones", "microphone", "output", "input"];
    "notifications" => "Notifications", "System", "ms-settings:notifications": ["alerts", "banners", "toast", "do not disturb", "dnd", "action center"];
    "focus" => "Focus", "System", "ms-settings:quiethours": ["focus assist", "quiet hours", "do not disturb", "dnd", "pomodoro", "distractions"];
    "power-battery" => "Power & Battery", "System", "ms-settings:powersleep": ["sleep", "screen timeout", "power mode", "hibernate", "energy", "lid", "charging"];
    "battery-saver" => "Battery Saver", "System", "ms-settings:batterysaver": ["energy saver", "low power", "battery life", "power saving"];
    "storage" => "Storage", "System", "ms-settings:storagesense": ["disk space", "storage sense", "drive", "cleanup", "temporary files", "free space"];
    "multitasking" => "Multitasking", "System", "ms-settings:multitasking": ["snap", "snap layouts", "alt tab", "virtual desktops", "window snapping"];
    "about" => "About", "System", "ms-settings:about": ["system info", "pc specs", "hardware", "ram", "cpu", "windows version", "rename pc", "device name"];
    "night-light" => "Night Light", "System", "ms-settings:nightlight": ["blue light", "warm colors", "eye strain", "flux", "color temperature", "display"];
    // Bluetooth & Devices
    "bluetooth" => "Bluetooth & Devices", "Bluetooth & Devices", "ms-settings:bluetooth": ["pair", "wireless", "headphones", "earbuds", "controller", "peripherals", "devices"];
    "printers" => "Printers & Scanners", "Bluetooth & Devices", "ms-settings:printers": ["print", "printer", "scanner", "fax", "print queue", "spooler"];
    "mouse" => "Mouse", "Bluetooth & Devices", "ms-settings:mousetouchpad": ["cursor", "pointer", "scroll", "sensitivity", "dpi", "primary button"];
    "touchpad" => "Touchpad", "Bluetooth & Devices", "ms-settings:devices-touchpad": ["trackpad", "gestures", "tap to click", "scrolling", "precision touchpad"];
    "keyboard" => "Keyboard", "Bluetooth & Devices", "ms-settings:typing": ["typing", "autocorrect", "spellcheck", "touch keyboard", "text suggestions"];
    // Network & Internet
    "network" => "Network & Internet", "Network & Internet", "ms-settings:network-status": ["internet", "connection", "network status", "offline", "online", "data usage"];
    "wifi" => "Wi-Fi", "Network & Internet", "ms-settings:network-wifi": ["wifi", "wireless", "wlan", "ssid", "hotspot", "internet"];
    "ethernet" => "Ethernet", "Network & Internet", "ms-settings:network-ethernet": ["lan", "wired", "cable", "nic", "ip address", "dns"];
    "vpn" => "VPN", "Network & Internet", "ms-settings:network-vpn": ["virtual private network", "tunnel", "wireguard", "openvpn", "corporate network"];
    "proxy" => "Proxy", "Network & Internet", "ms-settings:network-proxy": ["http proxy", "pac", "manual proxy", "automatic proxy", "network"];
    // Personalization
    "personalization" => "Personalization", "Personalization", "ms-settings:personalization": ["appearance", "customize", "desktop", "look and feel", "ui"];
    "background" => "Background", "Personalization", "ms-settings:personalization-background": ["wallpaper", "desktop background", "slideshow", "spotlight", "picture"];
    "colors" => "Colors", "Personalization", "ms-settings:colors": ["dark mode", "light mode", "accent color", "transparency", "theme mode"];
    "themes" => "Themes", "Personalization", "ms-settings:themes": ["desktop theme", "cursor theme", "sound scheme", "appearance"];
    "lock-screen" => "Lock Screen", "Personalization", "ms-settings:lockscreen": ["lockscreen", "screen saver", "screensaver", "spotlight", "login background"];
    "taskbar" => "Taskbar", "Personalization", "ms-settings:taskbar": ["system tray", "auto hide", "alignment", "start button", "widgets", "corner icons"];
    "fonts" => "Fonts", "Personalization", "ms-settings:fonts": ["typeface", "typography", "ttf", "otf", "install font"];
    // Apps
    "apps-features" => "Apps & Features", "Apps", "ms-settings:appsfeatures": ["programs", "uninstall", "modify", "remove app", "applications"];
    "installed-apps" => "Installed Apps", "Apps", "ms-settings:installed-apps": ["uninstall", "programs", "software", "remove", "applications", "app list"];
    "default-apps" => "Default Apps", "Apps", "ms-settings:defaultapps": ["file associations", "default browser", "open with", "protocols", "extensions"];
    "startup-apps" => "Startup Apps", "Apps", "ms-settings:startupapps": ["autostart", "boot", "login items", "launch at startup", "startup programs"];
    "optional-features" => "Optional Features", "Apps", "ms-settings:optionalfeatures": ["windows features", "openssh", "rsat", "add feature", "components"];
    // Accounts
    "accounts" => "Accounts", "Accounts", "ms-settings:yourinfo": ["profile", "user account", "microsoft account", "your info", "avatar"];
    "sign-in-options" => "Sign-in Options", "Accounts", "ms-settings:signinoptions": ["password", "pin", "windows hello", "fingerprint", "face recognition", "passkey", "security key"];
    // Time & Language
    "time-language" => "Time & Language", "Time & Language", "ms-settings:regionlanguage": ["language", "locale", "keyboard layout", "display language", "speech"];
    "date-time" => "Date & Time", "Time & Language", "ms-settings:dateandtime": ["clock", "timezone", "time zone", "ntp", "sync time", "calendar", "daylight saving"];
    "language-region" => "Language & Region", "Time & Language", "ms-settings:regionformatting": ["country", "region", "regional format", "currency", "date format", "locale"];
    // Gaming
    "gaming" => "Gaming", "Gaming", "ms-settings:gaming-gamebar": ["xbox", "game bar", "captures", "screenshots", "recording", "overlay"];
    "game-mode" => "Game Mode", "Gaming", "ms-settings:gaming-gamemode": ["gaming", "fps", "performance", "optimize games", "xbox"];
    // Accessibility
    "accessibility" => "Accessibility", "Accessibility", "ms-settings:easeofaccess-display": ["ease of access", "text size", "magnifier", "narrator", "high contrast", "color filters"];
    // Privacy & Security
    "privacy-security" => "Privacy & Security", "Privacy & Security", "ms-settings:privacy": ["permissions", "diagnostics", "telemetry", "location", "security"];
    "windows-security" => "Windows Security", "Privacy & Security", "ms-settings:windowsdefender": ["defender", "antivirus", "virus", "threat protection", "malware", "firewall", "smartscreen"];
    "camera-privacy" => "Camera Privacy", "Privacy & Security", "ms-settings:privacy-webcam": ["webcam", "video", "camera permissions", "privacy"];
    "microphone-privacy" => "Microphone Privacy", "Privacy & Security", "ms-settings:privacy-microphone": ["mic", "audio permissions", "voice", "recording", "privacy"];
    // Windows Update & System Maintenance
    "windows-update" => "Windows Update", "Windows Update", "ms-settings:windowsupdate": ["updates", "patches", "upgrade", "check for updates", "restart", "drivers"];
    "recovery" => "Recovery", "System", "ms-settings:recovery": ["reset pc", "factory reset", "advanced startup", "safe mode", "go back", "troubleshoot"];
    "developer-settings" => "Developer Settings", "System", "ms-settings:developers": ["developer mode", "for developers", "sideload", "sudo", "end task", "powershell", "terminal"];
    "clipboard-settings" => "Clipboard Settings", "System", "ms-settings:clipboard": ["clipboard history", "sync clipboard", "win+v", "copy paste"];
    // Classic Control Panel & Admin Tools
    "task-manager" => "Task Manager", "Admin Tools", "taskmgr.exe": ["taskmgr", "processes", "cpu", "memory", "gpu", "performance", "kill process", "end task"];
    "device-manager" => "Device Manager", "Admin Tools", "devmgmt.msc": ["devmgmt", "drivers", "hardware", "usb", "pci", "devices"];
    "disk-management" => "Disk Management", "Admin Tools", "diskmgmt.msc": ["diskmgmt", "partitions", "volumes", "format drive", "drive letter", "storage"];
    "services" => "Services", "Admin Tools", "services.msc": ["windows services", "daemons", "background services", "service control"];
    "registry-editor" => "Registry Editor", "Admin Tools", "regedit.exe": ["regedit", "registry", "hkey", "hkcu", "hklm"];
    "event-viewer" => "Event Viewer", "Admin Tools", "eventvwr.msc": ["eventvwr", "logs", "system logs", "application logs", "crash logs", "diagnostics"];
    "control-panel" => "Control Panel", "Control Panel", "control.exe": ["classic settings", "applets", "windows control panel"];
    "programs-features" => "Programs and Features", "Control Panel", "appwiz.cpl": ["appwiz", "uninstall", "change program", "remove software", "turn windows features"];
    "network-connections" => "Network Connections", "Control Panel", "ncpa.cpl": ["ncpa", "adapters", "network adapters", "ethernet", "wifi", "ip", "dns"];
    "sound-control-panel" => "Sound Control Panel", "Control Panel", "mmsys.cpl": ["mmsys", "audio devices", "playback", "recording", "sound devices", "speakers"];
    "system-properties" => "System Properties", "Control Panel", "sysdm.cpl": ["sysdm", "environment variables", "computer name", "virtual memory", "pagefile", "advanced system settings"];
    "windows-defender-firewall" => "Windows Defender Firewall", "Admin Tools", "wf.msc": ["firewall", "inbound rules", "outbound rules", "ports", "network security", "wf"];
    "credential-manager" => "Credential Manager", "Control Panel", "control.exe /name Microsoft.CredentialManager": ["credentials", "passwords", "windows credentials", "web credentials", "vault"];
    "resource-monitor" => "Resource Monitor", "Admin Tools", "resmon.exe": ["resmon", "cpu", "disk", "network", "memory", "handles", "performance"];
    "system-information" => "System Information", "Admin Tools", "msinfo32.exe": ["msinfo32", "sysinfo", "bios", "motherboard", "hardware", "diagnostics"];
    "disk-cleanup" => "Disk Cleanup", "Admin Tools", "cleanmgr.exe": ["cleanmgr", "temp files", "free space", "cleanup", "storage"];
};

pub fn all() -> &'static [WinSettingItem] {
    CATALOGUE
}

pub fn search(query: &str, limit: usize) -> Vec<&'static WinSettingItem> {
    let trimmed = query.trim();
    if trimmed.is_empty() || limit == 0 {
        return Vec::new();
    }
    let tokens: Vec<String> = trimmed.split_whitespace().map(str::to_lowercase).collect();
    let full_query = tokens.join(" ");
    let mut matches: Vec<(u8, usize, &'static WinSettingItem)> = CATALOGUE
        .iter()
        .enumerate()
        .filter_map(|(i, item)| score_item(item, &full_query, &tokens).map(|s| (s, i, item)))
        .collect();
    matches.sort_by_key(|&(score, index, _)| (score, index));
    matches
        .into_iter()
        .take(limit)
        .map(|(_, _, item)| item)
        .collect()
}

pub fn find_by_id(id: &str) -> Option<&'static WinSettingItem> {
    let bare = id.strip_prefix(WIN_SETTING_PREFIX).unwrap_or(id);
    CATALOGUE.iter().find(|item| item.id == bare)
}

pub fn launch(target: &str) -> Result<(), String> {
    let mut parts = target.split_whitespace();
    let Some(program) = parts.next() else {
        return Err("Windows setting target is empty".to_string());
    };
    let args: Vec<&str> = parts.collect();
    if args.is_empty() {
        return tc_platform_win::open(program);
    }
    let mut cmd = std::process::Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Windows could not launch `{}`: {e}", target.trim()))
}

pub fn to_result_row(item: &'static WinSettingItem) -> crate::launcher::ResultRow {
    crate::launcher::ResultRow {
        id: format!("{WIN_SETTING_PREFIX}{}", item.id),
        name: item.name.to_string(),
        detail: format!("{} · {}", item.category, item.target),
        kind: WIN_SETTING_SECTION.to_string(),
        target: item.target.to_string(),
        ..crate::launcher::ResultRow::default()
    }
}

fn score_item(item: &WinSettingItem, full_query: &str, tokens: &[String]) -> Option<u8> {
    let name = item.name.to_lowercase();
    let category = item.category.to_lowercase();
    let target = item.target.to_lowercase();
    let keywords: Vec<String> = item.keywords.iter().map(|k| k.to_lowercase()).collect();

    if !tokens.iter().all(|t| {
        let t = t.as_str();
        name.contains(t)
            || category.contains(t)
            || target.contains(t)
            || keywords.iter().any(|k| k.contains(t))
    }) {
        return None;
    }

    let score = if name == full_query {
        0
    } else if name.starts_with(full_query) {
        1
    } else if name.contains(full_query) {
        2
    } else if tokens.iter().all(|t| name.contains(t.as_str())) {
        3
    } else if keywords.iter().any(|k| k == full_query) {
        4
    } else if keywords.iter().any(|k| k.starts_with(full_query)) {
        5
    } else if keywords.iter().any(|k| k.contains(full_query)) {
        6
    } else if tokens
        .iter()
        .all(|t| name.contains(t.as_str()) || keywords.iter().any(|k| k.contains(t.as_str())))
    {
        7
    } else if category.contains(full_query) || target.contains(full_query) {
        8
    } else {
        9
    };
    Some(score)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn catalogue_has_at_least_50_unique_valid_entries() {
        let items = all();
        assert!(
            items.len() >= 50,
            "expected at least 50 items, got {}",
            items.len()
        );

        let mut seen_ids = HashSet::new();
        for item in items {
            assert!(!item.id.trim().is_empty(), "item id must not be empty");
            assert!(
                seen_ids.insert(item.id),
                "duplicate win setting id: {}",
                item.id
            );
            assert!(
                !item.name.trim().is_empty(),
                "item name must not be empty for {}",
                item.id
            );
            assert!(
                !item.category.trim().is_empty(),
                "item category must not be empty for {}",
                item.id
            );
            assert!(
                !item.target.trim().is_empty(),
                "item target must not be empty for {}",
                item.id
            );
        }
    }

    #[test]
    fn search_display_ranks_display_first() {
        let results = search("display", 10);
        assert!(!results.is_empty());
        assert_eq!(results[0].id, "display");
        assert_eq!(results[0].target, "ms-settings:display");
    }

    #[test]
    fn search_bluetooth_finds_bluetooth_uri() {
        let results = search("bluetooth", 10);
        assert!(!results.is_empty());
        assert_eq!(results[0].target, "ms-settings:bluetooth");
    }

    #[test]
    fn search_task_manager_by_executable_and_name() {
        let by_exe = search("taskmgr", 10);
        assert!(!by_exe.is_empty());
        assert_eq!(by_exe[0].target, "taskmgr.exe");

        let by_name = search("task manager", 10);
        assert!(!by_name.is_empty());
        assert_eq!(by_name[0].target, "taskmgr.exe");
    }

    #[test]
    fn search_credential_finds_credential_manager() {
        let results = search("credential", 10);
        assert!(!results.is_empty());
        assert_eq!(results[0].name, "Credential Manager");
        assert_eq!(
            results[0].target,
            "control.exe /name Microsoft.CredentialManager"
        );
    }

    #[test]
    fn search_empty_query_returns_empty() {
        assert!(search("", 10).is_empty());
        assert!(search("   ", 10).is_empty());
    }

    #[test]
    fn find_by_id_accepts_bare_and_prefixed_ids() {
        let bare = find_by_id("display");
        let prefixed = find_by_id(&format!("{WIN_SETTING_PREFIX}display"));
        assert!(bare.is_some());
        assert_eq!(bare, prefixed);
        assert_eq!(bare.map(|item| item.target), Some("ms-settings:display"));
        assert!(find_by_id("nonexistent-setting").is_none());
    }

    #[test]
    fn to_result_row_formats_fields_as_expected() {
        let Some(item) = find_by_id("display") else {
            panic!("display item missing from catalogue");
        };
        let row = to_result_row(item);
        assert_eq!(row.id, "win-setting:display");
        assert_eq!(row.name, "Display");
        assert_eq!(row.detail, "System · ms-settings:display");
        assert_eq!(row.kind, WIN_SETTING_SECTION);
        assert_eq!(row.target, "ms-settings:display");
    }
}
