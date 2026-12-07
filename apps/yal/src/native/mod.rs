//! The native palette: the Direct2D window the user types into.
//!
//! Pure Win32 + Direct2D + DirectWrite — no WebView2, no browser runtime.
//! Routes every native screen cleanly inside one always-ready window:
//! Launcher (with Calculator `ans`, Quicklinks, Snippets, Windows Settings),
//! Clipboard History, 2D Color Emoji Grid, Snippets Browser & Wizard, Quick
//! Notes, Quicklinks & `Tab` Inline Arguments, File Search, Window Switcher,
//! Calculator History, Shell Runner, floating `Ctrl+K` Action Panel,
//! Master-Detail preview panes, Pop-to-Root timer, and live-themed Settings.

mod actions;
mod activate;
mod render_model;
mod screens_nav;
mod settings;
mod settings_window_bridge;
mod state;
#[cfg(test)]
mod tests;

pub use state::{
    NativeContext, PopToRootPolicy, COMMAND_DISPATCH_HOTKEY, COMMAND_HOTKEY_CAPTURED,
    COMMAND_OPEN_SETTINGS, INLINE_SNIPPET_PREFIX, ROOT_QUICKLINK_PREFIX,
};

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tc_core::CommandId;
use tc_platform::{Clipboard, FileSystem, Settings};
use tc_platform_win::HotkeyTrigger;
use tc_ui::{
    Model, OnboardingEvent, OnboardingReply, OnboardingStep, OnboardingWindow, Palette,
    PaletteEvent, PaletteHandle, PaletteReply, SettingsWindow, Theme, ToastKind, ToastModel,
    Tokens,
};

use crate::hotkeys::{self, BINDING_LAUNCHER_TOGGLE};
use crate::launcher::{
    is_power_tool_command, LauncherState, CMD_COLOR_HISTORY, CMD_COLOR_PICKER, CMD_SCREEN_OCR,
    CMD_SCREEN_TRANSLATE, CMD_WELCOME_GUIDE, RANKING_FILE,
};
use crate::onboarding::{
    self, COMMAND_ONBOARDING_CAPTURE_DONE, COMMAND_ONBOARDING_FINISHED,
    COMMAND_ONBOARDING_HOTKEY_FIRED, COMMAND_OPEN_ONBOARDING,
};
use crate::open::Runner;
use crate::screens::{
    calc_history_model, color_history_model, create_note_model, create_quicklink_model,
    create_snippet_model, edit_setting_value_model, emoji_model, files_model, notes_model,
    ocr_preview_model, quicklink_arg_model, quicklinks_model, run_shell_model, set_alias_model,
    snippets_model, status_screen_model, windows_model,
};
use crate::tools::{self, COMMAND_OPEN_COLOR_INSPECTOR, COMMAND_OPEN_OCR_PREVIEW};

use actions::{handle_action, handle_action_menu_choice};
use activate::{
    handle_activate, handle_copy_chord, handle_editor_submit, handle_escape_or_back,
    handle_quaternary, handle_tertiary, paste_next_from_queue,
};
use render_model::{
    apply_recording_overlay, build_clipboard_screen_model, build_root_search_rows,
    model_for_with_icons, rebuild_current_model, supports_selection_detail_fast_path,
    update_model_for_selection,
};
use screens_nav::{
    enter_about, enter_calc_history, enter_clipboard, enter_color_history, enter_create_note,
    enter_create_quicklink, enter_create_snippet, enter_emoji, enter_files, enter_launcher,
    enter_notes, enter_quicklink_arg, enter_quicklinks, enter_run_shell, enter_settings,
    enter_snippets, enter_switch_windows, filter_windows, run_export_backup,
    spawn_import_backup_dialog, spawn_import_raycast_dialog, suggestions_with_favorites,
};
use settings::{collect_settings_rows, settings_model_for, theme_from_settings};
use settings_window_bridge::{
    build_settings_snapshot, deliver_settings_hotkey_capture, open_or_focus_settings_window,
    SettingsCaptureBridge, COMMAND_SETTINGS_CAPTURE_DONE,
};
use state::{
    lock_or_recover, lock_shown, pop_to_root_policy, spawn_icon_worker, CapturedHotkeyEvent,
    IconCache, Mode, RecordingTarget, Shown, COMMAND_SHOW_STATUS, KEY_POSITION_X, KEY_POSITION_Y,
};

/// The native palette window.
pub struct NativePalette {
    palette: Palette,
}

impl NativePalette {
    /// Opens the palette on the current thread (standalone mode: exits on dismiss/activate).
    pub fn open(
        launcher: Arc<LauncherState>,
        runner: Arc<Runner>,
        theme: Theme,
    ) -> Result<NativePalette, String> {
        let palette = build(launcher, runner, None, true, theme)?;
        Ok(NativePalette { palette })
    }

    /// Opens the palette on the current thread with full application context.
    pub fn open_with_context(
        launcher: Arc<LauncherState>,
        runner: Arc<Runner>,
        context: NativeContext,
        theme: Theme,
    ) -> Result<NativePalette, String> {
        let palette = build(launcher, runner, Some(context), false, theme)?;
        Ok(NativePalette { palette })
    }

    pub fn handle(&self) -> PaletteHandle {
        self.palette.handle()
    }

    pub fn show(&self) {
        self.palette.show();
    }

    pub fn run(&self) {
        self.palette.run();
    }
}

fn open_or_focus_onboarding(
    ctx: &Arc<NativeContext>,
    shown_lock: &Arc<Mutex<Shown>>,
    handle_slot: &Arc<Mutex<Option<PaletteHandle>>>,
    onboarding_window: &Rc<RefCell<Option<OnboardingWindow>>>,
    onboarding_hotkey_label: &Rc<RefCell<String>>,
) {
    if let Some(existing) = onboarding_window.borrow().as_ref() {
        if existing.is_open() {
            existing.focus();
            return;
        }
    }
    let _ = onboarding_window.borrow_mut().take();

    // Cancel any active Settings hotkey recording and mark palette hidden
    // without holding `MutexGuard<Shown>` across Win32 calls or `OnboardingWindow::open`.
    {
        let mut shown = lock_shown(shown_lock);
        shown.visible = false;
        shown.action_menu_open = false;
        shown.compact_expanded = false;
        shown.recording_hotkey = None;
    }
    ctx.hotkeys.cancel_capture();

    let is_replay = ctx.onboarding.take_replay_flag();
    let gen = ctx.onboarding.enter();
    let config =
        onboarding::build_onboarding_config(&*ctx.settings, ctx.hotkeys.has_service(), is_replay);
    let theme = onboarding::resolve_theme_for_appearance(config.appearance);
    *onboarding_hotkey_label.borrow_mut() = config.hotkey_label.clone();

    let cb_ctx = Arc::clone(ctx);
    let cb_handle_slot = Arc::clone(handle_slot);
    let cb_hotkey_label = Rc::clone(onboarding_hotkey_label);
    let callback = Box::new(move |ev: OnboardingEvent| -> OnboardingReply {
        match ev {
            OnboardingEvent::StartHotkeyCapture => {
                let bridge = Arc::clone(&cb_ctx.onboarding);
                let h_slot = Arc::clone(&cb_handle_slot);
                let started = cb_ctx.hotkeys.begin_capture(move |res| {
                    bridge.store_capture(gen, res);
                    if let Some(handle) = *lock_or_recover(&h_slot) {
                        tc_ui::post_command(handle, COMMAND_ONBOARDING_CAPTURE_DONE);
                    }
                });
                if started {
                    OnboardingReply::None
                } else {
                    OnboardingReply::CaptureUnavailable(
                        "Global hotkey service is unavailable".to_string(),
                    )
                }
            }
            OnboardingEvent::CancelHotkeyCapture => {
                cb_ctx.hotkeys.cancel_capture();
                OnboardingReply::None
            }
            OnboardingEvent::ResetHotkey => {
                cb_ctx.hotkeys.cancel_capture();
                let default_trigger = HotkeyTrigger::default_launcher();
                *cb_hotkey_label.borrow_mut() = default_trigger.format();
                cb_ctx
                    .hotkeys
                    .preview_launcher_hotkey(&cb_ctx.settings, default_trigger);
                OnboardingReply::None
            }
            OnboardingEvent::HotkeyUpdated(label) => {
                *cb_hotkey_label.borrow_mut() = label.clone();
                if let Some(trigger) = HotkeyTrigger::parse(&label) {
                    cb_ctx
                        .hotkeys
                        .preview_launcher_hotkey(&cb_ctx.settings, trigger);
                }
                OnboardingReply::None
            }
            OnboardingEvent::PreviewAppearance(app) => {
                OnboardingReply::ApplyTheme(Box::new(onboarding::resolve_theme_for_appearance(app)))
            }
            OnboardingEvent::StepChanged(step) => {
                cb_ctx
                    .onboarding
                    .set_waiting(gen, step == OnboardingStep::Ready);
                OnboardingReply::None
            }
            OnboardingEvent::Finished(outcome) => {
                cb_ctx.onboarding.exit(gen);
                cb_ctx.hotkeys.cancel_capture();
                cb_ctx.onboarding.store_finish(outcome);
                if let Some(handle) = *lock_or_recover(&cb_handle_slot) {
                    tc_ui::post_command(handle, COMMAND_ONBOARDING_FINISHED);
                }
                OnboardingReply::None
            }
        }
    });

    match OnboardingWindow::open(config, theme, callback) {
        Ok(win) => {
            *onboarding_window.borrow_mut() = Some(win);
        }
        Err(error) => {
            ctx.onboarding.exit(gen);
            eprintln!("yal: onboarding window unavailable: {error}");
        }
    }
}

struct CachedDetailModel {
    mode: Mode,
    query: String,
    show_detail: bool,
    model: Model,
}

fn build(
    launcher: Arc<LauncherState>,
    runner: Arc<Runner>,
    context: Option<NativeContext>,
    quit_on_close: bool,
    theme: Theme,
) -> Result<Palette, String> {
    let icons: Arc<Mutex<IconCache>> = Arc::new(Mutex::new(IconCache::default()));
    let handle_slot: Arc<Mutex<Option<PaletteHandle>>> = Arc::new(Mutex::new(None));
    let icon_tx = spawn_icon_worker(Arc::clone(&icons), Arc::clone(&handle_slot));
    let shown: Arc<Mutex<Shown>> = Arc::new(Mutex::new(Shown::new(icons, icon_tx)));
    let context = context.map(Arc::new);
    let onboarding_window: Rc<RefCell<Option<OnboardingWindow>>> = Rc::new(RefCell::new(None));
    let onboarding_hotkey_label: Rc<RefCell<String>> =
        Rc::new(RefCell::new(HotkeyTrigger::default_launcher().format()));
    let settings_window: Rc<RefCell<Option<SettingsWindow>>> = Rc::new(RefCell::new(None));
    let settings_capture: Arc<SettingsCaptureBridge> = Arc::new(SettingsCaptureBridge::default());
    let last_detail_model: Rc<RefCell<Option<CachedDetailModel>>> = Rc::new(RefCell::new(None));

    let rows = suggestions_with_favorites(&launcher, context.as_deref());
    let initial_model = {
        let mut guard = lock_shown(&shown);
        guard.rows = rows.clone();
        model_for_with_icons("", &rows, true, 0, context.as_deref(), &guard)
    };

    let handler_shown = Arc::clone(&shown);
    let handler_launcher = launcher;
    let handler_runner = runner;
    let handler_context = context.clone();
    let handler_handle = Arc::clone(&handle_slot);
    let handler_onboarding = Rc::clone(&onboarding_window);
    let handler_onboarding_hotkey = Rc::clone(&onboarding_hotkey_label);
    let handler_settings_win = Rc::clone(&settings_window);
    let handler_settings_capture = Arc::clone(&settings_capture);
    let handler_last_detail_model = Rc::clone(&last_detail_model);

    let close_reply = move || {
        if quit_on_close {
            PaletteReply::Quit
        } else {
            PaletteReply::Close
        }
    };

    let close_with_hud = move |msg: String| {
        if quit_on_close {
            PaletteReply::Quit
        } else {
            PaletteReply::CloseWithHud(msg)
        }
    };

    let handler = move |event: PaletteEvent| -> PaletteReply {
        let mut used_selection_fast_path = false;
        let reply = (|| -> PaletteReply {
            match event {
                PaletteEvent::Shown => {
                    let mut shown = lock_shown(&handler_shown);
                    shown.visible = true;
                    shown.action_menu_open = false;
                    let policy = handler_context
                        .as_deref()
                        .map(|ctx| pop_to_root_policy(&ctx.settings))
                        .unwrap_or(PopToRootPolicy::DEFAULT);
                    let should_reset = policy.should_reset(shown.last_dismissed_at, Instant::now());

                    if shown.mode != Mode::Launcher {
                        if matches!(shown.mode, Mode::EditSettingValue { masked: true, .. }) {
                            // Never retain or re-display a partially typed API key across hides.
                            shown.query.clear();
                            if let Some(ctx) = handler_context.as_ref() {
                                return enter_settings(ctx, &mut shown);
                            }
                            return enter_launcher(
                                &handler_launcher,
                                handler_context.as_deref(),
                                &mut shown,
                                true,
                            );
                        }
                        if should_reset {
                            if let Some(ctx) = handler_context.as_ref() {
                                ctx.palette.back_to_root();
                            }
                            return enter_launcher(
                                &handler_launcher,
                                handler_context.as_deref(),
                                &mut shown,
                                true,
                            );
                        }
                        if matches!(shown.mode, Mode::EditClipboard { .. }) {
                            return PaletteReply::Keep;
                        }
                        let saved_query = shown.query.clone();
                        if let Some(model) =
                            rebuild_current_model(handler_context.as_deref(), &mut shown, None)
                        {
                            return PaletteReply::UpdateWithEdit(saved_query, model);
                        }
                    }

                    if !should_reset && !shown.query.is_empty() {
                        let saved_query = shown.query.clone();
                        let rows = build_root_search_rows(
                            &handler_launcher,
                            handler_context.as_deref(),
                            &saved_query,
                        );
                        shown.rows = rows.clone();
                        let sel = shown.selected.min(rows.len().saturating_sub(1));
                        shown.selected = sel;
                        let model = model_for_with_icons(
                            &saved_query,
                            &rows,
                            false,
                            sel,
                            handler_context.as_deref(),
                            &shown,
                        );
                        return PaletteReply::UpdateWithEdit(saved_query, model);
                    }
                    if let Some(ctx) = handler_context.as_ref() {
                        ctx.palette.back_to_root();
                    }
                    enter_launcher(
                        &handler_launcher,
                        handler_context.as_deref(),
                        &mut shown,
                        false,
                    )
                }
                PaletteEvent::Refresh => {
                    let mut shown = lock_shown(&handler_shown);
                    match shown.mode {
                        Mode::Launcher => {
                            let query = shown.query.clone();
                            let is_suggestions = query.trim().is_empty();
                            let rows = if is_suggestions {
                                shown.rows.clone()
                            } else {
                                let fresh = build_root_search_rows(
                                    &handler_launcher,
                                    handler_context.as_deref(),
                                    &query,
                                );
                                shown.rows = fresh.clone();
                                fresh
                            };
                            let sel = shown.selected.min(rows.len().saturating_sub(1));
                            shown.selected = sel;
                            PaletteReply::Update(model_for_with_icons(
                                &query,
                                &rows,
                                is_suggestions,
                                sel,
                                handler_context.as_deref(),
                                &shown,
                            ))
                        }
                        Mode::Files => {
                            shown.invalidate_file_dir_cache_if_stale(Duration::from_millis(1500));
                            let query = shown.query.clone();
                            let filter = shown.file_filter;
                            let current_dir = shown.file_dir.clone();
                            let rows = shown.filtered_file_rows(&handler_launcher, &query);
                            let indexing = handler_context
                                .as_ref()
                                .is_some_and(|c| c.features.is_file_indexing());
                            let sel = shown.selected.min(rows.len().saturating_sub(1));
                            let show_detail = shown.show_detail;
                            shown.file_rows = rows.clone();
                            shown.selected = sel;
                            PaletteReply::Update(files_model(
                                &query,
                                &rows,
                                filter,
                                current_dir.as_deref(),
                                indexing,
                                sel,
                                show_detail,
                                |target| shown.lookup_or_queue_icon(target),
                            ))
                        }
                        Mode::Clipboard => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            let query = shown.query.clone();
                            let filter = shown.clipboard_filter;
                            let items = ctx.features.search_clipboard_view(&query, filter);
                            let sel = shown.selected.min(items.len().saturating_sub(1));
                            shown.clipboard_items = items.clone();
                            shown.selected = sel;
                            let mut model =
                                build_clipboard_screen_model(ctx, &mut shown, &query, &items, sel);
                            apply_recording_overlay(&mut model, &shown);
                            PaletteReply::Update(model)
                        }
                        Mode::RunShell => {
                            let query = shown.query.clone();
                            let last = shown.last_shell_output.clone();
                            PaletteReply::Update(run_shell_model(&query, last.as_deref()))
                        }
                        Mode::ColorHistory => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            let query = shown.query.clone();
                            let entries = ctx.features.color_history_items(&query);
                            let sel = shown.selected.min(entries.len().saturating_sub(1));
                            shown.color_entries = entries.clone();
                            shown.selected = sel;
                            let fmt = tools::configured_color_format(&*ctx.settings);
                            PaletteReply::Update(color_history_model(
                                &query,
                                &entries,
                                sel,
                                shown.show_detail,
                                fmt,
                            ))
                        }
                        Mode::EditClipboard { .. } => PaletteReply::Keep,
                        _ => PaletteReply::Keep,
                    }
                }
                PaletteEvent::SelectionChanged(idx) => {
                    let mut shown = lock_shown(&handler_shown);
                    if matches!(shown.mode, Mode::EditClipboard { .. }) {
                        return PaletteReply::Keep;
                    }
                    shown.selected = idx;
                    if shown.action_menu_open {
                        return PaletteReply::Keep;
                    }
                    if shown.recording_hotkey.is_none()
                        && supports_selection_detail_fast_path(&shown.mode)
                    {
                        let mut cache_slot = handler_last_detail_model.borrow_mut();
                        if let Some(cached) = cache_slot.as_mut() {
                            if cached.mode == shown.mode
                                && cached.query == shown.query
                                && cached.show_detail == shown.show_detail
                                && update_model_for_selection(
                                    &mut cached.model,
                                    handler_context.as_deref(),
                                    &mut shown,
                                )
                            {
                                used_selection_fast_path = true;
                                return PaletteReply::Update(cached.model.clone());
                            }
                        }
                    }
                    match rebuild_current_model(handler_context.as_deref(), &mut shown, None) {
                        Some(model) => PaletteReply::Update(model),
                        None => PaletteReply::Keep,
                    }
                }
                PaletteEvent::Command(COMMAND_OPEN_SETTINGS) | PaletteEvent::OpenSettings => {
                    let Some(ctx) = handler_context.as_ref() else {
                        return PaletteReply::Keep;
                    };
                    let was_visible = lock_or_recover(&handler_handle)
                        .map(tc_ui::is_visible)
                        .unwrap_or(false);
                    open_or_focus_settings_window(
                        ctx,
                        &handler_launcher,
                        &handler_shown,
                        &handler_handle,
                        &handler_settings_win,
                        &handler_settings_capture,
                    );
                    // Close without restoring `previous_foreground` so the newly focused
                    // Settings window is never buried behind the previously active app.
                    if was_visible {
                        PaletteReply::CloseNoRestore
                    } else {
                        PaletteReply::Keep
                    }
                }
                PaletteEvent::Command(COMMAND_SETTINGS_CAPTURE_DONE) => {
                    if let Some(ctx) = handler_context.as_ref() {
                        deliver_settings_hotkey_capture(
                            ctx,
                            &handler_settings_win,
                            &handler_settings_capture,
                        );
                    }
                    PaletteReply::Keep
                }
                PaletteEvent::Command(COMMAND_OPEN_OCR_PREVIEW) => {
                    let Some(ctx) = handler_context.as_ref() else {
                        return PaletteReply::Keep;
                    };
                    let Some(state) = ctx.tools.take_pending_ocr_preview() else {
                        return PaletteReply::Keep;
                    };
                    let mut shown = lock_shown(&handler_shown);
                    shown.visible = true;
                    shown.mode = Mode::OcrPreview;
                    shown.query.clear();
                    shown.selected = 0;
                    shown.action_menu_open = false;
                    let model = ocr_preview_model(&state, 0);
                    shown.ocr_preview = Some(state);
                    PaletteReply::Navigate(model)
                }
                PaletteEvent::Command(COMMAND_OPEN_COLOR_INSPECTOR) => {
                    let Some(ctx) = handler_context.as_ref() else {
                        return PaletteReply::Keep;
                    };
                    let pending_hex = ctx.tools.take_pending_color_hex();
                    let mut shown = lock_shown(&handler_shown);
                    shown.visible = true;
                    enter_color_history(ctx, &mut shown, pending_hex.as_deref())
                }
                PaletteEvent::Command(COMMAND_SHOW_STATUS) => {
                    let mut shown = lock_shown(&handler_shown);
                    let Some((badge, title, detail, refresh_theme)) = shown.pending_status.take()
                    else {
                        return PaletteReply::Keep;
                    };
                    shown.visible = true;
                    shown.mode = Mode::Status;
                    shown.query.clear();
                    shown.selected = 0;
                    shown.action_menu_open = false;
                    let model = status_screen_model(&badge, &title, &detail, Vec::new());
                    if refresh_theme {
                        if let Some(ctx) = handler_context.as_ref() {
                            let fresh_theme = theme_from_settings(&ctx.settings);
                            if let Some(win) = handler_settings_win.borrow().as_ref() {
                                if win.is_open() {
                                    win.apply_update(
                                        build_settings_snapshot(ctx),
                                        Some(fresh_theme),
                                        None,
                                        false,
                                    );
                                }
                            }
                            return PaletteReply::UpdateTheme(Box::new(fresh_theme), model);
                        }
                    }
                    PaletteReply::Navigate(model)
                }
                PaletteEvent::Command(COMMAND_HOTKEY_CAPTURED) => {
                    let Some(ctx) = handler_context.as_ref() else {
                        return PaletteReply::Keep;
                    };
                    let mut shown = lock_shown(&handler_shown);
                    let Some(event) = lock_or_recover(&shown.captured_hotkey).take() else {
                        shown.recording_hotkey = None;
                        return PaletteReply::Keep;
                    };
                    let trigger = match event {
                        CapturedHotkeyEvent::Trigger(t) => t,
                        CapturedHotkeyEvent::Cancelled => {
                            shown.recording_hotkey = None;
                            let toast = ToastModel {
                                kind: ToastKind::Info,
                                message: "Hotkey recording cancelled".to_string(),
                            };
                            return match rebuild_current_model(Some(ctx), &mut shown, Some(toast)) {
                                Some(model) => PaletteReply::Update(model),
                                None => PaletteReply::Keep,
                            };
                        }
                    };
                    let Some(target) = shown.recording_hotkey.take() else {
                        return PaletteReply::Keep;
                    };
                    let formatted = trigger.format();
                    let toast = match target {
                        RecordingTarget::Launcher => {
                            if let Some(conflict) = hotkeys::check_hotkey_conflict(
                                &*ctx.settings,
                                trigger,
                                Some(BINDING_LAUNCHER_TOGGLE),
                            ) {
                                ToastModel {
                                    kind: ToastKind::Error,
                                    message: hotkeys::conflict_message(conflict),
                                }
                            } else {
                                let _ = hotkeys::save_launcher_hotkey(&*ctx.settings, trigger);
                                ctx.hotkeys.reload_bindings(&ctx.settings);
                                if shown.mode == Mode::Settings {
                                    let q = shown.query.clone();
                                    shown.settings_rows = collect_settings_rows(ctx, &q);
                                }
                                ToastModel {
                                    kind: ToastKind::Success,
                                    message: format!("Launcher hotkey set to {formatted}"),
                                }
                            }
                        }
                        RecordingTarget::Command { entry_id, title } => {
                            let binding_id = hotkeys::command_binding_id(&entry_id);
                            if let Some(conflict) = hotkeys::check_hotkey_conflict(
                                &*ctx.settings,
                                trigger,
                                Some(&binding_id),
                            ) {
                                ToastModel {
                                    kind: ToastKind::Error,
                                    message: hotkeys::conflict_message(conflict),
                                }
                            } else {
                                let _ = hotkeys::set_command_hotkey(
                                    &*ctx.settings,
                                    &entry_id,
                                    Some(trigger),
                                );
                                ctx.hotkeys.reload_bindings(&ctx.settings);
                                if shown.mode == Mode::Settings {
                                    let q = shown.query.clone();
                                    shown.settings_rows = collect_settings_rows(ctx, &q);
                                }
                                ToastModel {
                                    kind: ToastKind::Success,
                                    message: format!("Hotkey {formatted} bound to {title}"),
                                }
                            }
                        }
                    };
                    match rebuild_current_model(Some(ctx), &mut shown, Some(toast)) {
                        Some(model) => PaletteReply::Update(model),
                        None => PaletteReply::Keep,
                    }
                }
                PaletteEvent::Command(COMMAND_DISPATCH_HOTKEY) => {
                    let Some(ctx) = handler_context.as_ref() else {
                        return PaletteReply::Keep;
                    };
                    let Some(entry_id) = lock_or_recover(&ctx.pending_hotkey_command).take() else {
                        return PaletteReply::Keep;
                    };
                    let mut shown = lock_shown(&handler_shown);
                    if let Some(ql_name) = entry_id.strip_prefix(ROOT_QUICKLINK_PREFIX) {
                        if let Some(link) = ctx
                            .features
                            .search_quicklinks("")
                            .into_iter()
                            .find(|l| l.name.eq_ignore_ascii_case(ql_name))
                        {
                            shown.visible = true;
                            return enter_quicklink_arg(link, true, String::new(), &mut shown);
                        }
                        return PaletteReply::Keep;
                    }
                    if is_power_tool_command(&entry_id) {
                        let actually_visible = lock_or_recover(&handler_handle)
                            .map(tc_ui::is_visible)
                            .unwrap_or(shown.visible);
                        match entry_id.as_str() {
                            CMD_WELCOME_GUIDE => {
                                ctx.onboarding.request_replay(true);
                                shown.visible = false;
                                shown.last_dismissed_at = Some(Instant::now());
                                drop(shown);
                                if let Some(handle) = *lock_or_recover(&handler_handle) {
                                    tc_ui::post_command(handle, COMMAND_OPEN_ONBOARDING);
                                }
                                return if actually_visible {
                                    close_reply()
                                } else {
                                    PaletteReply::Keep
                                };
                            }
                            CMD_COLOR_HISTORY => {
                                if actually_visible && shown.mode == Mode::ColorHistory {
                                    shown.visible = false;
                                    shown.last_dismissed_at = Some(Instant::now());
                                    drop(shown);
                                    return close_reply();
                                }
                                shown.visible = true;
                                return enter_color_history(ctx, &mut shown, None);
                            }
                            CMD_SCREEN_OCR => {
                                let delay = if actually_visible { 110 } else { 0 };
                                shown.visible = false;
                                shown.last_dismissed_at = Some(Instant::now());
                                drop(shown);
                                if let Some(handle) = *lock_or_recover(&handler_handle) {
                                    tools::launch_screen_ocr(
                                        handle,
                                        Arc::clone(&ctx.settings),
                                        Arc::clone(&ctx.tools),
                                        delay,
                                    );
                                }
                                return close_reply();
                            }
                            CMD_SCREEN_TRANSLATE => {
                                let delay = if actually_visible { 110 } else { 0 };
                                shown.visible = false;
                                shown.last_dismissed_at = Some(Instant::now());
                                drop(shown);
                                tools::launch_screen_translate(Arc::clone(&ctx.settings), delay);
                                return close_reply();
                            }
                            CMD_COLOR_PICKER => {
                                let delay = if actually_visible { 110 } else { 0 };
                                shown.visible = false;
                                shown.last_dismissed_at = Some(Instant::now());
                                drop(shown);
                                if let Some(handle) = *lock_or_recover(&handler_handle) {
                                    tools::launch_color_picker(
                                        handle,
                                        Arc::clone(&ctx.features),
                                        Arc::clone(&ctx.settings),
                                        Arc::clone(&ctx.tools),
                                        delay,
                                    );
                                }
                                return close_reply();
                            }
                            _ => return PaletteReply::Keep,
                        }
                    }
                    if let Some(cmd) = LauncherState::command_of(&entry_id) {
                        // Pressing an action's global shortcut while YAL is already showing
                        // that exact screen toggles it closed cleanly (just like Raycast).
                        // Check live Win32 visibility so stale state can never prevent opening.
                        let actually_visible = lock_or_recover(&handler_handle)
                            .map(tc_ui::is_visible)
                            .unwrap_or(shown.visible);
                        let settings_open = handler_settings_win
                            .borrow()
                            .as_ref()
                            .is_some_and(SettingsWindow::is_open);
                        let already_on_target = if cmd == CommandId::Settings {
                            settings_open
                        } else {
                            actually_visible
                                && match cmd {
                                    CommandId::ClipboardHistory => shown.mode == Mode::Clipboard,
                                    CommandId::SearchEmoji => shown.mode == Mode::Emoji,
                                    CommandId::SearchSnippets => shown.mode == Mode::Snippets,
                                    CommandId::SearchFiles => shown.mode == Mode::Files,
                                    CommandId::SwitchWindows => shown.mode == Mode::SwitchWindows,
                                    CommandId::ShowNotes | CommandId::SearchNotes => {
                                        shown.mode == Mode::Notes
                                    }
                                    CommandId::SearchQuicklinks => shown.mode == Mode::Quicklinks,
                                    CommandId::CalculatorHistory => shown.mode == Mode::CalcHistory,
                                    _ => false,
                                }
                        };
                        if already_on_target {
                            if cmd == CommandId::Settings {
                                if let Some(win) = handler_settings_win.borrow().as_ref() {
                                    win.close();
                                }
                                drop(shown);
                                return PaletteReply::Keep;
                            }
                            shown.visible = false;
                            shown.last_dismissed_at = Some(Instant::now());
                            drop(shown);
                            return close_reply();
                        }
                        shown.visible = true;
                        return match cmd {
                            CommandId::ClipboardHistory => enter_clipboard(ctx, &mut shown),
                            CommandId::PasteSequentially => {
                                shown.last_dismissed_at = Some(Instant::now());
                                drop(shown);
                                paste_next_from_queue(ctx, &close_with_hud)
                            }
                            CommandId::SearchEmoji => enter_emoji(ctx, &mut shown),
                            CommandId::SearchSnippets => enter_snippets(ctx, &mut shown),
                            CommandId::CreateSnippet => enter_create_snippet(&mut shown),
                            CommandId::ShowNotes | CommandId::SearchNotes => {
                                enter_notes(ctx, &mut shown)
                            }
                            CommandId::CreateNote => enter_create_note(&mut shown),
                            CommandId::SearchQuicklinks => enter_quicklinks(ctx, &mut shown),
                            CommandId::CreateQuicklink => enter_create_quicklink(&mut shown),
                            CommandId::RunShellCommand => enter_run_shell(&mut shown),
                            CommandId::ExportSettings => {
                                shown.mode = Mode::Status;
                                shown.query.clear();
                                shown.selected = 0;
                                shown.action_menu_open = false;
                                drop(shown);
                                run_export_backup(ctx)
                            }
                            CommandId::ImportSettings => {
                                shown.last_dismissed_at = Some(Instant::now());
                                drop(shown);
                                spawn_import_backup_dialog(
                                    Arc::clone(ctx),
                                    Arc::clone(&handler_launcher),
                                    Arc::clone(&handler_shown),
                                    Arc::clone(&handler_handle),
                                );
                                close_reply()
                            }
                            CommandId::ImportFromRaycast => {
                                shown.last_dismissed_at = Some(Instant::now());
                                drop(shown);
                                spawn_import_raycast_dialog(
                                    Arc::clone(ctx),
                                    Arc::clone(&handler_shown),
                                    Arc::clone(&handler_handle),
                                );
                                close_reply()
                            }
                            CommandId::SearchFiles => {
                                enter_files(&handler_launcher, ctx, &handler_handle, &mut shown)
                            }
                            CommandId::SwitchWindows => enter_switch_windows(&mut shown),
                            CommandId::CalculatorHistory => {
                                enter_calc_history(ctx, &handler_launcher, &mut shown)
                            }
                            CommandId::Settings => {
                                drop(shown);
                                open_or_focus_settings_window(
                                    ctx,
                                    &handler_launcher,
                                    &handler_shown,
                                    &handler_handle,
                                    &handler_settings_win,
                                    &handler_settings_capture,
                                );
                                PaletteReply::CloseNoRestore
                            }
                            CommandId::About => enter_about(&handler_launcher, &mut shown),
                            CommandId::Quit => PaletteReply::Quit,
                            _ => enter_launcher(&handler_launcher, Some(ctx), &mut shown, true),
                        };
                    }
                    PaletteReply::Keep
                }
                PaletteEvent::Command(COMMAND_OPEN_ONBOARDING) => {
                    let Some(ctx) = handler_context.as_ref() else {
                        return PaletteReply::Keep;
                    };
                    let was_visible = lock_or_recover(&handler_handle)
                        .map(tc_ui::is_visible)
                        .unwrap_or(false);
                    open_or_focus_onboarding(
                        ctx,
                        &handler_shown,
                        &handler_handle,
                        &handler_onboarding,
                        &handler_onboarding_hotkey,
                    );
                    if was_visible {
                        PaletteReply::Close
                    } else {
                        PaletteReply::Keep
                    }
                }
                PaletteEvent::Command(COMMAND_ONBOARDING_CAPTURE_DONE) => {
                    let Some(ctx) = handler_context.as_ref() else {
                        return PaletteReply::Keep;
                    };
                    let Some((gen, captured)) = ctx.onboarding.take_capture() else {
                        return PaletteReply::Keep;
                    };
                    if gen != ctx.onboarding.current_generation() {
                        return PaletteReply::Keep;
                    }
                    match captured {
                        Some(trigger) => {
                            let (result, warning) =
                                onboarding::validate_onboarding_hotkey(trigger, &*ctx.settings);
                            if let Some(win) = handler_onboarding.borrow().as_ref() {
                                win.deliver_captured_hotkey(result, warning);
                            }
                        }
                        None => {
                            let current = handler_onboarding_hotkey.borrow().clone();
                            if let Some(win) = handler_onboarding.borrow().as_ref() {
                                win.deliver_captured_hotkey(Ok(current), None);
                            }
                        }
                    }
                    PaletteReply::Keep
                }
                PaletteEvent::Command(COMMAND_ONBOARDING_HOTKEY_FIRED) => {
                    if let Some(win) = handler_onboarding.borrow().as_ref() {
                        if win.is_open() {
                            win.trigger_confetti();
                        }
                    }
                    PaletteReply::Keep
                }
                PaletteEvent::Command(COMMAND_ONBOARDING_FINISHED) => {
                    let _ = handler_onboarding.borrow_mut().take();
                    let Some(ctx) = handler_context.as_ref() else {
                        return PaletteReply::Keep;
                    };
                    let Some(outcome) = ctx.onboarding.take_finish() else {
                        return PaletteReply::Keep;
                    };
                    let (new_theme, _open_palette, toast_msg) =
                        onboarding::commit_onboarding_outcome(
                            &outcome,
                            &ctx.settings,
                            &ctx.palette,
                            &ctx.hotkeys,
                        );
                    ctx.palette.back_to_root();
                    let rows = suggestions_with_favorites(&handler_launcher, Some(ctx));
                    let mut shown = lock_shown(&handler_shown);
                    shown.visible = true;
                    shown.mode = Mode::Launcher;
                    shown.query.clear();
                    shown.selected = 0;
                    shown.action_menu_open = false;
                    shown.compact_expanded = false;
                    shown.rows = rows.clone();
                    shown.settings_rows.clear();
                    let mut model = model_for_with_icons("", &rows, true, 0, Some(ctx), &shown);
                    if let Some(message) = toast_msg {
                        model.toast = Some(ToastModel {
                            kind: ToastKind::Success,
                            message,
                        });
                    }
                    PaletteReply::UpdateTheme(Box::new(new_theme), model)
                }
                PaletteEvent::Command(_) => PaletteReply::Keep,
                PaletteEvent::QueryChanged(query) => {
                    let mut shown = lock_shown(&handler_shown);
                    if matches!(shown.mode, Mode::EditClipboard { .. }) {
                        return PaletteReply::Keep;
                    }
                    shown.query = query.clone();
                    shown.selected = 0;
                    shown.action_menu_open = false;
                    match shown.mode.clone() {
                        Mode::Launcher => {
                            let is_suggestions = query.trim().is_empty();
                            if is_suggestions {
                                shown.compact_expanded = false;
                            }
                            let rows = if is_suggestions {
                                suggestions_with_favorites(
                                    &handler_launcher,
                                    handler_context.as_deref(),
                                )
                            } else {
                                build_root_search_rows(
                                    &handler_launcher,
                                    handler_context.as_deref(),
                                    &query,
                                )
                            };
                            shown.rows = rows.clone();
                            PaletteReply::Update(model_for_with_icons(
                                &query,
                                &rows,
                                is_suggestions,
                                0,
                                handler_context.as_deref(),
                                &shown,
                            ))
                        }
                        Mode::Clipboard => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            let filter = shown.clipboard_filter;
                            let items = ctx.features.search_clipboard_view(&query, filter);
                            shown.clipboard_items = items.clone();
                            PaletteReply::Update(build_clipboard_screen_model(
                                ctx, &mut shown, &query, &items, 0,
                            ))
                        }
                        Mode::EditClipboard { .. } => PaletteReply::Keep,
                        Mode::Emoji => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            let cells = ctx.features.emoji_cells(&query);
                            shown.emoji_cells = cells.clone();
                            PaletteReply::Update(emoji_model(&query, cells, 0))
                        }
                        Mode::Snippets => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            let list = ctx.features.search_snippets(&query);
                            shown.snippets = list.clone();
                            PaletteReply::Update(snippets_model(
                                &query,
                                &list,
                                0,
                                shown.show_detail,
                                |rec| ctx.features.expand_snippet(rec),
                            ))
                        }
                        Mode::CreateSnippet(draft) => {
                            PaletteReply::Update(create_snippet_model(&draft, &query))
                        }
                        Mode::Notes => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            let list = ctx.features.search_notes(&query);
                            shown.notes = list.clone();
                            PaletteReply::Update(notes_model(&query, &list, 0, shown.show_detail))
                        }
                        Mode::CreateNote(draft) => {
                            PaletteReply::Update(create_note_model(&draft, &query))
                        }
                        Mode::Quicklinks => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            let list = ctx.features.search_quicklinks(&query);
                            shown.quicklinks = list.clone();
                            PaletteReply::Update(quicklinks_model(
                                &query,
                                &list,
                                0,
                                shown.show_detail,
                            ))
                        }
                        Mode::QuicklinkArg { link, .. } => {
                            PaletteReply::Update(quicklink_arg_model(&link, &query))
                        }
                        Mode::SetAlias {
                            title,
                            current_alias,
                            ..
                        } => PaletteReply::Update(set_alias_model(
                            &title,
                            current_alias.as_deref(),
                            &query,
                        )),
                        Mode::EditSettingValue {
                            title,
                            hint,
                            masked,
                            has_existing,
                            ..
                        } => PaletteReply::Update(edit_setting_value_model(
                            &title,
                            &hint,
                            masked,
                            has_existing,
                            &query,
                        )),
                        Mode::CreateQuicklink(draft) => {
                            PaletteReply::Update(create_quicklink_model(&draft, &query))
                        }
                        Mode::RunShell => {
                            let last = shown.last_shell_output.clone();
                            PaletteReply::Update(run_shell_model(&query, last.as_deref()))
                        }
                        Mode::Status => PaletteReply::Keep,
                        Mode::Files => {
                            let filter = shown.file_filter;
                            let current_dir = shown.file_dir.clone();
                            let rows = shown.filtered_file_rows(&handler_launcher, &query);
                            let indexing = handler_context
                                .as_ref()
                                .is_some_and(|c| c.features.is_file_indexing());
                            let show_detail = shown.show_detail;
                            shown.file_rows = rows.clone();
                            PaletteReply::Update(files_model(
                                &query,
                                &rows,
                                filter,
                                current_dir.as_deref(),
                                indexing,
                                0,
                                show_detail,
                                |target| shown.lookup_or_queue_icon(target),
                            ))
                        }
                        Mode::SwitchWindows => {
                            let filtered = filter_windows(&query);
                            shown.windows = filtered.clone();
                            PaletteReply::Update(windows_model(&query, &filtered, 0))
                        }
                        Mode::CalcHistory => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            let live = handler_launcher.evaluate_calc(&query);
                            let entries = ctx.features.search_calc_history(&query);
                            shown.calc_live = live.clone();
                            shown.calc_entries = entries.clone();
                            PaletteReply::Update(calc_history_model(
                                &query,
                                live.as_ref(),
                                &entries,
                                0,
                                shown.show_detail,
                            ))
                        }
                        Mode::ColorHistory => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            let entries = ctx.features.color_history_items(&query);
                            shown.color_entries = entries.clone();
                            let fmt = tools::configured_color_format(&*ctx.settings);
                            PaletteReply::Update(color_history_model(
                                &query,
                                &entries,
                                0,
                                shown.show_detail,
                                fmt,
                            ))
                        }
                        Mode::OcrPreview => PaletteReply::Keep,
                        Mode::Settings => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            let rows = collect_settings_rows(ctx, &query);
                            shown.settings_rows = rows.clone();
                            PaletteReply::Update(settings_model_for(&query, &rows, 0))
                        }
                    }
                }
                PaletteEvent::Activated(index) => handle_activate(
                    index,
                    false,
                    &handler_shown,
                    &handler_launcher,
                    &handler_runner,
                    handler_context.as_ref(),
                    &handler_handle,
                    &close_reply,
                    &close_with_hud,
                ),
                PaletteEvent::QuickSelect(index) => handle_activate(
                    index,
                    false,
                    &handler_shown,
                    &handler_launcher,
                    &handler_runner,
                    handler_context.as_ref(),
                    &handler_handle,
                    &close_reply,
                    &close_with_hud,
                ),
                PaletteEvent::SecondaryActivated(index) => handle_activate(
                    index,
                    true,
                    &handler_shown,
                    &handler_launcher,
                    &handler_runner,
                    handler_context.as_ref(),
                    &handler_handle,
                    &close_reply,
                    &close_with_hud,
                ),
                PaletteEvent::TertiaryActivated(index) => {
                    handle_tertiary(index, &handler_shown, &close_with_hud)
                }
                PaletteEvent::QuaternaryActivated(index) => {
                    handle_quaternary(index, &handler_shown, &close_with_hud)
                }
                PaletteEvent::CopyChord(index) => handle_copy_chord(
                    index,
                    &handler_shown,
                    &handler_launcher,
                    handler_context.as_deref(),
                    &close_with_hud,
                ),
                PaletteEvent::CopySelection(text) => {
                    if text.is_empty() {
                        return PaletteReply::Keep;
                    }
                    let dark = handler_context
                        .as_deref()
                        .map(|c| tools::settings_prefers_dark(&*c.settings))
                        .unwrap_or_else(tc_platform_win::apps_use_dark_theme);
                    if let Some(ctx) = handler_context.as_deref() {
                        ctx.hotkeys.suppress_clipboard_for_ms(600);
                    }
                    match tc_platform_win::clipboard().write_text(&text) {
                        Ok(()) => tc_ui::show_hud(
                            format!("Copied selection ({} chars)", text.chars().count()),
                            dark,
                        ),
                        Err(_) => tc_ui::show_hud("Failed to copy selection", dark),
                    }
                    PaletteReply::Keep
                }
                PaletteEvent::EditorSubmit { text, as_new } => {
                    handle_editor_submit(&text, as_new, &handler_shown, handler_context.as_deref())
                }
                PaletteEvent::Action(action, selected) => handle_action(
                    action,
                    selected,
                    &handler_shown,
                    &handler_launcher,
                    handler_context.as_deref(),
                    &handler_handle,
                    &close_with_hud,
                ),
                PaletteEvent::ActionMenuDismissed => {
                    let mut shown = lock_shown(&handler_shown);
                    shown.action_menu_open = false;
                    PaletteReply::Keep
                }
                PaletteEvent::ActionMenuActivated(action_id) => handle_action_menu_choice(
                    &action_id,
                    &handler_shown,
                    &handler_launcher,
                    &handler_runner,
                    handler_context.as_ref(),
                    &handler_handle,
                    &close_reply,
                    &close_with_hud,
                ),
                PaletteEvent::Escape => handle_escape_or_back(
                    &handler_shown,
                    &handler_launcher,
                    handler_context.as_deref(),
                    true,
                    &close_reply,
                ),
                PaletteEvent::WindowMoved(origin) => {
                    if let Some(ctx) = handler_context.as_ref() {
                        match origin {
                            Some((x, y)) => {
                                let _ = ctx.settings.set(KEY_POSITION_X, &x.to_string());
                                let _ = ctx.settings.set(KEY_POSITION_Y, &y.to_string());
                            }
                            None => {
                                let _ = ctx.settings.set(KEY_POSITION_X, "");
                                let _ = ctx.settings.set(KEY_POSITION_Y, "");
                            }
                        }
                        let mut shown = lock_shown(&handler_shown);
                        if shown.mode == Mode::Settings {
                            let q = shown.query.clone();
                            let updated = collect_settings_rows(ctx, &q);
                            let clamped = shown.selected.min(updated.len().saturating_sub(1));
                            shown.settings_rows = updated.clone();
                            shown.selected = clamped;
                            let mut model = settings_model_for(&q, &updated, clamped);
                            if origin.is_none() {
                                model.toast = Some(ToastModel {
                                    kind: ToastKind::Info,
                                    message: "Window centered".to_string(),
                                });
                            }
                            return PaletteReply::Update(model);
                        }
                    }
                    PaletteReply::Keep
                }
                PaletteEvent::Dismissed => {
                    let mut shown = lock_shown(&handler_shown);
                    shown.visible = false;
                    shown.last_dismissed_at = Some(Instant::now());
                    shown.action_menu_open = false;
                    shown.compact_expanded = false;
                    if shown.recording_hotkey.take().is_some() {
                        if let Some(ctx) = handler_context.as_ref() {
                            ctx.hotkeys.cancel_capture();
                        }
                    }
                    if quit_on_close {
                        PaletteReply::Quit
                    } else {
                        PaletteReply::Keep
                    }
                }
            }
        })();
        if !used_selection_fast_path {
            if let Some(model) = reply.model() {
                let shown = lock_shown(&handler_shown);
                if shown.recording_hotkey.is_none()
                    && !shown.action_menu_open
                    && model.action_menu.is_none()
                    && supports_selection_detail_fast_path(&shown.mode)
                {
                    let mut cached = model.clone();
                    cached.toast = None;
                    *handler_last_detail_model.borrow_mut() = Some(CachedDetailModel {
                        mode: shown.mode.clone(),
                        query: shown.query.clone(),
                        show_detail: shown.show_detail,
                        model: cached,
                    });
                } else {
                    *handler_last_detail_model.borrow_mut() = None;
                }
            } else if reply.closes() {
                *handler_last_detail_model.borrow_mut() = None;
            }
        }
        if matches!(reply, PaletteReply::Quit) {
            if let Some(ctx) = handler_context.as_ref() {
                ctx.onboarding.force_clear();
            }
            let _ = handler_onboarding.borrow_mut().take();
            let _ = handler_settings_win.borrow_mut().take();
        }
        if matches!(
            reply,
            PaletteReply::Close
                | PaletteReply::CloseNoRestore
                | PaletteReply::CloseWithHud(_)
                | PaletteReply::Quit
        ) {
            let mut shown = lock_shown(&handler_shown);
            shown.visible = false;
            shown.last_dismissed_at = Some(Instant::now());
            shown.action_menu_open = false;
            shown.compact_expanded = false;
            if shown.recording_hotkey.take().is_some() {
                if let Some(ctx) = handler_context.as_ref() {
                    ctx.hotkeys.cancel_capture();
                }
            }
        }
        reply
    };

    let palette = Palette::with_handler(theme, initial_model, Box::new(handler))?;
    if let Some(ctx) = context.as_ref() {
        let saved = ctx
            .settings
            .get(KEY_POSITION_X)
            .and_then(|s| s.trim().parse::<i32>().ok())
            .zip(
                ctx.settings
                    .get(KEY_POSITION_Y)
                    .and_then(|s| s.trim().parse::<i32>().ok()),
            );
        if saved.is_some() {
            palette.set_saved_position(saved);
        }
    }
    if let Ok(mut slot) = handle_slot.lock() {
        *slot = Some(palette.handle());
    }
    Ok(palette)
}

/// Runs the native palette on its own (`--native-palette`), without tray or global hotkey.
pub fn run(arguments: &[String]) -> Result<(), String> {
    let paths = tc_platform_win::windows_paths();
    let data = tc_platform_win::WindowsFileSystem::new();
    let _ = data.ensure_dir(&paths.data_dir);
    let _ = data.ensure_dir(&paths.cache_dir);

    let launcher = Arc::new(LauncherState::new(paths.data_dir.join(RANKING_FILE)));
    launcher.set_show_window_commands(true);
    let runner = Arc::new(Runner::new(Arc::clone(&launcher)));

    let theme = theme(arguments)?;
    let palette = NativePalette::open(launcher, runner, theme)?;
    palette.show();
    palette.run();
    Ok(())
}

fn theme(arguments: &[String]) -> Result<Theme, String> {
    let position = arguments
        .iter()
        .position(|argument| argument == "--style-pack");
    match position.and_then(|at| arguments.get(at + 1)) {
        Some(path) => {
            let tokens = Tokens::load(std::path::Path::new(path))
                .map_err(|error| format!("the style pack could not be worn: {error}"))?;
            Ok(tokens.theme())
        }
        None => Ok(Theme::dark()),
    }
}
