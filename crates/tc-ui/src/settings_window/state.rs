//! Pure-data model, live search filter, and single-source-of-truth layout engine
//! for YAL's standalone Raycast-DNA Settings window (`YalSettingsWindow`).
//!
//! Both Direct2D painting (`renderer.rs`) and Win32 mouse/keyboard hit-testing (`mod.rs`)
//! consume the exact `ContentLayout` built here so visuals and interactions stay 1:1 aligned.

use crate::model::ToastKind;
use crate::theme::{Theme, ThemePreset};

/// Logical Settings window dimensions in device-independent pixels (DIPs).
pub const SETTINGS_WIDTH_DIP: f32 = 920.0;
pub const SETTINGS_HEIGHT_DIP: f32 = 620.0;
/// Left category navigation sidebar width in DIPs.
pub const SIDEBAR_WIDTH_DIP: f32 = 218.0;
/// Top draggable title/breadcrumb bar height in DIPs.
pub const TITLEBAR_HEIGHT_DIP: f32 = 42.0;
/// Width of the top-right native close button (`×`).
pub const CLOSE_BTN_WIDTH_DIP: f32 = 46.0;

/// Simple DIP rectangle shared by layout, paint, and hit-testing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DipRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl DipRect {
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn xywh(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }

    pub fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }

    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }

    pub fn translated_y(self, dy: f32) -> Self {
        Self {
            left: self.left,
            top: self.top + dy,
            right: self.right,
            bottom: self.bottom + dy,
        }
    }
}

/// Top-level categories shown in the left Settings sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum SettingsCategory {
    #[default]
    General,
    Hotkeys,
    Features,
    OcrColor,
    Translate,
    DataAbout,
}

impl SettingsCategory {
    pub const ALL: [Self; 6] = [
        Self::General,
        Self::Hotkeys,
        Self::Features,
        Self::OcrColor,
        Self::Translate,
        Self::DataAbout,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Hotkeys => "Hotkeys",
            Self::Features => "Features",
            Self::OcrColor => "OCR & Color",
            Self::Translate => "Screen Translate",
            Self::DataAbout => "Data & About",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::General => "Theme, window style, and startup behavior",
            Self::Hotkeys => "Global launcher shortcut, Hyperkey, and command triggers",
            Self::Features => "Snippets, window management, and live file search",
            Self::OcrColor => "Pure-Rust neural PP-OCRv6 and screen color picker",
            Self::Translate => "In-place Lens translation and DPAPI-encrypted BYOK providers",
            Self::DataAbout => "Portable backups, welcome tour, and runtime info",
        }
    }
}

/// One configurable per-command global hotkey row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionHotkeyEntry {
    pub entry_id: String,
    pub label: String,
    pub shortcut: String,
}

/// Complete snapshot of all YAL settings rendered inside `SettingsWindow`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsSnapshot {
    // General
    pub system_dark: bool,
    pub theme_preset: ThemePreset,
    pub appearance: String,
    pub window_mode_compact: bool,
    pub pop_to_root: String,
    pub escape_behaviour: String,
    pub animations: bool,
    pub has_custom_position: bool,

    // Hotkeys
    pub launcher_hotkey: String,
    pub hyperkey_enabled: bool,
    pub action_hotkeys: Vec<ActionHotkeyEntry>,

    // Features
    pub snippets_auto_expand: bool,
    pub window_management: bool,
    pub file_search_enabled: bool,
    pub file_search_show: bool,

    // OCR & Color
    pub ocr_engine_neural: bool,
    pub ocr_engine_status: String,
    pub ocr_language: String,
    pub ocr_mode_smart: bool,
    pub color_format: String,

    // Screen Translate
    pub translate_target: String,
    pub translate_provider: String,
    pub translate_api_key_configured: bool,
    pub translate_openai_url: String,
    pub translate_openai_model: String,

    // About
    pub version: String,
}

impl Default for SettingsSnapshot {
    fn default() -> Self {
        Self {
            system_dark: true,
            theme_preset: ThemePreset::Auto,
            appearance: "System".to_string(),
            window_mode_compact: false,
            pop_to_root: "Immediately (0s)".to_string(),
            escape_behaviour: "Clear search, then hide".to_string(),
            animations: true,
            has_custom_position: false,
            launcher_hotkey: "Alt+Space".to_string(),
            hyperkey_enabled: false,
            action_hotkeys: Vec::new(),
            snippets_auto_expand: true,
            window_management: true,
            file_search_enabled: true,
            file_search_show: true,
            ocr_engine_neural: true,
            ocr_engine_status: "PP-OCRv6 (Ready)".to_string(),
            ocr_language: "Auto (System)".to_string(),
            ocr_mode_smart: true,
            color_format: "HEX".to_string(),
            translate_target: "English".to_string(),
            translate_provider: "Google (Free)".to_string(),
            translate_api_key_configured: false,
            translate_openai_url: "https://api.openai.com/v1".to_string(),
            translate_openai_model: "gpt-4o-mini".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

/// Which hotkey slot is currently capturing a live global shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsRecordingTarget {
    Launcher,
    Command { entry_id: String, label: String },
}

/// Events emitted by `SettingsWindow` back to the host app (`apps/yal`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsEvent {
    SetThemePreset(ThemePreset),
    SetAppearance(String),
    SetWindowModeCompact(bool),
    SetPopToRoot(String),
    CycleEscapeBehaviour,
    ToggleAnimations,
    ResetWindowPosition,

    SetLauncherPreset(String),
    StartHotkeyCapture(SettingsRecordingTarget),
    CancelHotkeyCapture,
    ClearCommandHotkey(String),
    ToggleHyperkey,

    ToggleSnippetsAutoExpand,
    ToggleWindowManagement,
    ToggleFileSearchEnabled,
    ToggleFileSearchShow,

    SetOcrEngineNeural(bool),
    CycleOcrLanguage,
    SetOcrModeSmart(bool),
    SetColorFormat(String),

    CycleTranslateTarget,
    SetTranslateProvider(String),
    SaveTranslateApiKey(String),
    ClearTranslateApiKey,
    SaveTranslateOpenAi { url: String, model: String },

    ExportBackup,
    ImportBackup,
    ReplayWelcomeGuide,
    Closed,
}

/// Host reply after handling a `SettingsEvent`.
#[derive(Clone, Debug)]
pub enum SettingsReply {
    None,
    Close,
    Update {
        snapshot: Box<SettingsSnapshot>,
        theme: Option<Box<Theme>>,
        toast: Option<(ToastKind, String)>,
        clear_recording: bool,
    },
}

/// Host callback type wired into `SettingsWindow::open`.
pub type SettingsCallback = Box<dyn Fn(SettingsEvent) -> SettingsReply>;

/// Interactive hit targets inside `SettingsWindow`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsHitTarget {
    CloseWindow,
    SidebarSearchFocus,
    InlineEditFocus(InlineEditSlotKind),
    SidebarCategory(SettingsCategory),
    ThemeCard(ThemePreset),
    WindowModeCard(bool),
    Action(SettingsEvent),
    /// Save button next to the inline DPAPI API key input (reads `EDIT` control text).
    SaveApiKeyButton,
    /// Save button next to the inline OpenAI Endpoint/Model inputs (reads `EDIT` text).
    SaveOpenAiButton,
}

/// Which inline native Win32 `EDIT` control occupies a positioned slot inside the canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineEditSlotKind {
    TranslateApiKey,
    OpenAiUrl,
    OpenAiModel,
}

/// Positioned native Win32 `EDIT` slot in content-space DIPs (scrolled with canvas).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineEditSlot {
    pub kind: InlineEditSlotKind,
    pub rect: DipRect,
    pub masked: bool,
}

/// Visual rendering instruction for a single control inside a settings row.
#[derive(Clone, Debug, PartialEq)]
pub enum ControlVisual {
    ToggleSwitch {
        rect: DipRect,
        on: bool,
        target: SettingsHitTarget,
    },
    Segmented {
        outer: DipRect,
        options: Vec<(String, DipRect, bool, SettingsHitTarget)>,
    },
    PillButton {
        rect: DipRect,
        label: String,
        primary: bool,
        destructive: bool,
        target: SettingsHitTarget,
    },
    HotkeyRecorder {
        keycap_rect: DipRect,
        shortcut: String,
        recording: bool,
        record_target: SettingsHitTarget,
        clear_rect: Option<DipRect>,
        clear_target: Option<SettingsHitTarget>,
    },
    Badge {
        rect: DipRect,
        label: String,
        positive: bool,
    },
}

/// A single row inside a grouped settings card (`fg@2.5%` surface).
#[derive(Clone, Debug)]
pub struct SettingsCardRow {
    pub rect: DipRect,
    pub title: String,
    pub subtitle: String,
    pub controls: Vec<ControlVisual>,
}

/// Special rich visual block rendered inside a settings card.
#[derive(Clone, Debug)]
pub enum SettingsBlock {
    SectionHeader {
        rect: DipRect,
        title: String,
    },
    CardFrame {
        rect: DipRect,
        rows: Vec<SettingsCardRow>,
    },
    ThemeSwatchGrid {
        card_rect: DipRect,
        cards: Vec<(ThemePreset, DipRect, bool)>,
    },
    WindowModeCards {
        card_rect: DipRect,
        compact_rect: DipRect,
        expanded_rect: DipRect,
        is_compact: bool,
    },
    InlineInputCard {
        card_rect: DipRect,
        rows: Vec<InlineInputRow>,
    },
    AboutCard {
        card_rect: DipRect,
        version: String,
    },
    EmptySearch {
        rect: DipRect,
        query: String,
    },
}

/// One row inside an inline-input settings card (DPAPI API key / OpenAI URL & Model).
#[derive(Clone, Debug)]
pub struct InlineInputRow {
    pub rect: DipRect,
    pub title: String,
    pub subtitle: String,
    pub status_badge: Option<(String, bool)>,
    pub edit_slot: InlineEditSlot,
    pub buttons: Vec<(String, DipRect, bool, bool, SettingsHitTarget)>,
}

/// Complete computed content layout (in content-space DIPs relative to viewport top).
#[derive(Clone, Debug, Default)]
pub struct ContentLayout {
    pub blocks: Vec<SettingsBlock>,
    pub hits: Vec<(DipRect, SettingsHitTarget)>,
    pub edit_slots: Vec<InlineEditSlot>,
    pub content_height: f32,
}

/// Mutable UI state for `SettingsWindow`.
#[derive(Clone, Debug)]
pub struct SettingsViewState {
    pub category: SettingsCategory,
    pub search_query: String,
    pub snapshot: SettingsSnapshot,
    pub scroll_offset: f32,
    pub hovered: Option<SettingsHitTarget>,
    pub scrollbar_hovered: bool,
    pub recording: Option<SettingsRecordingTarget>,
    pub toast: Option<(ToastKind, String)>,
}

impl SettingsViewState {
    pub fn new(snapshot: SettingsSnapshot) -> Self {
        Self {
            category: SettingsCategory::General,
            search_query: String::new(),
            snapshot,
            scroll_offset: 0.0,
            hovered: None,
            scrollbar_hovered: false,
            recording: None,
            toast: None,
        }
    }

    pub fn viewport_rect() -> DipRect {
        DipRect::new(
            SIDEBAR_WIDTH_DIP + 1.0,
            TITLEBAR_HEIGHT_DIP + 1.0,
            SETTINGS_WIDTH_DIP,
            SETTINGS_HEIGHT_DIP,
        )
    }

    pub fn close_btn_rect() -> DipRect {
        DipRect::new(
            SETTINGS_WIDTH_DIP - CLOSE_BTN_WIDTH_DIP,
            0.0,
            SETTINGS_WIDTH_DIP,
            TITLEBAR_HEIGHT_DIP,
        )
    }

    pub fn sidebar_search_rect() -> DipRect {
        DipRect::xywh(
            14.0,
            TITLEBAR_HEIGHT_DIP + 14.0,
            SIDEBAR_WIDTH_DIP - 28.0,
            32.0,
        )
    }

    fn sidebar_item_rects_array() -> [(SettingsCategory, DipRect); 6] {
        let start_y = TITLEBAR_HEIGHT_DIP + 60.0;
        let item_h = 34.0_f32;
        let gap = 3.0_f32;
        let w = SIDEBAR_WIDTH_DIP - 24.0;
        std::array::from_fn(|i| {
            let cat = SettingsCategory::ALL[i];
            let y = start_y + i as f32 * (item_h + gap);
            (cat, DipRect::xywh(12.0, y, w, item_h))
        })
    }

    pub fn sidebar_item_rects() -> Vec<(SettingsCategory, DipRect)> {
        Self::sidebar_item_rects_array().to_vec()
    }

    /// Build the exact content-pane layout for the active category (or global search query).
    pub fn build_content_layout(&self) -> ContentLayout {
        let vp = Self::viewport_rect();
        let pad_x = 24.0_f32;
        let content_x = vp.left + pad_x;
        let content_w = vp.width() - pad_x * 2.0 - 8.0; // leave 8px breathing room for overlay scrollbar
        let trimmed = self.search_query.trim();
        let q: std::borrow::Cow<'_, str> = if trimmed.is_empty()
            || (trimmed.is_ascii() && !trimmed.bytes().any(|b| b.is_ascii_uppercase()))
        {
            std::borrow::Cow::Borrowed(trimmed)
        } else {
            std::borrow::Cow::Owned(trimmed.to_ascii_lowercase())
        };
        let q_ref = q.as_ref();
        let q_is_ascii = q_ref.is_ascii();

        let mut out = ContentLayout {
            blocks: Vec::with_capacity(8),
            hits: Vec::with_capacity(24),
            edit_slots: Vec::new(),
            content_height: 0.0,
        };
        let mut y = 18.0_f32;

        let matches_query = |haystack: &str| -> bool {
            if q_ref.is_empty() {
                true
            } else if q_is_ascii {
                contains_ascii_ci(haystack, q_ref)
            } else {
                haystack.to_ascii_lowercase().contains(q_ref)
            }
        };

        let show_cat = |cat: SettingsCategory| -> bool { q_ref.is_empty() && self.category == cat };
        let searching = !q_ref.is_empty();

        // ---------------- 1. GENERAL ----------------
        if show_cat(SettingsCategory::General)
            || (searching && matches_query("theme preset obsidian porcelain nordic ember midnight rose mist glacier amber dusk color palette dark light appearance"))
        {
            push_section(&mut out, content_x, content_w, &mut y, "Theme Preset");
            let cols = 3usize;
            let gap = 10.0_f32;
            let inner_pad = 12.0_f32;
            let card_w = (content_w - inner_pad * 2.0 - gap * (cols as f32 - 1.0)) / cols as f32;
            let card_h = 68.0_f32;
            let rows_n = ThemePreset::ALL.len().div_ceil(cols);
            let grid_h = inner_pad * 2.0 + rows_n as f32 * card_h + (rows_n - 1) as f32 * gap;
            let card_rect = DipRect::xywh(content_x, y, content_w, grid_h);
            let mut cards = Vec::with_capacity(ThemePreset::ALL.len());
            for (idx, &preset) in ThemePreset::ALL.iter().enumerate() {
                let r = idx / cols;
                let c = idx % cols;
                let cx = content_x + inner_pad + c as f32 * (card_w + gap);
                let cy = y + inner_pad + r as f32 * (card_h + gap);
                let cr = DipRect::xywh(cx, cy, card_w, card_h);
                let active = self.snapshot.theme_preset == preset;
                cards.push((preset, cr, active));
                out.hits.push((cr, SettingsHitTarget::ThemeCard(preset)));
            }
            out.blocks.push(SettingsBlock::ThemeSwatchGrid { card_rect, cards });
            y += grid_h + 16.0;
        }

        if show_cat(SettingsCategory::General)
            || (searching && matches_query("window mode compact expanded search bar list"))
        {
            push_section(&mut out, content_x, content_w, &mut y, "Window Mode");
            let card_h = 118.0_f32;
            let card_rect = DipRect::xywh(content_x, y, content_w, card_h);
            let tile_w = 160.0_f32;
            let tile_h = 92.0_f32;
            let compact_rect = DipRect::xywh(content_x + 16.0, y + 13.0, tile_w, tile_h);
            let expanded_rect =
                DipRect::xywh(content_x + 16.0 + tile_w + 16.0, y + 13.0, tile_w, tile_h);
            out.hits
                .push((compact_rect, SettingsHitTarget::WindowModeCard(true)));
            out.hits
                .push((expanded_rect, SettingsHitTarget::WindowModeCard(false)));
            out.blocks.push(SettingsBlock::WindowModeCards {
                card_rect,
                compact_rect,
                expanded_rect,
                is_compact: self.snapshot.window_mode_compact,
            });
            y += card_h + 16.0;
        }

        // General behavior grouped card
        {
            let mut rows = Vec::new();
            if show_cat(SettingsCategory::General)
                || (searching && matches_query("appearance system dark light color mode"))
            {
                rows.push(RowSpec::Segmented {
                    title: "Appearance".to_string(),
                    subtitle: "Used when Theme Preset is set to Auto (System)".to_string(),
                    options: vec![
                        (
                            "System".into(),
                            SettingsEvent::SetAppearance("System".into()),
                        ),
                        ("Dark".into(), SettingsEvent::SetAppearance("Dark".into())),
                        ("Light".into(), SettingsEvent::SetAppearance("Light".into())),
                    ],
                    selected: self.snapshot.appearance.clone(),
                });
            }
            if show_cat(SettingsCategory::General)
                || (searching && matches_query("pop to root search reset timeout immediately"))
            {
                let cur = pop_to_root_short(&self.snapshot.pop_to_root);
                rows.push(RowSpec::Segmented {
                    title: "Pop to Root Search".to_string(),
                    subtitle: "Reset back to Root Search after hiding YAL".to_string(),
                    options: vec![
                        ("Now".into(), SettingsEvent::SetPopToRoot("0".into())),
                        ("30s".into(), SettingsEvent::SetPopToRoot("30".into())),
                        ("1m".into(), SettingsEvent::SetPopToRoot("60".into())),
                        ("5m".into(), SettingsEvent::SetPopToRoot("300".into())),
                        ("Never".into(), SettingsEvent::SetPopToRoot("never".into())),
                    ],
                    selected: cur.to_string(),
                });
            }
            if show_cat(SettingsCategory::General)
                || (searching && matches_query("escape key behaviour esc hide clear"))
            {
                rows.push(RowSpec::Pill {
                    title: "Escape Key".to_string(),
                    subtitle: "Action taken when pressing Esc inside the palette".to_string(),
                    label: self.snapshot.escape_behaviour.clone(),
                    primary: false,
                    destructive: false,
                    event: SettingsEvent::CycleEscapeBehaviour,
                });
            }
            if show_cat(SettingsCategory::General)
                || (searching && matches_query("animations motion transitions"))
            {
                rows.push(RowSpec::Toggle {
                    title: "Animations".to_string(),
                    subtitle: "Smooth motion and subtle visual transitions".to_string(),
                    on: self.snapshot.animations,
                    event: SettingsEvent::ToggleAnimations,
                });
            }
            if show_cat(SettingsCategory::General)
                || (searching && matches_query("window position reset center drag"))
            {
                rows.push(RowSpec::Pill {
                    title: "Window Position".to_string(),
                    subtitle: if self.snapshot.has_custom_position {
                        "Custom dragged position saved — click to re-center".to_string()
                    } else {
                        "Centered on the active monitor".to_string()
                    },
                    label: if self.snapshot.has_custom_position {
                        "Reset to Center".to_string()
                    } else {
                        "Centered".to_string()
                    },
                    primary: self.snapshot.has_custom_position,
                    destructive: false,
                    event: SettingsEvent::ResetWindowPosition,
                });
            }
            if !rows.is_empty() {
                push_section(&mut out, content_x, content_w, &mut y, "Behavior & Window");
                push_card(&mut out, content_x, content_w, &mut y, rows);
            }
        }

        // ---------------- 2. HOTKEYS ----------------
        {
            let mut rows = Vec::new();
            if show_cat(SettingsCategory::Hotkeys)
                || (searching
                    && matches_query("launcher hotkey shortcut record global alt+space ctrl+space"))
            {
                let is_rec = matches!(self.recording, Some(SettingsRecordingTarget::Launcher));
                rows.push(RowSpec::Hotkey {
                    title: "Launcher Hotkey".to_string(),
                    subtitle: "Click to record any key chord or double-tap modifier".to_string(),
                    shortcut: self.snapshot.launcher_hotkey.clone(),
                    recording: is_rec,
                    record_target: SettingsRecordingTarget::Launcher,
                    clear_entry_id: None,
                });
                rows.push(RowSpec::Segmented {
                    title: "Quick Presets".to_string(),
                    subtitle: "One-click built-in launcher activation shortcuts".to_string(),
                    options: vec![
                        (
                            "Alt+Space".into(),
                            SettingsEvent::SetLauncherPreset("Alt+Space".into()),
                        ),
                        (
                            "Ctrl+Space".into(),
                            SettingsEvent::SetLauncherPreset("Ctrl+Space".into()),
                        ),
                        (
                            "2× Ctrl".into(),
                            SettingsEvent::SetLauncherPreset("Double Ctrl".into()),
                        ),
                        (
                            "2× Alt".into(),
                            SettingsEvent::SetLauncherPreset("Double Alt".into()),
                        ),
                    ],
                    selected: match self.snapshot.launcher_hotkey.as_str() {
                        "Double Ctrl" => "2× Ctrl".to_string(),
                        "Double Alt" => "2× Alt".to_string(),
                        other => other.to_string(),
                    },
                });
            }
            if show_cat(SettingsCategory::Hotkeys)
                || (searching && matches_query("capslock hyperkey modifier"))
            {
                rows.push(RowSpec::Toggle {
                    title: "CapsLock Hyperkey".to_string(),
                    subtitle: "Hold CapsLock as Ctrl+Alt+Shift+Win for conflict-free shortcuts"
                        .to_string(),
                    on: self.snapshot.hyperkey_enabled,
                    event: SettingsEvent::ToggleHyperkey,
                });
            }
            if !rows.is_empty() {
                push_section(
                    &mut out,
                    content_x,
                    content_w,
                    &mut y,
                    "Global Launcher Hotkey",
                );
                push_card(&mut out, content_x, content_w, &mut y, rows);
            }
        }

        {
            let show_hotkeys = show_cat(SettingsCategory::Hotkeys);
            let mut rows = if show_hotkeys {
                Vec::with_capacity(self.snapshot.action_hotkeys.len())
            } else {
                Vec::new()
            };
            let q_has_space = searching && q_ref.as_bytes().contains(&b' ');
            let kw_match = searching && matches_query("hotkey shortcut");
            for entry in &self.snapshot.action_hotkeys {
                let matched = show_hotkeys
                    || (searching
                        && (kw_match
                            || matches_query(&entry.label)
                            || matches_query(&entry.shortcut)
                            || (q_has_space
                                && matches_query(&format!(
                                    "{} {} hotkey shortcut",
                                    entry.label, entry.shortcut
                                )))));
                if matched {
                    let is_rec = matches!(
                        &self.recording,
                        Some(SettingsRecordingTarget::Command { entry_id, .. })
                            if entry_id == &entry.entry_id
                    );
                    let has_key = !entry.shortcut.is_empty() && entry.shortcut != "Not Set";
                    rows.push(RowSpec::Hotkey {
                        title: entry.label.clone(),
                        subtitle: "Click shortcut badge to record · click × to clear".to_string(),
                        shortcut: entry.shortcut.clone(),
                        recording: is_rec,
                        record_target: SettingsRecordingTarget::Command {
                            entry_id: entry.entry_id.clone(),
                            label: entry.label.clone(),
                        },
                        clear_entry_id: if has_key {
                            Some(entry.entry_id.clone())
                        } else {
                            None
                        },
                    });
                }
            }
            if !rows.is_empty() {
                push_section(&mut out, content_x, content_w, &mut y, "Action Hotkeys");
                push_card(&mut out, content_x, content_w, &mut y, rows);
            }
        }

        // ---------------- 3. FEATURES ----------------
        {
            let mut rows = Vec::new();
            if show_cat(SettingsCategory::Features)
                || (searching && matches_query("auto-expand snippets keyword text expansion"))
            {
                rows.push(RowSpec::Toggle {
                    title: "Auto-Expand Snippets".to_string(),
                    subtitle: "Expand saved snippet keywords automatically as you type".to_string(),
                    on: self.snapshot.snippets_auto_expand,
                    event: SettingsEvent::ToggleSnippetsAutoExpand,
                });
            }
            if show_cat(SettingsCategory::Features)
                || (searching && matches_query("window management snap halves quarters maximize"))
            {
                rows.push(RowSpec::Toggle {
                    title: "Window Management".to_string(),
                    subtitle: "Include window snapping and display layout commands in Launcher"
                        .to_string(),
                    on: self.snapshot.window_management,
                    event: SettingsEvent::ToggleWindowManagement,
                });
            }
            if show_cat(SettingsCategory::Features)
                || (searching && matches_query("file search indexing background watcher folders"))
            {
                rows.push(RowSpec::Toggle {
                    title: "File Search Indexing".to_string(),
                    subtitle: "Index user project & document folders live in the background"
                        .to_string(),
                    on: self.snapshot.file_search_enabled,
                    event: SettingsEvent::ToggleFileSearchEnabled,
                });
            }
            if show_cat(SettingsCategory::Features)
                || (searching && matches_query("show files in launcher root search"))
            {
                rows.push(RowSpec::Toggle {
                    title: "Show Files in Launcher".to_string(),
                    subtitle: "Include indexed local files directly inside Root Search results"
                        .to_string(),
                    on: self.snapshot.file_search_show,
                    event: SettingsEvent::ToggleFileSearchShow,
                });
            }
            if !rows.is_empty() {
                push_section(&mut out, content_x, content_w, &mut y, "Core Modules");
                push_card(&mut out, content_x, content_w, &mut y, rows);
            }
        }

        // ---------------- 4. OCR & COLOR PICKER ----------------
        {
            let mut rows = Vec::new();
            if show_cat(SettingsCategory::OcrColor)
                || (searching
                    && matches_query("ocr engine pp-ocrv6 neural windows winrt text recognition"))
            {
                rows.push(RowSpec::Segmented {
                    title: "OCR Engine".to_string(),
                    subtitle: format!(
                        "Active: {} · Pure-Rust PP-OCRv6 Small (50 langs) or Windows WinRT",
                        self.snapshot.ocr_engine_status
                    ),
                    options: vec![
                        ("PP-OCRv6".into(), SettingsEvent::SetOcrEngineNeural(true)),
                        ("Windows".into(), SettingsEvent::SetOcrEngineNeural(false)),
                    ],
                    selected: if self.snapshot.ocr_engine_neural {
                        "PP-OCRv6".to_string()
                    } else {
                        "Windows".to_string()
                    },
                });
            }
            if show_cat(SettingsCategory::OcrColor)
                || (searching && matches_query("ocr formatting mode smart normcap raw line breaks"))
            {
                rows.push(RowSpec::Segmented {
                    title: "OCR Formatting Mode".to_string(),
                    subtitle: "Smart reflows wrapped paragraphs; Raw keeps exact line breaks"
                        .to_string(),
                    options: vec![
                        ("Smart".into(), SettingsEvent::SetOcrModeSmart(true)),
                        ("Raw".into(), SettingsEvent::SetOcrModeSmart(false)),
                    ],
                    selected: if self.snapshot.ocr_mode_smart {
                        "Smart".to_string()
                    } else {
                        "Raw".to_string()
                    },
                });
            }
            if show_cat(SettingsCategory::OcrColor)
                || (searching && matches_query("ocr language pack winrt auto system"))
            {
                rows.push(RowSpec::Pill {
                    title: "Windows OCR Language".to_string(),
                    subtitle: "Installed Windows OCR language pack used for WinRT fallback"
                        .to_string(),
                    label: self.snapshot.ocr_language.clone(),
                    primary: false,
                    destructive: false,
                    event: SettingsEvent::CycleOcrLanguage,
                });
            }
            if !rows.is_empty() {
                push_section(
                    &mut out,
                    content_x,
                    content_w,
                    &mut y,
                    "Text Recognition (OCR)",
                );
                push_card(&mut out, content_x, content_w, &mut y, rows);
            }
        }

        {
            let mut rows = Vec::new();
            if show_cat(SettingsCategory::OcrColor)
                || (searching && matches_query("color picker format hex rgb hsl oklch"))
            {
                rows.push(RowSpec::Segmented {
                    title: "Default Color Format".to_string(),
                    subtitle: "Notation copied automatically when picking colors from screen"
                        .to_string(),
                    options: vec![
                        ("HEX".into(), SettingsEvent::SetColorFormat("HEX".into())),
                        ("RGB".into(), SettingsEvent::SetColorFormat("RGB".into())),
                        ("HSL".into(), SettingsEvent::SetColorFormat("HSL".into())),
                        (
                            "OKLCH".into(),
                            SettingsEvent::SetColorFormat("OKLCH".into()),
                        ),
                    ],
                    selected: self.snapshot.color_format.clone(),
                });
            }
            if !rows.is_empty() {
                push_section(&mut out, content_x, content_w, &mut y, "Color Picker");
                push_card(&mut out, content_x, content_w, &mut y, rows);
            }
        }

        // ---------------- 5. SCREEN TRANSLATE ----------------
        {
            let mut rows = Vec::new();
            if show_cat(SettingsCategory::Translate)
                || (searching && matches_query("translate target language lens screen translation"))
            {
                rows.push(RowSpec::Pill {
                    title: "Target Language".to_string(),
                    subtitle: "Default Lens translation target (Tab switches live on overlay)"
                        .to_string(),
                    label: self.snapshot.translate_target.clone(),
                    primary: false,
                    destructive: false,
                    event: SettingsEvent::CycleTranslateTarget,
                });
            }
            if show_cat(SettingsCategory::Translate)
                || (searching && matches_query("translate provider google deepl openai ollama"))
            {
                let cur_prov = short_provider_label(&self.snapshot.translate_provider);
                rows.push(RowSpec::Segmented {
                    title: "Translation Provider".to_string(),
                    subtitle: "Google works free with zero setup; DeepL & OpenAI support BYOK"
                        .to_string(),
                    options: vec![
                        (
                            "Google".into(),
                            SettingsEvent::SetTranslateProvider("google".into()),
                        ),
                        (
                            "DeepL".into(),
                            SettingsEvent::SetTranslateProvider("deepl".into()),
                        ),
                        (
                            "OpenAI".into(),
                            SettingsEvent::SetTranslateProvider("openai".into()),
                        ),
                    ],
                    selected: cur_prov.to_string(),
                });
            }
            if !rows.is_empty() {
                push_section(
                    &mut out,
                    content_x,
                    content_w,
                    &mut y,
                    "Screen Translate (Lens)",
                );
                push_card(&mut out, content_x, content_w, &mut y, rows);
            }
        }

        let is_deepl = self.snapshot.translate_provider.contains("DeepL");
        let is_openai = self.snapshot.translate_provider.contains("OpenAI");
        if (is_deepl || is_openai)
            && (show_cat(SettingsCategory::Translate)
                || (searching && matches_query("api key dpapi deepl openai endpoint url model")))
        {
            push_section(
                &mut out,
                content_x,
                content_w,
                &mut y,
                "Credentials & Endpoint (Windows DPAPI)",
            );
            let mut input_rows = Vec::new();
            let mut card_y = y;

            // Row 1: Masked API Key input + Save + Clear
            let key_row_h = 84.0_f32;
            let key_row_rect = DipRect::xywh(content_x, card_y, content_w, key_row_h);
            let btn_h = 28.0_f32;
            let input_y = card_y + 44.0;
            let clear_w = 64.0_f32;
            let save_w = 78.0_f32;
            let clear_rect = DipRect::xywh(
                content_x + content_w - 14.0 - clear_w,
                input_y,
                clear_w,
                btn_h,
            );
            let save_rect = DipRect::xywh(clear_rect.left - 8.0 - save_w, input_y, save_w, btn_h);
            let edit_rect = DipRect::new(
                content_x + 14.0,
                input_y,
                (save_rect.left - 10.0).max(content_x + 120.0),
                input_y + btn_h,
            );
            let slot = InlineEditSlot {
                kind: InlineEditSlotKind::TranslateApiKey,
                rect: edit_rect,
                masked: true,
            };
            out.edit_slots.push(slot);
            out.hits
                .push((save_rect, SettingsHitTarget::SaveApiKeyButton));
            out.hits.push((
                clear_rect,
                SettingsHitTarget::Action(SettingsEvent::ClearTranslateApiKey),
            ));
            input_rows.push(InlineInputRow {
                rect: key_row_rect,
                title: if is_deepl {
                    "DeepL API Key".to_string()
                } else {
                    "OpenAI-Compatible API Key".to_string()
                },
                subtitle: "Encrypted per-user via Windows DPAPI (never written to settings.json or backups)"
                    .to_string(),
                status_badge: Some((
                    if self.snapshot.translate_api_key_configured {
                        "Configured (DPAPI)".to_string()
                    } else {
                        "Not Set".to_string()
                    },
                    self.snapshot.translate_api_key_configured,
                )),
                edit_slot: slot,
                buttons: vec![
                    (
                        "Save Key".to_string(),
                        save_rect,
                        true,
                        false,
                        SettingsHitTarget::SaveApiKeyButton,
                    ),
                    (
                        "Clear".to_string(),
                        clear_rect,
                        false,
                        true,
                        SettingsHitTarget::Action(SettingsEvent::ClearTranslateApiKey),
                    ),
                ],
            });
            card_y += key_row_h;

            if is_openai {
                // Row 2: Endpoint URL
                let url_row_h = 78.0_f32;
                let url_row_rect = DipRect::xywh(content_x, card_y, content_w, url_row_h);
                let url_input_y = card_y + 40.0;
                let url_edit_rect = DipRect::new(
                    content_x + 14.0,
                    url_input_y,
                    content_x + content_w - 14.0,
                    url_input_y + btn_h,
                );
                let url_slot = InlineEditSlot {
                    kind: InlineEditSlotKind::OpenAiUrl,
                    rect: url_edit_rect,
                    masked: false,
                };
                out.edit_slots.push(url_slot);
                input_rows.push(InlineInputRow {
                    rect: url_row_rect,
                    title: "Endpoint Base URL".to_string(),
                    subtitle:
                        "HTTPS API endpoint or local loopback (e.g. http://127.0.0.1:11434/v1)"
                            .to_string(),
                    status_badge: None,
                    edit_slot: url_slot,
                    buttons: Vec::new(),
                });
                card_y += url_row_h;

                // Row 3: Model + Save Endpoint button
                let model_row_h = 80.0_f32;
                let model_row_rect = DipRect::xywh(content_x, card_y, content_w, model_row_h);
                let model_input_y = card_y + 40.0;
                let save_ep_w = 116.0_f32;
                let save_ep_rect = DipRect::xywh(
                    content_x + content_w - 14.0 - save_ep_w,
                    model_input_y,
                    save_ep_w,
                    btn_h,
                );
                let model_edit_rect = DipRect::new(
                    content_x + 14.0,
                    model_input_y,
                    (save_ep_rect.left - 10.0).max(content_x + 120.0),
                    model_input_y + btn_h,
                );
                let model_slot = InlineEditSlot {
                    kind: InlineEditSlotKind::OpenAiModel,
                    rect: model_edit_rect,
                    masked: false,
                };
                out.edit_slots.push(model_slot);
                out.hits
                    .push((save_ep_rect, SettingsHitTarget::SaveOpenAiButton));
                input_rows.push(InlineInputRow {
                    rect: model_row_rect,
                    title: "Model Name".to_string(),
                    subtitle: "Chat-completions model identifier (e.g. gpt-4o-mini, llama3.2)"
                        .to_string(),
                    status_badge: None,
                    edit_slot: model_slot,
                    buttons: vec![(
                        "Save Endpoint".to_string(),
                        save_ep_rect,
                        true,
                        false,
                        SettingsHitTarget::SaveOpenAiButton,
                    )],
                });
                card_y += model_row_h;
            }

            let card_rect = DipRect::new(content_x, y, content_x + content_w, card_y);
            out.blocks.push(SettingsBlock::InlineInputCard {
                card_rect,
                rows: input_rows,
            });
            y = card_y + 16.0;
        }

        // ---------------- 6. DATA & ABOUT ----------------
        {
            let mut rows = Vec::new();
            if show_cat(SettingsCategory::DataAbout)
                || (searching && matches_query("export backup settings data archive"))
            {
                rows.push(RowSpec::Pill {
                    title: "Export Backup".to_string(),
                    subtitle:
                        "Save settings, snippets, quicklinks, and notes (excludes DPAPI secrets)"
                            .to_string(),
                    label: "Export…".to_string(),
                    primary: false,
                    destructive: false,
                    event: SettingsEvent::ExportBackup,
                });
            }
            if show_cat(SettingsCategory::DataAbout)
                || (searching && matches_query("import backup restore settings data"))
            {
                rows.push(RowSpec::Pill {
                    title: "Import Backup".to_string(),
                    subtitle: "Restore a previously exported YAL backup file".to_string(),
                    label: "Import…".to_string(),
                    primary: false,
                    destructive: false,
                    event: SettingsEvent::ImportBackup,
                });
            }
            if show_cat(SettingsCategory::DataAbout)
                || (searching && matches_query("welcome guide onboarding tour setup"))
            {
                rows.push(RowSpec::Pill {
                    title: "Welcome Guide".to_string(),
                    subtitle: "Replay the 5-step interactive setup and shortcut tour".to_string(),
                    label: "Open Guide".to_string(),
                    primary: false,
                    destructive: false,
                    event: SettingsEvent::ReplayWelcomeGuide,
                });
            }
            if !rows.is_empty() {
                push_section(
                    &mut out,
                    content_x,
                    content_w,
                    &mut y,
                    "Backup & Onboarding",
                );
                push_card(&mut out, content_x, content_w, &mut y, rows);
            }
        }

        if show_cat(SettingsCategory::DataAbout)
            || (searching && matches_query("about yal version rust direct2d"))
        {
            push_section(&mut out, content_x, content_w, &mut y, "About YAL");
            let card_h = 86.0_f32;
            let card_rect = DipRect::xywh(content_x, y, content_w, card_h);
            out.blocks.push(SettingsBlock::AboutCard {
                card_rect,
                version: self.snapshot.version.clone(),
            });
            y += card_h + 16.0;
        }

        if out.blocks.is_empty() && searching {
            out.blocks.push(SettingsBlock::EmptySearch {
                rect: DipRect::xywh(content_x, 72.0, content_w, 96.0),
                query: self.search_query.clone(),
            });
            y = 180.0;
        }

        out.content_height = (y + 12.0).max(vp.height());
        out
    }

    pub fn max_scroll(&self, layout: &ContentLayout) -> f32 {
        (layout.content_height - Self::viewport_rect().height()).max(0.0)
    }

    pub fn clamp_scroll(&mut self, layout: &ContentLayout) {
        let max_scroll = self.max_scroll(layout);
        self.scroll_offset = if self.scroll_offset.is_nan() {
            0.0
        } else {
            self.scroll_offset.clamp(0.0, max_scroll)
        };
    }

    /// Hit-test a window-relative DIP coordinate against close button, sidebar, and scrolled content.
    pub fn hit_test(&self, x: f32, y: f32, layout: &ContentLayout) -> Option<SettingsHitTarget> {
        if Self::close_btn_rect().contains(x, y) {
            return Some(SettingsHitTarget::CloseWindow);
        }
        if Self::sidebar_search_rect().contains(x, y) {
            return Some(SettingsHitTarget::SidebarSearchFocus);
        }
        for (cat, rect) in Self::sidebar_item_rects_array() {
            if rect.contains(x, y) {
                return Some(SettingsHitTarget::SidebarCategory(cat));
            }
        }
        let vp = Self::viewport_rect();
        if vp.contains(x, y) {
            let content_y = (y - vp.top) + self.scroll_offset;
            for (rect, target) in &layout.hits {
                if rect.contains(x, content_y) {
                    return Some(target.clone());
                }
            }
            for slot in &layout.edit_slots {
                if slot.rect.contains(x, content_y) {
                    return Some(SettingsHitTarget::InlineEditFocus(slot.kind));
                }
            }
        }
        None
    }
}

enum RowSpec {
    Toggle {
        title: String,
        subtitle: String,
        on: bool,
        event: SettingsEvent,
    },
    Segmented {
        title: String,
        subtitle: String,
        options: Vec<(String, SettingsEvent)>,
        selected: String,
    },
    Pill {
        title: String,
        subtitle: String,
        label: String,
        primary: bool,
        destructive: bool,
        event: SettingsEvent,
    },
    Hotkey {
        title: String,
        subtitle: String,
        shortcut: String,
        recording: bool,
        record_target: SettingsRecordingTarget,
        clear_entry_id: Option<String>,
    },
}

fn push_section(out: &mut ContentLayout, x: f32, w: f32, y: &mut f32, title: &str) {
    let rect = DipRect::xywh(x + 4.0, *y, w - 4.0, 22.0);
    out.blocks.push(SettingsBlock::SectionHeader {
        rect,
        title: title.to_string(),
    });
    *y += 26.0;
}

fn push_card(out: &mut ContentLayout, x: f32, w: f32, y: &mut f32, specs: Vec<RowSpec>) {
    let row_h = 56.0_f32;
    let card_top = *y;
    let mut rows = Vec::with_capacity(specs.len());

    for (idx, spec) in specs.into_iter().enumerate() {
        let ry = card_top + idx as f32 * row_h;
        let row_rect = DipRect::xywh(x, ry, w, row_h);
        let right_edge = x + w - 14.0;
        let mid_y = ry + row_h * 0.5;

        match spec {
            RowSpec::Toggle {
                title,
                subtitle,
                on,
                event,
            } => {
                let sw_rect = DipRect::xywh(right_edge - 30.0, mid_y - 8.5, 30.0, 17.0);
                // Make a comfortable 44×28 hit zone around the switch.
                let hit_rect = DipRect::xywh(right_edge - 42.0, mid_y - 14.0, 44.0, 28.0);
                let target = SettingsHitTarget::Action(event);
                out.hits.push((hit_rect, target.clone()));
                rows.push(SettingsCardRow {
                    rect: row_rect,
                    title,
                    subtitle,
                    controls: vec![ControlVisual::ToggleSwitch {
                        rect: sw_rect,
                        on,
                        target,
                    }],
                });
            }
            RowSpec::Segmented {
                title,
                subtitle,
                options,
                selected,
            } => {
                let seg_h = 26.0_f32;
                let outer_pad = 3.0_f32;
                let mut total_w = outer_pad * 2.0 + (options.len().saturating_sub(1) as f32 * 2.0);
                for (lbl, _) in &options {
                    total_w += (lbl.chars().count() as f32 * 6.8 + 16.0).clamp(44.0, 112.0);
                }
                let outer = DipRect::xywh(
                    right_edge - total_w,
                    mid_y - (seg_h + 6.0) * 0.5,
                    total_w,
                    seg_h + 6.0,
                );
                let mut cx = outer.left + outer_pad;
                let mut built = Vec::with_capacity(options.len());
                for (lbl, ev) in options {
                    let sw = (lbl.chars().count() as f32 * 6.8 + 16.0).clamp(44.0, 112.0);
                    let sr = DipRect::xywh(cx, outer.top + outer_pad, sw, seg_h);
                    let is_sel = lbl.eq_ignore_ascii_case(&selected);
                    let target = SettingsHitTarget::Action(ev);
                    out.hits.push((sr, target.clone()));
                    built.push((lbl, sr, is_sel, target));
                    cx += sw + 2.0;
                }
                rows.push(SettingsCardRow {
                    rect: row_rect,
                    title,
                    subtitle,
                    controls: vec![ControlVisual::Segmented {
                        outer,
                        options: built,
                    }],
                });
            }
            RowSpec::Pill {
                title,
                subtitle,
                label,
                primary,
                destructive,
                event,
            } => {
                let pill_w = (label.chars().count() as f32 * 6.9 + 24.0).clamp(76.0, 210.0);
                let pill_h = 28.0_f32;
                let pr = DipRect::xywh(right_edge - pill_w, mid_y - pill_h * 0.5, pill_w, pill_h);
                let target = SettingsHitTarget::Action(event);
                out.hits.push((pr, target.clone()));
                rows.push(SettingsCardRow {
                    rect: row_rect,
                    title,
                    subtitle,
                    controls: vec![ControlVisual::PillButton {
                        rect: pr,
                        label,
                        primary,
                        destructive,
                        target,
                    }],
                });
            }
            RowSpec::Hotkey {
                title,
                subtitle,
                shortcut,
                recording,
                record_target,
                clear_entry_id,
            } => {
                let mut cur_r = right_edge;
                let mut clear_rect = None;
                let mut clear_target = None;
                if let Some(entry_id) = clear_entry_id {
                    let cr = DipRect::xywh(cur_r - 24.0, mid_y - 12.0, 24.0, 24.0);
                    let ct = SettingsHitTarget::Action(SettingsEvent::ClearCommandHotkey(entry_id));
                    out.hits.push((cr, ct.clone()));
                    clear_rect = Some(cr);
                    clear_target = Some(ct);
                    cur_r = cr.left - 8.0;
                }
                let display = if recording {
                    "● Press shortcut…".to_string()
                } else if shortcut.is_empty() {
                    "Not Set".to_string()
                } else {
                    shortcut
                };
                let rec_w = (display.chars().count() as f32 * 7.2 + 28.0).clamp(88.0, 178.0);
                let rec_rect = DipRect::xywh(cur_r - rec_w, mid_y - 14.0, rec_w, 28.0);
                let rec_target = if recording {
                    SettingsHitTarget::Action(SettingsEvent::CancelHotkeyCapture)
                } else {
                    SettingsHitTarget::Action(SettingsEvent::StartHotkeyCapture(record_target))
                };
                out.hits.push((rec_rect, rec_target.clone()));
                rows.push(SettingsCardRow {
                    rect: row_rect,
                    title,
                    subtitle,
                    controls: vec![ControlVisual::HotkeyRecorder {
                        keycap_rect: rec_rect,
                        shortcut: display,
                        recording,
                        record_target: rec_target,
                        clear_rect,
                        clear_target,
                    }],
                });
            }
        }
    }

    let card_h = rows.len() as f32 * row_h;
    out.blocks.push(SettingsBlock::CardFrame {
        rect: DipRect::xywh(x, card_top, w, card_h),
        rows,
    });
    *y = card_top + card_h + 16.0;
}

/// Zero-allocation ASCII case-insensitive substring match (`needle_lower` must be lowercase ASCII).
#[inline]
fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let nb = needle_lower.as_bytes();
    if nb.is_empty() {
        return true;
    }
    let hb = haystack.as_bytes();
    if nb.len() > hb.len() {
        return false;
    }
    let first = nb[0];
    let rest = &nb[1..];
    let end = hb.len() - nb.len();
    let mut i = 0;
    while i <= end {
        if hb[i].to_ascii_lowercase() == first {
            let mut j = 0;
            let mut matched = true;
            while j < rest.len() {
                if hb[i + 1 + j].to_ascii_lowercase() != rest[j] {
                    matched = false;
                    break;
                }
                j += 1;
            }
            if matched {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn pop_to_root_short(label: &str) -> &'static str {
    let t = label.trim();
    let b = t.as_bytes();
    if b.len() >= 3 && b[..3].eq_ignore_ascii_case(b"imm") || t == "0" {
        "Now"
    } else if b.starts_with(b"30") {
        "30s"
    } else if b.starts_with(b"1 ") || t == "60" {
        "1m"
    } else if b.starts_with(b"5 ") || t == "300" {
        "5m"
    } else {
        "Never"
    }
}

fn short_provider_label(label: &str) -> &'static str {
    if label.contains("DeepL") {
        "DeepL"
    } else if label.contains("OpenAI") {
        "OpenAI"
    } else {
        "Google"
    }
}
