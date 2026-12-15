//! Shared native palette constants, runtime state (`Shown`, `Mode`), bounded `IconCache`,
//! and clipboard thumbnail lookup.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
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
pub(super) const CLIPBOARD_ROW_THUMB_CAPACITY: usize = 48;
pub(super) const CLIPBOARD_DETAIL_PREVIEW_CAPACITY: usize = 10;
pub(super) const CLIPBOARD_IDLE_DETAIL_CAPACITY: usize = 4;
const CLIPBOARD_FAILED_CACHE_CAPACITY: usize = 128;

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
    pub(super) clipboard_thumbs: ClipboardThumbCache,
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
        clipboard_thumbs: ClipboardThumbCache,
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
        self.clipboard_thumbs
            .set_clipboard_active(self.visible && matches!(self.mode, Mode::Clipboard));
    }

    pub(super) fn dismiss(&mut self) {
        self.visible = false;
        self.last_dismissed_at = Some(Instant::now());
        self.action_menu_open = false;
        self.compact_expanded = false;
        self.clipboard_thumbs.set_clipboard_active(false);
        self.clipboard_thumbs.trim_for_hide();
        self.file_dir_cache = None;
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

pub(super) type ClipboardThumbLookup = (u32, u32, Option<Arc<IconBitmap>>, Arc<IconBitmap>);

#[derive(Clone, Debug)]
struct ThumbJob {
    id: String,
    image_path: String,
    need_detail: bool,
    generation: u64,
}

#[derive(Default)]
struct ClipboardThumbState {
    row_thumbs: HashMap<String, (u64, u32, u32, Arc<IconBitmap>)>,
    detail_previews: HashMap<String, (u64, Arc<IconBitmap>)>,
    failed_permanent: HashSet<String>,
    pending: VecDeque<ThumbJob>,
    /// Tracks queued/in-flight IDs mapped to whether detail decode has been requested.
    queued: HashMap<String, bool>,
    in_flight: HashSet<String>,
    generation: u64,
    stamp: u64,
    closed: bool,
}

impl ClipboardThumbState {
    #[inline]
    fn next_stamp(&mut self) -> u64 {
        self.stamp = self.stamp.wrapping_add(1);
        self.stamp
    }

    fn insert_row_thumb(
        &mut self,
        id: String,
        width: u32,
        height: u32,
        row_thumb: Arc<IconBitmap>,
    ) {
        let stamp = self.next_stamp();
        if !self.row_thumbs.contains_key(&id)
            && self.row_thumbs.len() >= CLIPBOARD_ROW_THUMB_CAPACITY
        {
            if let Some(oldest_key) = self
                .row_thumbs
                .iter()
                .min_by_key(|(_, (s, _, _, _))| *s)
                .map(|(k, _)| k.clone())
            {
                self.row_thumbs.remove(&oldest_key);
            }
        }
        self.row_thumbs
            .insert(id, (stamp, width, height, row_thumb));
    }

    fn insert_detail_preview(&mut self, id: String, detail_bmp: Arc<IconBitmap>) {
        let stamp = self.next_stamp();
        if !self.detail_previews.contains_key(&id)
            && self.detail_previews.len() >= CLIPBOARD_DETAIL_PREVIEW_CAPACITY
        {
            if let Some(oldest_key) = self
                .detail_previews
                .iter()
                .min_by_key(|(_, (s, _))| *s)
                .map(|(k, _)| k.clone())
            {
                self.detail_previews.remove(&oldest_key);
            }
        }
        self.detail_previews.insert(id, (stamp, detail_bmp));
    }

    fn enqueue_job(&mut self, id: &str, image_path: &str, need_detail: bool) -> bool {
        if image_path.is_empty() || image_path.contains('\0') {
            return false;
        }
        if let Some(&already_needs_detail) = self.queued.get(id) {
            if !need_detail || already_needs_detail {
                return false;
            }
            // Upgrade an already-pending row-only job to high-priority detail decode.
            if let Some(pos) = self.pending.iter().position(|j| j.id == id) {
                if let Some(mut job) = self.pending.remove(pos) {
                    job.need_detail = true;
                    job.generation = self.generation;
                    self.pending.push_front(job);
                    self.queued.insert(id.to_string(), true);
                    return true;
                }
            }
            // If the row-only job is currently in-flight, push a follow-up detail job at the front.
            self.pending.push_front(ThumbJob {
                id: id.to_string(),
                image_path: image_path.to_string(),
                need_detail: true,
                generation: self.generation,
            });
            self.queued.insert(id.to_string(), true);
            return true;
        }
        let job = ThumbJob {
            id: id.to_string(),
            image_path: image_path.to_string(),
            need_detail,
            generation: self.generation,
        };
        if need_detail {
            self.pending.push_front(job);
        } else {
            self.pending.push_back(job);
        }
        self.queued.insert(id.to_string(), need_detail);
        true
    }
}

enum ThumbDecodeOutcome {
    Decoded {
        width: u32,
        height: u32,
        row_thumb: Arc<IconBitmap>,
        detail_bmp: Option<Arc<IconBitmap>>,
    },
    PermanentFailure,
    TransientFailure,
}

fn decode_clipboard_thumb_from_path(path: &str, need_detail: bool) -> ThumbDecodeOutcome {
    if path.is_empty() || path.contains('\0') {
        return ThumbDecodeOutcome::PermanentFailure;
    }
    let max_bytes = tc_clipboard::store::MAX_IMAGE_PNG_BYTES as u64;
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return ThumbDecodeOutcome::PermanentFailure;
        }
        Err(_) => return ThumbDecodeOutcome::TransientFailure,
    };
    if file.metadata().ok().is_some_and(|m| m.len() > max_bytes) {
        return ThumbDecodeOutcome::PermanentFailure;
    }
    let mut bytes = Vec::new();
    if file.take(max_bytes + 1).read_to_end(&mut bytes).is_err() {
        return ThumbDecodeOutcome::TransientFailure;
    }
    if bytes.len() as u64 > max_bytes {
        return ThumbDecodeOutcome::PermanentFailure;
    }
    let Some((width, height, rgba)) = tc_clipboard::decode_png_rgba(&bytes) else {
        return ThumbDecodeOutcome::PermanentFailure;
    };
    let Some(row_thumb) = downsample_square_cover_premultiplied(width, height, &rgba, 44) else {
        return ThumbDecodeOutcome::PermanentFailure;
    };
    let detail_bmp = if need_detail {
        let Some(detail) = downsample_rgba_premultiplied(width, height, &rgba, 440, 260) else {
            return ThumbDecodeOutcome::PermanentFailure;
        };
        Some(Arc::new(detail))
    } else {
        None
    };
    ThumbDecodeOutcome::Decoded {
        width,
        height,
        row_thumb: Arc::new(row_thumb),
        detail_bmp,
    }
}

/// Asynchronous, priority-queued, split-LRU clipboard thumbnail cache backed by
/// a dedicated `yal-clip-thumbs` worker thread.
///
/// Row thumbnails (`44×44`, ~7.7 KiB each, cap 48) and detail previews (`440×260`,
/// ~454 KiB each, cap 10, trimmed to 4 on hide) are stored separately so Clipboard
/// History opens in <10 ms without blocking the UI thread on disk I/O or PNG decoding.
#[derive(Clone)]
pub(super) struct ClipboardThumbCache {
    shared: Arc<(Mutex<ClipboardThumbState>, Condvar)>,
    clipboard_active: Arc<AtomicBool>,
}

impl ClipboardThumbCache {
    pub(super) fn new_with_worker(handle_slot: Arc<Mutex<Option<PaletteHandle>>>) -> Self {
        let shared = Arc::new((Mutex::new(ClipboardThumbState::default()), Condvar::new()));
        let clipboard_active = Arc::new(AtomicBool::new(false));
        let worker_shared = Arc::clone(&shared);
        let worker_active = Arc::clone(&clipboard_active);
        let _ = std::thread::Builder::new()
            .name("yal-clip-thumbs".to_string())
            .spawn(move || {
                let (lock, cv) = &*worker_shared;
                let mut pending_notify = false;
                let mut decoded_since_notify = 0usize;
                let mut last_notify = Instant::now();
                let mut sent_first_in_burst = false;

                loop {
                    let job = {
                        let mut st = lock_or_recover(lock);
                        loop {
                            if st.closed {
                                return;
                            }
                            if let Some(next) = st.pending.pop_front() {
                                if next.generation != st.generation {
                                    st.queued.remove(&next.id);
                                    continue;
                                }
                                st.in_flight.insert(next.id.clone());
                                break next;
                            }
                            if pending_notify {
                                pending_notify = false;
                                decoded_since_notify = 0;
                                last_notify = Instant::now();
                                drop(st);
                                notify_clipboard_refresh(&worker_active, &handle_slot);
                                st = lock_or_recover(lock);
                                continue;
                            }
                            sent_first_in_burst = false;
                            st = match cv.wait(st) {
                                Ok(g) => g,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                        }
                    };

                    let outcome =
                        decode_clipboard_thumb_from_path(&job.image_path, job.need_detail);

                    let inserted = {
                        let mut st = lock_or_recover(lock);
                        let still_valid =
                            st.generation == job.generation && st.in_flight.remove(&job.id);
                        if !st.pending.iter().any(|p| p.id == job.id) {
                            st.queued.remove(&job.id);
                        }
                        if !still_valid {
                            false
                        } else {
                            match outcome {
                                ThumbDecodeOutcome::Decoded {
                                    width,
                                    height,
                                    row_thumb,
                                    detail_bmp,
                                } => {
                                    st.failed_permanent.remove(&job.id);
                                    st.insert_row_thumb(job.id.clone(), width, height, row_thumb);
                                    if let Some(detail) = detail_bmp {
                                        st.insert_detail_preview(job.id.clone(), detail);
                                    }
                                    true
                                }
                                ThumbDecodeOutcome::PermanentFailure => {
                                    if st.failed_permanent.len() >= CLIPBOARD_FAILED_CACHE_CAPACITY
                                    {
                                        st.failed_permanent.clear();
                                    }
                                    st.failed_permanent.insert(job.id.clone());
                                    false
                                }
                                ThumbDecodeOutcome::TransientFailure => false,
                            }
                        }
                    };

                    if inserted {
                        decoded_since_notify += 1;
                        let flush_now = job.need_detail
                            || !sent_first_in_burst
                            || decoded_since_notify >= 4
                            || last_notify.elapsed() >= Duration::from_millis(35);
                        if flush_now {
                            sent_first_in_burst = true;
                            pending_notify = false;
                            decoded_since_notify = 0;
                            last_notify = Instant::now();
                            notify_clipboard_refresh(&worker_active, &handle_slot);
                        } else {
                            pending_notify = true;
                        }
                    }
                }
            });
        Self {
            shared,
            clipboard_active,
        }
    }

    #[cfg(test)]
    pub(super) fn new_for_test() -> Self {
        Self {
            shared: Arc::new((Mutex::new(ClipboardThumbState::default()), Condvar::new())),
            clipboard_active: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn set_clipboard_active(&self, active: bool) {
        self.clipboard_active.store(active, Ordering::Release);
    }

    pub(super) fn lookup_or_queue(
        &self,
        item: &ClipboardItem,
        load_if_missing: bool,
        need_detail: bool,
    ) -> Option<ClipboardThumbLookup> {
        if item.kind != ItemKind::Image {
            return None;
        }
        let (lock, cv) = &*self.shared;
        let mut st = lock_or_recover(lock);

        if !load_if_missing {
            // Non-promoting peek: items outside the active 0..32 window never outrank
            // the active window and never enqueue decode jobs.
            let (_, w, h, row_thumb) = st.row_thumbs.get(&item.id)?;
            let detail = if need_detail {
                st.detail_previews.get(&item.id).map(|(_, d)| Arc::clone(d))
            } else {
                None
            };
            return Some((*w, *h, detail, Arc::clone(row_thumb)));
        }

        let row_hit = if let Some(entry) = st.row_thumbs.get(&item.id) {
            let (w, h, bmp) = (entry.1, entry.2, Arc::clone(&entry.3));
            let next = st.next_stamp();
            if let Some(entry_mut) = st.row_thumbs.get_mut(&item.id) {
                entry_mut.0 = next;
            }
            Some((w, h, bmp))
        } else {
            None
        };

        let detail_hit = if need_detail {
            if let Some(entry) = st.detail_previews.get(&item.id) {
                let bmp = Arc::clone(&entry.1);
                let next = st.next_stamp();
                if let Some(entry_mut) = st.detail_previews.get_mut(&item.id) {
                    entry_mut.0 = next;
                }
                Some(bmp)
            } else {
                None
            }
        } else {
            None
        };

        let missing_row = row_hit.is_none();
        let missing_detail = need_detail && detail_hit.is_none();
        if (missing_row || missing_detail) && !st.failed_permanent.contains(&item.id) {
            if let Some(path) = item.image_path.as_deref() {
                if st.enqueue_job(&item.id, path, need_detail) {
                    cv.notify_one();
                }
            }
        }

        row_hit.map(|(w, h, row_thumb)| (w, h, detail_hit, row_thumb))
    }

    /// Silently pre-warms up to `max_images` recent clipboard image items in the
    /// background at startup (first image with detail preview, remaining row-only).
    pub(super) fn prewarm_recent(&self, items: &[ClipboardItem], max_images: usize) {
        let (lock, cv) = &*self.shared;
        let mut st = lock_or_recover(lock);
        let mut queued_any = false;
        let mut count = 0usize;
        for item in items {
            if count >= max_images {
                break;
            }
            if item.kind != ItemKind::Image {
                continue;
            }
            let Some(path) = item.image_path.as_deref() else {
                continue;
            };
            let need_detail = count == 0;
            if st.enqueue_job(&item.id, path, need_detail) {
                queued_any = true;
            }
            count += 1;
        }
        if queued_any {
            cv.notify_one();
        }
    }

    pub(super) fn remove(&self, id: &str) {
        let (lock, _) = &*self.shared;
        let mut st = lock_or_recover(lock);
        st.row_thumbs.remove(id);
        st.detail_previews.remove(id);
        st.failed_permanent.remove(id);
        st.queued.remove(id);
        st.in_flight.remove(id);
        st.pending.retain(|job| job.id != id);
    }

    pub(super) fn clear(&self) {
        let (lock, _) = &*self.shared;
        let mut st = lock_or_recover(lock);
        st.generation = st.generation.wrapping_add(1);
        st.row_thumbs.clear();
        st.detail_previews.clear();
        st.failed_permanent.clear();
        st.queued.clear();
        st.in_flight.clear();
        st.pending.clear();
    }

    /// Keeps tiny `44×44` row thumbnails (~370 KiB max) and the 4 most-recently-used
    /// `440×260` detail previews (~1.8 MiB max) warm across hides while releasing
    /// older detail previews and cancelling unstarted background jobs.
    pub(super) fn trim_for_hide(&self) {
        let (lock, _) = &*self.shared;
        let mut st = lock_or_recover(lock);
        while st.detail_previews.len() > CLIPBOARD_IDLE_DETAIL_CAPACITY {
            if let Some(oldest_key) = st
                .detail_previews
                .iter()
                .min_by_key(|(_, (s, _))| *s)
                .map(|(k, _)| k.clone())
            {
                st.detail_previews.remove(&oldest_key);
            } else {
                break;
            }
        }
        while let Some(job) = st.pending.pop_front() {
            if !st.in_flight.contains(&job.id) {
                st.queued.remove(&job.id);
            }
        }
    }

    pub(super) fn shutdown(&self) {
        let (lock, cv) = &*self.shared;
        let mut st = lock_or_recover(lock);
        st.closed = true;
        st.pending.clear();
        st.queued.clear();
        st.in_flight.clear();
        cv.notify_all();
    }

    #[cfg(test)]
    pub(super) fn insert_for_test(
        &self,
        id: &str,
        width: u32,
        height: u32,
        row_thumb: Arc<IconBitmap>,
        detail_bmp: Option<Arc<IconBitmap>>,
    ) {
        let (lock, _) = &*self.shared;
        let mut st = lock_or_recover(lock);
        st.insert_row_thumb(id.to_string(), width, height, row_thumb);
        if let Some(detail) = detail_bmp {
            st.insert_detail_preview(id.to_string(), detail);
        }
    }

    #[cfg(test)]
    pub(super) fn counts_for_test(&self) -> (usize, usize, usize) {
        let (lock, _) = &*self.shared;
        let st = lock_or_recover(lock);
        (
            st.row_thumbs.len(),
            st.detail_previews.len(),
            st.pending.len(),
        )
    }

    #[cfg(test)]
    pub(super) fn simulate_inflight_insert_for_test(
        &self,
        id: &str,
        generation: u64,
        row_thumb: Arc<IconBitmap>,
    ) -> bool {
        let (lock, _) = &*self.shared;
        let mut st = lock_or_recover(lock);
        let still_valid = st.generation == generation && st.in_flight.remove(id);
        st.queued.remove(id);
        if still_valid {
            st.insert_row_thumb(id.to_string(), 16, 16, row_thumb);
        }
        still_valid
    }

    #[cfg(test)]
    pub(super) fn pop_next_job_for_test(&self) -> Option<(String, bool, u64)> {
        let (lock, _) = &*self.shared;
        let mut st = lock_or_recover(lock);
        let job = st.pending.pop_front()?;
        st.in_flight.insert(job.id.clone());
        Some((job.id, job.need_detail, job.generation))
    }
}

fn notify_clipboard_refresh(
    clipboard_active: &AtomicBool,
    handle_slot: &Mutex<Option<PaletteHandle>>,
) {
    if !clipboard_active.load(Ordering::Acquire) {
        return;
    }
    if let Some(handle) = *lock_or_recover(handle_slot) {
        if tc_ui::is_visible(handle) {
            tc_ui::post_refresh(handle);
        }
    }
}

pub(super) fn lookup_clipboard_thumb_in(
    thumbs: &ClipboardThumbCache,
    item: &ClipboardItem,
    load_if_missing: bool,
    need_detail: bool,
) -> Option<ClipboardThumbLookup> {
    thumbs.lookup_or_queue(item, load_if_missing, need_detail)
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
