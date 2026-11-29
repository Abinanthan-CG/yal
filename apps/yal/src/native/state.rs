//! Shared native palette constants, runtime state (`Shown`, `Mode`), bounded `IconCache`,
//! clipboard thumbnail lookup, and hotkey capture helpers.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use tc_clipboard::{ClipboardItem, ItemKind};
use tc_palette::FileType;
use tc_platform::Settings;
use tc_platform_win::window_control::WindowInfo;
use tc_platform_win::{HotkeyTrigger, WindowsSettings};
use tc_snippets::StoredSnippet;
use tc_ui::{GridCell, IconBitmap, PaletteHandle, PaletteReply, ToastKind, ToastModel};

use crate::features::{
    CalcHistoryEntry, ClipboardViewFilter, ColorHistoryEntry, FeatureStores, NoteItem, Quicklink,
};
use crate::hotkeys::{self, HotkeyController};
use crate::launcher::{filter_directory_entries, LauncherState, ResultRow};
use crate::onboarding::OnboardingBridge;
use crate::palette::{PaletteState, SettingRow};
use crate::screens::{
    downsample_rgba_premultiplied, downsample_square_cover_premultiplied, NoteDraft,
    QuicklinkDraft, SnippetDraft,
};
use crate::tools::{OcrPreviewState, ToolsBridge};

use super::render_model::rebuild_current_model;

/// Cross-thread command code asking the native palette to open Settings.
pub const COMMAND_OPEN_SETTINGS: u32 = 1;
/// Cross-thread command code asking the palette to re-show with a pending status banner.
pub(super) const COMMAND_SHOW_STATUS: u32 = 2;
/// Cross-thread command code fired when live hotkey capture finishes.
pub const COMMAND_HOTKEY_CAPTURED: u32 = 3;
/// Cross-thread command code fired when a per-command global hotkey opens a palette screen.
pub const COMMAND_DISPATCH_HOTKEY: u32 = 4;

/// Setting key storing the launcher's legacy global hotkey in `settings.json`.
pub const KEY_LAUNCHER_HOTKEY: &str = hotkeys::KEY_LEGACY_LAUNCHER_HOTKEY;
/// Virtual action key in Settings for launching live hotkey recording.
pub(super) const KEY_RECORD_LAUNCHER_HOTKEY: &str = "hotkey.launcher.record";
/// Prefix for virtual action keys in Settings that record a built-in command hotkey.
pub(super) const KEY_RECORD_CMD_HOTKEY_PREFIX: &str = "hotkey.record.cmd.";
/// Persisted custom dragged palette X coordinate (physical screen pixels).
pub(super) const KEY_POSITION_X: &str = "palette.positionX";
/// Persisted custom dragged palette Y coordinate (physical screen pixels).
pub(super) const KEY_POSITION_Y: &str = "palette.positionY";
/// Virtual action key in Settings to reset custom dragged position back to center.
pub(super) const KEY_RESET_WINDOW_POSITION: &str = "palette.resetPosition";
/// Setting key toggling Window Management commands in the launcher (default: ON).
pub const KEY_WINDOW_MANAGEMENT_ENABLED: &str = "windowManagement.enabled";
/// Setting key storing the Pop-to-Root timer policy (`0`, `30`, `60`, `300`, `never`).
pub const KEY_POP_TO_ROOT_SECS: &str = "palette.popToRootSecs";

/// Header badge displayed while recording a global hotkey.
pub(super) const RECORDING_HOTKEY_BADGE: &str = "● Recording…";

/// Maximum number of decoded clipboard image thumbnails cached in memory.
pub(super) const CLIPBOARD_THUMB_CACHE_CAPACITY: usize = 48;

/// Prefix for an inline or root-search snippet row.
pub const INLINE_SNIPPET_PREFIX: &str = "snippet-inline:";
pub(super) const SNIPPET_SECTION: &str = "Snippets";

/// Prefix for a root-search quicklink row.
pub const ROOT_QUICKLINK_PREFIX: &str = "quicklink:";
pub(super) const QUICKLINK_SECTION: &str = "Quicklinks";

/// Built-in hotkey presets cycled in the native Settings pane.
pub(super) const HOTKEY_PRESETS: [&str; 4] =
    ["Alt+Space", "Ctrl+Space", "Double Ctrl", "Double Alt"];

/// The section an application belongs to.
pub(super) const APPLICATIONS: &str = "Applications";

/// Pop-to-Root reset timeout policy cycled in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopToRootPolicy {
    Immediately,
    AfterSecs(u64),
    Never,
}

impl PopToRootPolicy {
    /// Default reset timeout: return immediately to Root Search when reopened after closing.
    pub const DEFAULT: PopToRootPolicy = PopToRootPolicy::Immediately;

    /// Parse stored value from `settings.json` (defaults to 1 minute).
    pub fn parse(raw: Option<&str>) -> Self {
        let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
            return Self::DEFAULT;
        };
        let lower = value.to_ascii_lowercase();
        match lower.as_str() {
            "0" | "immediately" | "immediately (0s)" => Self::Immediately,
            "30" | "30 seconds" => Self::AfterSecs(30),
            "60" | "1 minute" | "60 seconds" => Self::AfterSecs(60),
            "300" | "5 minutes" => Self::AfterSecs(300),
            "never" => Self::Never,
            other => {
                let digits = other
                    .strip_suffix(" seconds")
                    .or_else(|| other.strip_suffix(" second"))
                    .unwrap_or(other);
                match digits.parse::<u64>() {
                    Ok(0) => Self::Immediately,
                    Ok(secs) => Self::AfterSecs(secs),
                    Err(_) => Self::DEFAULT,
                }
            }
        }
    }

    /// Human-readable label shown in the Settings screen.
    pub fn label(self) -> &'static str {
        match self {
            Self::Immediately => "Immediately (0s)",
            Self::AfterSecs(30) => "30 seconds",
            Self::AfterSecs(60) => "1 minute",
            Self::AfterSecs(300) => "5 minutes",
            Self::AfterSecs(_) => "1 minute",
            Self::Never => "Never",
        }
    }

    /// Canonical value written to `settings.json`.
    pub fn stored_value(self) -> &'static str {
        match self {
            Self::Immediately => "0",
            Self::AfterSecs(30) => "30",
            Self::AfterSecs(60) => "60",
            Self::AfterSecs(300) => "300",
            Self::AfterSecs(_) => "60",
            Self::Never => "never",
        }
    }

    /// Cycle cleanly through all five presets.
    pub fn next(self) -> Self {
        match self {
            Self::Immediately => Self::AfterSecs(30),
            Self::AfterSecs(30) => Self::AfterSecs(60),
            Self::AfterSecs(60) => Self::AfterSecs(300),
            Self::AfterSecs(300) => Self::Never,
            Self::Never => Self::Immediately,
            Self::AfterSecs(_) => Self::AfterSecs(60),
        }
    }

    /// Whether the palette should automatically pop back to Root Search on `Shown`.
    pub fn should_reset(self, last_dismissed_at: Option<Instant>, now: Instant) -> bool {
        match self {
            Self::Immediately => true,
            Self::AfterSecs(secs) => last_dismissed_at
                .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(secs)),
            Self::Never => false,
        }
    }
}

/// Application context shared with the native Direct2D palette.
pub struct NativeContext {
    pub palette: Arc<PaletteState>,
    pub settings: Arc<WindowsSettings>,
    pub features: Arc<FeatureStores>,
    pub hotkeys: Arc<HotkeyController>,
    pub pending_hotkey_command: Arc<Mutex<Option<String>>>,
    pub tools: Arc<ToolsBridge>,
    pub onboarding: Arc<OnboardingBridge>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum RecordingTarget {
    Launcher,
    Command { entry_id: String, title: String },
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum CapturedHotkeyEvent {
    Trigger(HotkeyTrigger),
    Cancelled,
}

#[derive(Default, PartialEq, Eq, Clone)]
pub(super) enum Mode {
    #[default]
    Launcher,
    Clipboard,
    EditClipboard {
        item: ClipboardItem,
        previous_query: String,
        previous_selected: usize,
    },
    Emoji,
    Snippets,
    CreateSnippet(SnippetDraft),
    Notes,
    CreateNote(NoteDraft),
    Quicklinks,
    QuicklinkArg {
        link: Quicklink,
        from_launcher: bool,
        previous_query: String,
    },
    SetAlias {
        entry_id: String,
        title: String,
        current_alias: Option<String>,
        previous_query: String,
    },
    CreateQuicklink(QuicklinkDraft),
    RunShell,
    Status,
    Files,
    SwitchWindows,
    CalcHistory,
    ColorHistory,
    OcrPreview,
    Settings,
}

/// Upper bound for decoded app/shell icon RGBA bitmaps kept resident in RAM.
pub(super) const MAX_ICON_CACHE_ENTRIES: usize = 256;

/// Unified bounded cache for asynchronously decoded Windows app/file icons.
/// Keeping `entries` and `queued` under the same lock guarantees eviction clears
/// both atomically so neither structure can grow unboundedly over long sessions.
#[derive(Default)]
pub(super) struct IconCache {
    pub(super) entries: HashMap<String, Option<Arc<IconBitmap>>>,
    pub(super) queued: HashSet<String>,
}

impl IconCache {
    pub(super) fn clear_if_full(&mut self) {
        if self.entries.len() >= MAX_ICON_CACHE_ENTRIES {
            self.entries.clear();
            self.queued.clear();
        }
    }
}

pub(super) struct Shown {
    pub(super) mode: Mode,
    pub(super) visible: bool,
    pub(super) query: String,
    pub(super) selected: usize,
    pub(super) show_detail: bool,
    pub(super) show_hidden_files: bool,
    pub(super) action_menu_open: bool,
    pub(super) compact_expanded: bool,
    pub(super) last_dismissed_at: Option<Instant>,
    pub(super) recording_hotkey: Option<RecordingTarget>,
    pub(super) captured_hotkey: Arc<Mutex<Option<CapturedHotkeyEvent>>>,
    pub(super) rows: Vec<ResultRow>,
    pub(super) clipboard_items: Vec<ClipboardItem>,
    pub(super) clipboard_filter: ClipboardViewFilter,
    pub(super) clipboard_thumbs: HashMap<String, (u32, u32, Arc<IconBitmap>, Arc<IconBitmap>)>,
    pub(super) emoji_cells: Vec<GridCell>,
    pub(super) snippets: Vec<StoredSnippet>,
    pub(super) notes: Vec<NoteItem>,
    pub(super) quicklinks: Vec<Quicklink>,
    pub(super) last_shell_output: Option<String>,
    pub(super) pending_status: Option<(String, String, String, bool)>,
    pub(super) file_rows: Vec<ResultRow>,
    pub(super) file_filter: FileType,
    pub(super) file_dir: Option<PathBuf>,
    pub(super) file_dir_cache: Option<(PathBuf, bool, Instant, Vec<tc_files::index::Entry>)>,
    pub(super) windows: Vec<WindowInfo>,
    pub(super) calc_live: Option<ResultRow>,
    pub(super) calc_entries: Vec<CalcHistoryEntry>,
    pub(super) color_entries: Vec<ColorHistoryEntry>,
    pub(super) ocr_preview: Option<OcrPreviewState>,
    pub(super) settings_rows: Vec<SettingRow>,
    pub(super) icons: Arc<Mutex<IconCache>>,
    pub(super) icon_tx: Option<mpsc::Sender<String>>,
}

impl Shown {
    pub(super) fn new(icons: Arc<Mutex<IconCache>>, icon_tx: mpsc::Sender<String>) -> Self {
        Self {
            mode: Mode::Launcher,
            visible: false,
            query: String::new(),
            selected: 0,
            show_detail: true,
            show_hidden_files: false,
            action_menu_open: false,
            compact_expanded: false,
            last_dismissed_at: None,
            recording_hotkey: None,
            captured_hotkey: Arc::new(Mutex::new(None)),
            rows: Vec::new(),
            clipboard_items: Vec::new(),
            clipboard_filter: ClipboardViewFilter::All,
            clipboard_thumbs: HashMap::new(),
            emoji_cells: Vec::new(),
            snippets: Vec::new(),
            notes: Vec::new(),
            quicklinks: Vec::new(),
            last_shell_output: None,
            pending_status: None,
            file_rows: Vec::new(),
            file_filter: FileType::All,
            file_dir: None,
            file_dir_cache: None,
            windows: Vec::new(),
            calc_live: None,
            calc_entries: Vec::new(),
            color_entries: Vec::new(),
            ocr_preview: None,
            settings_rows: Vec::new(),
            icons,
            icon_tx: Some(icon_tx),
        }
    }

    /// Filter the active File Search view (indexed search or drilled folder)
    /// without re-reading `std::fs::read_dir` on every keystroke.
    pub(super) fn filtered_file_rows(
        &mut self,
        launcher: &LauncherState,
        query: &str,
    ) -> Vec<ResultRow> {
        let filter = self.file_filter;
        let show_hidden = self.show_hidden_files;
        if let Some(dir) = self.file_dir.as_deref() {
            let cache_hit =
                self.file_dir_cache
                    .as_ref()
                    .is_some_and(|(cached_dir, cached_hidden, _, _)| {
                        cached_dir == dir && *cached_hidden == show_hidden
                    });
            if !cache_hit {
                let entries = tc_files::list_directory(dir, show_hidden);
                self.file_dir_cache =
                    Some((dir.to_path_buf(), show_hidden, Instant::now(), entries));
            }
            let entries = self
                .file_dir_cache
                .as_ref()
                .map(|(_, _, _, e)| e.as_slice())
                .unwrap_or(&[]);
            return filter_directory_entries(entries, query, filter);
        }
        let mut rows = launcher.file_screen_rows(query, filter);
        if !show_hidden {
            rows.retain(|r| !r.name.starts_with('.'));
        }
        rows
    }

    /// Drop the cached directory listing if it is older than `ttl`, avoiding
    /// repeated `read_dir` calls when background icon loads trigger `Refresh`.
    pub(super) fn invalidate_file_dir_cache_if_stale(&mut self, ttl: Duration) {
        if let Some((_, _, loaded_at, _)) = self.file_dir_cache.as_ref() {
            if loaded_at.elapsed() >= ttl {
                self.file_dir_cache = None;
            }
        }
    }

    /// Non-blocking O(1) cache lookup. If an icon is not yet decoded, queues it
    /// to the background `yal-icons` worker so the UI thread never stalls.
    /// Takes `&self` (interior-mutable `IconCache`) so callers can borrow other
    /// `Shown` slices (`rows`, `file_rows`, `clipboard_items`) without cloning.
    pub(super) fn lookup_or_queue_icon(&self, target: &str) -> Option<Arc<IconBitmap>> {
        lookup_or_queue_icon_in(&self.icons, self.icon_tx.as_ref(), target)
    }
}

pub(super) fn lookup_or_queue_icon_in(
    icons: &Mutex<IconCache>,
    icon_tx: Option<&mpsc::Sender<String>>,
    target: &str,
) -> Option<Arc<IconBitmap>> {
    if target.trim().is_empty() {
        return None;
    }
    let should_queue = {
        let mut cache = lock_or_recover(icons);
        if let Some(cached) = cache.entries.get(target) {
            return cached.clone();
        }
        cache.clear_if_full();
        cache.queued.insert(target.to_string())
    };
    if should_queue {
        if let Some(tx) = icon_tx {
            let _ = tx.send(target.to_string());
        }
    }
    None
}

pub(super) type ClipboardThumbMap = HashMap<String, (u32, u32, Arc<IconBitmap>, Arc<IconBitmap>)>;

pub(super) fn lookup_clipboard_thumb_in(
    thumbs: &mut ClipboardThumbMap,
    features: &FeatureStores,
    item: &ClipboardItem,
    load_if_missing: bool,
) -> Option<(u32, u32, Arc<IconBitmap>, Arc<IconBitmap>)> {
    if item.kind != ItemKind::Image {
        return None;
    }
    if let Some(cached) = thumbs.get(&item.id) {
        return Some(cached.clone());
    }
    if !load_if_missing {
        return None;
    }
    let (width, height, rgba) = features.load_clipboard_image_rgba(item)?;
    let detail_bitmap = Arc::new(downsample_rgba_premultiplied(
        width, height, &rgba, 440, 260,
    )?);
    let row_thumb = Arc::new(downsample_square_cover_premultiplied(
        width, height, &rgba, 44,
    )?);
    if thumbs.len() >= CLIPBOARD_THUMB_CACHE_CAPACITY {
        thumbs.clear();
    }
    let entry = (width, height, detail_bitmap, row_thumb);
    thumbs.insert(item.id.clone(), entry.clone());
    Some(entry)
}

pub(super) fn lock_or_recover<T>(lock: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|err| err.into_inner())
}

pub(super) fn start_hotkey_capture(
    ctx: &NativeContext,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    shown: &mut Shown,
    target: RecordingTarget,
) -> PaletteReply {
    let label = match &target {
        RecordingTarget::Launcher => "Launcher Hotkey".to_string(),
        RecordingTarget::Command { title, .. } => title.clone(),
    };
    let slot = Arc::clone(&shown.captured_hotkey);
    let h_slot = Arc::clone(handle_slot);
    let started = ctx.hotkeys.begin_capture(move |result| {
        let event = match result {
            Some(trigger) => CapturedHotkeyEvent::Trigger(trigger),
            None => CapturedHotkeyEvent::Cancelled,
        };
        *lock_or_recover(&slot) = Some(event);
        if let Some(handle) = *lock_or_recover(&h_slot) {
            tc_ui::post_command(handle, COMMAND_HOTKEY_CAPTURED);
        }
    });
    if !started {
        let toast = ToastModel {
            kind: ToastKind::Error,
            message: "Global hotkey hook is not active".to_string(),
        };
        return match rebuild_current_model(Some(ctx), shown, Some(toast)) {
            Some(model) => PaletteReply::Update(model),
            None => PaletteReply::Keep,
        };
    }
    shown.recording_hotkey = Some(target);
    let toast = ToastModel {
        kind: ToastKind::Info,
        message: format!("Press shortcut for {label} (Esc to cancel)"),
    };
    match rebuild_current_model(Some(ctx), shown, Some(toast)) {
        Some(model) => PaletteReply::Update(model),
        None => PaletteReply::Keep,
    }
}

pub(super) fn lock_shown(lock: &Arc<Mutex<Shown>>) -> std::sync::MutexGuard<'_, Shown> {
    lock.lock().unwrap_or_else(|err| err.into_inner())
}

pub(super) fn spawn_icon_worker(
    icons: Arc<Mutex<IconCache>>,
    handle_slot: Arc<Mutex<Option<PaletteHandle>>>,
) -> mpsc::Sender<String> {
    let (tx, rx) = mpsc::channel::<String>();
    let _ = std::thread::Builder::new()
        .name("yal-icons".to_string())
        .spawn(move || {
            while let Ok(first) = rx.recv() {
                let mut batch = vec![first];
                while let Ok(next) = rx.recv_timeout(Duration::from_millis(12)) {
                    batch.push(next);
                    if batch.len() >= 12 {
                        break;
                    }
                }
                let mut decoded_any = false;
                for target in batch {
                    let already = icons
                        .lock()
                        .ok()
                        .is_some_and(|cache| cache.entries.contains_key(&target));
                    if already {
                        continue;
                    }
                    let extracted = tc_platform_win::extract_icon(&target).map(|img| {
                        Arc::new(IconBitmap {
                            width: img.width,
                            height: img.height,
                            premultiplied_rgba: img.premultiplied_rgba,
                        })
                    });
                    if extracted.is_some() {
                        decoded_any = true;
                    }
                    if let Ok(mut cache) = icons.lock() {
                        cache.clear_if_full();
                        cache.entries.insert(target, extracted);
                    }
                }
                if decoded_any {
                    if let Ok(guard) = handle_slot.lock() {
                        if let Some(handle) = *guard {
                            tc_ui::post_refresh(handle);
                        }
                    }
                }
            }
        });
    tx
}

pub(super) fn pop_to_root_policy(settings: &WindowsSettings) -> PopToRootPolicy {
    let raw = settings
        .get(KEY_POP_TO_ROOT_SECS)
        .or_else(|| settings.get(tc_palette::KEY_POP_TO_ROOT));
    PopToRootPolicy::parse(raw.as_deref())
}
