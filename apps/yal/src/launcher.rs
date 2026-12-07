//! The launcher: the programs it knows, how it ranks them, and how it opens
//! one.
//!
//! Upstream's `LauncherOrder` does the ranking; this holds the index it ranks
//! and keeps the learned ranking in the app's own folder.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tc_apps::Program;
use tc_calc::{evaluate_with_context, CalcContext, CalcOutcome, ExchangeRates, FullCatalog};
use tc_commands::catalog::{display_name, pane_of, CommandSettings};
use tc_commands::model::CustomCommand;
use tc_core::{CommandId, SystemActionId};
use tc_files::index::Entry as FileEntry;
use tc_files::store::IndexStore;
use tc_palette::FileType;
use tc_search::entry_naming::SearchProfile;
use tc_search::matcher::SearchSensitivity;
use tc_search::order::{LauncherOrder, Query, Rankable, Signals};
use tc_search::ranking::{usage_of, LauncherRankingStore, LauncherUsage};

/// How many results the palette shows at once.
const LIMIT: usize = 50;

/// The name of the file the learned ranking is kept in.
///
/// Upstream calls it `launcher-ranking.json` and keeps it in the app's own
/// folder, so a backup moves between systems.
pub const RANKING_FILE: &str = "launcher-ranking.json";

/// The prefix a system action's row id carries.
///
/// A program is opened by its target; a system action is run by its identifier,
/// and the two are told apart by this prefix.
pub const SYSTEM_ACTION_PREFIX: &str = "system-action:";

/// The section the system actions are listed under.
pub const SYSTEM_ACTION_SECTION: &str = "System Actions";

/// The prefix a calculator row's id carries.
///
/// A calculator row is not opened; its answer is copied.
pub const CALCULATOR_PREFIX: &str = "calculator:";
/// The prefix the launcher opens a window command by.
pub const WINDOW_COMMAND_PREFIX: &str = "window-command:";
/// The section the window commands are listed under.
pub const WINDOW_COMMAND_SECTION: &str = "Window Commands";

/// The section the calculator's answer is listed under.
pub const CALCULATOR_SECTION: &str = "Calculator";
/// The section the built-in commands are listed under.
pub const COMMAND_SECTION: &str = "Commands";
/// The section the user's own commands are listed under.
pub const CUSTOM_COMMAND_SECTION: &str = "Custom Commands";

/// The section the files are listed under.
///
/// "It sits below the apps and commands, so return still opens the top
/// result."
pub const FILE_SECTION: &str = "Files";

/// The prefix a file row's id carries.
pub const FILE_PREFIX: &str = "file:";

/// Built-in native power-tool command entry IDs.
pub const CMD_SCREEN_OCR: &str = "command:screen-ocr";
pub const CMD_SCREEN_TRANSLATE: &str = "command:screen-translate";
pub const CMD_COLOR_PICKER: &str = "command:color-picker";
pub const CMD_COLOR_HISTORY: &str = "command:color-history";
pub const CMD_WELCOME_GUIDE: &str = "command:welcome-guide";

struct PowerToolSpec {
    id: &'static str,
    name: &'static str,
    detail: &'static str,
    keywords: &'static [&'static str],
}

const POWER_TOOL_COMMANDS: &[PowerToolSpec] = &[
    PowerToolSpec {
        id: CMD_SCREEN_OCR,
        name: "Extract Text (OCR)",
        detail: "Capture text or QR codes from any screen region (Smart/Raw)",
        keywords: &[
            "ocr",
            "qr",
            "qrcode",
            "qr code",
            "text",
            "capture",
            "screenshot",
            "normcap",
            "scan",
            "read",
        ],
    },
    PowerToolSpec {
        id: CMD_SCREEN_TRANSLATE,
        name: "Translate Screen (Lens)",
        detail: "Translate text on screen in place like Google Lens",
        keywords: &[
            "translate",
            "lens",
            "google lens",
            "screen translate",
            "ocr",
            "language",
            "japanese",
            "chinese",
            "spanish",
            "french",
            "german",
        ],
    },
    PowerToolSpec {
        id: CMD_COLOR_PICKER,
        name: "Pick Color",
        detail: "Sample any screen pixel with magnifier loupe",
        keywords: &[
            "color",
            "eyedropper",
            "hex",
            "rgb",
            "hsl",
            "oklch",
            "pipette",
            "swatch",
        ],
    },
    PowerToolSpec {
        id: CMD_COLOR_HISTORY,
        name: "Color History",
        detail: "Inspect picked colors, WCAG contrast & shade ramps",
        keywords: &[
            "color",
            "palette",
            "swatch",
            "contrast",
            "wcag",
            "hex",
            "inspector",
        ],
    },
    PowerToolSpec {
        id: CMD_WELCOME_GUIDE,
        name: "Show Welcome Guide",
        detail: "Replay YAL's interactive setup & feature tour",
        keywords: &[
            "onboarding",
            "welcome",
            "tour",
            "setup",
            "guide",
            "confetti",
            "getting started",
        ],
    },
];

/// Whether `id` names one of the built-in native power-tool commands.
pub fn is_power_tool_command(id: &str) -> bool {
    POWER_TOOL_COMMANDS.iter().any(|spec| spec.id == id)
}

/// Build a launcher `ResultRow` for a built-in native power-tool command ID.
pub fn power_tool_row(id: &str) -> Option<ResultRow> {
    POWER_TOOL_COMMANDS
        .iter()
        .find(|spec| spec.id == id)
        .map(power_tool_row_from_spec)
}

fn power_tool_row_from_spec(spec: &PowerToolSpec) -> ResultRow {
    ResultRow {
        id: spec.id.to_string(),
        name: spec.name.to_string(),
        detail: spec.detail.to_string(),
        kind: COMMAND_SECTION.to_string(),
        target: spec.id.to_string(),
        needs_confirm: false,
        is_dir: None,
        arguments: Vec::new(),
        ..ResultRow::default()
    }
}

struct StaticBuiltinCommand {
    command: CommandId,
    entry_id: &'static str,
    name: String,
    name_lower: String,
    detail: &'static str,
}

struct FoldedBuiltinCommand {
    entry_id: &'static str,
    name: String,
    name_lower: String,
    detail: &'static str,
}

struct FoldedPowerTool {
    spec: &'static PowerToolSpec,
    name_lower: String,
    detail_lower: String,
    keywords_lower: Vec<String>,
}

struct FoldedSystemAction {
    id: String,
    name: &'static str,
    name_lower: String,
    detail: &'static str,
    target: &'static str,
    needs_confirm: bool,
}

struct FoldedWindowCommand {
    id: String,
    name: &'static str,
    name_lower: String,
    detail: &'static str,
    target: &'static str,
}

fn static_builtin_commands() -> &'static [StaticBuiltinCommand] {
    static TABLE: OnceLock<Vec<StaticBuiltinCommand>> = OnceLock::new();
    TABLE.get_or_init(|| {
        CommandId::ALL
            .into_iter()
            .filter(|command| AVAILABLE_COMMANDS.contains(command))
            .map(|command| {
                let name = display_name(command);
                let name_lower = name.to_lowercase();
                let detail = pane_of(command)
                    .map(|pane| pane.label())
                    .unwrap_or(COMMAND_SECTION);
                StaticBuiltinCommand {
                    command,
                    entry_id: command.entry_id(),
                    name,
                    name_lower,
                    detail,
                }
            })
            .collect()
    })
}

fn build_folded_builtin_commands(settings: &CommandSettings) -> Vec<FoldedBuiltinCommand> {
    static_builtin_commands()
        .iter()
        .filter(|entry| settings.switches.is_listed(entry.command))
        .map(|entry| {
            let (name, name_lower) = match settings.row(entry.command).alias {
                Some(alias) => {
                    let lower = alias.to_lowercase();
                    (alias, lower)
                }
                None => (entry.name.clone(), entry.name_lower.clone()),
            };
            FoldedBuiltinCommand {
                entry_id: entry.entry_id,
                name,
                name_lower,
                detail: entry.detail,
            }
        })
        .collect()
}

fn folded_power_tools() -> &'static [FoldedPowerTool] {
    static TABLE: OnceLock<Vec<FoldedPowerTool>> = OnceLock::new();
    TABLE.get_or_init(|| {
        POWER_TOOL_COMMANDS
            .iter()
            .map(|spec| FoldedPowerTool {
                spec,
                name_lower: spec.name.to_lowercase(),
                detail_lower: spec.detail.to_lowercase(),
                keywords_lower: spec.keywords.iter().map(|kw| kw.to_lowercase()).collect(),
            })
            .collect()
    })
}

fn folded_system_actions() -> &'static [FoldedSystemAction] {
    static TABLE: OnceLock<Vec<FoldedSystemAction>> = OnceLock::new();
    TABLE.get_or_init(|| {
        SystemActionId::ALL
            .into_iter()
            .map(|action| {
                let name = action.english_name();
                FoldedSystemAction {
                    id: format!("{SYSTEM_ACTION_PREFIX}{}", action.as_str()),
                    name,
                    name_lower: name.to_lowercase(),
                    detail: action.category().label(),
                    target: action.as_str(),
                    needs_confirm: action.confirmation() != tc_core::SystemActionConfirmation::None,
                }
            })
            .collect()
    })
}

fn folded_window_commands() -> &'static [FoldedWindowCommand] {
    static TABLE: OnceLock<Vec<FoldedWindowCommand>> = OnceLock::new();
    TABLE.get_or_init(|| {
        tc_windows::command::WindowCommandCatalog::all()
            .into_iter()
            .map(|command| FoldedWindowCommand {
                id: format!("{WINDOW_COMMAND_PREFIX}{}", command.id.as_str()),
                name: command.name,
                name_lower: command.name.to_lowercase(),
                detail: command.group.label(),
                target: command.id.as_str(),
            })
            .collect()
    })
}

fn system_time_zone() -> &'static jiff::tz::TimeZone {
    static TZ: OnceLock<jiff::tz::TimeZone> = OnceLock::new();
    TZ.get_or_init(jiff::tz::TimeZone::system)
}

/// The built-in commands this build can run.
///
/// The catalogue holds every built-in command; the launcher offers only the
/// ones whose feature is in the build, so a row is never a dead end.
const AVAILABLE_COMMANDS: [CommandId; 21] = [
    CommandId::ClipboardHistory,
    CommandId::PasteSequentially,
    CommandId::SearchEmoji,
    CommandId::SearchSnippets,
    CommandId::CreateSnippet,
    CommandId::SearchFiles,
    CommandId::SwitchWindows,
    CommandId::CalculatorHistory,
    CommandId::ShowNotes,
    CommandId::CreateNote,
    CommandId::SearchNotes,
    CommandId::SearchQuicklinks,
    CommandId::CreateQuicklink,
    CommandId::RunShellCommand,
    CommandId::ExportSettings,
    CommandId::ImportSettings,
    CommandId::ImportFromRaycast,
    CommandId::Settings,
    CommandId::About,
    CommandId::Support,
    CommandId::Quit,
];

fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One value a command asks for before it runs.
#[derive(Debug, Clone, Serialize)]
pub struct CommandArgument {
    /// The name shown beside the field.
    pub name: String,
    /// Whether the field may be left empty.
    pub is_optional: bool,
}

/// One row in the results list.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ResultRow {
    /// The key the launcher opens the row by.
    pub id: String,
    /// The name the row is shown under.
    pub name: String,
    /// The line under the name: who publishes it, or where it came from.
    pub detail: String,
    /// The section the row belongs to.
    pub kind: String,
    /// What the launcher opens.
    pub target: String,
    /// Whether the launcher has to ask before it does it.
    pub needs_confirm: bool,
    /// The values the command asks for first.
    #[serde(default)]
    pub arguments: Vec<CommandArgument>,
    /// Whether the row is a folder. Only the file rows say.
    #[serde(default)]
    pub is_dir: Option<bool>,
    /// Optional left-side source pill badge on a calculator hero card (e.g. "US Dollar", "Expression").
    #[serde(default)]
    pub calc_source_badge: Option<String>,
    /// Optional right-side target pill badge on a calculator hero card (e.g. "Days", "Indian Rupee").
    #[serde(default)]
    pub calc_badge: Option<String>,
    /// Optional RGBA preview swatch for color calculator results.
    #[serde(default)]
    pub color_swatch: Option<[u8; 4]>,
}

/// A program, with the names the search matches against.
#[derive(Clone)]
struct Entry {
    program: Program,
    profile: SearchProfile,
    signals: Signals,
}

/// The file search: the index, the home folder it ranks against, and the
/// files the user has made a favorite of.
///
/// "Turn it on in Settings → File Search. It's off by default. While it's
/// off, there's no command and no index on disk."
pub struct FileSearch {
    /// The index the rows come from.
    ///
    /// The lock is there because a SQLite connection cannot be shared between
    /// threads on its own, and the launcher is read from more than one.
    store: Mutex<IndexStore>,
    /// The user's home folder, which the ranking prefers.
    home: PathBuf,
    /// The files the user has made a favorite of.
    favorites: Vec<String>,
}

impl FileSearch {
    /// A file search over an index.
    pub fn new(store: IndexStore, home: PathBuf, favorites: Vec<String>) -> FileSearch {
        FileSearch {
            store: Mutex::new(store),
            home,
            favorites,
        }
    }

    /// Fast SQLite candidate search (FTS5 trigram for 3+ char words, indexed
    /// LIKE for 1–2 char words) without loading the full table into memory.
    fn search_candidates(&self, query: &str, limit: usize) -> Vec<FileEntry> {
        let store = lock_or_recover(&self.store);
        store.search_candidates(query, limit).unwrap_or_default()
    }

    /// Fast indexed lookup of the most recently modified files without
    /// scanning the full index.
    fn recent_candidates(&self, limit: usize) -> Vec<FileEntry> {
        let store = lock_or_recover(&self.store);
        store.recent_candidates(limit).unwrap_or_default()
    }
}

impl Rankable for Entry {
    fn profile(&self) -> &SearchProfile {
        &self.profile
    }

    fn signals(&self) -> &Signals {
        &self.signals
    }
}

/// Cached rankable record referencing an entry in `LauncherState::entries`.
///
/// Avoids cloning every `Program`, `SearchProfile`, and `Signals` on each
/// keystroke; usage signals are updated in-place only when the ranking store
/// mutates, reloads, or the clock advances past the decay refresh window.
struct CachedRankedEntry {
    entry_idx: usize,
    profile: SearchProfile,
    signals: Signals,
}

impl Rankable for CachedRankedEntry {
    fn profile(&self) -> &SearchProfile {
        &self.profile
    }

    fn signals(&self) -> &Signals {
        &self.signals
    }
}

/// Learned ranking store paired with its pre-built rankable entry cache.
struct RankingState {
    store: LauncherRankingStore,
    cached_entries: Vec<CachedRankedEntry>,
    cached_revision: u64,
    cached_at: f64,
    dirty: bool,
}

/// Seconds between periodic frecency-decay refreshes when no visits occurred.
/// Frecency has a 10-day half-life (864,000 s), so 60 s drift is < 0.005%.
const RANKING_DECAY_REFRESH_SECS: f64 = 60.0;

impl RankingState {
    fn new(store: LauncherRankingStore) -> Self {
        Self {
            store,
            cached_entries: Vec::new(),
            cached_revision: u64::MAX,
            cached_at: f64::NEG_INFINITY,
            dirty: true,
        }
    }

    fn sync_entries(&mut self, entries: &[Entry], at: f64) {
        if self.cached_entries.len() != entries.len() {
            self.cached_entries = entries
                .iter()
                .enumerate()
                .map(|(entry_idx, entry)| CachedRankedEntry {
                    entry_idx,
                    profile: entry.profile.clone(),
                    signals: entry.signals.clone(),
                })
                .collect();
            self.dirty = true;
        }
        let rev = self.store.revision();
        let clock_drifted = (at - self.cached_at).abs() >= RANKING_DECAY_REFRESH_SECS;
        if !self.dirty && self.cached_revision == rev && (!clock_drifted || self.store.is_empty()) {
            return;
        }
        let visits = self.store.visits();
        for cached in &mut self.cached_entries {
            let program_id = &entries[cached.entry_idx].program.id;
            if let Some(visit) = visits.get(program_id) {
                cached.signals.usage = usage_of(Some(visit), at);
            } else if cached.signals.usage.frecency != 1.0
                || !cached.signals.usage.search_terms.is_empty()
            {
                cached.signals.usage = LauncherUsage::unused();
            }
        }
        self.cached_revision = rev;
        self.cached_at = at;
        self.dirty = false;
    }
}

fn program_result_row(entry: &Entry) -> ResultRow {
    ResultRow {
        id: entry.program.id.clone(),
        name: entry.program.name.clone(),
        detail: entry
            .program
            .publisher
            .clone()
            .unwrap_or_else(|| entry.program.source.label().to_string()),
        kind: "Applications".to_string(),
        target: entry.program.target.clone(),
        needs_confirm: false,
        is_dir: None,
        arguments: Vec::new(),
        ..ResultRow::default()
    }
}

/// The launcher: the index, and what it has learned.
pub struct LauncherState {
    entries: Vec<Entry>,
    ranking: Mutex<RankingState>,
    sensitivity: SearchSensitivity,
    /// Whether the window commands are listed in the results. This is the
    /// "Show in launcher" switch, and window management is off until it is
    /// turned on - upstream's own default.
    show_window_commands: AtomicBool,
    /// The built-in commands, and the switches that decide which of them exist.
    commands: CommandSettings,
    /// Pre-filtered, pre-lowercased built-in commands synchronized with `commands`.
    folded_commands: Vec<FoldedBuiltinCommand>,
    /// The user's own shell commands.
    custom_commands: Vec<CustomCommand>,
    /// Pre-lowercased names parallel to `custom_commands`.
    custom_command_names_lower: Vec<String>,
    /// The file search, when it is on.
    files: Mutex<Option<FileSearch>>,
    /// Whether the files are listed in the launcher. This is the
    /// "Show in launcher" switch under the File Search one.
    show_files: AtomicBool,
    /// Live exchange rates snapshot (loaded from cache/bundled and refreshed in background).
    rates: Mutex<Arc<ExchangeRates>>,
    /// Last copied/committed numeric calculator result, exposed as `ans` in subsequent queries.
    last_calc_answer: Mutex<Option<f64>>,
    /// Base pixels per `1rem`/`1em` for CSS calculations (default 16.0).
    rem_px: f64,
}

impl LauncherState {
    /// The index, built from the programs Windows knows about.
    pub fn new(ranking_file: PathBuf) -> LauncherState {
        LauncherState::from_programs(tc_platform_win::programs(), ranking_file)
    }

    /// The index, from a list of programs.
    pub fn from_programs(programs: Vec<Program>, ranking_file: PathBuf) -> LauncherState {
        let entries = programs
            .into_iter()
            .map(|program| {
                let profile = program.profile();
                let signals = Signals {
                    alias: None,
                    usage: tc_search::ranking::LauncherUsage::unused(),
                    // Applications sit above the launcher's own commands.
                    priority: 4,
                    title: program.name.clone(),
                    boosted_terms: Default::default(),
                };
                Entry {
                    program,
                    profile,
                    signals,
                }
            })
            .collect();
        let commands = CommandSettings::new();
        let folded_commands = build_folded_builtin_commands(&commands);
        LauncherState {
            entries,
            ranking: Mutex::new(RankingState::new(LauncherRankingStore::open(
                ranking_file,
                now_seconds(),
            ))),
            sensitivity: SearchSensitivity::Medium,
            show_window_commands: AtomicBool::new(false),
            commands,
            folded_commands,
            custom_commands: Vec::new(),
            custom_command_names_lower: Vec::new(),
            files: Mutex::new(None),
            show_files: AtomicBool::new(false),
            rates: Mutex::new(Arc::new(ExchangeRates::bundled())),
            last_calc_answer: Mutex::new(None),
            rem_px: 16.0,
        }
    }

    /// Re-read the persisted learned ranking file from disk (e.g. after restoring a backup).
    pub fn reload_ranking(&self, ranking_file: PathBuf) {
        let loaded = LauncherRankingStore::open(ranking_file, now_seconds());
        let mut state = lock_or_recover(&self.ranking);
        state.store = loaded;
        state.dirty = true;
    }

    /// Replace the live currency & crypto exchange-rate snapshot (safe from any thread).
    pub fn set_rates(&self, rates: Arc<ExchangeRates>) {
        *lock_or_recover(&self.rates) = rates;
    }

    /// Store the latest copied/committed numeric calculator answer for `ans` chaining.
    pub fn set_last_calc_answer(&self, value: Option<f64>) {
        *lock_or_recover(&self.last_calc_answer) = value.filter(|v| v.is_finite());
    }

    /// Read the latest copied/committed numeric calculator answer for `ans` chaining.
    pub fn last_calc_answer(&self) -> Option<f64> {
        *lock_or_recover(&self.last_calc_answer)
    }

    /// Evaluate a calculator query using the live exchange rates, `rem` base, and `ans`.
    pub fn evaluate_calc(&self, query: &str) -> Option<ResultRow> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return None;
        }
        let rates = Arc::clone(&*lock_or_recover(&self.rates));
        let calc_ctx = CalcContext {
            now_utc: jiff::Timestamp::now(),
            local_tz: system_time_zone().clone(),
            rates: Some(rates),
            rem_px: self.rem_px,
            use_24h_clock: false,
            last_answer: self.last_calc_answer(),
        };
        calculator_row_with_ctx(trimmed, &calc_ctx)
    }

    /// Configure the CSS `1rem`/`1em` pixel base for the calculator.
    pub fn set_rem_px(&mut self, rem_px: f64) {
        if rem_px.is_finite() && rem_px > 0.0 {
            self.rem_px = rem_px;
        }
    }

    /// Show or hide the files in the launcher (safe to toggle live from Settings).
    pub fn set_show_files(&self, show: bool) {
        self.show_files.store(show, Ordering::Relaxed);
    }

    /// Show or hide the window commands in the results (safe to toggle live from Settings).
    pub fn set_show_window_commands(&self, show: bool) {
        self.show_window_commands.store(show, Ordering::Relaxed);
    }

    /// The built-in commands, and the switches that decide which of them exist.
    pub fn set_command_settings(&mut self, settings: CommandSettings) {
        self.folded_commands = build_folded_builtin_commands(&settings);
        self.commands = settings;
    }

    /// The user's own shell commands.
    pub fn set_custom_commands(&mut self, commands: Vec<CustomCommand>) {
        self.custom_command_names_lower = commands
            .iter()
            .map(|command| command.name.to_lowercase())
            .collect();
        self.custom_commands = commands;
    }

    /// Turn the file search on, with its index (safe to attach live after background walk).
    pub fn set_file_search(&self, files: FileSearch) {
        *lock_or_recover(&self.files) = Some(files);
    }

    /// Whether a file index store is currently attached.
    pub fn has_file_search(&self) -> bool {
        lock_or_recover(&self.files).is_some()
    }

    /// The rows of the file-search screen.
    ///
    /// With nothing typed the list is the recent files; with something typed
    /// it is the results. The filter narrows the search as it runs.
    pub fn file_screen_rows(&self, query: &str, filter: FileType) -> Vec<ResultRow> {
        let (entries, home) = {
            let guard = lock_or_recover(&self.files);
            let Some(files) = guard.as_ref() else {
                return Vec::new();
            };
            let candidates = if query.trim().is_empty() {
                let fetch_limit = if filter == FileType::All { 80 } else { 400 };
                files.recent_candidates(fetch_limit)
            } else {
                let fetch_limit = if filter == FileType::All { 400 } else { 800 };
                files.search_candidates(query, fetch_limit)
            };
            (candidates, files.home.clone())
        };
        tc_palette::screen_rows(
            &entries,
            query,
            &home,
            filter,
            tc_files::search::RESULT_LIMIT,
        )
        .into_iter()
        .map(file_row)
        .collect()
    }

    /// The files the launcher lists under its own rows.
    ///
    /// "When your search has three or more characters, a Files section lists
    /// up to five matches."
    pub fn launcher_file_rows(&self, query: &str) -> Vec<ResultRow> {
        if query.trim().chars().count() < tc_palette::LAUNCHER_FILES_MIN_CHARS {
            return Vec::new();
        }
        let (entries, home, favorites) = {
            let guard = lock_or_recover(&self.files);
            let Some(files) = guard.as_ref() else {
                return Vec::new();
            };
            (
                files.search_candidates(query, 200),
                files.home.clone(),
                files.favorites.clone(),
            )
        };
        tc_palette::launcher_rows(&entries, query, &home, &favorites)
            .into_iter()
            .map(file_row)
            .collect()
    }

    /// Append built-in commands and native power tools whose name/keywords
    /// match the pre-lowercased query `wanted`.
    ///
    /// "Commands are actions you can run by name from the launcher." A command
    /// whose feature is off, or whose row checkbox is cleared, is not offered.
    fn extend_command_rows_folded(&self, wanted: &str, rows: &mut Vec<ResultRow>) {
        for command in &self.folded_commands {
            if command.name_lower.contains(wanted) {
                rows.push(ResultRow {
                    id: command.entry_id.to_string(),
                    name: command.name.clone(),
                    detail: command.detail.to_string(),
                    kind: COMMAND_SECTION.to_string(),
                    target: command.entry_id.to_string(),
                    needs_confirm: false,
                    is_dir: None,
                    arguments: Vec::new(),
                    ..ResultRow::default()
                });
            }
        }
        for tool in folded_power_tools() {
            if tool.name_lower.contains(wanted)
                || tool.detail_lower.contains(wanted)
                || tool.keywords_lower.iter().any(|kw| kw.contains(wanted))
            {
                rows.push(power_tool_row_from_spec(tool.spec));
            }
        }
    }

    /// Append user custom commands whose name matches the pre-lowercased query `wanted`.
    ///
    /// "Only the command's name is searchable, not the command itself." A
    /// command that is switched off, or taken out of the main search, is not
    /// offered.
    fn extend_custom_command_rows_folded(&self, wanted: &str, rows: &mut Vec<ResultRow>) {
        for (command, name_lower) in self
            .custom_commands
            .iter()
            .zip(self.custom_command_names_lower.iter())
        {
            if command.is_enabled && command.shows_in_root_search && name_lower.contains(wanted) {
                let entry_id = command.entry_id();
                rows.push(ResultRow {
                    id: entry_id.clone(),
                    name: command.name.clone(),
                    detail: command.command.clone(),
                    kind: CUSTOM_COMMAND_SECTION.to_string(),
                    target: entry_id,
                    needs_confirm: command.requires_confirmation,
                    is_dir: None,
                    arguments: command
                        .arguments
                        .iter()
                        .map(|argument| CommandArgument {
                            name: argument.name.clone(),
                            is_optional: argument.is_optional,
                        })
                        .collect(),
                    ..ResultRow::default()
                });
            }
        }
    }

    /// The custom command a row id names.
    pub fn custom_command_of(&self, id: &str) -> Option<&CustomCommand> {
        let uuid = CustomCommand::id_from_entry_id(id)?;
        self.custom_commands
            .iter()
            .find(|command| command.id == uuid)
    }

    /// The built-in command a row id names.
    pub fn command_of(id: &str) -> Option<CommandId> {
        CommandId::from_entry_id(id)
    }

    /// Resolve a built-in native power-tool command row by its entry ID.
    pub fn power_tool_row(id: &str) -> Option<ResultRow> {
        power_tool_row(id)
    }

    /// The programs the launcher knows about.
    pub fn program_count(&self) -> usize {
        self.entries.len()
    }

    /// The rows that match the query, best first.
    pub fn search(&self, query: &str) -> Vec<ResultRow> {
        self.search_inner(query, self.show_files.load(Ordering::Relaxed))
    }

    fn search_inner(&self, query: &str, include_files: bool) -> Vec<ResultRow> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let search = Query::new(trimmed);
        let wanted = trimmed.to_lowercase();
        let mut rows: Vec<ResultRow> = {
            let mut ranking = lock_or_recover(&self.ranking);
            ranking.sync_entries(&self.entries, now_seconds());
            LauncherOrder::ranked(&ranking.cached_entries, &search, self.sensitivity, LIMIT)
                .into_iter()
                .map(|cached| program_result_row(&self.entries[cached.entry_idx]))
                .collect()
        };
        // The calculator's answer comes first: a query that is a calculation is
        // asking for the answer, not for a program.
        if let Some(row) = self.evaluate_calc(trimmed) {
            rows.insert(0, row);
        }
        // The system actions are matched by their name, and they sit under the
        // applications: a program is what the user is usually looking for.
        self.extend_system_actions_folded(&wanted, &mut rows);
        // The window commands come next.
        self.extend_window_commands_folded(&wanted, &mut rows);
        // The commands come after the applications, and the user's own commands
        // after the built-in ones.
        self.extend_command_rows_folded(&wanted, &mut rows);
        self.extend_custom_command_rows_folded(&wanted, &mut rows);
        // The files come last of all: "It sits below the apps and commands,
        // so return still opens the top result."
        if include_files {
            rows.extend(self.launcher_file_rows(trimmed));
        }
        rows
    }

    /// Append window commands whose name matches the pre-lowercased query `wanted`.
    ///
    /// The query has to appear in the name as a whole, the way the system
    /// actions are found: "left" finds "Left Half" and "Top Left Quarter",
    /// and "lhf" finds nothing at all.
    fn extend_window_commands_folded(&self, wanted: &str, rows: &mut Vec<ResultRow>) {
        if !self.show_window_commands.load(Ordering::Relaxed) {
            return;
        }
        for command in folded_window_commands() {
            if command.name_lower.contains(wanted) {
                rows.push(ResultRow {
                    id: command.id.clone(),
                    name: command.name.to_string(),
                    detail: command.detail.to_string(),
                    kind: WINDOW_COMMAND_SECTION.to_string(),
                    target: command.target.to_string(),
                    needs_confirm: false,
                    is_dir: None,
                    arguments: Vec::new(),
                    ..ResultRow::default()
                });
            }
        }
    }

    /// The window command a row id names, if it names one.
    pub fn window_command_of(id: &str) -> Option<tc_windows::command::WindowCommandId> {
        let rest = id.strip_prefix(WINDOW_COMMAND_PREFIX)?;
        tc_windows::command::WindowCommandId::parse(rest)
    }

    /// Append system actions whose name matches the pre-lowercased query `wanted`.
    ///
    /// The query has to appear in the name as a whole, so a system action is
    /// found by a word of its name and not by scattered letters: "lock" finds
    /// "Lock Screen", and "vsc" finds no action at all.
    fn extend_system_actions_folded(&self, wanted: &str, rows: &mut Vec<ResultRow>) {
        for action in folded_system_actions() {
            if action.name_lower.contains(wanted) {
                rows.push(ResultRow {
                    id: action.id.clone(),
                    name: action.name.to_string(),
                    detail: action.detail.to_string(),
                    kind: SYSTEM_ACTION_SECTION.to_string(),
                    target: action.target.to_string(),
                    needs_confirm: action.needs_confirm,
                    is_dir: None,
                    arguments: Vec::new(),
                    ..ResultRow::default()
                });
            }
        }
    }

    /// The system action a row id names, if it names one.
    pub fn system_action_of(id: &str) -> Option<SystemActionId> {
        let rest = id.strip_prefix(SYSTEM_ACTION_PREFIX)?;
        SystemActionId::parse(rest)
    }

    /// Resolve a launcher row by its canonical entry id (applications,
    /// built-in commands, custom commands, system actions, window commands,
    /// and Windows Settings items). Used for alias-matched entries.
    pub fn row_for_entry_id(&self, id: &str) -> Option<ResultRow> {
        if let Some(entry) = self.entries.iter().find(|entry| entry.program.id == id) {
            return Some(program_result_row(entry));
        }
        if let Some(action) = Self::system_action_of(id) {
            return Some(ResultRow {
                id: format!("{SYSTEM_ACTION_PREFIX}{}", action.as_str()),
                name: action.english_name().to_string(),
                detail: action.category().label().to_string(),
                kind: SYSTEM_ACTION_SECTION.to_string(),
                target: action.as_str().to_string(),
                needs_confirm: action.confirmation() != tc_core::SystemActionConfirmation::None,
                is_dir: None,
                arguments: Vec::new(),
                ..ResultRow::default()
            });
        }
        if let Some(command_id) = Self::window_command_of(id) {
            let command = tc_windows::command::WindowCommandCatalog::command(command_id);
            return Some(ResultRow {
                id: format!("{WINDOW_COMMAND_PREFIX}{}", command.id.as_str()),
                name: command.name.to_string(),
                detail: command.group.label().to_string(),
                kind: WINDOW_COMMAND_SECTION.to_string(),
                target: command.id.as_str().to_string(),
                needs_confirm: false,
                is_dir: None,
                arguments: Vec::new(),
                ..ResultRow::default()
            });
        }
        if let Some(command) = Self::command_of(id) {
            if AVAILABLE_COMMANDS.contains(&command) && self.commands.switches.is_listed(command) {
                return Some(ResultRow {
                    id: command.entry_id().to_string(),
                    name: self.commands.name(command),
                    detail: pane_of(command)
                        .map(|pane| pane.label().to_string())
                        .unwrap_or_else(|| COMMAND_SECTION.to_string()),
                    kind: COMMAND_SECTION.to_string(),
                    target: command.entry_id().to_string(),
                    needs_confirm: false,
                    is_dir: None,
                    arguments: Vec::new(),
                    ..ResultRow::default()
                });
            }
        }
        if let Some(row) = Self::power_tool_row(id) {
            return Some(row);
        }
        if let Some(command) = self.custom_command_of(id) {
            if command.is_enabled {
                return Some(ResultRow {
                    id: command.entry_id(),
                    name: command.name.clone(),
                    detail: command.command.clone(),
                    kind: CUSTOM_COMMAND_SECTION.to_string(),
                    target: command.entry_id(),
                    needs_confirm: command.requires_confirmation,
                    is_dir: None,
                    arguments: command
                        .arguments
                        .iter()
                        .map(|argument| CommandArgument {
                            name: argument.name.clone(),
                            is_optional: argument.is_optional,
                        })
                        .collect(),
                    ..ResultRow::default()
                });
            }
        }
        if let Some(setting_id) = id.strip_prefix(crate::win_settings::WIN_SETTING_PREFIX) {
            if let Some(item) = crate::win_settings::find_by_id(setting_id) {
                return Some(crate::win_settings::to_result_row(item));
            }
        }
        None
    }

    /// The row's target, and the key the ranking learns under.
    pub fn target_of(&self, id: &str) -> Option<(String, String)> {
        self.entries
            .iter()
            .find(|entry| entry.program.id == id)
            .map(|entry| (entry.program.target.clone(), entry.program.name.clone()))
    }

    /// Learn that the user opened an entry by a query.
    pub fn remember(&self, id: &str, query: &str) {
        let mut ranking = lock_or_recover(&self.ranking);
        ranking.store.visit(id, Some(query), now_seconds());
        let _ = ranking.store.save();
    }

    /// The rows with nothing typed: what the user opens most, then the rest.
    pub fn suggestions(&self) -> Vec<ResultRow> {
        let mut ranking = lock_or_recover(&self.ranking);
        ranking.sync_entries(&self.entries, now_seconds());
        LauncherOrder::by_usage(&ranking.cached_entries)
            .into_iter()
            .take(LIMIT)
            .map(|cached| program_result_row(&self.entries[cached.entry_idx]))
            .collect()
    }
}

/// Filter pre-loaded directory entries in memory by `filter` and multi-word `query`.
pub fn filter_directory_entries(
    entries: &[FileEntry],
    query: &str,
    filter: FileType,
) -> Vec<ResultRow> {
    let words = tc_files::query_words(query);
    entries
        .iter()
        .filter(|entry| tc_palette::matches(entry, filter))
        .filter(|entry| words.is_empty() || tc_files::matches_words(&entry.name, &words))
        .cloned()
        .map(file_row)
        .collect()
}

/// List immediate children of `dir` for directory drill-down navigation,
/// filtered by `filter` and optional multi-word `query`.
#[cfg(test)]
pub fn list_directory_rows(
    dir: &std::path::Path,
    query: &str,
    filter: FileType,
    include_hidden: bool,
) -> Vec<ResultRow> {
    let entries = tc_files::list_directory(dir, include_hidden);
    filter_directory_entries(&entries, query, filter)
}

/// A file, as a row.
///
/// "Each row shows the name, the folder it's in, and whether it's a file or
/// a folder."
fn file_row(entry: FileEntry) -> ResultRow {
    ResultRow {
        id: format!("{FILE_PREFIX}{}", entry.path),
        name: entry.name,
        detail: entry.parent,
        kind: FILE_SECTION.to_string(),
        target: entry.path,
        needs_confirm: false,
        is_dir: Some(entry.is_dir),
        arguments: Vec::new(),
        ..ResultRow::default()
    }
}

/// The clock the ranking reads, in seconds since the epoch.
pub fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Extract a finite leading numeric value from a calculator `copy_text` string
/// (e.g. `"42"`, `"8440.00 INR"`, `"10000 m"`, `"$1,250.50"`) for `ans` chaining.
pub fn parse_numeric_answer(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let token = trimmed.split_whitespace().next()?;
    let stripped = token
        .trim_start_matches(['$', '€', '£', '¥', '₹', '₩'])
        .trim_end_matches('%')
        .replace(',', "");
    stripped.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// The calculator's answer to the query, using default live context.
#[cfg(test)]
fn calculator_row(query: &str) -> Option<ResultRow> {
    calculator_row_with_ctx(query, &CalcContext::live())
}

/// The calculator's answer to the query, as a row, using the provided context.
fn calculator_row_with_ctx(query: &str, ctx: &CalcContext) -> Option<ResultRow> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let CalcOutcome::Card(card) = evaluate_with_context(trimmed, &FullCatalog, ctx) else {
        return None;
    };
    let tc_calc::Payload::Value { display, copy_text } = &card.payload else {
        return None;
    };
    // A query that only repeats itself is not a calculation.
    if display == trimmed {
        return None;
    }
    let source_badge = card
        .source_badge
        .clone()
        .unwrap_or_else(|| "Expression".to_string());
    let target_badge = card
        .target_badge
        .clone()
        .unwrap_or_else(|| "Result".to_string());
    Some(ResultRow {
        id: format!("{CALCULATOR_PREFIX}{copy_text}"),
        name: display.clone(),
        detail: card.expression.clone(),
        kind: CALCULATOR_SECTION.to_string(),
        target: copy_text.clone(),
        needs_confirm: false,
        is_dir: None,
        arguments: Vec::new(),
        calc_source_badge: Some(source_badge),
        calc_badge: Some(target_badge),
        color_swatch: card.color_swatch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tc_apps::Source;

    fn program(name: &str) -> Program {
        Program::new(name, format!("C:\\{name}.exe"), Source::Registry)
    }

    fn launcher(programs: Vec<Program>) -> LauncherState {
        LauncherState::from_programs(programs, PathBuf::from("unused-ranking.json"))
    }

    /// An index over a handful of files, in memory.
    fn file_search(entries: &[FileEntry]) -> FileSearch {
        let mut store = tc_files::store::IndexStore::open_in_memory().expect("an in-memory index");
        tc_files::index::Backing::rewrite_entries(&mut store, "C:\\Users\\dabin", entries);
        FileSearch::new(store, PathBuf::from("C:\\Users\\dabin"), Vec::new())
    }

    fn file(path: &str, name: &str, modified_ns: i64, is_dir: bool) -> FileEntry {
        FileEntry {
            path: path.to_string(),
            name: name.to_string(),
            parent: path
                .rsplit_once('\\')
                .map(|(parent, _)| parent)
                .unwrap_or("")
                .to_string(),
            size: 10,
            modified_ns,
            is_dir,
        }
    }

    fn sample_files() -> Vec<FileEntry> {
        vec![
            file(
                "C:\\Users\\dabin\\Documents\\annual report.pdf",
                "annual report.pdf",
                300,
                false,
            ),
            file(
                "C:\\Users\\dabin\\Documents\\notes.txt",
                "notes.txt",
                400,
                false,
            ),
            file(
                "C:\\Users\\dabin\\Documents\\annual report",
                "annual report",
                800,
                true,
            ),
        ]
    }

    #[test]
    fn there_are_no_files_while_the_file_search_is_off() {
        let launcher = launcher(vec![]);
        assert!(launcher.launcher_file_rows("annual").is_empty());
        assert!(launcher
            .file_screen_rows("annual", FileType::All)
            .is_empty());
    }

    #[test]
    fn the_files_are_listed_under_their_own_section() {
        let launcher = launcher(vec![]);
        launcher.set_file_search(file_search(&sample_files()));
        launcher.set_show_files(true);
        let rows = launcher.search("annual");
        let files: Vec<&ResultRow> = rows.iter().filter(|row| row.kind == FILE_SECTION).collect();
        assert_eq!(files.len(), 2);
        assert!(files[0].id.starts_with(FILE_PREFIX));
    }

    #[test]
    fn the_files_sit_below_the_programs() {
        let launcher = launcher(vec![program("Annual")]);
        launcher.set_file_search(file_search(&sample_files()));
        launcher.set_show_files(true);
        let rows = launcher.search("annual");
        assert_eq!(rows[0].kind, "Applications");
        assert_eq!(rows[rows.len() - 1].kind, FILE_SECTION);
    }

    #[test]
    fn the_files_can_be_kept_out_of_the_launcher() {
        let launcher = launcher(vec![]);
        launcher.set_file_search(file_search(&sample_files()));
        launcher.set_show_files(false);
        let rows = launcher.search("annual");
        assert!(rows.iter().all(|row| row.kind != FILE_SECTION));
    }

    #[test]
    fn the_file_screen_shows_the_recent_files_with_nothing_typed() {
        let launcher = launcher(vec![]);
        launcher.set_file_search(file_search(&sample_files()));
        let rows = launcher.file_screen_rows("", FileType::All);
        assert_eq!(rows[0].name, "notes.txt", "the newest own file");
    }

    #[test]
    fn the_file_screen_shows_the_results_with_something_typed() {
        let launcher = launcher(vec![]);
        launcher.set_file_search(file_search(&sample_files()));
        let rows = launcher.file_screen_rows("annual", FileType::All);
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn the_file_screen_narrows_to_the_folders() {
        let launcher = launcher(vec![]);
        launcher.set_file_search(file_search(&sample_files()));
        let rows = launcher.file_screen_rows("annual", FileType::Folders);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "annual report");
        assert_eq!(rows[0].is_dir, Some(true));
    }

    #[test]
    fn a_file_row_says_where_the_file_is() {
        let launcher = launcher(vec![]);
        launcher.set_file_search(file_search(&sample_files()));
        let rows = launcher.file_screen_rows("notes", FileType::All);
        assert_eq!(rows[0].detail, "C:\\Users\\dabin\\Documents");
        assert_eq!(rows[0].is_dir, Some(false));
    }

    #[test]
    fn a_program_is_found_by_its_name() {
        let launcher = launcher(vec![program("Notepad"), program("WordPad")]);
        let rows = launcher.search("note");
        let apps: Vec<&ResultRow> = rows.iter().filter(|r| r.kind == "Applications").collect();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "Notepad");
        assert_eq!(
            rows[0].name, "Notepad",
            "Applications always rank above Commands"
        );
    }

    #[test]
    fn scattered_letters_still_find_the_program() {
        let launcher = launcher(vec![program("Visual Studio Code")]);
        let rows = launcher.search("vsc");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Visual Studio Code");
    }

    #[test]
    fn a_query_that_fits_nothing_finds_nothing() {
        let launcher = launcher(vec![program("Notepad")]);
        assert!(launcher.search("qqqqzzz").is_empty());
    }

    #[test]
    fn an_empty_query_finds_nothing() {
        let launcher = launcher(vec![program("Notepad")]);
        assert!(launcher.search("").is_empty());
    }

    #[test]
    fn a_window_command_is_found_by_its_name() {
        let launcher = launcher(vec![]);
        launcher.set_show_window_commands(true);
        let rows = launcher.search("left half");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Left Half");
        assert_eq!(rows[0].kind, "Window Commands");
        assert_eq!(rows[0].id, "window-command:left-half");
    }

    #[test]
    fn the_window_commands_are_listed_under_their_own_section() {
        let launcher = launcher(vec![]);
        launcher.set_show_window_commands(true);
        let rows = launcher.search("quarter");
        assert_eq!(rows.len(), 4, "the four quarters");
        for row in &rows {
            assert_eq!(row.kind, "Window Commands");
        }
    }

    #[test]
    fn the_window_commands_can_be_hidden_from_the_launcher() {
        let launcher = launcher(vec![]);
        // Window management is off until it is turned on, so the commands are
        // not in the results to begin with.
        assert!(launcher.search("left half").is_empty());
        launcher.set_show_window_commands(true);
        assert!(!launcher.search("left half").is_empty());
        launcher.set_show_window_commands(false);
        assert!(launcher.search("left half").is_empty());
    }

    #[test]
    fn a_window_command_row_names_the_command_it_runs() {
        let command = LauncherState::window_command_of("window-command:top-left-quarter");
        assert_eq!(
            command,
            Some(tc_windows::command::WindowCommandId::TopLeftQuarter)
        );
        assert!(LauncherState::window_command_of("left-half").is_none());
        assert!(LauncherState::window_command_of("window-command:nope").is_none());
    }

    #[test]
    fn a_window_command_is_found_by_a_word_of_its_name() {
        let launcher = launcher(vec![]);
        launcher.set_show_window_commands(true);
        // "half" finds the halves, the quarters are not halves.
        let rows = launcher.search("half");
        assert!(rows.iter().any(|row| row.name == "Left Half"));
        assert!(rows.iter().all(|row| row.name.contains("Half")));
    }

    #[test]
    fn the_suggestions_are_the_programs_the_machine_has() {
        let launcher = launcher(vec![program("Notepad"), program("WordPad")]);
        assert_eq!(launcher.suggestions().len(), 2);
    }

    #[test]
    fn a_row_carries_what_to_open() {
        let launcher = launcher(vec![program("Notepad")]);
        let rows = launcher.search("notepad");
        assert_eq!(rows[0].target, "C:\\Notepad.exe");
        assert_eq!(rows[0].kind, "Applications");
        let (target, _) = launcher.target_of(&rows[0].id).expect("the row is known");
        assert_eq!(target, "C:\\Notepad.exe");
    }

    #[test]
    fn a_system_action_is_found_by_its_name() {
        let launcher = launcher(vec![]);
        let rows = launcher.search("lock");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Lock Screen");
        assert_eq!(rows[0].kind, "System Actions");
        assert_eq!(rows[0].id, "system-action:lock-screen");
    }

    #[test]
    fn a_system_action_that_needs_asking_says_so() {
        let launcher = launcher(vec![]);
        let rows = launcher.search("empty");
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0].needs_confirm,
            "emptying the bin has to be asked for"
        );
        let quiet = launcher.search("sleep displays");
        assert!(
            !quiet[0].needs_confirm,
            "sleeping the display needs no asking"
        );
    }

    #[test]
    fn a_system_action_row_names_the_action_it_runs() {
        let launcher = launcher(vec![]);
        let rows = launcher.search("volume up");
        assert_eq!(rows[0].target, "volume-up");
        assert_eq!(rows[0].detail, "Volume");
    }

    #[test]
    fn a_row_that_is_not_a_system_action_is_not_one() {
        assert_eq!(LauncherState::system_action_of("app:notepad"), None);
        assert_eq!(
            LauncherState::system_action_of("system-action:banana"),
            None
        );
        assert_eq!(
            LauncherState::system_action_of("system-action:lock-screen"),
            Some(SystemActionId::LockScreen)
        );
    }

    #[test]
    fn an_empty_query_finds_no_system_action() {
        let launcher = launcher(vec![]);
        assert!(launcher.search("").is_empty());
    }

    // MARK: - The calculator's row

    #[test]
    fn a_calculation_is_a_row_of_its_own() {
        let row = calculator_row("10 km to m").expect("the query is a conversion");
        assert_eq!(row.name, "10,000 m");
        assert_eq!(row.detail, "10 km");
        assert_eq!(row.kind, CALCULATOR_SECTION);
        assert_eq!(row.target, "10000 m");
        assert!(row.id.starts_with(CALCULATOR_PREFIX));
        assert!(!row.needs_confirm);
    }

    #[test]
    fn the_calculator_row_comes_first() {
        let launcher = launcher(vec![program("Notepad")]);
        let rows = launcher.search("2+2");
        assert_eq!(rows.first().expect("a row").kind, CALCULATOR_SECTION);
        assert_eq!(rows.first().expect("a row").name, "4");
    }

    #[test]
    fn a_number_that_only_repeats_itself_is_not_a_calculation() {
        assert!(calculator_row("5").is_none());
        assert!(calculator_row("").is_none());
        assert!(calculator_row("notepad").is_none());
    }

    #[test]
    fn a_percentage_is_a_row_of_its_own() {
        let row = calculator_row("20% off 500").expect("the query is a discount");
        assert_eq!(row.name, "400");
        assert_eq!(row.detail, "20% off 500");
        assert_eq!(row.kind, CALCULATOR_SECTION);
    }

    #[test]
    fn an_amount_of_money_is_a_row_of_its_own() {
        let row = calculator_row("20% discount off $100").expect("the query is a money discount");
        assert_eq!(row.name, "80.00 USD");
        assert_eq!(row.kind, CALCULATOR_SECTION);
    }

    // MARK: - The commands

    #[test]
    fn a_built_in_command_is_found_by_its_name() {
        let launcher = launcher(vec![]);
        let rows = launcher.search("quit yal");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Quit YAL");
        assert_eq!(rows[0].kind, COMMAND_SECTION);
        assert_eq!(rows[0].id, "command:quit");
    }

    #[test]
    fn a_built_in_command_names_the_pane_it_belongs_to() {
        let launcher = launcher(vec![]);
        let rows = launcher.search("support yal");
        assert_eq!(rows[0].detail, "Commands");
    }

    #[test]
    fn a_built_in_command_that_is_switched_off_is_not_offered() {
        let mut launcher = launcher(vec![]);
        let mut settings = CommandSettings::new();
        settings.switches.hidden.insert(CommandId::Quit);
        launcher.set_command_settings(settings);
        assert!(launcher.search("quit yal").is_empty());
    }

    #[test]
    fn a_built_in_command_can_be_given_an_alias() {
        let mut launcher = launcher(vec![]);
        let mut settings = CommandSettings::new();
        settings.set_alias(CommandId::Quit, Some("Leave".to_string()));
        launcher.set_command_settings(settings);
        let rows = launcher.search("leave");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Leave");
    }

    #[test]
    fn a_custom_command_is_found_by_its_name() {
        let mut launcher = launcher(vec![]);
        launcher.set_custom_commands(vec![CustomCommand::new("Nap", "Start-Sleep 5")]);
        let rows = launcher.search("nap");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Nap");
        assert_eq!(rows[0].kind, CUSTOM_COMMAND_SECTION);
        assert_eq!(rows[0].detail, "Start-Sleep 5");
        assert!(rows[0].id.starts_with("custom-command:"));
    }

    #[test]
    fn a_custom_command_that_is_switched_off_is_not_offered() {
        let mut launcher = launcher(vec![]);
        let mut command = CustomCommand::new("Nap", "Start-Sleep 5");
        command.is_enabled = false;
        launcher.set_custom_commands(vec![command]);
        assert!(launcher.search("nap").is_empty());
    }

    #[test]
    fn a_custom_command_taken_out_of_the_main_search_is_not_offered() {
        let mut launcher = launcher(vec![]);
        let mut command = CustomCommand::new("Nap", "Start-Sleep 5");
        command.shows_in_root_search = false;
        launcher.set_custom_commands(vec![command]);
        assert!(launcher.search("nap").is_empty());
    }

    #[test]
    fn a_custom_command_carries_the_values_it_asks_for_and_asks_first() {
        let mut launcher = launcher(vec![]);
        let mut command = CustomCommand::new("Move", "Move-Item $1 $2");
        command.arguments = vec![
            tc_commands::model::CustomCommandArgument::new("From", false),
            tc_commands::model::CustomCommandArgument::new("To", true),
        ];
        let id = command.entry_id();
        launcher.set_custom_commands(vec![command]);
        let rows = launcher.search("move");
        assert_eq!(rows[0].arguments.len(), 2);
        assert_eq!(rows[0].arguments[0].name, "From");
        assert!(rows[0].needs_confirm, "a command asks before it runs");
        assert!(launcher.custom_command_of(&id).is_some());
    }

    #[test]
    fn the_custom_command_names_the_values_it_asks_for() {
        let mut launcher = launcher(vec![]);
        let mut command = CustomCommand::new("Move", "Move-Item $1");
        command.arguments = vec![tc_commands::model::CustomCommandArgument::new(
            "From", false,
        )];
        launcher.set_custom_commands(vec![command]);
        let rows = launcher.search("move");
        assert_eq!(rows[0].arguments.len(), 1);
        assert!(!rows[0].arguments[0].is_optional);
    }

    #[test]
    fn calc_ans_chaining_uses_last_committed_numeric_answer() {
        let launcher = launcher(vec![]);
        assert_eq!(launcher.last_calc_answer(), None);
        launcher.set_last_calc_answer(parse_numeric_answer("42"));
        assert_eq!(launcher.last_calc_answer(), Some(42.0));

        let rows = launcher.search("ans * 2");
        let first = rows.first().expect("chained calculation result");
        assert_eq!(first.kind, CALCULATOR_SECTION);
        assert_eq!(first.name, "84");

        // Also extracts leading number from unit/currency answers.
        assert_eq!(parse_numeric_answer("8,440.50 INR"), Some(8440.5));
        assert_eq!(parse_numeric_answer("10000 m"), Some(10000.0));
        assert_eq!(parse_numeric_answer("#ff5733"), None);
    }

    #[test]
    fn paste_sequentially_command_is_listed_and_resolvable() {
        let launcher = launcher(vec![]);
        let rows = launcher.search("paste sequentially");
        assert!(rows
            .iter()
            .any(|row| row.id == CommandId::PasteSequentially.entry_id()));
        let resolved = launcher
            .row_for_entry_id(CommandId::PasteSequentially.entry_id())
            .expect("resolve PasteSequentially by entry_id");
        assert_eq!(resolved.name, "Paste Sequentially");
        assert_eq!(resolved.kind, COMMAND_SECTION);
    }

    #[test]
    fn row_for_entry_id_resolves_apps_actions_window_commands_custom_and_settings() {
        let mut launcher = launcher(vec![program("Visual Studio Code")]);
        let custom = CustomCommand::new("Deploy", "echo deploy");
        let custom_id = custom.entry_id();
        launcher.set_custom_commands(vec![custom]);

        let app_id = launcher.entries[0].program.id.clone();
        let app_row = launcher.row_for_entry_id(&app_id).expect("app row");
        assert_eq!(app_row.name, "Visual Studio Code");
        assert_eq!(app_row.kind, "Applications");

        let sys_row = launcher
            .row_for_entry_id("system-action:lock-screen")
            .expect("system action row");
        assert_eq!(sys_row.kind, SYSTEM_ACTION_SECTION);

        let win_row = launcher
            .row_for_entry_id("window-command:always-on-top")
            .expect("window command row");
        assert_eq!(win_row.kind, WINDOW_COMMAND_SECTION);

        let custom_row = launcher
            .row_for_entry_id(&custom_id)
            .expect("custom command row");
        assert_eq!(custom_row.name, "Deploy");
        assert_eq!(custom_row.kind, CUSTOM_COMMAND_SECTION);

        let setting_row = launcher
            .row_for_entry_id("win-setting:display")
            .expect("windows setting row");
        assert_eq!(setting_row.name, "Display");

        assert!(launcher.row_for_entry_id("unknown:entry").is_none());
    }

    #[test]
    fn list_directory_rows_filters_by_query_type_and_hidden_flag() {
        let dir = std::env::temp_dir().join(format!(
            "yal-list-dir-rows-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("SubFolder")).expect("create subdir");
        std::fs::write(dir.join("notes.md"), "hello").expect("create md");
        std::fs::write(dir.join("photo.png"), "png").expect("create png");
        std::fs::write(dir.join(".hidden.txt"), "secret").expect("create hidden");

        let visible = list_directory_rows(&dir, "", FileType::All, false);
        assert_eq!(visible.len(), 3);
        // Directories come first.
        assert_eq!(visible[0].name, "SubFolder");
        assert_eq!(visible[0].is_dir, Some(true));

        let with_hidden = list_directory_rows(&dir, "", FileType::All, true);
        assert!(with_hidden.iter().any(|r| r.name == ".hidden.txt"));

        let images_only = list_directory_rows(&dir, "", FileType::Images, false);
        assert_eq!(images_only.len(), 1);
        assert_eq!(images_only[0].name, "photo.png");

        let query_match = list_directory_rows(&dir, "notes", FileType::Documents, false);
        assert_eq!(query_match.len(), 1);
        assert_eq!(query_match[0].name, "notes.md");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn power_tool_commands_are_searchable_by_name_detail_and_keywords() {
        let launcher = launcher(vec![]);

        for query in ["ocr", "normcap", "qr", "qrcode"] {
            let rows = launcher.search(query);
            assert!(
                rows.iter()
                    .any(|row| row.id == CMD_SCREEN_OCR && row.kind == COMMAND_SECTION),
                "expected `{query}` to find `{CMD_SCREEN_OCR}`"
            );
        }

        for query in ["eyedropper", "oklch"] {
            let rows = launcher.search(query);
            assert!(
                rows.iter()
                    .any(|row| row.id == CMD_COLOR_PICKER && row.kind == COMMAND_SECTION),
                "expected `{query}` to find `{CMD_COLOR_PICKER}`"
            );
        }

        for query in ["wcag", "color history"] {
            let rows = launcher.search(query);
            assert!(
                rows.iter()
                    .any(|row| row.id == CMD_COLOR_HISTORY && row.kind == COMMAND_SECTION),
                "expected `{query}` to find `{CMD_COLOR_HISTORY}`"
            );
        }

        for query in ["welcome", "onboarding", "confetti", "getting started"] {
            let rows = launcher.search(query);
            assert!(
                rows.iter()
                    .any(|row| row.id == CMD_WELCOME_GUIDE && row.kind == COMMAND_SECTION),
                "expected `{query}` to find `{CMD_WELCOME_GUIDE}`"
            );
        }
    }

    #[test]
    fn row_for_entry_id_resolves_all_power_tool_commands() {
        let launcher = launcher(vec![]);
        for (id, expected_name) in [
            (CMD_SCREEN_OCR, "Extract Text (OCR)"),
            (CMD_COLOR_PICKER, "Pick Color"),
            (CMD_COLOR_HISTORY, "Color History"),
            (CMD_WELCOME_GUIDE, "Show Welcome Guide"),
        ] {
            assert!(is_power_tool_command(id));
            let row = launcher
                .row_for_entry_id(id)
                .expect("resolve power-tool command row");
            assert_eq!(row.id, id);
            assert_eq!(row.target, id);
            assert_eq!(row.name, expected_name);
            assert_eq!(row.kind, COMMAND_SECTION);
            assert!(!row.needs_confirm);
            assert_eq!(row.is_dir, None);
            assert!(row.arguments.is_empty());
        }
        assert!(!is_power_tool_command("command:unknown"));
        assert!(power_tool_row("command:unknown").is_none());
    }
}
