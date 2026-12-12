//! Global hotkey settings, alias persistence, conflict checks, and live
//! `GlobalHotkeyService` coordination for YAL.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use tc_platform::Settings;
use tc_platform_win::{
    ConflictKind, GlobalHotkeyService, HotkeyBinding, HotkeyTrigger, WindowsSettings,
};

use crate::features::FeatureStores;
use crate::lock_or_recover;

pub const KEY_HOTKEY_LAUNCHER: &str = "hotkey.launcher";
pub const KEY_LEGACY_LAUNCHER_HOTKEY: &str = "launcher.hotkey";
pub const KEY_HOTKEY_HYPERKEY: &str = "hotkey.hyperkey";
pub const KEY_SNIPPETS_AUTO_EXPAND: &str = "snippets.autoExpand";
pub const HOTKEY_COMMAND_PREFIX: &str = "hotkey.command.";
pub const ALIAS_PREFIX: &str = "alias.";
pub const BINDING_LAUNCHER_TOGGLE: &str = "launcher.toggle";
pub const BINDING_COMMAND_PREFIX: &str = "cmd:";
pub const DISABLED_HOTKEY_VALUE: &str = "none";

pub const DEFAULT_COMMAND_HOTKEYS: &[(&str, &str, &str)] = &[
    (
        "command:clipboard-history",
        "Clipboard History",
        "Ctrl+Alt+V",
    ),
    ("command:search-emoji", "Emoji & Symbols", "Ctrl+Alt+E"),
    ("command:search-snippets", "Snippets", "Ctrl+Alt+S"),
    ("command:search-files", "Search Files", "Ctrl+Alt+F"),
    ("command:switch-windows", "Switch Windows", "Ctrl+Alt+W"),
    ("command:show-notes", "Quick Notes", "Ctrl+Alt+N"),
    ("command:search-quicklinks", "Quicklinks", "Ctrl+Alt+Q"),
    (
        "command:calculator-history",
        "Calculator History",
        "Ctrl+Alt+C",
    ),
    (
        "command:paste-sequentially",
        "Paste Next (Queue)",
        "Ctrl+Alt+P",
    ),
    ("command:screen-ocr", "Extract Text (OCR)", "Ctrl+Alt+T"),
    (
        "command:screen-translate",
        "Translate Screen (Lens)",
        "Ctrl+Alt+L",
    ),
    ("command:color-picker", "Pick Color", "Ctrl+Alt+X"),
];

pub fn default_command_hotkey(entry_id: &str) -> Option<HotkeyTrigger> {
    DEFAULT_COMMAND_HOTKEYS
        .iter()
        .find(|(id, _, _)| *id == entry_id)
        .and_then(|(_, _, chord)| HotkeyTrigger::parse(chord))
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

pub fn configured_launcher_hotkey(settings: &impl Settings) -> HotkeyTrigger {
    for key in [KEY_HOTKEY_LAUNCHER, KEY_LEGACY_LAUNCHER_HOTKEY] {
        if let Some(trigger) = settings
            .get(key)
            .and_then(|raw| HotkeyTrigger::parse(raw.trim()))
        {
            return trigger;
        }
    }
    HotkeyTrigger::default_launcher()
}

pub fn save_launcher_hotkey(
    settings: &impl Settings,
    trigger: HotkeyTrigger,
) -> Result<(), String> {
    let formatted = trigger.format();
    settings.set(KEY_HOTKEY_LAUNCHER, &formatted)?;
    settings.set(KEY_LEGACY_LAUNCHER_HOTKEY, &formatted)
}

pub fn hyperkey_enabled(settings: &impl Settings) -> bool {
    settings.get(KEY_HOTKEY_HYPERKEY).as_deref() == Some("true")
}

pub fn set_hyperkey_enabled_setting(settings: &impl Settings, enabled: bool) -> Result<(), String> {
    settings.set(KEY_HOTKEY_HYPERKEY, if enabled { "true" } else { "false" })
}

pub fn snippets_auto_expand_enabled(settings: &impl Settings) -> bool {
    settings.get(KEY_SNIPPETS_AUTO_EXPAND).as_deref() != Some("false")
}

pub fn set_snippets_auto_expand_setting(
    settings: &impl Settings,
    enabled: bool,
) -> Result<(), String> {
    settings.set(
        KEY_SNIPPETS_AUTO_EXPAND,
        if enabled { "true" } else { "false" },
    )
}

pub fn command_hotkey_key(entry_id: &str) -> String {
    format!("{HOTKEY_COMMAND_PREFIX}{entry_id}")
}

pub fn command_binding_id(entry_id: &str) -> String {
    format!("{BINDING_COMMAND_PREFIX}{entry_id}")
}

pub fn command_entry_from_binding(binding_id: &str) -> Option<&str> {
    binding_id.strip_prefix(BINDING_COMMAND_PREFIX)
}

pub fn get_command_hotkey(settings: &impl Settings, entry_id: &str) -> Option<HotkeyTrigger> {
    if let Some(raw) = settings.get(&command_hotkey_key(entry_id)) {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case(DISABLED_HOTKEY_VALUE) {
            return None;
        }
        if !trimmed.is_empty() {
            return HotkeyTrigger::parse(trimmed);
        }
    }
    default_command_hotkey(entry_id)
}

pub fn configured_command_hotkey_label(settings: &impl Settings, entry_id: &str) -> String {
    get_command_hotkey(settings, entry_id)
        .map(|trigger| trigger.format())
        .unwrap_or_else(|| "Disabled".to_string())
}

pub fn set_command_hotkey(
    settings: &impl Settings,
    entry_id: &str,
    trigger: Option<HotkeyTrigger>,
) -> Result<(), String> {
    let value = match trigger {
        Some(t) => t.format(),
        None if default_command_hotkey(entry_id).is_some() => DISABLED_HOTKEY_VALUE.to_string(),
        None => String::new(),
    };
    settings.set(&command_hotkey_key(entry_id), &value)
}

pub fn all_command_hotkeys(settings: &impl Settings) -> Vec<(String, HotkeyTrigger)> {
    let launcher_trigger = configured_launcher_hotkey(settings);
    let mut map: BTreeMap<String, Option<HotkeyTrigger>> = BTreeMap::new();

    for (key, value) in settings.all() {
        let Some(entry_id) = key
            .strip_prefix(HOTKEY_COMMAND_PREFIX)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case(DISABLED_HOTKEY_VALUE) {
            map.insert(entry_id.to_string(), None);
        } else if let Some(trigger) = HotkeyTrigger::parse(trimmed) {
            map.insert(entry_id.to_string(), Some(trigger));
        }
    }

    let mut used: Vec<HotkeyTrigger> = vec![launcher_trigger];
    used.extend(map.values().flatten().copied());

    for &(entry_id, _, _) in DEFAULT_COMMAND_HOTKEYS {
        if !map.contains_key(entry_id) {
            if let Some(default_trigger) = default_command_hotkey(entry_id) {
                if !used.contains(&default_trigger) {
                    used.push(default_trigger);
                    map.insert(entry_id.to_string(), Some(default_trigger));
                }
            }
        }
    }

    map.into_iter()
        .filter_map(|(id, trig)| trig.map(|t| (id, t)))
        .collect()
}

pub fn build_all_bindings(settings: &impl Settings) -> Vec<HotkeyBinding> {
    let mut bindings = vec![HotkeyBinding::new(
        BINDING_LAUNCHER_TOGGLE,
        configured_launcher_hotkey(settings),
    )];
    for (entry_id, trigger) in all_command_hotkeys(settings) {
        bindings.push(HotkeyBinding::new(command_binding_id(&entry_id), trigger));
    }
    bindings
}

pub fn check_hotkey_conflict(
    settings: &impl Settings,
    trigger: HotkeyTrigger,
    ignore_binding_id: Option<&str>,
) -> Option<ConflictKind> {
    tc_platform_win::check_conflict(trigger, &build_all_bindings(settings), ignore_binding_id)
}

pub fn conflict_message(kind: ConflictKind) -> String {
    match kind {
        ConflictKind::ReservedTextEditing => {
            "Reserved for standard text editing (Ctrl+C/V/X/Z)".to_string()
        }
        ConflictKind::ReservedWindowsKey => "Bare Windows key is reserved by Windows".to_string(),
        ConflictKind::SystemShortcut(label) => format!("{label} is reserved by Windows"),
        ConflictKind::Duplicate(id) => {
            if id == BINDING_LAUNCHER_TOGGLE {
                "Already assigned to Launcher Toggle".to_string()
            } else {
                format!(
                    "Already assigned to {}",
                    command_entry_from_binding(&id).unwrap_or(&id)
                )
            }
        }
    }
}

pub fn alias_key(entry_id: &str) -> String {
    format!("{ALIAS_PREFIX}{entry_id}")
}

pub fn get_alias(settings: &impl Settings, entry_id: &str) -> Option<String> {
    settings
        .get(&alias_key(entry_id))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn set_alias(
    settings: &impl Settings,
    entry_id: &str,
    alias: Option<&str>,
) -> Result<(), String> {
    settings.set(&alias_key(entry_id), alias.map(str::trim).unwrap_or(""))
}

pub fn all_aliases(settings: &impl Settings) -> BTreeMap<String, String> {
    settings
        .all()
        .into_iter()
        .filter_map(|(key, value)| {
            let entry_id = key.strip_prefix(ALIAS_PREFIX).filter(|s| !s.is_empty())?;
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| (entry_id.to_string(), trimmed.to_string()))
        })
        .collect()
}

pub fn find_alias_matches(settings: &impl Settings, query: &str) -> (Vec<String>, Vec<String>) {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut exact = Vec::new();
    let mut prefix = Vec::new();
    for (entry_id, alias) in all_aliases(settings) {
        let lower = alias.to_ascii_lowercase();
        if lower == q {
            exact.push(entry_id);
        } else if lower.starts_with(&q) {
            prefix.push(entry_id);
        }
    }
    (exact, prefix)
}

#[derive(Debug, Default)]
pub struct SettingsDerivedSnapshot {
    pub revision: u64,
    pub aliases: HashMap<String, String>,
    pub aliases_lower: Vec<(String, String)>,
    pub explicit_hotkeys: HashMap<String, Option<String>>,
    pub window_mode_expanded: bool,
}

impl SettingsDerivedSnapshot {
    fn from_map(revision: u64, values: BTreeMap<String, String>) -> Self {
        let mut aliases = HashMap::new();
        let mut aliases_lower = Vec::new();
        let mut explicit_hotkeys = HashMap::new();
        let mut window_mode_expanded = false;

        for (key, value) in values {
            if key == tc_palette::KEY_WINDOW_MODE {
                window_mode_expanded = value.trim().eq_ignore_ascii_case("expanded");
            } else if let Some(entry_id) = key.strip_prefix(ALIAS_PREFIX).filter(|s| !s.is_empty())
            {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    let id = entry_id.to_string();
                    aliases_lower.push((id.clone(), trimmed.to_ascii_lowercase()));
                    aliases.insert(id, trimmed.to_string());
                }
            } else if let Some(entry_id) = key
                .strip_prefix(HOTKEY_COMMAND_PREFIX)
                .filter(|s| !s.is_empty())
            {
                let trimmed = value.trim();
                if trimmed.eq_ignore_ascii_case(DISABLED_HOTKEY_VALUE) {
                    explicit_hotkeys.insert(entry_id.to_string(), None);
                } else if !trimmed.is_empty() {
                    explicit_hotkeys.insert(
                        entry_id.to_string(),
                        HotkeyTrigger::parse(trimmed).map(|hk| hk.format()),
                    );
                }
            }
        }

        Self {
            revision,
            aliases,
            aliases_lower,
            explicit_hotkeys,
            window_mode_expanded,
        }
    }

    pub fn find_alias_matches(&self, query: &str) -> (Vec<String>, Vec<String>) {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let mut exact = Vec::new();
        let mut prefix = Vec::new();
        for (entry_id, lower) in &self.aliases_lower {
            if *lower == q {
                exact.push(entry_id.clone());
            } else if lower.starts_with(&q) {
                prefix.push(entry_id.clone());
            }
        }
        (exact, prefix)
    }
}

#[derive(Default)]
pub struct SettingsIndexCache {
    cached: Mutex<Option<Arc<SettingsDerivedSnapshot>>>,
}

impl SettingsIndexCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self, settings: &WindowsSettings) -> Arc<SettingsDerivedSnapshot> {
        let rev = settings.revision();
        {
            let guard = lock_or_recover(&self.cached);
            if let Some(existing) = guard.as_ref() {
                if existing.revision == rev {
                    return Arc::clone(existing);
                }
            }
        }
        let (snap_rev, values) = settings.all_with_revision();
        let fresh = Arc::new(SettingsDerivedSnapshot::from_map(snap_rev, values));
        let mut guard = lock_or_recover(&self.cached);
        *guard = Some(Arc::clone(&fresh));
        fresh
    }

    pub fn find_alias_matches(
        &self,
        settings: &WindowsSettings,
        query: &str,
    ) -> (Vec<String>, Vec<String>) {
        self.snapshot(settings).find_alias_matches(query)
    }
}

#[derive(Default)]
pub struct HotkeyController {
    service: Mutex<Option<Arc<GlobalHotkeyService>>>,
    suppress_clipboard_until_ms: Arc<AtomicU64>,
    settings_cache: SettingsIndexCache,
}

impl HotkeyController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn settings_snapshot(&self, settings: &WindowsSettings) -> Arc<SettingsDerivedSnapshot> {
        self.settings_cache.snapshot(settings)
    }

    pub fn find_alias_matches(
        &self,
        settings: &WindowsSettings,
        query: &str,
    ) -> (Vec<String>, Vec<String>) {
        self.settings_cache.find_alias_matches(settings, query)
    }

    pub fn attach(&self, service: Arc<GlobalHotkeyService>) {
        *lock_or_recover(&self.service) = Some(service);
    }

    pub fn detach(&self) -> Option<Arc<GlobalHotkeyService>> {
        lock_or_recover(&self.service).take()
    }

    fn service(&self) -> Option<Arc<GlobalHotkeyService>> {
        lock_or_recover(&self.service).as_ref().map(Arc::clone)
    }

    pub fn has_service(&self) -> bool {
        self.service().is_some()
    }

    pub fn preview_launcher_hotkey(&self, settings: &WindowsSettings, trigger: HotkeyTrigger) {
        let mut bindings = build_all_bindings(settings);
        if let Some(launcher) = bindings
            .iter_mut()
            .find(|b| b.id == BINDING_LAUNCHER_TOGGLE)
        {
            launcher.trigger = trigger;
        } else {
            bindings.insert(0, HotkeyBinding::new(BINDING_LAUNCHER_TOGGLE, trigger));
        }
        if let Some(service) = self.service() {
            service.set_bindings(bindings);
        }
    }

    pub fn reload_bindings(&self, settings: &WindowsSettings) {
        if let Some(service) = self.service() {
            service.set_bindings(build_all_bindings(settings));
        }
    }

    pub fn set_hyperkey_enabled(&self, enabled: bool) {
        if let Some(service) = self.service() {
            service.set_hyperkey_enabled(enabled);
        }
    }

    pub fn begin_capture(
        &self,
        on_captured: impl FnOnce(Option<HotkeyTrigger>) + Send + 'static,
    ) -> bool {
        let Some(service) = self.service() else {
            return false;
        };
        service.begin_capture(on_captured);
        true
    }

    pub fn cancel_capture(&self) {
        if let Some(service) = self.service() {
            service.cancel_capture();
        }
    }

    pub fn suppress_clipboard_for_ms(&self, duration_ms: u64) {
        let until = now_epoch_ms().saturating_add(duration_ms);
        self.suppress_clipboard_until_ms
            .fetch_max(until, Ordering::AcqRel);
    }

    pub fn should_suppress_clipboard(&self) -> bool {
        now_epoch_ms() < self.suppress_clipboard_until_ms.load(Ordering::Acquire)
    }

    pub fn sync_snippet_keywords(&self, settings: &WindowsSettings, features: Arc<FeatureStores>) {
        let Some(service) = self.service() else {
            return;
        };
        if !snippets_auto_expand_enabled(settings) {
            service.set_snippet_keywords(Vec::new(), |_, _| {});
            return;
        }
        let keywords = features.auto_expand_keywords();
        let suppress = Arc::clone(&self.suppress_clipboard_until_ms);
        service.set_snippet_keywords(keywords, move |keyword, chars_to_erase| {
            if tc_platform_win::is_foreground_current_process() {
                return;
            }
            if let Some(expanded) = features.expand_snippet_keyword(&keyword) {
                let until = now_epoch_ms().saturating_add(700);
                suppress.fetch_max(until, Ordering::AcqRel);
                let _ = tc_platform_win::erase_and_paste_async(chars_to_erase, expanded);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tc_platform::fakes::FakeSettings;

    #[test]
    fn launcher_hotkey_reads_current_legacy_and_default() {
        let settings = FakeSettings::new();
        assert_eq!(
            configured_launcher_hotkey(&settings),
            HotkeyTrigger::default_launcher()
        );

        settings
            .set(KEY_LEGACY_LAUNCHER_HOTKEY, "Ctrl+Space")
            .expect("set legacy");
        assert_eq!(
            configured_launcher_hotkey(&settings),
            HotkeyTrigger::parse("Ctrl+Space").expect("parse")
        );

        settings.set(KEY_HOTKEY_LAUNCHER, "   ").expect("set blank");
        assert_eq!(
            configured_launcher_hotkey(&settings),
            HotkeyTrigger::parse("Ctrl+Space").expect("parse")
        );

        let trigger = HotkeyTrigger::parse("Double Alt").expect("parse");
        save_launcher_hotkey(&settings, trigger).expect("save");
        assert_eq!(
            settings.get(KEY_HOTKEY_LAUNCHER).as_deref(),
            Some("Double Alt")
        );
        assert_eq!(
            settings.get(KEY_LEGACY_LAUNCHER_HOTKEY).as_deref(),
            Some("Double Alt")
        );
        assert_eq!(configured_launcher_hotkey(&settings), trigger);
    }

    #[test]
    fn command_hotkeys_persist_clear_build_bindings_and_detect_conflicts() {
        let settings = FakeSettings::new();
        assert_eq!(
            get_command_hotkey(&settings, "command:clipboard-history"),
            HotkeyTrigger::parse("Ctrl+Alt+V")
        );
        assert_eq!(
            get_command_hotkey(&settings, "command:screen-ocr"),
            HotkeyTrigger::parse("Ctrl+Alt+T")
        );
        assert_eq!(
            get_command_hotkey(&settings, "command:color-picker"),
            HotkeyTrigger::parse("Ctrl+Alt+X")
        );
        assert_eq!(
            all_command_hotkeys(&settings).len(),
            DEFAULT_COMMAND_HOTKEYS.len()
        );

        let clip_trigger = HotkeyTrigger::parse("Ctrl+Shift+V").expect("parse");
        set_command_hotkey(&settings, "command:clipboard-history", Some(clip_trigger))
            .expect("save command hotkey");

        assert_eq!(
            get_command_hotkey(&settings, "command:clipboard-history"),
            Some(clip_trigger)
        );
        assert_eq!(
            all_command_hotkeys(&settings).len(),
            DEFAULT_COMMAND_HOTKEYS.len()
        );

        let bindings = build_all_bindings(&settings);
        assert_eq!(bindings.len(), 1 + DEFAULT_COMMAND_HOTKEYS.len());
        assert_eq!(bindings[0].id, BINDING_LAUNCHER_TOGGLE);
        let clip_binding = bindings
            .iter()
            .find(|b| b.id == command_binding_id("command:clipboard-history"))
            .expect("clipboard binding");
        assert_eq!(clip_binding.trigger, clip_trigger);
        assert_eq!(
            command_entry_from_binding(&clip_binding.id),
            Some("command:clipboard-history")
        );

        let dup = check_hotkey_conflict(&settings, clip_trigger, None);
        assert_eq!(
            dup,
            Some(ConflictKind::Duplicate(command_binding_id(
                "command:clipboard-history"
            )))
        );
        assert!(conflict_message(dup.expect("conflict")).contains("command:clipboard-history"));

        let self_id = command_binding_id("command:clipboard-history");
        assert_eq!(
            check_hotkey_conflict(&settings, clip_trigger, Some(&self_id)),
            None
        );

        let copy_chord = HotkeyTrigger::parse("Ctrl+C").expect("parse");
        assert_eq!(
            check_hotkey_conflict(&settings, copy_chord, None),
            Some(ConflictKind::ReservedTextEditing)
        );

        set_command_hotkey(&settings, "command:clipboard-history", None).expect("clear");
        assert_eq!(
            get_command_hotkey(&settings, "command:clipboard-history"),
            None
        );
        assert_eq!(
            all_command_hotkeys(&settings).len(),
            DEFAULT_COMMAND_HOTKEYS.len() - 1
        );
    }

    #[test]
    fn aliases_persist_clear_and_match_exact_and_prefix() {
        let settings = FakeSettings::new();
        set_alias(&settings, "app:vscode", Some(" code ")).expect("set alias");
        set_alias(&settings, "app:codex", Some("codepad")).expect("set alias");
        set_alias(&settings, "command:settings", Some("prefs")).expect("set alias");

        assert_eq!(get_alias(&settings, "app:vscode").as_deref(), Some("code"));
        assert_eq!(all_aliases(&settings).len(), 3);

        let (exact, prefix) = find_alias_matches(&settings, "CODE");
        assert_eq!(exact, vec!["app:vscode".to_string()]);
        assert_eq!(prefix, vec!["app:codex".to_string()]);

        let (empty_e, empty_p) = find_alias_matches(&settings, "   ");
        assert!(empty_e.is_empty() && empty_p.is_empty());

        set_alias(&settings, "app:vscode", Some("  ")).expect("clear alias");
        assert_eq!(get_alias(&settings, "app:vscode"), None);
        assert_eq!(all_aliases(&settings).len(), 2);
    }

    #[test]
    fn clipboard_suppression_window_tracks_active_period() {
        let controller = HotkeyController::new();
        assert!(!controller.has_service());
        assert!(!controller.should_suppress_clipboard());
        controller.suppress_clipboard_for_ms(2_000);
        assert!(controller.should_suppress_clipboard());
        assert!(!controller.begin_capture(|_| {}));
    }

    #[test]
    fn system_shortcut_conflict_formats_clear_message() {
        let msg = conflict_message(ConflictKind::SystemShortcut("Alt+Tab"));
        assert_eq!(msg, "Alt+Tab is reserved by Windows");

        let settings = FakeSettings::new();
        assert_eq!(
            configured_command_hotkey_label(&settings, "command:clipboard-history"),
            "Ctrl+Alt+V"
        );
        set_command_hotkey(&settings, "command:clipboard-history", None).expect("clear");
        assert_eq!(
            configured_command_hotkey_label(&settings, "command:clipboard-history"),
            "Disabled"
        );
    }

    #[test]
    fn settings_index_cache_updates_immediately_on_set_set_batch_and_reload() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "yal-settings-cache-test-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("settings.json");

        let settings = WindowsSettings::load(file.clone());
        let cache = SettingsIndexCache::new();

        let s0 = cache.snapshot(&settings);
        assert!(s0.aliases.is_empty());
        assert!(!s0.window_mode_expanded);
        let s0_again = cache.snapshot(&settings);
        assert!(Arc::ptr_eq(&s0, &s0_again));

        set_alias(&settings, "app:vscode", Some("code")).expect("set alias");
        let (exact, prefix) = cache.find_alias_matches(&settings, "CODE");
        assert_eq!(exact, vec!["app:vscode".to_string()]);
        assert!(prefix.is_empty());

        let s1 = cache.snapshot(&settings);
        assert!(!Arc::ptr_eq(&s0, &s1));
        assert_eq!(
            s1.aliases.get("app:vscode").map(String::as_str),
            Some("code")
        );

        settings
            .set_batch(&[
                (tc_palette::KEY_WINDOW_MODE, "expanded"),
                (&command_hotkey_key("command:search-files"), "Ctrl+Shift+F"),
                (&alias_key("app:codex"), "codepad"),
            ])
            .expect("set_batch");
        let s2 = cache.snapshot(&settings);
        assert!(s2.window_mode_expanded);
        assert_eq!(
            s2.explicit_hotkeys
                .get("command:search-files")
                .and_then(|v| v.as_deref()),
            Some("Ctrl+Shift+F")
        );
        let (exact2, prefix2) = cache.find_alias_matches(&settings, "code");
        assert_eq!(exact2, vec!["app:vscode".to_string()]);
        assert_eq!(prefix2, vec!["app:codex".to_string()]);

        std::fs::write(
            &file,
            r#"{"window.mode":"compact","alias.app:term":"sh","hotkey.command.command:search-files":"none"}"#,
        )
        .expect("write settings file");
        settings.reload();
        let s3 = cache.snapshot(&settings);
        assert!(!s3.window_mode_expanded);
        assert_eq!(s3.aliases.get("app:term").map(String::as_str), Some("sh"));
        assert!(!s3.aliases.contains_key("app:vscode"));
        assert_eq!(s3.explicit_hotkeys.get("command:search-files"), Some(&None));
        let (exact3, _) = cache.find_alias_matches(&settings, "sh");
        assert_eq!(exact3, vec!["app:term".to_string()]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
