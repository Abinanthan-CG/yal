//! Shared native palette constants, runtime state (`Shown`, `Mode`), bounded `IconCache`,
//! and async clipboard thumbnail cache and worker.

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
use tc_ui::{GridCell, IconBitmap, Model, PaletteHandle, PaletteReply, ToastKind, ToastModel};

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

pub(super) use crate::lock_or_recover;

pub(super) const KEY_TRANSLATE_API_KEY_EDIT: &str = "translate.apiKey.edit";
pub const COMMAND_OPEN_SETTINGS: u32 = 1;
pub(super) const COMMAND_SHOW_STATUS: u32 = 2;
pub const COMMAND_HOTKEY_CAPTURED: u32 = 3;
pub const COMMAND_DISPATCH_HOTKEY: u32 = 4;

pub(super) const KEY_LAUNCHER_HOTKEY: &str = hotkeys::KEY_LEGACY_LAUNCHER_HOTKEY;
pub(super) const KEY_RECORD_LAUNCHER_HOTKEY: &str = "hotkey.launcher.record";
pub(super) const KEY_RECORD_CMD_HOTKEY_PREFIX: &str = "hotkey.record.cmd.";
pub(super) const KEY_POSITION_X: &str = "palette.positionX";
pub(super) const KEY_POSITION_Y: &str = "palette.positionY";
pub(super) const KEY_RESET_WINDOW_POSITION: &str = "palette.resetPosition";
pub(super) const KEY_WINDOW_MANAGEMENT_ENABLED: &str = "windowManagement.enabled";
pub(super) const KEY_POP_TO_ROOT_SECS: &str = "palette.popToRootSecs";
pub(super) const RECORDING_HOTKEY_BADGE: &str = "● Recording…";
pub(super) const CLIPBOARD_THUMB_CACHE_CAPACITY: usize = 48;

pub const INLINE_SNIPPET_PREFIX: &str = "snippet-inline:";
pub(super) const SNIPPET_SECTION: &str = "Snippets";
pub const ROOT_QUICKLINK_PREFIX: &str = "quicklink:";
pub(super) const QUICKLINK_SECTION: &str = "Quicklinks";
pub(super) const HOTKEY_PRESETS: [&str; 4] =
    ["Alt+Space", "Ctrl+Space", "Double Ctrl", "Double Alt"];
pub(super) const APPLICATIONS: &str = "Applications";
pub(super) const MAX_ICON_CACHE_ENTRIES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopToRootPolicy {
    Immediately,
    AfterSecs(u64),
    Never,
}

impl PopToRootPolicy {
    pub const DEFAULT: Self = Self::Immediately;

    pub fn parse(raw: Option<&str>) -> Self {
        let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
            return Self::DEFAULT;
        };
        match value.to_ascii_lowercase().as_str() {
            "0" | "immediately" | "immediately (0s)" => Self::Immediately,
            "30" | "30 seconds" => Self::AfterSecs(30),
            "60" | "1 minute" | "60 seconds" => Self::AfterSecs(60),
            "300" | "5 minutes" => Self::AfterSecs(300),
            "never" => Self::Never,
            other => match other
                .strip_suffix(" seconds")
                .or_else(|| other.strip_suffix(" second"))
                .unwrap_or(other)
                .parse::<u64>()
            {
                Ok(0) => Self::Immediately,
                Ok(secs) => Self::AfterSecs(secs),
                Err(_) => Self::DEFAULT,
            },
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Immediately => "Immediately (0s)",
            Self::AfterSecs(30) => "30 seconds",
            Self::AfterSecs(300) => "5 minutes",
            Self::AfterSecs(_) => "1 minute",
            Self::Never => "Never",
        }
    }

    pub fn stored_value(self) -> &'static str {
        match self {
            Self::Immediately => "0",
            Self::AfterSecs(30) => "30",
            Self::AfterSecs(300) => "300",
            Self::AfterSecs(_) => "60",
            Self::Never => "never",
        }
    }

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

    pub fn should_reset(self, last_dismissed_at: Option<Instant>, now: Instant) -> bool {
        match self {
            Self::Immediately => true,
            Self::AfterSecs(secs) => last_dismissed_at
                .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(secs)),
            Self::Never => false,
        }
    }
}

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
    EditSettingValue {
        key: String,
        title: String,
        hint: String,
        masked: bool,
        has_existing: bool,
        previous_query: String,
        previous_selected: usize,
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

pub(super) type ClipboardThumbEntry = (u32, u32, Arc<IconBitmap>, Arc<IconBitmap>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ClipboardThumbJob {
    pub(super) id: String,
    pub(super) image_path: String,
}

pub(super) struct ClipboardThumbCache {
    capacity: usize,
    next_stamp: u64,
    generation: u64,
    entries: HashMap<String, (u64, Option<ClipboardThumbEntry>)>,
    queued: HashSet<String>,
}

impl Default for ClipboardThumbCache {
    fn default() -> Self {
        Self::new(CLIPBOARD_THUMB_CACHE_CAPACITY)
    }
}

impl ClipboardThumbCache {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            next_stamp: 0,
            generation: 0,
            entries: HashMap::new(),
            queued: HashSet::new(),
        }
    }

    /// Look up `id` in the cache, promoting its recency on a hit.
    ///
    /// Returns:
    /// - `None` if `id` is not cached.
    /// - `Some(None)` if `id` is negatively cached (previous decode failed).
    /// - `Some(Some(entry))` if `id` is positively cached.
    pub(super) fn get(&mut self, id: &str) -> Option<Option<ClipboardThumbEntry>> {
        let slot = self.entries.get_mut(id)?;
        self.next_stamp = self.next_stamp.wrapping_add(1);
        slot.0 = self.next_stamp;
        Some(slot.1.clone())
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }

    pub(super) fn insert(&mut self, id: String, value: Option<ClipboardThumbEntry>) {
        self.queued.remove(&id);
        if self.capacity == 0 {
            return;
        }
        if !self.entries.contains_key(&id) && self.entries.len() >= self.capacity {
            if let Some(lru_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (stamp, _))| *stamp)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&lru_key);
            }
        }
        self.next_stamp = self.next_stamp.wrapping_add(1);
        self.entries.insert(id, (self.next_stamp, value));
    }

    pub(super) fn mark_queued(&mut self, id: &str) -> bool {
        self.queued.insert(id.to_string())
    }

    pub(super) fn unmark_queued(&mut self, id: &str) {
        self.queued.remove(id);
    }

    pub(super) fn remove(&mut self, id: &str) {
        self.entries.remove(id);
        self.queued.remove(id);
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.queued.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn is_queued(&self, id: &str) -> bool {
        self.queued.contains(id)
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
    pub(super) clipboard_thumbs: Arc<Mutex<ClipboardThumbCache>>,
    pub(super) clipboard_thumb_tx: Option<mpsc::Sender<ClipboardThumbJob>>,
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
    pub(super) fn new(
        icons: Arc<Mutex<IconCache>>,
        icon_tx: mpsc::Sender<String>,
        clipboard_thumbs: Arc<Mutex<ClipboardThumbCache>>,
        clipboard_thumb_tx: mpsc::Sender<ClipboardThumbJob>,
    ) -> Self {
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
            clipboard_thumbs,
            clipboard_thumb_tx: Some(clipboard_thumb_tx),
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

    pub(super) fn reset_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.query.clear();
        self.selected = 0;
        self.action_menu_open = false;
    }

    pub(super) fn dismiss(&mut self) {
        self.visible = false;
        self.last_dismissed_at = Some(Instant::now());
        self.action_menu_open = false;
        self.compact_expanded = false;
    }

    pub(super) fn filtered_file_rows(
        &mut self,
        launcher: &LauncherState,
        query: &str,
    ) -> Vec<ResultRow> {
        let filter = self.file_filter;
        let show_hidden = self.show_hidden_files;
        if let Some(dir) = self.file_dir.as_deref() {
            let cache_hit = self
                .file_dir_cache
                .as_ref()
                .is_some_and(|(d, h, _, _)| d == dir && *h == show_hidden);
            if !cache_hit {
                let entries = tc_files::list_directory(dir, show_hidden);
                self.file_dir_cache =
                    Some((dir.to_path_buf(), show_hidden, Instant::now(), entries));
            }
            let entries = self
                .file_dir_cache
                .as_ref()
                .map_or(&[][..], |(_, _, _, e)| e.as_slice());
            return filter_directory_entries(entries, query, filter);
        }
        let mut rows = launcher.file_screen_rows(query, filter);
        if !show_hidden {
            rows.retain(|r| !r.name.starts_with('.'));
        }
        rows
    }

    pub(super) fn invalidate_file_dir_cache_if_stale(&mut self, ttl: Duration) {
        if self
            .file_dir_cache
            .as_ref()
            .is_some_and(|(_, _, loaded_at, _)| loaded_at.elapsed() >= ttl)
        {
            self.file_dir_cache = None;
        }
    }

    pub(super) fn lookup_or_queue_icon(&self, target: &str) -> Option<Arc<IconBitmap>> {
        lookup_or_queue_icon_in(&self.icons, self.icon_tx.as_ref(), target)
    }
}

pub(super) fn toast(kind: ToastKind, message: impl Into<String>) -> ToastModel {
    ToastModel {
        kind,
        message: message.into(),
    }
}

pub(super) fn update_with_toast(
    mut model: Model,
    kind: ToastKind,
    message: impl Into<String>,
) -> PaletteReply {
    model.toast = Some(toast(kind, message));
    PaletteReply::Update(model)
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

pub(super) fn lookup_or_queue_clipboard_thumb_in(
    thumbs: &Mutex<ClipboardThumbCache>,
    thumb_tx: Option<&mpsc::Sender<ClipboardThumbJob>>,
    item: &ClipboardItem,
    load_if_missing: bool,
) -> Option<ClipboardThumbEntry> {
    if item.kind != ItemKind::Image {
        return None;
    }
    let job_to_send = {
        let mut cache = lock_or_recover(thumbs);
        if let Some(cached) = cache.get(&item.id) {
            return cached;
        }
        if !load_if_missing {
            return None;
        }
        let Some(path) = item
            .image_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        else {
            cache.insert(item.id.clone(), None);
            return None;
        };
        if thumb_tx.is_some() && cache.mark_queued(&item.id) {
            Some(ClipboardThumbJob {
                id: item.id.clone(),
                image_path: path.to_string(),
            })
        } else {
            None
        }
    };
    if let (Some(job), Some(tx)) = (job_to_send, thumb_tx) {
        if tx.send(job).is_err() {
            lock_or_recover(thumbs).unmark_queued(&item.id);
        }
    }
    None
}

pub(super) fn decode_clipboard_thumb(image_path: &str) -> Option<ClipboardThumbEntry> {
    let bytes = std::fs::read(image_path).ok()?;
    let (width, height, rgba) = tc_clipboard::decode_png_rgba(&bytes)?;
    let detail_bitmap = Arc::new(downsample_rgba_premultiplied(
        width, height, &rgba, 440, 260,
    )?);
    let row_thumb = Arc::new(downsample_square_cover_premultiplied(
        width, height, &rgba, 44,
    )?);
    Some((width, height, detail_bitmap, row_thumb))
}

pub(super) fn spawn_clipboard_thumb_worker(
    thumbs: Arc<Mutex<ClipboardThumbCache>>,
    handle_slot: Arc<Mutex<Option<PaletteHandle>>>,
) -> mpsc::Sender<ClipboardThumbJob> {
    spawn_clipboard_thumb_worker_with_notifier(thumbs, move || {
        if let Some(handle) = *lock_or_recover(&handle_slot) {
            tc_ui::post_refresh(handle);
        }
    })
}

pub(super) fn spawn_clipboard_thumb_worker_with_notifier<F>(
    thumbs: Arc<Mutex<ClipboardThumbCache>>,
    mut notify_refresh: F,
) -> mpsc::Sender<ClipboardThumbJob>
where
    F: FnMut() + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<ClipboardThumbJob>();
    let _ = std::thread::Builder::new()
        .name("yal-clip-thumbs".to_string())
        .spawn(move || {
            while let Ok(first) = rx.recv() {
                let mut batch = vec![first];
                while let Ok(next) = rx.recv_timeout(Duration::from_millis(8)) {
                    batch.push(next);
                    if batch.len() >= 8 {
                        break;
                    }
                }
                let mut decoded_since_notify = false;
                let mut last_notify = Instant::now();
                for job in batch {
                    let generation = {
                        let mut cache = lock_or_recover(&thumbs);
                        if cache.contains(&job.id) {
                            cache.unmark_queued(&job.id);
                            continue;
                        }
                        cache.generation()
                    };
                    let decoded = decode_clipboard_thumb(&job.image_path);
                    let succeeded = decoded.is_some();
                    {
                        let mut cache = lock_or_recover(&thumbs);
                        if cache.generation() == generation {
                            cache.insert(job.id, decoded);
                        } else {
                            cache.unmark_queued(&job.id);
                        }
                    }
                    if succeeded {
                        decoded_since_notify = true;
                        if last_notify.elapsed() >= Duration::from_millis(60) {
                            notify_refresh();
                            decoded_since_notify = false;
                            last_notify = Instant::now();
                        }
                    }
                }
                if decoded_since_notify {
                    notify_refresh();
                }
            }
        });
    tx
}

pub(super) fn lock_shown(lock: &Arc<Mutex<Shown>>) -> std::sync::MutexGuard<'_, Shown> {
    lock_or_recover(lock)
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
                    if lock_or_recover(&icons).entries.contains_key(&target) {
                        continue;
                    }
                    let extracted = tc_platform_win::extract_icon(&target).map(|img| {
                        Arc::new(IconBitmap {
                            width: img.width,
                            height: img.height,
                            premultiplied_rgba: img.premultiplied_rgba,
                        })
                    });
                    decoded_any |= extracted.is_some();
                    let mut cache = lock_or_recover(&icons);
                    cache.clear_if_full();
                    cache.entries.insert(target, extracted);
                }
                if decoded_any {
                    if let Some(handle) = *lock_or_recover(&handle_slot) {
                        tc_ui::post_refresh(handle);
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
