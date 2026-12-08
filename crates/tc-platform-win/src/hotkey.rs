//! Global hotkeys and modifier-tap detection on Windows.
//!
//! Two layers keep the rules testable without a live desktop:
//!
//! 1. [`HotkeyMatcher`] is a pure, deterministic state machine that tracks left
//!    and right modifier states, matches exact chords, detects single and double
//!    modifier taps within the 250 ms tap window (handling 49.7-day `u32` tick
//!    wraparound), and checks conflicts.
//! 2. [`GlobalHotkeyService`] runs a dedicated thread with a blocking
//!    `GetMessageW` loop (0% idle CPU) and a `WH_KEYBOARD_LL` hook that feeds
//!    events into [`HotkeyMatcher`] in microseconds, suppresses Alt/Win menu
//!    activation when swallowing chords, and dispatches matched binding IDs
//!    asynchronously so the hook never stalls.

use std::collections::{HashSet, VecDeque};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use tc_platform::Hotkey;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL,
    MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
    HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, PM_NOREMOVE, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
    WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::win_helpers::{
    current_module_instance, key_input, lock_or_recover, pump_message_loop, send_inputs,
};

/// Maximum duration of a modifier press (and gap between two taps in a
/// double-tap) in milliseconds, matching Tinycast's 250 ms tap window.
pub const TAP_WINDOW_MS: u32 = 250;

/// Modifier and control virtual-key constants.
const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;
const VK_CAPITAL: u32 = 0x14;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_SNAPSHOT: u32 = 0x2C;
const VK_DELETE: u32 = 0x2E;
const VK_LSHIFT: u32 = 0xA0;
const VK_RSHIFT: u32 = 0xA1;
const VK_LCONTROL: u32 = 0xA2;
const VK_RCONTROL: u32 = 0xA3;
const VK_LMENU: u32 = 0xA4;
const VK_RMENU: u32 = 0xA5;
const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;

/// Maximum number of recent characters retained for snippet keyword matching.
const SNIPPET_BUFFER_CAPACITY: usize = 64;

/// Unassigned virtual key injected on Alt/Win chord swallow so Windows does not
/// interpret the solo modifier release as `SC_KEYMENU` or Start Menu.
const VK_MENU_MASK: u16 = 0xFF;

/// Which logical modifier key a tap targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModifierKey {
    Ctrl,
    Alt,
    Shift,
    Win,
}

impl ModifierKey {
    /// Human-readable name.
    pub fn label(self) -> &'static str {
        match self {
            ModifierKey::Ctrl => "Ctrl",
            ModifierKey::Alt => "Alt",
            ModifierKey::Shift => "Shift",
            ModifierKey::Win => "Win",
        }
    }
}

/// Which physical side of a modifier key a tap targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ModifierSide {
    #[default]
    Any,
    Left,
    Right,
}

impl ModifierSide {
    fn matches(self, actual: ModifierSide) -> bool {
        self == ModifierSide::Any || self == actual
    }
}

/// A set of held modifiers for a chord hotkey.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct HotkeyModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

impl HotkeyModifiers {
    /// All four modifiers held (`Ctrl+Alt+Shift+Win`), used by the CapsLock Hyperkey.
    pub fn all() -> Self {
        Self {
            ctrl: true,
            alt: true,
            shift: true,
            win: true,
        }
    }

    /// Whether no modifier is held.
    pub fn is_empty(self) -> bool {
        !self.ctrl && !self.alt && !self.shift && !self.win
    }

    /// Win32 `MOD_*` flags for `RegisterHotKey`.
    pub fn win32_flags(self) -> HOT_KEY_MODIFIERS {
        let flags = [
            (self.alt, MOD_ALT.0),
            (self.ctrl, MOD_CONTROL.0),
            (self.shift, MOD_SHIFT.0),
            (self.win, MOD_WIN.0),
        ]
        .into_iter()
        .fold(
            MOD_NOREPEAT.0,
            |acc, (on, bit)| if on { acc | bit } else { acc },
        );
        HOT_KEY_MODIFIERS(flags)
    }
}

/// What activates a global hotkey binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyTrigger {
    /// One or more modifiers held while pressing a virtual key (e.g. `Alt+Space`).
    Chord { modifiers: HotkeyModifiers, vk: u32 },
    /// Pressing and releasing a modifier key alone within [`TAP_WINDOW_MS`].
    SingleTap {
        key: ModifierKey,
        side: ModifierSide,
    },
    /// Two quick taps of a modifier key within [`TAP_WINDOW_MS`].
    DoubleTap {
        key: ModifierKey,
        side: ModifierSide,
    },
}

impl HotkeyTrigger {
    /// Default launcher shortcut on Windows (`Alt+Space`, translated from
    /// Tinycast's macOS `⌥Space`).
    pub fn default_launcher() -> Self {
        HotkeyTrigger::Chord {
            modifiers: HotkeyModifiers {
                alt: true,
                ..Default::default()
            },
            vk: 0x20,
        }
    }

    /// Secondary fallback launcher shortcut (`Ctrl+Space`).
    pub fn fallback_launcher() -> Self {
        HotkeyTrigger::Chord {
            modifiers: HotkeyModifiers {
                ctrl: true,
                ..Default::default()
            },
            vk: 0x20,
        }
    }

    /// Parse a human-readable hotkey specification.
    ///
    /// Supported forms:
    /// - Chords: `Alt+Space`, `Ctrl+Space`, `Ctrl+Shift+V`, `Ctrl+Alt+K`
    /// - Double taps: `Double Ctrl`, `Double Alt`, `Double Shift`, `Double Right Alt`
    /// - Single taps: `Right Alt`, `Single Right Alt`, `Left Alt`
    pub fn parse(text: &str) -> Option<Self> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }

        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower
            .strip_prefix("double ")
            .or_else(|| lower.strip_prefix("double-"))
            .or_else(|| lower.strip_prefix("2x "))
        {
            let (key, side) = parse_modifier_with_side(rest.trim())?;
            return Some(HotkeyTrigger::DoubleTap { key, side });
        }

        if let Some(rest) = lower
            .strip_prefix("single ")
            .or_else(|| lower.strip_prefix("tap "))
        {
            let (key, side) = parse_modifier_with_side(rest.trim())?;
            return Some(HotkeyTrigger::SingleTap { key, side });
        }

        if !trimmed.contains('+') {
            if let Some((key, side)) = parse_modifier_with_side(&lower) {
                if side != ModifierSide::Any {
                    return Some(HotkeyTrigger::SingleTap { key, side });
                }
            }
            if let Some(vk) = named_key_to_vk(&lower) {
                if (0x70..=0x7B).contains(&vk) || vk == VK_SNAPSHOT {
                    return Some(HotkeyTrigger::Chord {
                        modifiers: HotkeyModifiers::default(),
                        vk,
                    });
                }
            }
            return None;
        }

        let parts: Vec<&str> = trimmed
            .split('+')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.len() < 2 {
            return None;
        }

        let mut modifiers = HotkeyModifiers::default();
        for part in &parts[..parts.len() - 1] {
            match parse_modifier_key(&part.to_ascii_lowercase())? {
                ModifierKey::Ctrl => modifiers.ctrl = true,
                ModifierKey::Alt => modifiers.alt = true,
                ModifierKey::Shift => modifiers.shift = true,
                ModifierKey::Win => modifiers.win = true,
            }
        }
        if modifiers.is_empty() {
            return None;
        }

        let vk = named_key_to_vk(&parts[parts.len() - 1].to_ascii_lowercase())?;
        Some(HotkeyTrigger::Chord { modifiers, vk })
    }

    /// Format this trigger cleanly for display and persistence in `settings.json`.
    pub fn format(self) -> String {
        match self {
            HotkeyTrigger::Chord { modifiers, vk } => {
                let mut parts: Vec<String> = [
                    (modifiers.ctrl, "Ctrl"),
                    (modifiers.alt, "Alt"),
                    (modifiers.shift, "Shift"),
                    (modifiers.win, "Win"),
                ]
                .into_iter()
                .filter(|&(on, _)| on)
                .map(|(_, name)| name.to_string())
                .collect();
                parts.push(vk_to_name(vk));
                parts.join("+")
            }
            HotkeyTrigger::SingleTap { key, side } => match side {
                ModifierSide::Any => format!("Single {}", key.label()),
                ModifierSide::Left => format!("Left {}", key.label()),
                ModifierSide::Right => format!("Right {}", key.label()),
            },
            HotkeyTrigger::DoubleTap { key, side } => match side {
                ModifierSide::Any => format!("Double {}", key.label()),
                ModifierSide::Left => format!("Double Left {}", key.label()),
                ModifierSide::Right => format!("Double Right {}", key.label()),
            },
        }
    }
}

/// A named global hotkey binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyBinding {
    /// Application-defined identifier (for example `"launcher.toggle"` or a command id).
    pub id: String,
    /// The chord or modifier tap that fires this binding.
    pub trigger: HotkeyTrigger,
}

impl HotkeyBinding {
    pub fn new(id: impl Into<String>, trigger: HotkeyTrigger) -> Self {
        Self {
            id: id.into(),
            trigger,
        }
    }
}

/// Why a candidate trigger cannot be assigned cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictKind {
    /// Shadows standard Windows text editing (`Ctrl+C`, `Ctrl+V`, `Ctrl+X`, `Ctrl+Z`).
    ReservedTextEditing,
    /// Bare Windows key is reserved for the OS shell.
    ReservedWindowsKey,
    /// Shadows a core Windows system or shell shortcut.
    SystemShortcut(&'static str),
    /// Another binding already owns this trigger.
    Duplicate(String),
}

/// Check whether `trigger` conflicts with reserved Windows shortcuts or an
/// existing set of bindings (optionally ignoring `ignore_id` when rebinding an
/// existing action).
pub fn check_conflict(
    trigger: HotkeyTrigger,
    existing: &[HotkeyBinding],
    ignore_id: Option<&str>,
) -> Option<ConflictKind> {
    match trigger {
        HotkeyTrigger::Chord { modifiers, vk } => {
            if modifiers.ctrl
                && !modifiers.alt
                && !modifiers.shift
                && !modifiers.win
                && matches!(vk, 0x43 | 0x56 | 0x58 | 0x5A)
            {
                return Some(ConflictKind::ReservedTextEditing);
            }
            if let Some(label) = system_shortcut_label(modifiers, vk) {
                return Some(ConflictKind::SystemShortcut(label));
            }
        }
        HotkeyTrigger::SingleTap {
            key: ModifierKey::Win,
            ..
        } => {
            return Some(ConflictKind::ReservedWindowsKey);
        }
        HotkeyTrigger::DoubleTap { .. } | HotkeyTrigger::SingleTap { .. } => {}
    }

    for binding in existing {
        if ignore_id == Some(binding.id.as_str()) {
            continue;
        }
        if binding.trigger == trigger {
            return Some(ConflictKind::Duplicate(binding.id.clone()));
        }
    }

    None
}

fn system_shortcut_label(modifiers: HotkeyModifiers, vk: u32) -> Option<&'static str> {
    match (
        modifiers.ctrl,
        modifiers.alt,
        modifiers.shift,
        modifiers.win,
        vk,
    ) {
        (false, true, false, false, VK_TAB) => Some("Alt+Tab"),
        (false, true, false, false, VK_ESCAPE) => Some("Alt+Esc"),
        (false, true, false, false, 0x73) => Some("Alt+F4"),
        (false, true, false, false, VK_SNAPSHOT) => Some("Alt+PrintScreen"),
        (true, false, false, false, VK_ESCAPE) => Some("Ctrl+Esc"),
        (true, false, true, false, VK_ESCAPE) => Some("Ctrl+Shift+Esc"),
        (false, false, false, false, VK_SNAPSHOT) => Some("PrintScreen"),
        (false, false, false, true, 0x4C) => Some("Win+L"),
        (false, false, false, true, 0x44) => Some("Win+D"),
        (false, false, false, true, 0x45) => Some("Win+E"),
        (false, false, false, true, 0x52) => Some("Win+R"),
        (false, false, false, true, VK_TAB) => Some("Win+Tab"),
        (false, false, false, true, 0x47) => Some("Win+G"),
        _ => None,
    }
}

/// Probe whether Windows lets this process register a chord via `RegisterHotKey`.
///
/// Immediately unregisters on success. Useful for warning the user in Settings
/// when another application already owns a chord.
pub fn is_chord_available_in_os(modifiers: HotkeyModifiers, vk: u32) -> bool {
    const PROBE_ID: i32 = 0x7A10;
    // SAFETY: Passing `None` registers a thread-scoped probe hotkey with no window handle.
    let ok = unsafe { RegisterHotKey(None, PROBE_ID, modifiers.win32_flags(), vk) }.is_ok();
    if ok {
        // SAFETY: `PROBE_ID` was just registered on this thread above.
        unsafe {
            let _ = UnregisterHotKey(None, PROBE_ID);
        }
    }
    ok
}

/// A single low-level keyboard event fed to [`HotkeyMatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    /// Windows virtual-key code (`KBDLLHOOKSTRUCT::vkCode`).
    pub vk: u32,
    /// `true` for key down (`WM_KEYDOWN` / `WM_SYSKEYDOWN`), `false` for key up.
    pub is_down: bool,
    /// Tick count in milliseconds (`KBDLLHOOKSTRUCT::time`, wraps every ~49.7 days).
    pub timestamp_ms: u32,
    /// Whether the event was synthesized (`LLKHF_INJECTED`).
    pub injected: bool,
}

/// What the hook procedure should do after feeding a [`KeyEvent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDecision {
    /// Pass the key event through to Windows unchanged.
    Pass,
    /// Swallow the key event without triggering a new binding (e.g. held chord repeat or key-up).
    Swallow,
    /// Fire the matched binding ID and swallow the keystroke (used for chords).
    /// `mask_menu` is `true` when `Alt` or `Win` was held so the hook injects a
    /// harmless mask key preventing `SC_KEYMENU` / Start Menu activation.
    TriggerSwallow { id: String, mask_menu: bool },
    /// Fire the matched binding ID and let the keystroke pass through (used for modifier taps).
    TriggerPass(String),
}

const MODIFIER_SPECS: [(u32, ModifierKey, ModifierSide, u8); 8] = [
    (VK_LCONTROL, ModifierKey::Ctrl, ModifierSide::Left, 1 << 0),
    (VK_RCONTROL, ModifierKey::Ctrl, ModifierSide::Right, 1 << 1),
    (VK_LMENU, ModifierKey::Alt, ModifierSide::Left, 1 << 2),
    (VK_RMENU, ModifierKey::Alt, ModifierSide::Right, 1 << 3),
    (VK_LSHIFT, ModifierKey::Shift, ModifierSide::Left, 1 << 4),
    (VK_RSHIFT, ModifierKey::Shift, ModifierSide::Right, 1 << 5),
    (VK_LWIN, ModifierKey::Win, ModifierSide::Left, 1 << 6),
    (VK_RWIN, ModifierKey::Win, ModifierSide::Right, 1 << 7),
];

#[derive(Debug, Clone, Copy, Default)]
struct PhysicalModifiers(u8);

impl PhysicalModifiers {
    fn mask(key: ModifierKey, side: ModifierSide) -> u8 {
        let shift = match key {
            ModifierKey::Ctrl => 0,
            ModifierKey::Alt => 2,
            ModifierKey::Shift => 4,
            ModifierKey::Win => 6,
        };
        match side {
            ModifierSide::Left => 1 << shift,
            ModifierSide::Right => 1 << (shift + 1),
            ModifierSide::Any => 0b11 << shift,
        }
    }

    fn logical(self) -> HotkeyModifiers {
        HotkeyModifiers {
            ctrl: self.get(ModifierKey::Ctrl, ModifierSide::Any),
            alt: self.get(ModifierKey::Alt, ModifierSide::Any),
            shift: self.get(ModifierKey::Shift, ModifierSide::Any),
            win: self.get(ModifierKey::Win, ModifierSide::Any),
        }
    }

    fn count_held(self) -> usize {
        self.0.count_ones() as usize
    }

    fn get(self, key: ModifierKey, side: ModifierSide) -> bool {
        (self.0 & Self::mask(key, side)) != 0
    }

    fn set(&mut self, key: ModifierKey, side: ModifierSide, down: bool) {
        if side == ModifierSide::Any {
            return;
        }
        let bit = Self::mask(key, side);
        if down {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingTap {
    key: ModifierKey,
    side: ModifierSide,
    pressed_at_ms: u32,
    tainted: bool,
}

#[derive(Debug, Clone, Copy)]
struct CompletedTap {
    key: ModifierKey,
    side: ModifierSide,
    released_at_ms: u32,
}

struct TapCompletion {
    key: ModifierKey,
    side: ModifierSide,
    timestamp_ms: u32,
    prev_same_key_side: Option<ModifierSide>,
}

/// Shared modifier, CapsLock Hyperkey, and tap-window tracker used by both
/// [`HotkeyMatcher`] and [`HotkeyCapture`].
#[derive(Debug, Default)]
struct ModifierTracker {
    modifiers: PhysicalModifiers,
    pending_tap: Option<PendingTap>,
    last_tap: Option<CompletedTap>,
    hyperkey_enabled: bool,
    hyperkey_down: bool,
}

impl ModifierTracker {
    fn set_hyperkey_enabled(&mut self, enabled: bool) {
        self.hyperkey_enabled = enabled;
        if !enabled {
            self.hyperkey_down = false;
        }
    }

    fn effective_modifiers(&self) -> HotkeyModifiers {
        if self.hyperkey_down {
            HotkeyModifiers::all()
        } else {
            self.modifiers.logical()
        }
    }

    fn needs_menu_mask(&self) -> bool {
        let physical = self.modifiers.logical();
        physical.alt || physical.win
    }

    fn taint_tap(&mut self) {
        if let Some(pending) = self.pending_tap.as_mut() {
            pending.tainted = true;
        }
        self.last_tap = None;
    }

    fn reset_taps(&mut self) {
        self.pending_tap = None;
        self.last_tap = None;
    }

    fn record_tap(&mut self, key: ModifierKey, side: ModifierSide, released_at_ms: u32) {
        self.last_tap = Some(CompletedTap {
            key,
            side,
            released_at_ms,
        });
    }

    fn clear_stale_keys(
        &mut self,
        exclude_vk: u32,
        is_vk_physically_down: &impl Fn(u32) -> bool,
    ) -> bool {
        let mut stale_found = false;
        for (vk, _, _, bit) in MODIFIER_SPECS {
            if vk != exclude_vk && (self.modifiers.0 & bit) != 0 && !is_vk_physically_down(vk) {
                self.modifiers.0 &= !bit;
                stale_found = true;
            }
        }
        if self.hyperkey_down && exclude_vk != VK_CAPITAL && !is_vk_physically_down(VK_CAPITAL) {
            self.hyperkey_down = false;
            stale_found = true;
        }
        if stale_found {
            self.reset_taps();
        }
        stale_found
    }

    fn sync_missed_alt_down(&mut self, vk: u32, is_vk_physically_down: impl Fn(u32) -> bool) {
        if classify_modifier_vk(vk).is_some() || self.modifiers.logical().alt {
            return;
        }
        let lalt = is_vk_physically_down(VK_LMENU);
        let ralt = is_vk_physically_down(VK_RMENU);
        if lalt || ralt {
            self.modifiers
                .set(ModifierKey::Alt, ModifierSide::Left, lalt);
            self.modifiers
                .set(ModifierKey::Alt, ModifierSide::Right, ralt);
        } else {
            self.modifiers
                .set(ModifierKey::Alt, ModifierSide::Left, true);
        }
    }

    /// Handle CapsLock Hyperkey transitions; returns `true` if the event was consumed.
    fn handle_hyperkey(&mut self, event: KeyEvent) -> bool {
        if !self.hyperkey_enabled || event.vk != VK_CAPITAL {
            return false;
        }
        if event.is_down {
            self.hyperkey_down = true;
            self.taint_tap();
        } else {
            self.hyperkey_down = false;
        }
        true
    }

    /// Advance modifier hold/tap state; returns `Some(TapCompletion)` when a clean
    /// solo modifier tap completes within [`TAP_WINDOW_MS`].
    fn handle_modifier(
        &mut self,
        key: ModifierKey,
        side: ModifierSide,
        is_down: bool,
        timestamp_ms: u32,
    ) -> Option<TapCompletion> {
        if is_down {
            if self.modifiers.get(key, side) {
                return None;
            }
            self.modifiers.set(key, side, true);
            if self.modifiers.count_held() > 1 || self.hyperkey_down {
                self.taint_tap();
            } else {
                self.pending_tap = Some(PendingTap {
                    key,
                    side,
                    pressed_at_ms: timestamp_ms,
                    tainted: false,
                });
            }
            return None;
        }

        self.modifiers.set(key, side, false);
        let pending = self.pending_tap.take()?;
        let within_window = timestamp_ms.wrapping_sub(pending.pressed_at_ms) <= TAP_WINDOW_MS;
        if pending.tainted || pending.key != key || pending.side != side || !within_window {
            self.last_tap = None;
            return None;
        }

        let prev_same_key_side = self.last_tap.and_then(|previous| {
            let gap_ok = timestamp_ms.wrapping_sub(previous.released_at_ms) <= TAP_WINDOW_MS;
            (gap_ok && previous.key == key).then_some(previous.side)
        });
        Some(TapCompletion {
            key,
            side,
            timestamp_ms,
            prev_same_key_side,
        })
    }
}

/// Pure, testable global hotkey & modifier-tap state machine.
#[derive(Debug, Default)]
pub struct HotkeyMatcher {
    bindings: Vec<HotkeyBinding>,
    tracker: ModifierTracker,
    suppressed_vks: HashSet<u32>,
}

impl HotkeyMatcher {
    pub fn new(bindings: Vec<HotkeyBinding>) -> Self {
        Self {
            bindings,
            ..Self::default()
        }
    }

    /// Enable or disable CapsLock as a Hyperkey (`Ctrl+Alt+Shift+Win`).
    pub fn set_hyperkey_enabled(&mut self, enabled: bool) {
        self.tracker.set_hyperkey_enabled(enabled);
    }

    fn effective_modifiers(&self) -> HotkeyModifiers {
        self.tracker.effective_modifiers()
    }

    /// Replace the active bindings without disturbing held modifier state.
    pub fn set_bindings(&mut self, bindings: Vec<HotkeyBinding>) {
        self.bindings = bindings;
        self.tracker.reset_taps();
        self.suppressed_vks.clear();
    }

    /// Clear tracked modifiers and suppressed VKs that Windows says are no
    /// longer physically held (e.g. after desktop lock or UAC), skipping
    /// `exclude_vk` (the key currently arriving in this hook event).
    pub fn clear_stale_keys(
        &mut self,
        exclude_vk: u32,
        is_vk_physically_down: impl Fn(u32) -> bool,
    ) {
        if self
            .tracker
            .clear_stale_keys(exclude_vk, &is_vk_physically_down)
        {
            self.suppressed_vks.clear();
        } else if !self.suppressed_vks.is_empty() {
            self.suppressed_vks
                .retain(|&vk| vk == exclude_vk || is_vk_physically_down(vk));
        }
    }

    /// Reconcile a missed `Alt` key-down when Windows delivers `WM_SYSKEYDOWN`
    /// for a non-modifier key (for example after returning from an elevated
    /// window, UAC prompt, or Alt+Tab switcher where `WH_KEYBOARD_LL` did not
    /// see the initial `Alt` press).
    pub fn sync_missed_alt_down(&mut self, vk: u32, is_vk_physically_down: impl Fn(u32) -> bool) {
        self.tracker.sync_missed_alt_down(vk, is_vk_physically_down);
    }

    /// Process one keyboard event and decide whether to trigger and/or swallow.
    pub fn feed(&mut self, event: KeyEvent) -> HookDecision {
        if event.injected {
            return HookDecision::Pass;
        }
        if self.tracker.handle_hyperkey(event) {
            return HookDecision::Swallow;
        }
        if let Some((key, side)) = classify_modifier_vk(event.vk) {
            let Some(tap) =
                self.tracker
                    .handle_modifier(key, side, event.is_down, event.timestamp_ms)
            else {
                return HookDecision::Pass;
            };
            if let Some(prev_side) = tap.prev_same_key_side {
                if let Some(binding) = self.bindings.iter().find(|b| {
                    matches!(
                        b.trigger,
                        HotkeyTrigger::DoubleTap {
                            key: bkey,
                            side: bside,
                        } if bkey == tap.key && bside.matches(prev_side) && bside.matches(tap.side)
                    )
                }) {
                    self.tracker.last_tap = None;
                    return HookDecision::TriggerPass(binding.id.clone());
                }
            }
            if let Some(binding) = self.bindings.iter().find(|b| {
                matches!(
                    b.trigger,
                    HotkeyTrigger::SingleTap {
                        key: bkey,
                        side: bside,
                    } if bkey == tap.key && bside.matches(tap.side)
                )
            }) {
                self.tracker.last_tap = None;
                return HookDecision::TriggerPass(binding.id.clone());
            }
            self.tracker.record_tap(tap.key, tap.side, tap.timestamp_ms);
            return HookDecision::Pass;
        }

        // Any non-modifier key taints a pending modifier tap and breaks any double-tap sequence.
        self.tracker.taint_tap();

        if event.is_down {
            if self.suppressed_vks.contains(&event.vk) {
                return HookDecision::Swallow;
            }
            let current = self.effective_modifiers();
            if !current.is_empty() || (0x70..=0x7B).contains(&event.vk) {
                if let Some(binding) = self.bindings.iter().find(|b| {
                    matches!(
                        b.trigger,
                        HotkeyTrigger::Chord { modifiers, vk }
                            if modifiers == current && vk == event.vk
                    )
                }) {
                    self.suppressed_vks.insert(event.vk);
                    return HookDecision::TriggerSwallow {
                        id: binding.id.clone(),
                        mask_menu: self.tracker.needs_menu_mask(),
                    };
                }
            }
            HookDecision::Pass
        } else if self.suppressed_vks.remove(&event.vk) {
            HookDecision::Swallow
        } else {
            HookDecision::Pass
        }
    }

    fn is_hyperkey_enabled(&self) -> bool {
        self.tracker.hyperkey_enabled
    }

    fn absorb_capture_cleanup(&mut self, capture: &mut HotkeyCapture) {
        self.suppressed_vks
            .extend(std::mem::take(&mut capture.swallow_keyup_vks));
        self.tracker.modifiers = capture.tracker.modifiers;
        if self.tracker.hyperkey_enabled {
            self.tracker.hyperkey_down = capture.tracker.hyperkey_down;
        }
        self.tracker.reset_taps();
    }
}

/// Outcome of feeding a keyboard event to [`HotkeyCapture`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureOutcome {
    /// Stay in capture mode and swallow the keystroke so it does not leak.
    PendingSwallow,
    /// Stay in capture mode and let the keystroke pass through (modifier transitions).
    PendingPass,
    /// A valid trigger was captured; caller should exit capture mode.
    Captured(HotkeyTrigger),
    /// Capture was cancelled via bare `Escape`; caller should exit capture mode.
    Cancelled,
}

/// Pure, deterministic state machine for live hotkey recording.
#[derive(Debug, Default)]
pub struct HotkeyCapture {
    tracker: ModifierTracker,
    swallow_keyup_vks: HashSet<u32>,
}

impl HotkeyCapture {
    pub fn new(hyperkey_enabled: bool) -> Self {
        let mut tracker = ModifierTracker::default();
        tracker.set_hyperkey_enabled(hyperkey_enabled);
        Self {
            tracker,
            swallow_keyup_vks: HashSet::new(),
        }
    }

    /// Enable or disable CapsLock Hyperkey support while capturing.
    pub fn set_hyperkey_enabled(&mut self, enabled: bool) {
        self.tracker.set_hyperkey_enabled(enabled);
    }

    /// Reconcile any modifiers that Windows reports are no longer physically held.
    pub fn clear_stale_keys(
        &mut self,
        exclude_vk: u32,
        is_vk_physically_down: impl Fn(u32) -> bool,
    ) {
        self.tracker
            .clear_stale_keys(exclude_vk, &is_vk_physically_down);
    }

    /// Process one keyboard event during live hotkey capture.
    pub fn feed(&mut self, event: KeyEvent) -> CaptureOutcome {
        if event.injected {
            return CaptureOutcome::PendingPass;
        }
        if self.tracker.handle_hyperkey(event) {
            return CaptureOutcome::PendingSwallow;
        }
        if let Some((key, side)) = classify_modifier_vk(event.vk) {
            let Some(tap) =
                self.tracker
                    .handle_modifier(key, side, event.is_down, event.timestamp_ms)
            else {
                return CaptureOutcome::PendingPass;
            };
            if tap.prev_same_key_side.is_some() {
                self.tracker.last_tap = None;
                return CaptureOutcome::Captured(HotkeyTrigger::DoubleTap {
                    key: tap.key,
                    side: ModifierSide::Any,
                });
            }
            self.tracker.record_tap(tap.key, tap.side, tap.timestamp_ms);
            return CaptureOutcome::PendingPass;
        }

        self.tracker.taint_tap();

        if !event.is_down {
            return if self.swallow_keyup_vks.remove(&event.vk) {
                CaptureOutcome::PendingSwallow
            } else {
                CaptureOutcome::PendingPass
            };
        }

        let modifiers = self.tracker.effective_modifiers();
        if event.vk == VK_ESCAPE && modifiers.is_empty() {
            self.swallow_keyup_vks.insert(event.vk);
            return CaptureOutcome::Cancelled;
        }

        self.swallow_keyup_vks.insert(event.vk);
        if !modifiers.is_empty() || (0x70..=0x7B).contains(&event.vk) {
            return CaptureOutcome::Captured(HotkeyTrigger::Chord {
                modifiers,
                vk: event.vk,
            });
        }

        CaptureOutcome::PendingSwallow
    }
}

/// Rolling keystroke buffer that detects global snippet auto-expansion keywords.
#[derive(Debug, Default)]
pub struct SnippetExpander {
    keywords: Vec<String>,
    buffer: VecDeque<char>,
}

impl SnippetExpander {
    /// Create a new expander initialized with `keywords` (empty strings ignored).
    pub fn new(keywords: Vec<String>) -> Self {
        let keywords = keywords.into_iter().filter(|kw| !kw.is_empty()).collect();
        Self {
            keywords,
            buffer: VecDeque::with_capacity(SNIPPET_BUFFER_CAPACITY),
        }
    }

    /// Replace the registered keywords (ignoring empty strings) and clear the buffer.
    pub fn set_keywords(&mut self, keywords: Vec<String>) {
        self.keywords = keywords.into_iter().filter(|kw| !kw.is_empty()).collect();
        self.clear();
    }

    /// Clear all buffered characters.
    pub fn clear(&mut self) {
        self.buffer.clear();
    }

    fn has_keywords(&self) -> bool {
        !self.keywords.is_empty()
    }

    fn push_char(&mut self, ch: char) {
        if self.buffer.len() >= SNIPPET_BUFFER_CAPACITY {
            self.buffer.pop_front();
        }
        self.buffer.push_back(ch);
    }

    fn buffer_ends_with_keyword(&self, kw: &str) -> Option<usize> {
        let mut kw_len = 0usize;
        let mut buf_iter = self.buffer.iter().rev();
        for expected in kw.chars().rev() {
            let actual = buf_iter.next()?;
            if *actual != expected {
                return None;
            }
            kw_len += 1;
        }
        if kw_len == 0 {
            return None;
        }
        match buf_iter.next() {
            None => Some(kw_len),
            Some(prev) if prev.is_whitespace() => Some(kw_len),
            Some(_) => None,
        }
    }

    /// Feed one key event. Returns `Some((keyword, erase_len))` when a keyword
    /// is completed by Space or Tab, where `erase_len` is `keyword.chars().count() + 1`.
    pub fn feed_key(
        &mut self,
        vk: u32,
        modifiers: HotkeyModifiers,
        is_down: bool,
    ) -> Option<(String, usize)> {
        if !is_down {
            return None;
        }

        if is_snippet_ignored_modifier_vk(vk) {
            return None;
        }

        if modifiers.ctrl || modifiers.alt || modifiers.win {
            self.clear();
            return None;
        }

        if vk == VK_BACK {
            self.buffer.pop_back();
            return None;
        }

        if is_snippet_reset_vk(vk) {
            self.clear();
            return None;
        }

        if vk == VK_SPACE || vk == VK_TAB {
            let mut best: Option<(&str, usize)> = None;
            for kw in &self.keywords {
                if let Some(char_len) = self.buffer_ends_with_keyword(kw) {
                    if best.is_none_or(|(_, best_len)| char_len > best_len) {
                        best = Some((kw.as_str(), char_len));
                    }
                }
            }
            if let Some((kw, char_len)) = best {
                let matched = kw.to_string();
                self.clear();
                return Some((matched, char_len + 1));
            }
            let trigger_ch = if vk == VK_SPACE { ' ' } else { '\t' };
            self.push_char(trigger_ch);
            return None;
        }

        if let Some(ch) = vk_to_printable_ascii(vk, modifiers.shift) {
            self.push_char(ch);
        }
        None
    }
}

fn is_snippet_ignored_modifier_vk(vk: u32) -> bool {
    classify_modifier_vk(vk).is_some() || matches!(vk, VK_SHIFT | VK_CONTROL | VK_MENU | VK_CAPITAL)
}

fn is_snippet_reset_vk(vk: u32) -> bool {
    matches!(
        vk,
        VK_RETURN
            | VK_ESCAPE
            | VK_LEFT
            | VK_UP
            | VK_RIGHT
            | VK_DOWN
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_DELETE
    )
}

fn vk_to_printable_ascii(vk: u32, shift: bool) -> Option<char> {
    match vk {
        0x41..=0x5A => {
            let upper = vk as u8 as char;
            Some(if shift {
                upper
            } else {
                upper.to_ascii_lowercase()
            })
        }
        0x30..=0x39 => {
            if shift {
                let shifted = b")!@#$%^&*(";
                shifted.get((vk - 0x30) as usize).map(|&b| b as char)
            } else {
                Some(vk as u8 as char)
            }
        }
        0x60..=0x69 => Some((b'0' + (vk - 0x60) as u8) as char),
        0xBA => Some(if shift { ':' } else { ';' }),
        0xBB => Some(if shift { '+' } else { '=' }),
        0xBC => Some(if shift { '<' } else { ',' }),
        0xBD => Some(if shift { '_' } else { '-' }),
        0xBE => Some(if shift { '>' } else { '.' }),
        0xBF => Some(if shift { '?' } else { '/' }),
        0xC0 => Some(if shift { '~' } else { '`' }),
        0xDB => Some(if shift { '{' } else { '[' }),
        0xDC => Some(if shift { '|' } else { '\\' }),
        0xDD => Some(if shift { '}' } else { ']' }),
        0xDE => Some(if shift { '"' } else { '\'' }),
        _ => None,
    }
}

fn classify_modifier_vk(vk: u32) -> Option<(ModifierKey, ModifierSide)> {
    MODIFIER_SPECS
        .iter()
        .find(|&&(code, ..)| code == vk)
        .map(|&(_, key, side, _)| (key, side))
}

fn parse_modifier_key(token: &str) -> Option<ModifierKey> {
    match token {
        "ctrl" | "control" => Some(ModifierKey::Ctrl),
        "alt" | "option" | "opt" => Some(ModifierKey::Alt),
        "shift" => Some(ModifierKey::Shift),
        "win" | "super" | "meta" | "cmd" | "command" => Some(ModifierKey::Win),
        _ => None,
    }
}

fn parse_modifier_with_side(text: &str) -> Option<(ModifierKey, ModifierSide)> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let (side, key_str) = match tokens.as_slice() {
        [only] => (ModifierSide::Any, *only),
        ["left" | "l", key] => (ModifierSide::Left, *key),
        ["right" | "r", key] => (ModifierSide::Right, *key),
        _ => return None,
    };
    Some((parse_modifier_key(key_str)?, side))
}

const NAMED_VKS: &[(u32, &str, &[&str])] = &[
    (0x20, "Space", &["space", "spacebar"]),
    (0x0D, "Enter", &["enter", "return"]),
    (0x1B, "Esc", &["escape", "esc"]),
    (0x09, "Tab", &["tab"]),
    (0x08, "Backspace", &["backspace"]),
    (0x2E, "Delete", &["delete", "del"]),
    (0x2D, "Insert", &["insert", "ins"]),
    (
        VK_SNAPSHOT,
        "PrintScreen",
        &["printscreen", "prtsc", "prtscr", "snapshot"],
    ),
    (0x24, "Home", &["home"]),
    (0x23, "End", &["end"]),
    (0x21, "PageUp", &["pageup", "pgup"]),
    (0x22, "PageDown", &["pagedown", "pgdn"]),
    (0x25, "Left", &["left"]),
    (0x26, "Up", &["up"]),
    (0x27, "Right", &["right"]),
    (0x28, "Down", &["down"]),
    (0xBC, ",", &[",", "comma"]),
    (0xBE, ".", &[".", "period"]),
    (0xBF, "/", &["/", "slash"]),
    (0xBA, ";", &[";", "semicolon"]),
    (0xDE, "'", &["'", "quote"]),
    (0xDB, "[", &["[", "lbracket"]),
    (0xDD, "]", &["]", "rbracket"]),
    (0xBD, "-", &["-", "minus"]),
    (0xBB, "=", &["=", "equal", "plus"]),
    (0xC0, "`", &["`", "backtick", "grave"]),
    (0xDC, "\\", &["\\", "backslash"]),
];

fn named_key_to_vk(name: &str) -> Option<u32> {
    if let Some(&(vk, ..)) = NAMED_VKS
        .iter()
        .find(|&&(_, _, aliases)| aliases.contains(&name))
    {
        return Some(vk);
    }
    if let Some(num) = name.strip_prefix('f').and_then(|s| s.parse::<u32>().ok()) {
        return (1..=20).contains(&num).then_some(0x6F + num);
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_ascii_uppercase() as u32),
        _ => None,
    }
}

fn vk_to_name(vk: u32) -> String {
    if let Some(&(_, label, _)) = NAMED_VKS.iter().find(|&&(code, ..)| code == vk) {
        return label.to_string();
    }
    match vk {
        0x70..=0x83 => format!("F{}", vk - 0x6F),
        0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
        other => format!("VK_{other:02X}"),
    }
}

/// Inject an unassigned keystroke (which carries `LLKHF_INJECTED` so our own
/// matcher ignores it) to prevent Windows from interpreting an `Alt` or `Win`
/// release after a swallowed chord as a menu-bar or Start Menu activation.
fn suppress_modifier_menu_activation() {
    let vk = VIRTUAL_KEY(VK_MENU_MASK);
    let _ = send_inputs(&[key_input(vk, false), key_input(vk, true)]);
}

enum DispatchEvent {
    Hotkey(String),
    Captured(
        Option<HotkeyTrigger>,
        Box<dyn FnOnce(Option<HotkeyTrigger>) + Send>,
    ),
    Snippet {
        keyword: String,
        erase_len: usize,
        callback: Arc<dyn Fn(String, usize) + Send + Sync>,
    },
}

struct ActiveCapture {
    state: HotkeyCapture,
    on_captured: Box<dyn FnOnce(Option<HotkeyTrigger>) + Send>,
}

#[derive(Default)]
struct SnippetState {
    expander: SnippetExpander,
    callback: Option<Arc<dyn Fn(String, usize) + Send + Sync>>,
}

/// Shared runtime state read by the active `WH_KEYBOARD_LL` callback.
struct ActiveHookState {
    matcher: Arc<Mutex<HotkeyMatcher>>,
    capture: Arc<Mutex<Option<ActiveCapture>>>,
    snippets: Arc<Mutex<SnippetState>>,
    tx: mpsc::Sender<DispatchEvent>,
}

static HOOK_STATE: OnceLock<Mutex<Option<ActiveHookState>>> = OnceLock::new();

fn hook_state_cell() -> &'static Mutex<Option<ActiveHookState>> {
    HOOK_STATE.get_or_init(|| Mutex::new(None))
}

fn replace_active_capture(
    slot: &Mutex<Option<ActiveCapture>>,
    next: ActiveCapture,
) -> Option<Box<dyn FnOnce(Option<HotkeyTrigger>) + Send>> {
    let mut guard = lock_or_recover(slot);
    guard.replace(next).map(|prev| prev.on_captured)
}

/// A live background global hotkey service backed by `WH_KEYBOARD_LL`.
///
/// The hook thread blocks in `GetMessageW` (0% idle CPU) and sends matched
/// binding IDs, captured triggers, and snippet matches to a dedicated dispatch
/// thread so the low-level hook callback always finishes in microseconds.
pub struct GlobalHotkeyService {
    matcher: Arc<Mutex<HotkeyMatcher>>,
    capture: Arc<Mutex<Option<ActiveCapture>>>,
    snippets: Arc<Mutex<SnippetState>>,
    hook_thread_id: u32,
    hook_thread: Option<JoinHandle<()>>,
    dispatch_thread: Option<JoinHandle<()>>,
}

impl GlobalHotkeyService {
    /// Start listening for `bindings`. `on_trigger` is called on a background
    /// dispatch thread (never inside the keyboard hook itself).
    pub fn spawn(
        bindings: Vec<HotkeyBinding>,
        on_trigger: impl Fn(String) + Send + 'static,
    ) -> Result<Self, String> {
        let matcher = Arc::new(Mutex::new(HotkeyMatcher::new(bindings)));
        let capture = Arc::new(Mutex::new(None));
        let snippets = Arc::new(Mutex::new(SnippetState::default()));
        let (event_tx, event_rx) = mpsc::channel::<DispatchEvent>();

        {
            let mut slot = lock_or_recover(hook_state_cell());
            if slot.is_some() {
                return Err("a global hotkey service is already running".to_string());
            }
            *slot = Some(ActiveHookState {
                matcher: Arc::clone(&matcher),
                capture: Arc::clone(&capture),
                snippets: Arc::clone(&snippets),
                tx: event_tx,
            });
        }

        let dispatch_thread = std::thread::Builder::new()
            .name("yal-hotkey-dispatch".to_string())
            .spawn(move || {
                while let Ok(event) = event_rx.recv() {
                    match event {
                        DispatchEvent::Hotkey(id) => on_trigger(id),
                        DispatchEvent::Captured(trigger, callback) => callback(trigger),
                        DispatchEvent::Snippet {
                            keyword,
                            erase_len,
                            callback,
                        } => callback(keyword, erase_len),
                    }
                }
            })
            .map_err(|error| {
                *lock_or_recover(hook_state_cell()) = None;
                format!("the hotkey dispatch thread could not be started: {error}")
            })?;

        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32, String>>();
        let hook_thread = std::thread::Builder::new()
            .name("yal-hotkey-hook".to_string())
            .spawn(move || {
                // SAFETY: Calling `PeekMessageW` with `PM_NOREMOVE` creates this thread's
                // Win32 message queue before installing the low-level keyboard hook.
                unsafe {
                    let mut msg = MSG::default();
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                }
                // SAFETY: `GetCurrentThreadId` has no preconditions and returns the Win32 TID.
                let tid = unsafe { GetCurrentThreadId() };
                let module = match current_module_instance() {
                    Ok(h) => Some(h),
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                        return;
                    }
                };
                // SAFETY: `service_hook_proc` matches `HOOKPROC`, `module` is valid, and
                // this thread pumps messages with `GetMessageW` until `WM_QUIT`.
                let hook = match unsafe {
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(service_hook_proc), module, 0)
                } {
                    Ok(h) => h,
                    Err(error) => {
                        let _ = ready_tx.send(Err(format!(
                            "the global keyboard hook could not be installed: {error}"
                        )));
                        return;
                    }
                };

                let _ = ready_tx.send(Ok(tid));

                // SAFETY: Message loop runs on this thread's queue and `hook` is unhooked
                // on the same thread immediately after loop exit.
                unsafe {
                    pump_message_loop();
                    let _ = UnhookWindowsHookEx(hook);
                }
            })
            .map_err(|error| {
                *lock_or_recover(hook_state_cell()) = None;
                format!("the hotkey thread could not be started: {error}")
            })?;

        let hook_thread_id = match ready_rx
            .recv()
            .map_err(|_| "the hotkey thread exited before installing the hook".to_string())
            .and_then(|res| res)
        {
            Ok(tid) => tid,
            Err(error) => {
                *lock_or_recover(hook_state_cell()) = None;
                let _ = hook_thread.join();
                let _ = dispatch_thread.join();
                return Err(error);
            }
        };

        Ok(Self {
            matcher,
            capture,
            snippets,
            hook_thread_id,
            hook_thread: Some(hook_thread),
            dispatch_thread: Some(dispatch_thread),
        })
    }

    /// Update the active hotkey bindings live without reinstalling the hook.
    pub fn set_bindings(&self, bindings: Vec<HotkeyBinding>) {
        lock_or_recover(&self.matcher).set_bindings(bindings);
    }

    /// Enable or disable CapsLock as a Hyperkey (`Ctrl+Alt+Shift+Win`) live.
    pub fn set_hyperkey_enabled(&self, enabled: bool) {
        lock_or_recover(&self.matcher).set_hyperkey_enabled(enabled);
        if let Some(active_capture) = lock_or_recover(&self.capture).as_mut() {
            active_capture.state.set_hyperkey_enabled(enabled);
        }
    }

    /// Enter live hotkey capture mode until a valid trigger is captured or cancelled.
    ///
    /// Calls `on_captured(Some(trigger))` when a shortcut is recorded, or
    /// `on_captured(None)` when the user cancels capture with `Esc`.
    pub fn begin_capture(&self, on_captured: impl FnOnce(Option<HotkeyTrigger>) + Send + 'static) {
        let hyperkey_enabled = lock_or_recover(&self.matcher).is_hyperkey_enabled();
        lock_or_recover(&self.snippets).expander.clear();
        let prev_cb = replace_active_capture(
            &self.capture,
            ActiveCapture {
                state: HotkeyCapture::new(hyperkey_enabled),
                on_captured: Box::new(on_captured),
            },
        );
        if let Some(prev_cb) = prev_cb {
            prev_cb(None);
        }
    }

    /// Exit live hotkey capture mode without firing a callback.
    pub fn cancel_capture(&self) {
        let mut guard = lock_or_recover(&self.capture);
        let _ = guard.take();
    }

    /// Configure global snippet keywords and the callback fired on keyword expansion.
    pub fn set_snippet_keywords(
        &self,
        keywords: Vec<String>,
        on_match: impl Fn(String, usize) + Send + Sync + 'static,
    ) {
        let mut guard = lock_or_recover(&self.snippets);
        guard.expander.set_keywords(keywords);
        guard.callback = Some(Arc::new(on_match));
    }

    /// Stop the hook and release resources cleanly.
    pub fn stop(&mut self) {
        if self.hook_thread_id != 0 {
            // SAFETY: `hook_thread_id` is the live Win32 thread ID returned by `GetCurrentThreadId`.
            unsafe {
                let _ = PostThreadMessageW(self.hook_thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            self.hook_thread_id = 0;
        }
        if let Some(handle) = self.hook_thread.take() {
            let _ = handle.join();
        }
        // Clear the global state (dropping the Sender so dispatch_thread exits cleanly).
        *lock_or_recover(hook_state_cell()) = None;
        if let Some(handle) = self.dispatch_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for GlobalHotkeyService {
    fn drop(&mut self) {
        self.stop();
    }
}

enum HookAction {
    Pass,
    Swallow {
        mask_menu: bool,
        dispatch_hotkey: Option<(mpsc::Sender<DispatchEvent>, String)>,
    },
}

fn is_vk_physically_down(vk: u32) -> bool {
    // SAFETY: `GetAsyncKeyState` accepts any virtual-key code.
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

unsafe extern "system" fn service_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        service_hook_proc_inner(code, wparam, lparam)
    }))
    .unwrap_or_else(|_| CallNextHookEx(None, code, wparam, lparam))
}

fn dispatch_hook_event(active: &ActiveHookState, msg: u32, event: KeyEvent) -> HookAction {
    let Ok(mut matcher) = active.matcher.try_lock() else {
        return HookAction::Pass;
    };
    if let Ok(mut capture_guard) = active.capture.try_lock() {
        if let Some(active_capture) = capture_guard.as_mut() {
            if event.is_down {
                active_capture
                    .state
                    .clear_stale_keys(event.vk, is_vk_physically_down);
            }
            return match active_capture.state.feed(event) {
                CaptureOutcome::PendingSwallow => HookAction::Swallow {
                    mask_menu: false,
                    dispatch_hotkey: None,
                },
                CaptureOutcome::PendingPass => HookAction::Pass,
                outcome @ (CaptureOutcome::Captured(_) | CaptureOutcome::Cancelled) => {
                    let result = match outcome {
                        CaptureOutcome::Captured(trigger) => Some(trigger),
                        _ => None,
                    };
                    let is_chord = matches!(result, Some(HotkeyTrigger::Chord { .. }));
                    let mask_menu = is_chord && active_capture.state.tracker.needs_menu_mask();
                    matcher.absorb_capture_cleanup(&mut active_capture.state);
                    if let Some(finished) = capture_guard.take() {
                        let _ = active
                            .tx
                            .send(DispatchEvent::Captured(result, finished.on_captured));
                    }
                    if result.is_none() || is_chord {
                        HookAction::Swallow {
                            mask_menu,
                            dispatch_hotkey: None,
                        }
                    } else {
                        HookAction::Pass
                    }
                }
            };
        }
    }

    if event.is_down {
        matcher.clear_stale_keys(event.vk, is_vk_physically_down);
        if msg == WM_SYSKEYDOWN && !event.injected {
            matcher.sync_missed_alt_down(event.vk, is_vk_physically_down);
        }
    }
    let effective_mods = matcher.effective_modifiers();
    let decision = matcher.feed(event);
    if let HookDecision::TriggerPass(id) = &decision {
        let _ = active.tx.send(DispatchEvent::Hotkey(id.clone()));
    }
    if matches!(decision, HookDecision::Pass) && !event.injected {
        if let Ok(mut snippets) = active.snippets.try_lock() {
            if snippets.expander.has_keywords() {
                if let Some((keyword, erase_len)) =
                    snippets
                        .expander
                        .feed_key(event.vk, effective_mods, event.is_down)
                {
                    if let Some(callback) = snippets.callback.as_ref().map(Arc::clone) {
                        let _ = active.tx.send(DispatchEvent::Snippet {
                            keyword,
                            erase_len,
                            callback,
                        });
                    }
                }
            }
        }
    }
    match decision {
        HookDecision::TriggerSwallow { id, mask_menu } => HookAction::Swallow {
            mask_menu,
            dispatch_hotkey: Some((active.tx.clone(), id)),
        },
        HookDecision::Swallow => HookAction::Swallow {
            mask_menu: false,
            dispatch_hotkey: None,
        },
        HookDecision::Pass | HookDecision::TriggerPass(_) => HookAction::Pass,
    }
}

unsafe fn service_hook_proc_inner(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        let is_down = match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => Some(true),
            WM_KEYUP | WM_SYSKEYUP => Some(false),
            _ => None,
        };
        if let Some(is_down) = is_down {
            // SAFETY: For `code >= 0` in `WH_KEYBOARD_LL`, `lparam` points to a valid `KBDLLHOOKSTRUCT`.
            let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let event = KeyEvent {
                vk: info.vkCode,
                is_down,
                timestamp_ms: info.time,
                injected: (info.flags.0 & LLKHF_INJECTED.0) != 0,
            };
            let action = hook_state_cell()
                .try_lock()
                .ok()
                .and_then(|slot| {
                    slot.as_ref()
                        .map(|active| dispatch_hook_event(active, msg, event))
                })
                .unwrap_or(HookAction::Pass);
            if let HookAction::Swallow {
                mask_menu,
                dispatch_hotkey,
            } = action
            {
                if mask_menu {
                    suppress_modifier_menu_activation();
                }
                if let Some((tx, id)) = dispatch_hotkey {
                    let _ = tx.send(DispatchEvent::Hotkey(id));
                }
                return LRESULT(1);
            }
        }
    }
    // SAFETY: Forwarding unhandled events to `CallNextHookEx` preserves the Windows hook chain.
    CallNextHookEx(None, code, wparam, lparam)
}

/// Lightweight probe implementing [`tc_platform::Hotkey`] for `--self-test`.
#[derive(Debug, Default)]
pub struct WindowsHotkey {
    hook: Mutex<Option<HHOOK>>,
}

// SAFETY: `HHOOK` is only accessed while holding `self.hook` (`Mutex`), and
// `UnhookWindowsHookEx` is valid to call from any thread in the installing process.
unsafe impl Send for WindowsHotkey {}
// SAFETY: Synchronization is enforced by `Mutex<Option<HHOOK>>`.
unsafe impl Sync for WindowsHotkey {}

impl WindowsHotkey {
    pub fn new() -> WindowsHotkey {
        WindowsHotkey::default()
    }

    /// Install a probe hook to verify the desktop allows keyboard hooks.
    pub fn install(&self) -> Option<HHOOK> {
        let mut guard = lock_or_recover(&self.hook);
        if let Some(hook) = *guard {
            return Some(hook);
        }
        let module = Some(current_module_instance().ok()?);
        // SAFETY: `probe_hook_proc` matches `HOOKPROC` and forwards all events to `CallNextHookEx`.
        let hook =
            unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(probe_hook_proc), module, 0) }.ok()?;
        *guard = Some(hook);
        Some(hook)
    }

    /// Remove the probe hook if installed.
    pub fn uninstall(&self) {
        let taken = lock_or_recover(&self.hook).take();
        if let Some(hook) = taken {
            // SAFETY: `hook` was returned by `SetWindowsHookExW` and has not been unhooked yet.
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
    }
}

impl Drop for WindowsHotkey {
    fn drop(&mut self) {
        self.uninstall();
    }
}

impl Hotkey for WindowsHotkey {
    fn is_available(&self) -> bool {
        if self.install().is_some() {
            self.uninstall();
            true
        } else {
            false
        }
    }

    fn unavailable_reason(&self) -> Option<String> {
        if self.is_available() {
            None
        } else {
            Some(
                "The keyboard hook is unavailable. The secure desktop, the lock screen and \
                 administrator windows all block it."
                    .to_string(),
            )
        }
    }
}

unsafe extern "system" fn probe_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: Forwarding all probe hook events to `CallNextHookEx` preserves the Windows hook chain.
    CallNextHookEx(None, code, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(vk: u32, t: u32) -> KeyEvent {
        KeyEvent {
            vk,
            is_down: true,
            timestamp_ms: t,
            injected: false,
        }
    }

    fn up(vk: u32, t: u32) -> KeyEvent {
        KeyEvent {
            vk,
            is_down: false,
            timestamp_ms: t,
            injected: false,
        }
    }

    #[test]
    fn parses_and_formats_chords_and_taps() {
        let alt_space = HotkeyTrigger::parse("Alt+Space").expect("Alt+Space");
        assert_eq!(alt_space, HotkeyTrigger::default_launcher());
        assert_eq!(alt_space.format(), "Alt+Space");

        let ctrl_shift_v = HotkeyTrigger::parse("ctrl + shift + v").expect("Ctrl+Shift+V");
        assert_eq!(ctrl_shift_v.format(), "Ctrl+Shift+V");

        let double_ctrl = HotkeyTrigger::parse("Double Ctrl").expect("Double Ctrl");
        assert_eq!(double_ctrl.format(), "Double Ctrl");

        let right_alt = HotkeyTrigger::parse("Right Alt").expect("Right Alt");
        assert_eq!(right_alt.format(), "Right Alt");

        assert!(HotkeyTrigger::parse("Space").is_none());
        assert!(HotkeyTrigger::parse("").is_none());
    }

    #[test]
    fn chord_triggers_once_masks_alt_menu_and_swallows_repeats_and_keyup() {
        let mut matcher = HotkeyMatcher::new(vec![HotkeyBinding::new(
            "launcher.toggle",
            HotkeyTrigger::default_launcher(),
        )]);

        assert_eq!(matcher.feed(down(VK_LMENU, 100)), HookDecision::Pass);
        assert_eq!(
            matcher.feed(down(0x20, 120)),
            HookDecision::TriggerSwallow {
                id: "launcher.toggle".to_string(),
                mask_menu: true,
            }
        );
        // Holding Space produces auto-repeat keydowns — swallowed without re-firing.
        assert_eq!(matcher.feed(down(0x20, 200)), HookDecision::Swallow);
        // Keyup of Space is swallowed cleanly.
        assert_eq!(matcher.feed(up(0x20, 220)), HookDecision::Swallow);
        // Releasing Alt passes through so Windows modifier state stays synced.
        assert_eq!(matcher.feed(up(VK_LMENU, 240)), HookDecision::Pass);
    }

    #[test]
    fn ctrl_chord_does_not_request_menu_masking() {
        let mut matcher = HotkeyMatcher::new(vec![HotkeyBinding::new(
            "launcher.toggle",
            HotkeyTrigger::fallback_launcher(),
        )]);

        matcher.feed(down(VK_LCONTROL, 100));
        assert_eq!(
            matcher.feed(down(0x20, 120)),
            HookDecision::TriggerSwallow {
                id: "launcher.toggle".to_string(),
                mask_menu: false,
            }
        );
    }

    #[test]
    fn extra_modifier_does_not_fire_narrower_chord() {
        let mut matcher = HotkeyMatcher::new(vec![HotkeyBinding::new(
            "launcher.toggle",
            HotkeyTrigger::default_launcher(),
        )]);

        matcher.feed(down(VK_LMENU, 100));
        matcher.feed(down(VK_LSHIFT, 110));
        assert_eq!(matcher.feed(down(0x20, 120)), HookDecision::Pass);
    }

    #[test]
    fn double_tap_ctrl_fires_within_250ms_window_including_tick_wraparound() {
        let mut matcher = HotkeyMatcher::new(vec![HotkeyBinding::new(
            "launcher.toggle",
            HotkeyTrigger::DoubleTap {
                key: ModifierKey::Ctrl,
                side: ModifierSide::Any,
            },
        )]);

        // Cross u32::MAX cleanly (49.7-day uptime wraparound).
        let t0 = u32::MAX - 100;
        assert_eq!(matcher.feed(down(VK_LCONTROL, t0)), HookDecision::Pass);
        assert_eq!(
            matcher.feed(up(VK_LCONTROL, t0.wrapping_add(80))),
            HookDecision::Pass
        );
        assert_eq!(
            matcher.feed(down(VK_LCONTROL, t0.wrapping_add(160))),
            HookDecision::Pass
        );
        assert_eq!(
            matcher.feed(up(VK_LCONTROL, t0.wrapping_add(230))),
            HookDecision::TriggerPass("launcher.toggle".to_string())
        );
    }

    #[test]
    fn double_tap_fails_if_gap_exceeds_250ms_or_hold_too_long() {
        let mut matcher = HotkeyMatcher::new(vec![HotkeyBinding::new(
            "launcher.toggle",
            HotkeyTrigger::DoubleTap {
                key: ModifierKey::Ctrl,
                side: ModifierSide::Any,
            },
        )]);

        // Gap > 250 ms between taps.
        matcher.feed(down(VK_LCONTROL, 1000));
        matcher.feed(up(VK_LCONTROL, 1080));
        matcher.feed(down(VK_LCONTROL, 1400));
        assert_eq!(matcher.feed(up(VK_LCONTROL, 1450)), HookDecision::Pass);

        // Held longer than 250 ms.
        matcher.feed(down(VK_LCONTROL, 2000));
        matcher.feed(up(VK_LCONTROL, 2400));
        matcher.feed(down(VK_LCONTROL, 2450));
        assert_eq!(matcher.feed(up(VK_LCONTROL, 2500)), HookDecision::Pass);
    }

    #[test]
    fn ctrl_c_never_triggers_single_or_double_ctrl_tap() {
        let mut matcher = HotkeyMatcher::new(vec![HotkeyBinding::new(
            "single.ctrl",
            HotkeyTrigger::SingleTap {
                key: ModifierKey::Ctrl,
                side: ModifierSide::Left,
            },
        )]);

        matcher.feed(down(VK_LCONTROL, 100));
        matcher.feed(down(0x43, 130)); // 'C'
        matcher.feed(up(0x43, 150));
        assert_eq!(matcher.feed(up(VK_LCONTROL, 180)), HookDecision::Pass);
    }

    #[test]
    fn single_tap_respects_left_vs_right_side() {
        let mut matcher = HotkeyMatcher::new(vec![HotkeyBinding::new(
            "right.alt",
            HotkeyTrigger::SingleTap {
                key: ModifierKey::Alt,
                side: ModifierSide::Right,
            },
        )]);

        matcher.feed(down(VK_LMENU, 100));
        assert_eq!(matcher.feed(up(VK_LMENU, 160)), HookDecision::Pass);

        matcher.feed(down(VK_RMENU, 500));
        assert_eq!(
            matcher.feed(up(VK_RMENU, 560)),
            HookDecision::TriggerPass("right.alt".to_string())
        );
    }

    #[test]
    fn injected_events_are_ignored() {
        let mut matcher = HotkeyMatcher::new(vec![HotkeyBinding::new(
            "launcher.toggle",
            HotkeyTrigger::default_launcher(),
        )]);

        matcher.feed(down(VK_LMENU, 100));
        let injected_space = KeyEvent {
            vk: 0x20,
            is_down: true,
            timestamp_ms: 120,
            injected: true,
        };
        assert_eq!(matcher.feed(injected_space), HookDecision::Pass);
    }

    #[test]
    fn stale_modifier_recovery_clears_stuck_bits_and_suppressed_keys() {
        let mut matcher = HotkeyMatcher::new(vec![HotkeyBinding::new(
            "launcher.toggle",
            HotkeyTrigger::default_launcher(),
        )]);

        matcher.feed(down(VK_LMENU, 100));
        matcher.feed(down(0x20, 120));
        // Simulate missed key-ups (e.g. Win+L): OS says neither Alt nor Space is held.
        matcher.clear_stale_keys(0x20, |_| false);
        assert_eq!(matcher.feed(down(0x20, 500)), HookDecision::Pass);
    }

    #[test]
    fn conflict_check_blocks_text_editing_win_tap_and_duplicates() {
        let existing = vec![HotkeyBinding::new(
            "launcher.toggle",
            HotkeyTrigger::default_launcher(),
        )];

        assert_eq!(
            check_conflict(HotkeyTrigger::parse("Ctrl+C").unwrap(), &existing, None),
            Some(ConflictKind::ReservedTextEditing)
        );
        assert_eq!(
            check_conflict(HotkeyTrigger::parse("Ctrl+V").unwrap(), &existing, None),
            Some(ConflictKind::ReservedTextEditing)
        );
        assert_eq!(
            check_conflict(
                HotkeyTrigger::SingleTap {
                    key: ModifierKey::Win,
                    side: ModifierSide::Left,
                },
                &existing,
                None,
            ),
            Some(ConflictKind::ReservedWindowsKey)
        );
        assert_eq!(
            check_conflict(HotkeyTrigger::default_launcher(), &existing, None),
            Some(ConflictKind::Duplicate("launcher.toggle".to_string()))
        );
        assert_eq!(
            check_conflict(
                HotkeyTrigger::default_launcher(),
                &existing,
                Some("launcher.toggle"),
            ),
            None
        );
    }

    #[test]
    fn global_hotkey_service_starts_updates_and_stops_cleanly() {
        let service = GlobalHotkeyService::spawn(
            vec![HotkeyBinding::new(
                "launcher.toggle",
                HotkeyTrigger::default_launcher(),
            )],
            |_| {},
        );
        if let Ok(mut svc) = service {
            svc.set_bindings(vec![HotkeyBinding::new(
                "launcher.toggle",
                HotkeyTrigger::fallback_launcher(),
            )]);
            svc.set_hyperkey_enabled(true);
            svc.set_snippet_keywords(vec!["!sig".to_string()], |_, _| {});
            svc.begin_capture(|_| {});
            svc.cancel_capture();
            svc.stop();
        }
    }

    #[test]
    fn hyperkey_capslock_matches_all_modifiers_and_swallows_capslock() {
        let mut matcher = HotkeyMatcher::new(vec![HotkeyBinding::new(
            "hyper.j",
            HotkeyTrigger::Chord {
                modifiers: HotkeyModifiers::all(),
                vk: 0x4A, // 'J'
            },
        )]);
        matcher.set_hyperkey_enabled(true);

        // CapsLock press, auto-repeat, and release are all swallowed.
        assert_eq!(matcher.feed(down(VK_CAPITAL, 100)), HookDecision::Swallow);
        assert_eq!(matcher.feed(down(VK_CAPITAL, 130)), HookDecision::Swallow);
        assert_eq!(
            matcher.feed(down(0x4A, 150)),
            HookDecision::TriggerSwallow {
                id: "hyper.j".to_string(),
                mask_menu: false,
            }
        );
        assert_eq!(matcher.feed(up(0x4A, 170)), HookDecision::Swallow);
        assert_eq!(matcher.feed(up(VK_CAPITAL, 190)), HookDecision::Swallow);

        // If physical Alt is also held alongside Hyperkey, mask_menu becomes true.
        assert_eq!(matcher.feed(down(VK_LMENU, 200)), HookDecision::Pass);
        assert_eq!(matcher.feed(down(VK_CAPITAL, 210)), HookDecision::Swallow);
        assert_eq!(
            matcher.feed(down(0x4A, 220)),
            HookDecision::TriggerSwallow {
                id: "hyper.j".to_string(),
                mask_menu: true,
            }
        );
        assert_eq!(matcher.feed(up(0x4A, 230)), HookDecision::Swallow);
        assert_eq!(matcher.feed(up(VK_CAPITAL, 240)), HookDecision::Swallow);
        assert_eq!(matcher.feed(up(VK_LMENU, 250)), HookDecision::Pass);
    }

    #[test]
    fn hyperkey_solo_tap_swallowed_and_disable_restores_passthrough() {
        let mut matcher = HotkeyMatcher::new(vec![]);
        matcher.set_hyperkey_enabled(true);

        // Solo CapsLock tap is swallowed on both down and up so CapsLock LED never toggles.
        assert_eq!(matcher.feed(down(VK_CAPITAL, 100)), HookDecision::Swallow);
        assert_eq!(matcher.feed(up(VK_CAPITAL, 150)), HookDecision::Swallow);

        // Holding CapsLock while disabling hyperkey clears active hyperkey state and passes CapsLock.
        assert_eq!(matcher.feed(down(VK_CAPITAL, 200)), HookDecision::Swallow);
        matcher.set_hyperkey_enabled(false);
        assert_eq!(matcher.feed(up(VK_CAPITAL, 240)), HookDecision::Pass);
        assert_eq!(matcher.feed(down(VK_CAPITAL, 300)), HookDecision::Pass);
    }

    #[test]
    fn hyperkey_stale_capslock_recovery_clears_hyperkey_down() {
        let mut matcher = HotkeyMatcher::new(vec![HotkeyBinding::new(
            "hyper.j",
            HotkeyTrigger::Chord {
                modifiers: HotkeyModifiers::all(),
                vk: 0x4A,
            },
        )]);
        matcher.set_hyperkey_enabled(true);

        assert_eq!(matcher.feed(down(VK_CAPITAL, 100)), HookDecision::Swallow);
        // Simulate missed CapsLock key-up (e.g., after desktop lock).
        matcher.clear_stale_keys(0x4A, |_| false);
        assert_eq!(matcher.feed(down(0x4A, 500)), HookDecision::Pass);
    }

    #[test]
    fn hotkey_capture_records_chords_fkeys_double_tap_hyperkey_and_escape() {
        // 1. Ctrl+Shift+K chord
        let mut cap = HotkeyCapture::new(false);
        assert_eq!(
            cap.feed(down(VK_LCONTROL, 100)),
            CaptureOutcome::PendingPass
        );
        assert_eq!(cap.feed(down(VK_LSHIFT, 110)), CaptureOutcome::PendingPass);
        assert_eq!(
            cap.feed(down(0x4B, 120)),
            CaptureOutcome::Captured(HotkeyTrigger::Chord {
                modifiers: HotkeyModifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
                vk: 0x4B,
            })
        );
        assert_eq!(cap.feed(up(0x4B, 140)), CaptureOutcome::PendingSwallow);

        // 2. Bare F5 (0x74)
        let mut cap = HotkeyCapture::new(false);
        assert_eq!(
            cap.feed(down(0x74, 200)),
            CaptureOutcome::Captured(HotkeyTrigger::Chord {
                modifiers: HotkeyModifiers::default(),
                vk: 0x74,
            })
        );

        // 3. Bare letter 'a' is swallowed without capturing
        let mut cap = HotkeyCapture::new(false);
        assert_eq!(cap.feed(down(0x41, 300)), CaptureOutcome::PendingSwallow);
        assert_eq!(cap.feed(up(0x41, 320)), CaptureOutcome::PendingSwallow);

        // 4. Escape cancels and swallows Escape keyup
        let mut cap = HotkeyCapture::new(false);
        assert_eq!(cap.feed(down(VK_ESCAPE, 400)), CaptureOutcome::Cancelled);
        assert_eq!(cap.feed(up(VK_ESCAPE, 420)), CaptureOutcome::PendingSwallow);

        // 5. Double Ctrl tap
        let mut cap = HotkeyCapture::new(false);
        assert_eq!(
            cap.feed(down(VK_LCONTROL, 500)),
            CaptureOutcome::PendingPass
        );
        assert_eq!(cap.feed(up(VK_LCONTROL, 550)), CaptureOutcome::PendingPass);
        assert_eq!(
            cap.feed(down(VK_RCONTROL, 620)),
            CaptureOutcome::PendingPass
        );
        assert_eq!(
            cap.feed(up(VK_RCONTROL, 670)),
            CaptureOutcome::Captured(HotkeyTrigger::DoubleTap {
                key: ModifierKey::Ctrl,
                side: ModifierSide::Any,
            })
        );

        // 6. Hyperkey + J
        let mut cap = HotkeyCapture::new(true);
        assert_eq!(
            cap.feed(down(VK_CAPITAL, 700)),
            CaptureOutcome::PendingSwallow
        );
        assert_eq!(
            cap.feed(down(0x4A, 720)),
            CaptureOutcome::Captured(HotkeyTrigger::Chord {
                modifiers: HotkeyModifiers::all(),
                vk: 0x4A,
            })
        );
    }

    #[test]
    fn snippet_expander_matches_keywords_boundaries_backspaces_and_ring_buffer() {
        let none = HotkeyModifiers::default();
        let shift = HotkeyModifiers {
            shift: true,
            ..Default::default()
        };
        let ctrl = HotkeyModifiers {
            ctrl: true,
            ..Default::default()
        };

        let mut exp = SnippetExpander::new(vec!["!sig".to_string(), "sig".to_string()]);

        // `!sig ` triggers with erase count 5 (`!sig` + Space), picking longest match.
        assert_eq!(exp.feed_key(0x31, shift, true), None); // '!'
        assert_eq!(exp.feed_key(0x53, none, true), None); // 's'
        assert_eq!(exp.feed_key(0x49, none, true), None); // 'i'
        assert_eq!(exp.feed_key(0x47, none, true), None); // 'g'
        assert_eq!(
            exp.feed_key(VK_SPACE, none, true),
            Some(("".to_string() + "!sig", 5))
        );

        // `!sig\t` also triggers with erase count 5.
        assert_eq!(exp.feed_key(0x31, shift, true), None); // '!'
        assert_eq!(exp.feed_key(0x53, none, true), None); // 's'
        assert_eq!(exp.feed_key(0x49, none, true), None); // 'i'
        assert_eq!(exp.feed_key(0x47, none, true), None); // 'g'
        assert_eq!(
            exp.feed_key(VK_TAB, none, true),
            Some(("".to_string() + "!sig", 5))
        );

        // `hello !sig ` triggers after space boundary.
        for vk in [0x48, 0x45, 0x4C, 0x4C, 0x4F] {
            assert_eq!(exp.feed_key(vk, none, true), None);
        }
        assert_eq!(exp.feed_key(VK_SPACE, none, true), None);
        assert_eq!(exp.feed_key(0x31, shift, true), None); // '!'
        assert_eq!(exp.feed_key(0x53, none, true), None); // 's'
        assert_eq!(exp.feed_key(0x49, none, true), None); // 'i'
        assert_eq!(exp.feed_key(0x47, none, true), None); // 'g'
        assert_eq!(
            exp.feed_key(VK_SPACE, none, true),
            Some(("".to_string() + "!sig", 5))
        );

        // `foo!sig ` does NOT trigger because there is no whitespace boundary before `!sig`.
        for vk in [0x46, 0x4F, 0x4F] {
            assert_eq!(exp.feed_key(vk, none, true), None);
        }
        assert_eq!(exp.feed_key(0x31, shift, true), None); // '!'
        assert_eq!(exp.feed_key(0x53, none, true), None); // 's'
        assert_eq!(exp.feed_key(0x49, none, true), None); // 'i'
        assert_eq!(exp.feed_key(0x47, none, true), None); // 'g'
        assert_eq!(exp.feed_key(VK_SPACE, none, true), None);

        // Backspace edits: `!six<BS>g ` triggers `!sig`.
        assert_eq!(exp.feed_key(0x31, shift, true), None); // '!'
        assert_eq!(exp.feed_key(0x53, none, true), None); // 's'
        assert_eq!(exp.feed_key(0x49, none, true), None); // 'i'
        assert_eq!(exp.feed_key(0x58, none, true), None); // 'x'
        assert_eq!(exp.feed_key(VK_BACK, none, true), None);
        assert_eq!(exp.feed_key(0x47, none, true), None); // 'g'
        assert_eq!(
            exp.feed_key(VK_SPACE, none, true),
            Some(("".to_string() + "!sig", 5))
        );

        // Ctrl chord (`Ctrl+A`) clears the buffer.
        assert_eq!(exp.feed_key(0x31, shift, true), None); // '!'
        assert_eq!(exp.feed_key(0x53, none, true), None); // 's'
        assert_eq!(exp.feed_key(0x49, none, true), None); // 'i'
        assert_eq!(exp.feed_key(0x47, none, true), None); // 'g'
        assert_eq!(exp.feed_key(0x41, ctrl, true), None); // Ctrl+A clears
        assert_eq!(exp.feed_key(VK_SPACE, none, true), None);

        // Ring buffer caps at 64 chars cleanly and still matches keywords after whitespace.
        for _ in 0..80 {
            assert_eq!(exp.feed_key(0x41, none, true), None); // 'a'
        }
        assert_eq!(exp.buffer.len(), SNIPPET_BUFFER_CAPACITY);
        assert_eq!(exp.feed_key(VK_SPACE, none, true), None);
        assert_eq!(exp.feed_key(0x31, shift, true), None); // '!'
        assert_eq!(exp.feed_key(0x53, none, true), None); // 's'
        assert_eq!(exp.feed_key(0x49, none, true), None); // 'i'
        assert_eq!(exp.feed_key(0x47, none, true), None); // 'g'
        assert_eq!(
            exp.feed_key(VK_SPACE, none, true),
            Some(("".to_string() + "!sig", 5))
        );
    }

    #[test]
    fn sync_missed_alt_down_recovers_alt_chord_on_syskeydown() {
        let alt_v = HotkeyTrigger::parse("Alt+V").expect("Alt+V");
        let mut matcher = HotkeyMatcher::new(vec![HotkeyBinding::new("clip", alt_v)]);

        // Simulate missing the initial `Alt` key-down (e.g. after returning from an
        // elevated window or Alt+Tab), then Windows delivers `WM_SYSKEYDOWN` for `V`.
        matcher.sync_missed_alt_down(0x56, |vk| vk == VK_LMENU);
        assert_eq!(
            matcher.feed(down(0x56, 500)),
            HookDecision::TriggerSwallow {
                id: "clip".to_string(),
                mask_menu: true,
            }
        );
        assert_eq!(matcher.feed(up(0x56, 520)), HookDecision::Swallow);
        assert_eq!(matcher.feed(up(VK_LMENU, 540)), HookDecision::Pass);
    }

    #[test]
    fn conflict_check_blocks_system_shortcuts_and_allows_safe_chords() {
        let blocked = [
            ("Alt+Tab", "Alt+Tab"),
            ("Alt+Esc", "Alt+Esc"),
            ("Alt+F4", "Alt+F4"),
            ("Ctrl+Esc", "Ctrl+Esc"),
            ("Ctrl+Shift+Esc", "Ctrl+Shift+Esc"),
            ("PrintScreen", "PrintScreen"),
            ("Alt+PrintScreen", "Alt+PrintScreen"),
            ("Win+L", "Win+L"),
            ("Win+D", "Win+D"),
            ("Win+E", "Win+E"),
            ("Win+R", "Win+R"),
            ("Win+Tab", "Win+Tab"),
            ("Win+G", "Win+G"),
        ];
        for (spec, expected_label) in blocked {
            let trigger = HotkeyTrigger::parse(spec).unwrap_or_else(|| panic!("parse {spec}"));
            assert_eq!(
                check_conflict(trigger, &[], None),
                Some(ConflictKind::SystemShortcut(expected_label)),
                "{spec} should be rejected as SystemShortcut"
            );
        }

        assert_eq!(
            HotkeyTrigger::parse("prtsc").map(HotkeyTrigger::format),
            Some("PrintScreen".to_string())
        );

        for allowed in ["Win+.", "Win+F", "Alt+Space", "Ctrl+Space"] {
            let trigger =
                HotkeyTrigger::parse(allowed).unwrap_or_else(|| panic!("parse {allowed}"));
            assert_eq!(
                check_conflict(trigger, &[], None),
                None,
                "{allowed} should not be flagged as a system shortcut"
            );
        }
    }

    #[test]
    fn replace_active_capture_cancels_previous_outside_lock_and_keeps_new() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let slot = Arc::new(Mutex::new(None));
        let first_called_with_none = Arc::new(AtomicBool::new(false));
        let lock_was_free = Arc::new(AtomicBool::new(false));
        let second_called = Arc::new(AtomicBool::new(false));

        let slot_for_first = Arc::clone(&slot);
        let first_flag = Arc::clone(&first_called_with_none);
        let lock_flag = Arc::clone(&lock_was_free);
        let first_prev = replace_active_capture(
            &slot,
            ActiveCapture {
                state: HotkeyCapture::new(false),
                on_captured: Box::new(move |trigger| {
                    if trigger.is_none() {
                        first_flag.store(true, Ordering::SeqCst);
                    }
                    // Verify `slot` is not locked when the previous callback runs.
                    if slot_for_first.try_lock().is_ok() {
                        lock_flag.store(true, Ordering::SeqCst);
                    }
                }),
            },
        );
        assert!(first_prev.is_none());

        let second_flag = Arc::clone(&second_called);
        let prev = replace_active_capture(
            &slot,
            ActiveCapture {
                state: HotkeyCapture::new(false),
                on_captured: Box::new(move |_| {
                    second_flag.store(true, Ordering::SeqCst);
                }),
            },
        );
        let prev_cb = prev.expect("previous capture callback should be returned");
        prev_cb(None);

        assert!(first_called_with_none.load(Ordering::SeqCst));
        assert!(lock_was_free.load(Ordering::SeqCst));
        assert!(!second_called.load(Ordering::SeqCst));
        assert!(lock_or_recover(&slot).is_some());
    }

    mod prop_tests {
        use super::*;
        use proptest::prelude::*;

        const ALL_ROUNDTRIP_VKS: &[u32] = &[
            0x20,
            0x0D,
            0x1B,
            0x09,
            0x08,
            0x2E,
            0x2D,
            VK_SNAPSHOT,
            0x24,
            0x23,
            0x21,
            0x22,
            0x25,
            0x26,
            0x27,
            0x28,
            0xBC,
            0xBE,
            0xBF,
            0xBA,
            0xDE,
            0xDB,
            0xDD,
            0xBD,
            0xBB,
            0xC0,
            0xDC,
            0x30,
            0x31,
            0x32,
            0x33,
            0x34,
            0x35,
            0x36,
            0x37,
            0x38,
            0x39,
            0x41,
            0x42,
            0x43,
            0x44,
            0x45,
            0x46,
            0x47,
            0x48,
            0x49,
            0x4A,
            0x4B,
            0x4C,
            0x4D,
            0x4E,
            0x4F,
            0x50,
            0x51,
            0x52,
            0x53,
            0x54,
            0x55,
            0x56,
            0x57,
            0x58,
            0x59,
            0x5A,
            0x70,
            0x71,
            0x72,
            0x73,
            0x74,
            0x75,
            0x76,
            0x77,
            0x78,
            0x79,
            0x7A,
            0x7B,
            0x7C,
            0x7D,
            0x7E,
            0x7F,
            0x80,
            0x81,
            0x82,
            0x83,
        ];

        const BARE_ALLOWED_VKS: &[u32] = &[
            0x70,
            0x71,
            0x72,
            0x73,
            0x74,
            0x75,
            0x76,
            0x77,
            0x78,
            0x79,
            0x7A,
            0x7B,
            VK_SNAPSHOT,
        ];

        const EVENT_VKS: &[u32] = &[
            VK_LCONTROL,
            VK_RCONTROL,
            VK_LSHIFT,
            VK_RSHIFT,
            VK_LMENU,
            VK_RMENU,
            VK_LWIN,
            VK_RWIN,
            VK_CONTROL,
            VK_MENU,
            VK_SHIFT,
            VK_CAPITAL,
            VK_ESCAPE,
            VK_SPACE,
            VK_TAB,
            VK_BACK,
            VK_RETURN,
            0x41,
            0x43,
            0x4A,
            0x4B,
            0x56,
            0x70,
            0x74,
            0x7B,
            0x31,
        ];

        fn modifier_key_strategy() -> impl Strategy<Value = ModifierKey> {
            prop_oneof![
                Just(ModifierKey::Ctrl),
                Just(ModifierKey::Alt),
                Just(ModifierKey::Shift),
                Just(ModifierKey::Win),
            ]
        }

        fn modifier_side_strategy() -> impl Strategy<Value = ModifierSide> {
            prop_oneof![
                Just(ModifierSide::Any),
                Just(ModifierSide::Left),
                Just(ModifierSide::Right),
            ]
        }

        fn non_empty_modifiers_strategy() -> impl Strategy<Value = HotkeyModifiers> {
            (1u8..=15u8).prop_map(|mask| HotkeyModifiers {
                ctrl: (mask & 1) != 0,
                alt: (mask & 2) != 0,
                shift: (mask & 4) != 0,
                win: (mask & 8) != 0,
            })
        }

        fn valid_trigger_strategy() -> impl Strategy<Value = HotkeyTrigger> {
            prop_oneof![
                (
                    non_empty_modifiers_strategy(),
                    prop::sample::select(ALL_ROUNDTRIP_VKS)
                )
                    .prop_map(|(modifiers, vk)| HotkeyTrigger::Chord { modifiers, vk }),
                prop::sample::select(BARE_ALLOWED_VKS).prop_map(|vk| HotkeyTrigger::Chord {
                    modifiers: HotkeyModifiers::default(),
                    vk,
                }),
                (modifier_key_strategy(), modifier_side_strategy())
                    .prop_map(|(key, side)| HotkeyTrigger::SingleTap { key, side }),
                (modifier_key_strategy(), modifier_side_strategy())
                    .prop_map(|(key, side)| HotkeyTrigger::DoubleTap { key, side }),
            ]
        }

        fn timestamp_strategy() -> impl Strategy<Value = u32> {
            prop_oneof![(u32::MAX - 500)..=u32::MAX, 0u32..=500, any::<u32>(),]
        }

        fn key_event_strategy() -> impl Strategy<Value = KeyEvent> {
            (
                prop_oneof![prop::sample::select(EVENT_VKS), 0u32..=0xFF],
                any::<bool>(),
                timestamp_strategy(),
                any::<bool>(),
            )
                .prop_map(|(vk, is_down, timestamp_ms, injected)| KeyEvent {
                    vk,
                    is_down,
                    timestamp_ms,
                    injected,
                })
        }

        #[derive(Debug, Clone)]
        enum MatcherOp {
            Feed(KeyEvent),
            SetHyperkey(bool),
            ClearStale { exclude_vk: u32, held_mask: u16 },
            SyncMissedAlt { vk: u32, lalt: bool, ralt: bool },
            SetBindings(Vec<HotkeyTrigger>),
        }

        fn matcher_op_strategy() -> impl Strategy<Value = MatcherOp> {
            prop_oneof![
                6 => key_event_strategy().prop_map(MatcherOp::Feed),
                1 => any::<bool>().prop_map(MatcherOp::SetHyperkey),
                1 => (prop::sample::select(EVENT_VKS), any::<u16>())
                    .prop_map(|(exclude_vk, held_mask)| MatcherOp::ClearStale {
                        exclude_vk,
                        held_mask,
                    }),
                1 => (prop::sample::select(EVENT_VKS), any::<bool>(), any::<bool>())
                    .prop_map(|(vk, lalt, ralt)| MatcherOp::SyncMissedAlt { vk, lalt, ralt }),
                1 => prop::collection::vec(valid_trigger_strategy(), 0..=6)
                    .prop_map(MatcherOp::SetBindings),
            ]
        }

        fn held_by_mask(vk: u32, held_mask: u16) -> bool {
            let bit = match vk {
                VK_LCONTROL => 0,
                VK_RCONTROL => 1,
                VK_LMENU => 2,
                VK_RMENU => 3,
                VK_LSHIFT => 4,
                VK_RSHIFT => 5,
                VK_LWIN => 6,
                VK_RWIN => 7,
                VK_CAPITAL => 8,
                _ => (vk % 7) + 9,
            };
            (held_mask & (1u16 << bit)) != 0
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                failure_persistence: None,
                cases: 512,
                ..ProptestConfig::default()
            })]

            #[test]
            fn prop_hotkey_trigger_parse_never_panics_and_canonicalizes(
                raw in prop_oneof![
                    any::<String>(),
                    "[A-Za-z0-9 +_\\-\\.\\/;,:'\\[\\]\\`\\\\]{0,40}",
                ],
            ) {
                if let Some(trigger) = HotkeyTrigger::parse(&raw) {
                    let formatted = trigger.format();
                    prop_assert_eq!(HotkeyTrigger::parse(&formatted), Some(trigger));
                }
            }

            #[test]
            fn prop_hotkey_trigger_format_parse_round_trips(
                trigger in valid_trigger_strategy(),
            ) {
                let formatted = trigger.format();
                prop_assert_eq!(HotkeyTrigger::parse(&formatted), Some(trigger));
            }
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                failure_persistence: None,
                cases: 384,
                ..ProptestConfig::default()
            })]

            #[test]
            fn prop_hotkey_matcher_and_capture_state_machines_preserve_invariants(
                initial_triggers in prop::collection::vec(valid_trigger_strategy(), 0..=6),
                initial_hyperkey in any::<bool>(),
                ops in prop::collection::vec(matcher_op_strategy(), 1..=64),
            ) {
                let make_bindings = |triggers: &[HotkeyTrigger]| -> Vec<HotkeyBinding> {
                    triggers
                        .iter()
                        .enumerate()
                        .map(|(i, &t)| HotkeyBinding::new(format!("bind.{i}"), t))
                        .collect()
                };

                let mut active_bindings = make_bindings(&initial_triggers);
                let mut matcher = HotkeyMatcher::new(active_bindings.clone());
                matcher.set_hyperkey_enabled(initial_hyperkey);

                let mut capture = HotkeyCapture::new(initial_hyperkey);

                for op in ops {
                    match op {
                        MatcherOp::Feed(event) => {
                            let hyper_on = matcher.is_hyperkey_enabled();
                            let decision = matcher.feed(event);
                            if event.injected {
                                prop_assert_eq!(decision, HookDecision::Pass);
                            } else {
                                if hyper_on && event.vk == VK_CAPITAL {
                                    prop_assert_eq!(&decision, &HookDecision::Swallow);
                                }
                                match &decision {
                                    HookDecision::TriggerSwallow { id, .. }
                                    | HookDecision::TriggerPass(id) => {
                                        prop_assert!(active_bindings.iter().any(|b| &b.id == id));
                                    }
                                    HookDecision::Pass | HookDecision::Swallow => {}
                                }
                            }

                            let outcome = capture.feed(event);
                            if event.injected {
                                prop_assert_eq!(outcome, CaptureOutcome::PendingPass);
                            } else {
                                match outcome {
                                    CaptureOutcome::Captured(HotkeyTrigger::Chord {
                                        modifiers,
                                        vk,
                                    }) => {
                                        prop_assert!(classify_modifier_vk(vk).is_none());
                                        prop_assert!(
                                            !modifiers.is_empty() || (0x70..=0x7B).contains(&vk)
                                        );
                                    }
                                    CaptureOutcome::Captured(HotkeyTrigger::DoubleTap {
                                        side,
                                        ..
                                    }) => {
                                        prop_assert_eq!(side, ModifierSide::Any);
                                    }
                                    CaptureOutcome::Captured(HotkeyTrigger::SingleTap { .. }) => {
                                        prop_assert!(false, "HotkeyCapture never emits SingleTap");
                                    }
                                    CaptureOutcome::Cancelled => {
                                        prop_assert_eq!(event.vk, VK_ESCAPE);
                                        prop_assert!(event.is_down);
                                    }
                                    CaptureOutcome::PendingPass | CaptureOutcome::PendingSwallow => {}
                                }
                            }
                        }
                        MatcherOp::SetHyperkey(enabled) => {
                            matcher.set_hyperkey_enabled(enabled);
                            capture.set_hyperkey_enabled(enabled);
                        }
                        MatcherOp::ClearStale { exclude_vk, held_mask } => {
                            matcher.clear_stale_keys(exclude_vk, |vk| held_by_mask(vk, held_mask));
                            capture.clear_stale_keys(exclude_vk, |vk| held_by_mask(vk, held_mask));
                        }
                        MatcherOp::SyncMissedAlt { vk, lalt, ralt } => {
                            matcher.sync_missed_alt_down(vk, |q| match q {
                                VK_LMENU => lalt,
                                VK_RMENU => ralt,
                                _ => false,
                            });
                        }
                        MatcherOp::SetBindings(triggers) => {
                            active_bindings = make_bindings(&triggers);
                            matcher.set_bindings(active_bindings.clone());
                        }
                    }
                }

                // Reconciling when OS reports nothing held clears all tracked modifiers/hyperkey.
                matcher.clear_stale_keys(0, |_| false);
                prop_assert_eq!(matcher.tracker.modifiers.count_held(), 0);
                prop_assert!(!matcher.tracker.hyperkey_down);
                prop_assert!(matcher.suppressed_vks.is_empty());

                capture.clear_stale_keys(0, |_| false);
                prop_assert_eq!(capture.tracker.modifiers.count_held(), 0);
                prop_assert!(!capture.tracker.hyperkey_down);
            }

            #[test]
            fn prop_snippet_expander_respects_capacity_and_match_invariants(
                keywords in prop::collection::vec("[!a-zA-Z0-9._-]{0,8}", 0..=6),
                events in prop::collection::vec(
                    (
                        prop_oneof![prop::sample::select(EVENT_VKS), 0x30u32..=0xDF],
                        0u8..=15u8,
                        any::<bool>(),
                    ),
                    1..=96,
                ),
            ) {
                let mut expander = SnippetExpander::new(keywords.clone());
                for (vk, mod_mask, is_down) in events {
                    let mods = HotkeyModifiers {
                        ctrl: (mod_mask & 1) != 0,
                        alt: (mod_mask & 2) != 0,
                        shift: (mod_mask & 4) != 0,
                        win: (mod_mask & 8) != 0,
                    };
                    let res = expander.feed_key(vk, mods, is_down);
                    prop_assert!(expander.buffer.len() <= SNIPPET_BUFFER_CAPACITY);
                    if !is_down {
                        prop_assert!(res.is_none());
                    }
                    if let Some((matched, erase_len)) = res {
                        prop_assert!(!matched.is_empty());
                        prop_assert!(keywords.contains(&matched));
                        prop_assert_eq!(erase_len, matched.chars().count() + 1);
                        prop_assert!(vk == VK_SPACE || vk == VK_TAB);
                        prop_assert!(expander.buffer.is_empty());
                    }
                }
            }
        }
    }
}
