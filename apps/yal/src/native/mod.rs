//! The native palette: the Direct2D window the user types into.
//!
//! Pure Win32 + Direct2D + DirectWrite — no WebView2, no browser runtime.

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
    COMMAND_OPEN_SETTINGS, INLINE_SNIPPET_PREFIX, REFRESH_CLIPBOARD, REFRESH_FILES, REFRESH_ICONS,
    REFRESH_SHELL, ROOT_QUICKLINK_PREFIX,
};

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tc_core::CommandId;
use tc_platform::{Clipboard, FileSystem, Settings};
use tc_platform_win::HotkeyTrigger;
use tc_ui::{
    Model, OnboardingEvent, OnboardingReply, OnboardingStep, OnboardingWindow, Palette,
    PaletteEvent, PaletteHandle, PaletteReply, SettingsWindow, Theme, ToastKind, Tokens,
};

use crate::launcher::{is_power_tool_command, LauncherState, CMD_COLOR_HISTORY, RANKING_FILE};
use crate::onboarding::{
    self, COMMAND_ONBOARDING_CAPTURE_DONE, COMMAND_ONBOARDING_FINISHED,
    COMMAND_ONBOARDING_HOTKEY_FIRED, COMMAND_OPEN_ONBOARDING,
};
use crate::open::Runner;
use crate::screens::{
    color_history_model, ocr_preview_model, run_shell_model, status_screen_model,
};
use crate::tools::{self, COMMAND_OPEN_COLOR_INSPECTOR, COMMAND_OPEN_OCR_PREVIEW};

use actions::{handle_action, handle_action_menu_choice};
use activate::{
    handle_activate, handle_copy_chord, handle_editor_submit, handle_escape_or_back,
    handle_quaternary, handle_tertiary, run_power_tool, run_screen_command,
};
use render_model::{
    apply_recording_overlay, build_clipboard_screen_model, build_root_search_rows,
    model_for_with_icons, patch_launcher_row_icons, rebuild_current_model, rebuild_reply,
    supports_selection_detail_fast_path, update_model_for_selection,
};
use screens_nav::{
    build_files_model, enter_color_history, enter_launcher, enter_quicklink_arg, enter_settings,
    filter_windows, suggestions_with_favorites,
};
use settings::{
    collect_settings_rows, save_captured_hotkey, settings_model_for, theme_from_settings,
};
use settings_window_bridge::{
    build_settings_snapshot, deliver_settings_hotkey_capture, open_or_focus_settings_window,
    SettingsCaptureBridge, COMMAND_SETTINGS_CAPTURE_DONE,
};
use state::{
    lock_or_recover, lock_shown, pop_to_root_policy, spawn_icon_worker, toast, update_with_toast,
    CapturedHotkeyEvent, IconCache, Mode, RecordingTarget, Shown, COMMAND_SHOW_STATUS,
    KEY_POSITION_X, KEY_POSITION_Y,
};

pub struct NativePalette {
    palette: Palette,
}

impl NativePalette {
    pub fn open(
        launcher: Arc<LauncherState>,
        runner: Arc<Runner>,
        theme: Theme,
    ) -> Result<Self, String> {
        Ok(Self {
            palette: build(launcher, runner, None, true, theme)?,
        })
    }

    pub fn open_with_context(
        launcher: Arc<LauncherState>,
        runner: Arc<Runner>,
        context: NativeContext,
        theme: Theme,
    ) -> Result<Self, String> {
        Ok(Self {
            palette: build(launcher, runner, Some(context), false, theme)?,
        })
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

    let (cb_ctx, cb_handle_slot, cb_hotkey_label) = (
        Arc::clone(ctx),
        Arc::clone(handle_slot),
        Rc::clone(onboarding_hotkey_label),
    );
    let callback = Box::new(move |ev: OnboardingEvent| -> OnboardingReply {
        match ev {
            OnboardingEvent::StartHotkeyCapture => {
                let (bridge, h_slot) =
                    (Arc::clone(&cb_ctx.onboarding), Arc::clone(&cb_handle_slot));
                if cb_ctx.hotkeys.begin_capture(move |res| {
                    bridge.store_capture(gen, res);
                    if let Some(handle) = *lock_or_recover(&h_slot) {
                        tc_ui::post_command(handle, COMMAND_ONBOARDING_CAPTURE_DONE);
                    }
                }) {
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
        Ok(win) => *onboarding_window.borrow_mut() = Some(win),
        Err(error) => {
            ctx.onboarding.exit(gen);
            eprintln!("yal: onboarding window unavailable: {error}");
        }
    }
}

pub(super) struct CachedDetailModel {
    pub(super) mode: Mode,
    pub(super) query: String,
    pub(super) show_detail: bool,
    pub(super) compact_expanded: bool,
    pub(super) settings_revision: u64,
    pub(super) model: Model,
}

pub(super) fn handle_refresh_event(
    shown: &mut Shown,
    launcher: &LauncherState,
    ctx: Option<&NativeContext>,
    last_detail_model: &RefCell<Option<CachedDetailModel>>,
) -> (PaletteReply, bool) {
    let reasons = shown.refresh_reasons.swap(0, Ordering::AcqRel);
    if !shown.visible || reasons == 0 {
        return (PaletteReply::Keep, false);
    }
    let settings_revision = ctx.map_or(0, |c| c.settings.revision());
    match shown.mode {
        Mode::Launcher => {
            let query = shown.query.clone();
            let is_suggestions = query.trim().is_empty();
            if (reasons & REFRESH_FILES) != 0 && !is_suggestions {
                shown.rows = build_root_search_rows(launcher, ctx, &query);
                let sel = shown.selected.min(shown.rows.len().saturating_sub(1));
                shown.selected = sel;
                let mut model = model_for_with_icons(&query, &shown.rows, false, sel, ctx, shown);
                apply_recording_overlay(&mut model, shown);
                return (PaletteReply::Update(model), false);
            }
            if (reasons & REFRESH_ICONS) != 0 {
                if shown.recording_hotkey.is_none() && !shown.action_menu_open {
                    let mut cache_slot = last_detail_model.borrow_mut();
                    if let Some(cached) = cache_slot.as_mut() {
                        if cached.mode == Mode::Launcher
                            && cached.query == shown.query
                            && cached.show_detail == shown.show_detail
                            && cached.compact_expanded == shown.compact_expanded
                            && cached.settings_revision == settings_revision
                            && cached.model.rows.len() == shown.rows.len()
                        {
                            if patch_launcher_row_icons(
                                &mut cached.model,
                                &shown.rows,
                                &shown.icons,
                            ) {
                                return (PaletteReply::Update(cached.model.clone()), true);
                            }
                            return (PaletteReply::Keep, false);
                        }
                    }
                }
                let sel = shown.selected.min(shown.rows.len().saturating_sub(1));
                shown.selected = sel;
                let mut model =
                    model_for_with_icons(&query, &shown.rows, is_suggestions, sel, ctx, shown);
                apply_recording_overlay(&mut model, shown);
                return (PaletteReply::Update(model), false);
            }
            (PaletteReply::Keep, false)
        }
        Mode::Files => {
            if (reasons & (REFRESH_FILES | REFRESH_ICONS)) == 0 {
                return (PaletteReply::Keep, false);
            }
            if (reasons & REFRESH_FILES) != 0 {
                shown.invalidate_file_dir_cache_if_stale(Duration::from_millis(1500));
            }
            let sel = shown.selected;
            (
                PaletteReply::Update(build_files_model(shown, launcher, ctx, sel)),
                false,
            )
        }
        Mode::Clipboard => {
            if (reasons & (REFRESH_CLIPBOARD | REFRESH_ICONS)) == 0 {
                return (PaletteReply::Keep, false);
            }
            let Some(ctx) = ctx else {
                return (PaletteReply::Keep, false);
            };
            let query = shown.query.clone();
            let items = ctx
                .features
                .search_clipboard_view(&query, shown.clipboard_filter);
            let sel = shown.selected.min(items.len().saturating_sub(1));
            shown.clipboard_items = items.clone();
            shown.selected = sel;
            let mut model = build_clipboard_screen_model(ctx, shown, &query, &items, sel);
            apply_recording_overlay(&mut model, shown);
            (PaletteReply::Update(model), false)
        }
        Mode::RunShell => {
            if (reasons & REFRESH_SHELL) == 0 {
                return (PaletteReply::Keep, false);
            }
            (
                PaletteReply::Update(run_shell_model(
                    &shown.query,
                    shown.last_shell_output.as_deref(),
                )),
                false,
            )
        }
        Mode::ColorHistory => {
            if (reasons & REFRESH_CLIPBOARD) == 0 {
                return (PaletteReply::Keep, false);
            }
            let Some(ctx) = ctx else {
                return (PaletteReply::Keep, false);
            };
            let entries = ctx.features.color_history_items(&shown.query);
            let sel = shown.selected.min(entries.len().saturating_sub(1));
            shown.color_entries = entries.clone();
            shown.selected = sel;
            let fmt = tools::configured_color_format(&*ctx.settings);
            (
                PaletteReply::Update(color_history_model(
                    &shown.query,
                    &entries,
                    sel,
                    shown.show_detail,
                    fmt,
                )),
                false,
            )
        }
        _ => (PaletteReply::Keep, false),
    }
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
    let refresh_reasons = context.as_ref().map_or_else(
        || Arc::new(AtomicU32::new(0)),
        |ctx| Arc::clone(&ctx.features.refresh_reasons),
    );
    let icon_tx = spawn_icon_worker(
        Arc::clone(&icons),
        Arc::clone(&handle_slot),
        Arc::clone(&refresh_reasons),
    );
    let shown: Arc<Mutex<Shown>> =
        Arc::new(Mutex::new(Shown::new(icons, icon_tx, refresh_reasons)));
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

    let (
        handler_shown,
        handler_launcher,
        handler_runner,
        handler_context,
        handler_handle,
        handler_onboarding,
        handler_onboarding_hotkey,
        handler_settings_win,
        handler_settings_capture,
        handler_last_detail_model,
    ) = (
        Arc::clone(&shown),
        launcher,
        runner,
        context.clone(),
        Arc::clone(&handle_slot),
        Rc::clone(&onboarding_window),
        Rc::clone(&onboarding_hotkey_label),
        Rc::clone(&settings_window),
        Arc::clone(&settings_capture),
        Rc::clone(&last_detail_model),
    );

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
                        .map_or(PopToRootPolicy::DEFAULT, |ctx| {
                            pop_to_root_policy(&ctx.settings)
                        });
                    let should_reset = policy.should_reset(shown.last_dismissed_at, Instant::now());

                    if shown.mode != Mode::Launcher {
                        if matches!(shown.mode, Mode::EditSettingValue { masked: true, .. }) {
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
                    let (refresh_reply, reused_cache) = handle_refresh_event(
                        &mut shown,
                        &handler_launcher,
                        handler_context.as_deref(),
                        &handler_last_detail_model,
                    );
                    used_selection_fast_path = reused_cache;
                    refresh_reply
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
                        let settings_revision = handler_context
                            .as_deref()
                            .map_or(0, |ctx| ctx.settings.revision());
                        let mut cache_slot = handler_last_detail_model.borrow_mut();
                        if let Some(cached) = cache_slot.as_mut() {
                            if cached.mode == shown.mode
                                && cached.query == shown.query
                                && cached.show_detail == shown.show_detail
                                && cached.compact_expanded == shown.compact_expanded
                                && cached.settings_revision == settings_revision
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
                    rebuild_reply(handler_context.as_deref(), &mut shown, None)
                }
                PaletteEvent::Command(COMMAND_OPEN_SETTINGS) | PaletteEvent::OpenSettings => {
                    let Some(ctx) = handler_context.as_ref() else {
                        return PaletteReply::Keep;
                    };
                    let was_visible =
                        lock_or_recover(&handler_handle).is_some_and(tc_ui::is_visible);
                    open_or_focus_settings_window(
                        ctx,
                        &handler_launcher,
                        &handler_shown,
                        &handler_handle,
                        &handler_settings_win,
                        &handler_settings_capture,
                    );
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
                    shown.reset_mode(Mode::OcrPreview);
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
                    shown.reset_mode(Mode::Status);
                    let model = status_screen_model(&badge, &title, &detail, Vec::new());
                    if refresh_theme {
                        if let Some(ctx) = handler_context.as_ref() {
                            let fresh_theme = theme_from_settings(&ctx.settings);
                            if let Some(win) = handler_settings_win
                                .borrow()
                                .as_ref()
                                .filter(|w| w.is_open())
                            {
                                win.apply_update(
                                    build_settings_snapshot(ctx),
                                    Some(fresh_theme),
                                    None,
                                    false,
                                );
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
                            return rebuild_reply(
                                Some(ctx),
                                &mut shown,
                                Some(toast(ToastKind::Info, "Hotkey recording cancelled")),
                            );
                        }
                    };
                    let Some(target) = shown.recording_hotkey.take() else {
                        return PaletteReply::Keep;
                    };
                    let (kind, msg) = match target {
                        RecordingTarget::Launcher => save_captured_hotkey(ctx, None, trigger),
                        RecordingTarget::Command { entry_id, title } => {
                            save_captured_hotkey(ctx, Some((&entry_id, &title, false)), trigger)
                        }
                    };
                    if kind == ToastKind::Success && shown.mode == Mode::Settings {
                        shown.settings_rows = collect_settings_rows(ctx, &shown.query);
                    }
                    rebuild_reply(Some(ctx), &mut shown, Some(toast(kind, msg)))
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
                    let actually_visible =
                        lock_or_recover(&handler_handle).map_or(shown.visible, tc_ui::is_visible);
                    if is_power_tool_command(&entry_id) {
                        if entry_id == CMD_COLOR_HISTORY
                            && actually_visible
                            && shown.mode == Mode::ColorHistory
                        {
                            shown.dismiss();
                            drop(shown);
                            return close_reply();
                        }
                        let delay = if actually_visible { 110 } else { 0 };
                        return run_power_tool(
                            &entry_id,
                            shown,
                            ctx,
                            &handler_handle,
                            delay,
                            actually_visible,
                            &close_reply,
                        )
                        .unwrap_or(PaletteReply::Keep);
                    }
                    if let Some(cmd) = LauncherState::command_of(&entry_id) {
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
                                return PaletteReply::Keep;
                            }
                            shown.dismiss();
                            drop(shown);
                            return close_reply();
                        }
                        shown.visible = true;
                        if cmd == CommandId::Quit {
                            return PaletteReply::Quit;
                        }
                        if cmd == CommandId::Settings {
                            drop(shown);
                            open_or_focus_settings_window(
                                ctx,
                                &handler_launcher,
                                &handler_shown,
                                &handler_handle,
                                &handler_settings_win,
                                &handler_settings_capture,
                            );
                            return PaletteReply::CloseNoRestore;
                        }
                        if matches!(
                            cmd,
                            CommandId::ClipboardHistory
                                | CommandId::PasteSequentially
                                | CommandId::SearchEmoji
                                | CommandId::SearchSnippets
                                | CommandId::CreateSnippet
                                | CommandId::ShowNotes
                                | CommandId::SearchNotes
                                | CommandId::CreateNote
                                | CommandId::SearchQuicklinks
                                | CommandId::CreateQuicklink
                                | CommandId::RunShellCommand
                                | CommandId::ExportSettings
                                | CommandId::ImportSettings
                                | CommandId::ImportFromRaycast
                                | CommandId::SearchFiles
                                | CommandId::SwitchWindows
                                | CommandId::CalculatorHistory
                                | CommandId::About
                        ) {
                            return run_screen_command(
                                cmd,
                                shown,
                                &handler_shown,
                                &handler_launcher,
                                ctx,
                                &handler_handle,
                                &close_reply,
                                &close_with_hud,
                            )
                            .unwrap_or(PaletteReply::Keep);
                        }
                        return enter_launcher(&handler_launcher, Some(ctx), &mut shown, true);
                    }
                    PaletteReply::Keep
                }
                PaletteEvent::Command(COMMAND_OPEN_ONBOARDING) => {
                    let Some(ctx) = handler_context.as_ref() else {
                        return PaletteReply::Keep;
                    };
                    let was_visible =
                        lock_or_recover(&handler_handle).is_some_and(tc_ui::is_visible);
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
                    if gen == ctx.onboarding.current_generation() {
                        let (result, warning) = match captured {
                            Some(trigger) => {
                                onboarding::validate_onboarding_hotkey(trigger, &*ctx.settings)
                            }
                            None => (Ok(handler_onboarding_hotkey.borrow().clone()), None),
                        };
                        if let Some(win) = handler_onboarding.borrow().as_ref() {
                            win.deliver_captured_hotkey(result, warning);
                        }
                    }
                    PaletteReply::Keep
                }
                PaletteEvent::Command(COMMAND_ONBOARDING_HOTKEY_FIRED) => {
                    if let Some(win) = handler_onboarding.borrow().as_ref().filter(|w| w.is_open())
                    {
                        win.trigger_confetti();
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
                    shown.reset_mode(Mode::Launcher);
                    shown.compact_expanded = false;
                    shown.rows = rows.clone();
                    shown.settings_rows.clear();
                    let mut model = model_for_with_icons("", &rows, true, 0, Some(ctx), &shown);
                    if let Some(message) = toast_msg {
                        model.toast = Some(toast(ToastKind::Success, message));
                    }
                    PaletteReply::UpdateTheme(Box::new(new_theme), model)
                }
                PaletteEvent::Command(_) => PaletteReply::Keep,
                PaletteEvent::QueryChanged(query) => {
                    let mut shown = lock_shown(&handler_shown);
                    if matches!(
                        shown.mode,
                        Mode::EditClipboard { .. } | Mode::Status | Mode::OcrPreview
                    ) {
                        return PaletteReply::Keep;
                    }
                    shown.query = query.clone();
                    shown.selected = 0;
                    shown.action_menu_open = false;
                    match &shown.mode {
                        Mode::Launcher => {
                            if query.trim().is_empty() {
                                shown.compact_expanded = false;
                                shown.rows = suggestions_with_favorites(
                                    &handler_launcher,
                                    handler_context.as_deref(),
                                );
                            } else {
                                shown.rows = build_root_search_rows(
                                    &handler_launcher,
                                    handler_context.as_deref(),
                                    &query,
                                );
                            }
                        }
                        Mode::Clipboard => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            shown.clipboard_items = ctx
                                .features
                                .search_clipboard_view(&query, shown.clipboard_filter);
                        }
                        Mode::Emoji => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            shown.emoji_cells = ctx.features.emoji_cells(&query);
                        }
                        Mode::Snippets => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            shown.snippets = ctx.features.search_snippets(&query);
                        }
                        Mode::Notes => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            shown.notes = ctx.features.search_notes(&query);
                        }
                        Mode::Quicklinks => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            shown.quicklinks = ctx.features.search_quicklinks(&query);
                        }
                        Mode::Files => {
                            shown.file_rows = shown.filtered_file_rows(&handler_launcher, &query);
                        }
                        Mode::SwitchWindows => {
                            shown.windows = filter_windows(&query);
                        }
                        Mode::CalcHistory => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            shown.calc_live = handler_launcher.evaluate_calc(&query);
                            shown.calc_entries = ctx.features.search_calc_history(&query);
                        }
                        Mode::ColorHistory => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            shown.color_entries = ctx.features.color_history_items(&query);
                        }
                        Mode::Settings => {
                            let Some(ctx) = handler_context.as_ref() else {
                                return PaletteReply::Keep;
                            };
                            shown.settings_rows = collect_settings_rows(ctx, &query);
                        }
                        _ => {}
                    }
                    rebuild_reply(handler_context.as_deref(), &mut shown, None)
                }
                PaletteEvent::Activated(index) | PaletteEvent::QuickSelect(index) => {
                    handle_activate(
                        index,
                        false,
                        &handler_shown,
                        &handler_launcher,
                        &handler_runner,
                        handler_context.as_ref(),
                        &handler_handle,
                        &close_reply,
                        &close_with_hud,
                    )
                }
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
                    if !text.is_empty() {
                        let dark = handler_context
                            .as_deref()
                            .map_or_else(tc_platform_win::apps_use_dark_theme, |c| {
                                tools::settings_prefers_dark(&*c.settings)
                            });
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
                    lock_shown(&handler_shown).action_menu_open = false;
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
                            let updated = collect_settings_rows(ctx, &shown.query);
                            let clamped = shown.selected.min(updated.len().saturating_sub(1));
                            shown.settings_rows = updated.clone();
                            shown.selected = clamped;
                            let model = settings_model_for(&shown.query, &updated, clamped);
                            return if origin.is_none() {
                                update_with_toast(model, ToastKind::Info, "Window centered")
                            } else {
                                PaletteReply::Update(model)
                            };
                        }
                    }
                    PaletteReply::Keep
                }
                PaletteEvent::Dismissed => {
                    let mut shown = lock_shown(&handler_shown);
                    shown.dismiss();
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
            if matches!(reply, PaletteReply::UpdateTheme(_, _)) {
                *handler_last_detail_model.borrow_mut() = None;
            } else if let Some(model) = reply.model() {
                let shown = lock_shown(&handler_shown);
                if shown.recording_hotkey.is_none()
                    && !shown.action_menu_open
                    && model.action_menu.is_none()
                    && supports_selection_detail_fast_path(&shown.mode)
                {
                    let mut cached = model.clone();
                    cached.toast = None;
                    let settings_revision = handler_context
                        .as_deref()
                        .map_or(0, |ctx| ctx.settings.revision());
                    *handler_last_detail_model.borrow_mut() = Some(CachedDetailModel {
                        mode: shown.mode.clone(),
                        query: shown.query.clone(),
                        show_detail: shown.show_detail,
                        compact_expanded: shown.compact_expanded,
                        settings_revision,
                        model: cached,
                    });
                } else {
                    *handler_last_detail_model.borrow_mut() = None;
                }
            } else if reply.closes() {
                *handler_last_detail_model.borrow_mut() = None;
            } else {
                let shown = lock_shown(&handler_shown);
                if shown.recording_hotkey.is_some() || shown.action_menu_open {
                    *handler_last_detail_model.borrow_mut() = None;
                }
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
            shown.dismiss();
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
    *lock_or_recover(&handle_slot) = Some(palette.handle());
    Ok(palette)
}

pub fn run(arguments: &[String]) -> Result<(), String> {
    let paths = tc_platform_win::windows_paths();
    let data = tc_platform_win::WindowsFileSystem::new();
    let _ = data.ensure_dir(&paths.data_dir);
    let _ = data.ensure_dir(&paths.cache_dir);

    let launcher = Arc::new(LauncherState::new(paths.data_dir.join(RANKING_FILE)));
    launcher.set_show_window_commands(true);
    let runner = Arc::new(Runner::new(Arc::clone(&launcher)));

    let palette = NativePalette::open(launcher, runner, theme(arguments)?)?;
    palette.show();
    palette.run();
    Ok(())
}

fn theme(arguments: &[String]) -> Result<Theme, String> {
    match arguments
        .iter()
        .position(|argument| argument == "--style-pack")
        .and_then(|at| arguments.get(at + 1))
    {
        Some(path) => Tokens::load(std::path::Path::new(path))
            .map(|t| t.theme())
            .map_err(|error| format!("the style pack could not be worn: {error}")),
        None => Ok(Theme::dark()),
    }
}
