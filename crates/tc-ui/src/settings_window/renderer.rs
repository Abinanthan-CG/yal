//! Pure Direct2D + DirectWrite renderer for YAL's standalone Settings window.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::{
    Common::{D2D_RECT_F, D2D_SIZE_U},
    ID2D1HwndRenderTarget, ID2D1PathGeometry, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows_numerics::Matrix3x2;

use crate::d2d_shared::{
    apply_ellipsis_trimming, build_launch_ring_geometry_scaled, create_hwnd_render_target,
    create_round_stroke_style, create_text_layout, draw_line_d2d, draw_text_d2d,
    draw_vertical_fade_d2d, dwrite_format, dwrite_format_wrapped, end_draw_ok, fill_ellipse_d2d,
    fill_rect_d2d, fill_rounded_d2d, linear_gradient_brush, measure_width, shared_d2d_factory,
    shared_dwrite_factory, shortcut_keycap_tokens, stroke_ellipse_d2d, stroke_rounded_d2d, to_d2d,
    DISPLAY_FONT_FAMILY, FONT_FAMILY,
};
use crate::model::ToastKind;
use crate::theme::{Appearance, Color, Theme, ThemePreset};

use super::state::{
    ContentLayout, ControlVisual, DipRect, InlineInputRow, SettingsBlock, SettingsCardRow,
    SettingsCategory, SettingsHitTarget, SettingsViewState, SIDEBAR_WIDTH_DIP, TITLEBAR_HEIGHT_DIP,
};

/// Canonical opaque sidebar search surface shared 1:1 between Direct2D painting
/// and Win32 `WM_CTLCOLOREDIT` so the child `EDIT` blends seamlessly on every theme.
pub(super) fn search_surface_color(theme: &Theme) -> Color {
    let sidebar_base = theme.fg_alpha(0.025).blend_over(theme.background);
    theme.fg_alpha(0.06).blend_over(sidebar_base)
}

pub(super) struct SettingsRenderer {
    target: ID2D1HwndRenderTarget,
    dwrite: IDWriteFactory,
    dpi: f32,
    titlebar_fmt: IDWriteTextFormat,
    nav_fmt: IDWriteTextFormat,
    nav_active_fmt: IDWriteTextFormat,
    section_fmt: IDWriteTextFormat,
    row_title_fmt: IDWriteTextFormat,
    row_sub_fmt: IDWriteTextFormat,
    row_sub_wrap_fmt: IDWriteTextFormat,
    control_fmt: IDWriteTextFormat,
    control_bold_fmt: IDWriteTextFormat,
    keycap_fmt: IDWriteTextFormat,
    micro_fmt: IDWriteTextFormat,
    about_title_fmt: IDWriteTextFormat,
    round_stroke: Option<ID2D1StrokeStyle>,
    logo_ring: Option<ID2D1PathGeometry>,
    logo_arrow: Option<ID2D1PathGeometry>,
    solid_brush: ID2D1SolidColorBrush,
    last_px: (u32, u32),
}

impl SettingsRenderer {
    pub(super) fn new(hwnd: HWND, dpi: f32) -> Result<Self, String> {
        let factory = shared_d2d_factory()?;
        let dwrite = shared_dwrite_factory()?;
        let dpi = dpi.max(96.0);
        let (target, solid_brush, last_px) = create_hwnd_render_target(&factory, hwnd, dpi, true)?;

        let fmt = |family, weight, size, align| dwrite_format(&dwrite, family, weight, size, align);
        let titlebar_fmt = fmt(
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            13.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let nav_fmt = fmt(
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            13.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let nav_active_fmt = fmt(
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_MEDIUM,
            13.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let section_fmt = fmt(
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            11.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let row_title_fmt = fmt(
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_MEDIUM,
            13.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let row_sub_fmt = fmt(
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            11.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let row_sub_wrap_fmt = dwrite_format_wrapped(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            11.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let control_fmt = fmt(
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            11.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let control_bold_fmt = fmt(
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_MEDIUM,
            11.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let keycap_fmt = fmt(
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_MEDIUM,
            10.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let micro_fmt = fmt(
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            10.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let about_title_fmt = fmt(
            DISPLAY_FONT_FAMILY,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            16.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;

        let _ = apply_ellipsis_trimming(
            &dwrite,
            &[
                &titlebar_fmt,
                &nav_fmt,
                &nav_active_fmt,
                &section_fmt,
                &row_title_fmt,
                &row_sub_fmt,
                &control_fmt,
                &control_bold_fmt,
                &micro_fmt,
                &about_title_fmt,
            ],
        );

        let round_stroke = create_round_stroke_style(&factory);
        let (logo_ring, logo_arrow) = build_launch_ring_geometry_scaled(&factory, 1.35);

        Ok(Self {
            target,
            dwrite,
            dpi,
            titlebar_fmt,
            nav_fmt,
            nav_active_fmt,
            section_fmt,
            row_title_fmt,
            row_sub_fmt,
            row_sub_wrap_fmt,
            control_fmt,
            control_bold_fmt,
            keycap_fmt,
            micro_fmt,
            about_title_fmt,
            round_stroke,
            logo_ring,
            logo_arrow,
            solid_brush,
            last_px,
        })
    }

    pub(super) fn set_dpi(&mut self, dpi: f32) {
        self.dpi = dpi.max(96.0);
        unsafe {
            self.target.SetDpi(self.dpi, self.dpi);
        }
    }

    pub(super) fn resize(&mut self, w: u32, h: u32) {
        let clamped = (w.max(1), h.max(1));
        if self.last_px == clamped {
            return;
        }
        let size = D2D_SIZE_U {
            width: clamped.0,
            height: clamped.1,
        };
        unsafe {
            if self.target.Resize(&size).is_ok() {
                self.last_px = clamped;
            }
        }
    }

    fn layout(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        w: f32,
        h: f32,
    ) -> Option<IDWriteTextLayout> {
        if w <= 1.0 {
            return None;
        }
        create_text_layout(&self.dwrite, fmt, text, w, h)
    }

    fn fill_rect(&mut self, rect: DipRect, color: Color) {
        fill_rect_d2d(&self.target, &self.solid_brush, rect, color);
    }

    fn fill_round(&mut self, rect: DipRect, radius: f32, color: Color) {
        fill_rounded_d2d(&self.target, &self.solid_brush, rect, radius, color);
    }

    fn stroke_round(&mut self, rect: DipRect, radius: f32, width: f32, color: Color) {
        stroke_rounded_d2d(
            &self.target,
            &self.solid_brush,
            rect,
            radius,
            width,
            color,
            None,
        );
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: Color) {
        fill_ellipse_d2d(&self.target, &self.solid_brush, (cx, cy), (r, r), color);
    }

    fn stroke_ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, width: f32, color: Color) {
        stroke_ellipse_d2d(
            &self.target,
            &self.solid_brush,
            (cx, cy),
            (rx, ry),
            width,
            color,
            self.round_stroke.as_ref(),
        );
    }

    fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: Color) {
        draw_line_d2d(
            &self.target,
            &self.solid_brush,
            (x0, y0),
            (x1, y1),
            width,
            color,
            self.round_stroke.as_ref(),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        text: &str,
        fmt: &IDWriteTextFormat,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: Color,
    ) {
        if let Some(tl) = self.layout(text, fmt, w, h) {
            draw_text_d2d(&self.target, &self.solid_brush, &tl, (x, y), color, false);
        }
    }

    pub(super) fn draw(
        &mut self,
        view: &SettingsViewState,
        layout: &ContentLayout,
        theme: &Theme,
    ) -> bool {
        let size = unsafe { self.target.GetSize() };
        let (w, h) = (size.width, size.height);
        let hl = Theme::hairline(self.dpi);

        unsafe {
            self.target.BeginDraw();
            self.target.Clear(Some(&to_d2d(theme.background)));
        }

        if theme.background != theme.background_secondary {
            draw_vertical_fade_d2d(
                &self.target,
                DipRect::new(0.0, 0.0, w, h),
                theme.background,
                theme.background_secondary,
            );
        }

        // Left Sidebar + right hairline separator.
        self.fill_rect(
            DipRect::new(0.0, 0.0, SIDEBAR_WIDTH_DIP, h),
            theme.fg_alpha(0.025),
        );
        self.fill_rect(
            DipRect::new(SIDEBAR_WIDTH_DIP, 0.0, SIDEBAR_WIDTH_DIP + hl, h),
            theme.border,
        );

        // Top Titlebar strip + bottom hairline + top specular rim.
        self.fill_rect(
            DipRect::new(0.0, 0.0, w, TITLEBAR_HEIGHT_DIP),
            theme.fg_alpha(0.035),
        );
        self.fill_rect(
            DipRect::new(0.0, TITLEBAR_HEIGHT_DIP, w, TITLEBAR_HEIGHT_DIP + hl),
            theme.border,
        );
        let top_rim = match theme.appearance {
            Appearance::Dark => theme.fg_alpha(0.08),
            Appearance::Light => Color::rgba(0xff, 0xff, 0xff, 0xb0),
        };
        self.fill_rect(DipRect::new(0.0, 0.0, w, hl), top_rim);

        let titlebar_fmt = self.titlebar_fmt.clone();
        self.draw_text(
            "Settings",
            &titlebar_fmt,
            18.0,
            (TITLEBAR_HEIGHT_DIP - 18.0) * 0.5,
            SIDEBAR_WIDTH_DIP - 28.0,
            20.0,
            theme.text_dim,
        );

        let header_title = if view.search_query.trim().is_empty() {
            view.category.label().to_string()
        } else {
            format!("Search: \"{}\"", view.search_query.trim())
        };
        self.draw_text(
            &header_title,
            &titlebar_fmt,
            SIDEBAR_WIDTH_DIP + 24.0,
            (TITLEBAR_HEIGHT_DIP - 18.0) * 0.5,
            260.0,
            20.0,
            theme.text,
        );

        if let Some((kind, ref msg)) = view.toast {
            let dot_col = match kind {
                ToastKind::Success => theme.success_color(),
                ToastKind::Info => theme.accent,
                ToastKind::Error => theme.destructive_color(),
            };
            let close_r = SettingsViewState::close_btn_rect();
            let toast_right = close_r.left - 12.0;
            let toast_w = (msg.chars().count() as f32 * 6.5 + 34.0).clamp(110.0, 340.0);
            let toast_rect = DipRect::new(toast_right - toast_w, 8.0, toast_right, 34.0);
            self.fill_round(toast_rect, 6.0, dot_col.with_alpha(0.14));
            self.stroke_round(toast_rect, 6.0, hl, dot_col.with_alpha(0.32));
            self.fill_circle(toast_rect.left + 12.0, toast_rect.center_y(), 3.0, dot_col);
            let fmt = self.row_sub_fmt.clone();
            self.draw_text(
                msg,
                &fmt,
                toast_rect.left + 22.0,
                toast_rect.top + 5.5,
                toast_rect.width() - 28.0,
                16.0,
                theme.text,
            );
        }

        let close_r = SettingsViewState::close_btn_rect();
        let close_hov = view.hovered == Some(SettingsHitTarget::CloseWindow);
        if close_hov {
            self.fill_rect(close_r, Color::rgb(0xc4, 0x2b, 0x1c));
        }
        self.draw_close_x(
            close_r.center_x(),
            close_r.center_y(),
            if close_hov {
                Color::rgb(0xff, 0xff, 0xff)
            } else {
                theme.text_dim
            },
        );

        // Sidebar Search Box Frame.
        let search_r = SettingsViewState::sidebar_search_rect();
        self.fill_round(search_r, 6.0, search_surface_color(theme));
        self.stroke_round(search_r, 6.0, hl, theme.fg_alpha(0.16));
        self.draw_search_icon(
            search_r.left + 13.0,
            search_r.center_y(),
            theme.text_tertiary(),
        );

        // Sidebar Navigation Tabs.
        let searching = !view.search_query.trim().is_empty();
        for (cat, rect) in SettingsViewState::sidebar_item_rects() {
            let active = !searching && view.category == cat;
            let hov = view.hovered == Some(SettingsHitTarget::SidebarCategory(cat));
            if active {
                self.fill_round(rect, 6.0, theme.selection);
                self.fill_round(
                    DipRect::xywh(rect.left + 2.0, rect.top + 9.0, 3.0, 16.0),
                    1.5,
                    theme.accent,
                );
            } else if hov {
                self.fill_round(rect, 6.0, theme.hover);
            }

            let icon_col = if active {
                theme.accent
            } else if hov {
                theme.text
            } else {
                theme.text_dim
            };
            self.draw_category_icon(cat, rect.left + 20.0, rect.center_y(), icon_col);
            let fmt = if active {
                self.nav_active_fmt.clone()
            } else {
                self.nav_fmt.clone()
            };
            self.draw_text(
                cat.label(),
                &fmt,
                rect.left + 36.0,
                rect.top + 8.0,
                rect.width() - 42.0,
                18.0,
                if active { theme.text } else { theme.text_dim },
            );
        }

        let micro_fmt = self.micro_fmt.clone();
        self.draw_text(
            &format!("YAL v{} · Pure Rust", view.snapshot.version),
            &micro_fmt,
            18.0,
            h - 26.0,
            SIDEBAR_WIDTH_DIP - 28.0,
            16.0,
            theme.text_tertiary(),
        );

        // Right Scrollable Content Viewport.
        let vp = SettingsViewState::viewport_rect();
        unsafe {
            self.target
                .PushAxisAlignedClip(&vp.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        let dy = vp.top - view.scroll_offset;
        for block in &layout.blocks {
            self.draw_block(block, view, theme, dy, hl);
        }

        let max_scroll = view.max_scroll(layout);
        if max_scroll > 1.0 {
            let fade_r = (vp.right - 12.0).max(vp.left);
            if view.scroll_offset > 1.0 {
                draw_vertical_fade_d2d(
                    &self.target,
                    DipRect::new(vp.left, vp.top, fade_r, vp.top + 18.0),
                    theme.background.with_alpha(0.86),
                    theme.background.with_alpha(0.0),
                );
            }
            if view.scroll_offset < max_scroll - 1.0 {
                draw_vertical_fade_d2d(
                    &self.target,
                    DipRect::new(vp.left, vp.bottom - 18.0, fade_r, vp.bottom),
                    theme.background_secondary.with_alpha(0.0),
                    theme.background_secondary.with_alpha(0.86),
                );
            }
            self.draw_scrollbar(
                vp,
                layout,
                view.scroll_offset,
                theme,
                view.scrollbar_hovered,
            );
        }

        unsafe {
            self.target.PopAxisAlignedClip();
        }
        end_draw_ok(&self.target)
    }

    fn draw_card_box(&mut self, rect: DipRect, theme: &Theme, hl: f32) {
        self.fill_round(rect, 8.0, theme.fg_alpha(0.03));
        self.stroke_round(rect, 8.0, hl, theme.fg_alpha(0.08));
    }

    fn draw_block(
        &mut self,
        block: &SettingsBlock,
        view: &SettingsViewState,
        theme: &Theme,
        dy: f32,
        hl: f32,
    ) {
        match block {
            SettingsBlock::SectionHeader { rect, title } => {
                let r = rect.translated_y(dy);
                let fmt = self.section_fmt.clone();
                self.draw_text(
                    title,
                    &fmt,
                    r.left,
                    r.top + 2.0,
                    r.width(),
                    r.height(),
                    theme.text_dim,
                );
            }
            SettingsBlock::CardFrame { rect, rows } => {
                self.draw_card_box(rect.translated_y(dy), theme, hl);
                for (i, row) in rows.iter().enumerate() {
                    let rr = row.rect.translated_y(dy);
                    if i > 0 {
                        self.fill_rect(
                            DipRect::new(rr.left + 14.0, rr.top, rr.right - 14.0, rr.top + hl),
                            theme.fg_alpha(0.07),
                        );
                    }
                    self.draw_card_row(row, rr, view, theme, dy, hl);
                }
            }
            SettingsBlock::ThemeSwatchGrid { card_rect, cards } => {
                self.draw_card_box(card_rect.translated_y(dy), theme, hl);
                let sys_dark = view.snapshot.system_dark;
                for &(preset, rect, active) in cards {
                    let r = rect.translated_y(dy);
                    let hov = view.hovered == Some(SettingsHitTarget::ThemeCard(preset));
                    self.draw_theme_preview_card(preset, r, active, hov, sys_dark, theme, hl);
                }
            }
            SettingsBlock::WindowModeCards {
                card_rect,
                compact_rect,
                expanded_rect,
                is_compact,
            } => {
                let cr = card_rect.translated_y(dy);
                self.draw_card_box(cr, theme, hl);
                let (c_r, e_r) = (
                    compact_rect.translated_y(dy),
                    expanded_rect.translated_y(dy),
                );
                let c_hov = view.hovered == Some(SettingsHitTarget::WindowModeCard(true));
                let e_hov = view.hovered == Some(SettingsHitTarget::WindowModeCard(false));
                self.draw_window_mode_card(c_r, true, *is_compact, c_hov, theme, hl);
                self.draw_window_mode_card(e_r, false, !*is_compact, e_hov, theme, hl);

                let info_x = e_r.right + 20.0;
                let info_w = (cr.right - info_x - 16.0).max(40.0);
                let tf = self.row_title_fmt.clone();
                let sf = self.row_sub_wrap_fmt.clone();
                self.draw_text(
                    if *is_compact {
                        "Compact Bar"
                    } else {
                        "Expanded List"
                    },
                    &tf,
                    info_x,
                    cr.top + 26.0,
                    info_w,
                    20.0,
                    theme.text,
                );
                self.draw_text(
                    if *is_compact {
                        "Opens as a sleek 66px search bar and expands smoothly when you start typing."
                    } else {
                        "Opens immediately with suggestions and pinned commands ready to launch."
                    },
                    &sf,
                    info_x,
                    cr.top + 50.0,
                    info_w,
                    54.0,
                    theme.text_dim,
                );
            }
            SettingsBlock::InlineInputCard { card_rect, rows } => {
                self.draw_card_box(card_rect.translated_y(dy), theme, hl);
                for (i, row) in rows.iter().enumerate() {
                    let rr = row.rect.translated_y(dy);
                    if i > 0 {
                        self.fill_rect(
                            DipRect::new(rr.left + 14.0, rr.top, rr.right - 14.0, rr.top + hl),
                            theme.fg_alpha(0.07),
                        );
                    }
                    self.draw_inline_input_row(row, rr, view, theme, dy, hl);
                }
            }
            SettingsBlock::AboutCard { card_rect, version } => {
                let cr = card_rect.translated_y(dy);
                self.draw_card_box(cr, theme, hl);
                let (cx, cy) = (cr.left + 40.0, cr.center_y());
                let badge = DipRect::xywh(cx - 22.0, cy - 22.0, 44.0, 44.0);
                self.fill_round(badge, 10.0, theme.accent.with_alpha(0.14));
                self.stroke_round(badge, 10.0, hl, theme.accent.with_alpha(0.32));
                self.draw_yal_emblem(cx, cy, theme.accent);

                let af = self.about_title_fmt.clone();
                let sf = self.row_sub_fmt.clone();
                self.draw_text(
                    &format!("YAL v{version} — Yet Another Launcher"),
                    &af,
                    cr.left + 76.0,
                    cr.top + 19.0,
                    cr.width() - 92.0,
                    22.0,
                    theme.text,
                );
                self.draw_text(
                    "Pure Rust · Win32 + Direct2D + DirectWrite · PP-OCRv6 Neural OCR · Zero WebView2",
                    &sf,
                    cr.left + 76.0,
                    cr.top + 46.0,
                    cr.width() - 92.0,
                    20.0,
                    theme.text_dim,
                );
            }
            SettingsBlock::EmptySearch { rect, query } => {
                let r = rect.translated_y(dy);
                let tf = self.row_title_fmt.clone();
                let sf = self.row_sub_fmt.clone();
                self.draw_text(
                    &format!("No settings match \"{}\"", query.trim()),
                    &tf,
                    r.left + 12.0,
                    r.top + 12.0,
                    r.width() - 24.0,
                    22.0,
                    theme.text,
                );
                self.draw_text(
                    "Try searching for theme, hotkey, ocr, translate, snippets, or backup.",
                    &sf,
                    r.left + 12.0,
                    r.top + 38.0,
                    r.width() - 24.0,
                    20.0,
                    theme.text_dim,
                );
            }
        }
    }

    fn draw_card_row(
        &mut self,
        row: &SettingsCardRow,
        rr: DipRect,
        view: &SettingsViewState,
        theme: &Theme,
        dy: f32,
        hl: f32,
    ) {
        let mut control_left = rr.right - 14.0;
        for ctrl in &row.controls {
            let l = match ctrl {
                ControlVisual::ToggleSwitch { rect, .. }
                | ControlVisual::PillButton { rect, .. }
                | ControlVisual::Badge { rect, .. } => rect.left,
                ControlVisual::Segmented { outer, .. } => outer.left,
                ControlVisual::HotkeyRecorder { keycap_rect, .. } => keycap_rect.left,
            };
            control_left = control_left.min(l);
        }
        let text_w = (control_left - rr.left - 28.0).max(80.0);
        let tf = self.row_title_fmt.clone();
        let sf = self.row_sub_fmt.clone();
        self.draw_text(
            &row.title,
            &tf,
            rr.left + 14.0,
            rr.top + 11.0,
            text_w,
            18.0,
            theme.text,
        );
        self.draw_text(
            &row.subtitle,
            &sf,
            rr.left + 14.0,
            rr.top + 31.0,
            text_w,
            16.0,
            theme.text_dim,
        );

        for ctrl in &row.controls {
            match ctrl {
                ControlVisual::ToggleSwitch { rect, on, target } => {
                    let sr = rect.translated_y(dy);
                    let hov = view.hovered.as_ref() == Some(target);
                    self.draw_toggle_switch(sr, *on, hov, theme, hl);
                }
                ControlVisual::Segmented { outer, options } => {
                    let or = outer.translated_y(dy);
                    self.fill_round(or, 7.0, theme.fg_alpha(0.06));
                    self.stroke_round(or, 7.0, hl, theme.fg_alpha(0.10));
                    for (lbl, opt_r, active, target) in options {
                        let r = opt_r.translated_y(dy);
                        let hov = view.hovered.as_ref() == Some(target);
                        if *active {
                            self.fill_round(r, 5.0, theme.fg_alpha(0.14));
                            self.stroke_round(r, 5.0, hl, theme.fg_alpha(0.18));
                        } else if hov {
                            self.fill_round(r, 5.0, theme.fg_alpha(0.07));
                        }
                        let fmt = if *active {
                            self.control_bold_fmt.clone()
                        } else {
                            self.control_fmt.clone()
                        };
                        self.draw_text(
                            lbl,
                            &fmt,
                            r.left,
                            r.top + 5.0,
                            r.width(),
                            16.0,
                            if *active { theme.text } else { theme.text_dim },
                        );
                    }
                }
                ControlVisual::PillButton {
                    rect,
                    label,
                    primary,
                    destructive,
                    target,
                } => {
                    let r = rect.translated_y(dy);
                    let hov = view.hovered.as_ref() == Some(target);
                    self.draw_pill_button(r, label, *primary, *destructive, hov, theme, hl);
                }
                ControlVisual::HotkeyRecorder {
                    keycap_rect,
                    shortcut,
                    recording,
                    record_target,
                    clear_rect,
                    clear_target,
                } => {
                    let kr = keycap_rect.translated_y(dy);
                    let hov = view.hovered.as_ref() == Some(record_target);
                    if *recording {
                        let orange = theme.palette[1];
                        let pill_bg = orange.with_alpha(0.18).blend_over(theme.background);
                        let rec_fg = orange.contrast_adjust(&[pill_bg], 4.5);
                        self.fill_round(kr, 6.0, orange.with_alpha(0.18));
                        self.stroke_round(kr, 6.0, 1.2, orange.with_alpha(0.85));
                        let fmt = self.control_bold_fmt.clone();
                        self.draw_text(
                            shortcut,
                            &fmt,
                            kr.left,
                            kr.top + 6.0,
                            kr.width(),
                            16.0,
                            rec_fg,
                        );
                    } else if shortcut == "Not Set" {
                        self.fill_round(kr, 6.0, theme.fg_alpha(if hov { 0.11 } else { 0.06 }));
                        self.stroke_round(kr, 6.0, hl, theme.fg_alpha(0.15));
                        let fmt = self.control_fmt.clone();
                        self.draw_text(
                            "Record…",
                            &fmt,
                            kr.left,
                            kr.top + 6.0,
                            kr.width(),
                            16.0,
                            if hov {
                                theme.text
                            } else {
                                theme.text_tertiary()
                            },
                        );
                    } else {
                        self.fill_round(kr, 6.0, theme.fg_alpha(if hov { 0.11 } else { 0.05 }));
                        self.stroke_round(
                            kr,
                            6.0,
                            hl,
                            theme.fg_alpha(if hov { 0.28 } else { 0.16 }),
                        );
                        self.draw_centered_keycaps(shortcut, kr, theme, hl);
                    }
                    if let (Some(cr), Some(ct)) = (clear_rect, clear_target) {
                        let cr = cr.translated_y(dy);
                        let chov = view.hovered.as_ref() == Some(ct);
                        let red = theme.destructive_color();
                        self.fill_round(
                            cr,
                            5.0,
                            if chov {
                                red.with_alpha(0.16)
                            } else {
                                theme.fg_alpha(0.05)
                            },
                        );
                        self.draw_close_x(
                            cr.center_x(),
                            cr.center_y(),
                            if chov { red } else { theme.text_dim },
                        );
                    }
                }
                ControlVisual::Badge {
                    rect,
                    label,
                    positive,
                } => {
                    let r = rect.translated_y(dy);
                    let col = if *positive {
                        theme.success_color()
                    } else {
                        theme.text_dim
                    };
                    self.fill_round(r, 5.0, col.with_alpha(0.14));
                    let fmt = self.control_bold_fmt.clone();
                    self.draw_text(label, &fmt, r.left, r.top + 4.0, r.width(), 16.0, col);
                }
            }
        }
    }

    fn draw_inline_input_row(
        &mut self,
        row: &InlineInputRow,
        rr: DipRect,
        view: &SettingsViewState,
        theme: &Theme,
        dy: f32,
        hl: f32,
    ) {
        let tf = self.row_title_fmt.clone();
        let sf = self.row_sub_fmt.clone();
        self.draw_text(
            &row.title,
            &tf,
            rr.left + 14.0,
            rr.top + 9.0,
            rr.width() - 180.0,
            18.0,
            theme.text,
        );
        self.draw_text(
            &row.subtitle,
            &sf,
            rr.left + 14.0,
            rr.top + 25.0,
            rr.width() - 28.0,
            15.0,
            theme.text_dim,
        );

        if let Some((ref badge, positive)) = row.status_badge {
            let col = if positive {
                theme.success_color()
            } else {
                theme.text_dim
            };
            let bw = (badge.chars().count() as f32 * 6.5 + 16.0).clamp(64.0, 150.0);
            let br = DipRect::xywh(rr.right - 14.0 - bw, rr.top + 9.0, bw, 20.0);
            self.fill_round(br, 5.0, col.with_alpha(0.14));
            let fmt = self.control_bold_fmt.clone();
            self.draw_text(badge, &fmt, br.left, br.top + 2.0, br.width(), 16.0, col);
        }

        let er = row.edit_slot.rect.translated_y(dy);
        self.fill_round(er, 6.0, theme.field);
        self.stroke_round(er, 6.0, hl, theme.fg_alpha(0.22));

        for (lbl, br, primary, destructive, target) in &row.buttons {
            let r = br.translated_y(dy);
            let hov = view.hovered.as_ref() == Some(target);
            self.draw_pill_button(r, lbl, *primary, *destructive, hov, theme, hl);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_theme_preview_card(
        &mut self,
        preset: ThemePreset,
        rect: DipRect,
        active: bool,
        hovered: bool,
        sys_dark: bool,
        current_theme: &Theme,
        hl: f32,
    ) {
        let sample = Theme::from_preset(preset, sys_dark);
        let preview = DipRect::new(
            rect.left + 4.0,
            rect.top + 4.0,
            rect.right - 4.0,
            rect.bottom - 22.0,
        );

        self.fill_round(
            rect,
            8.0,
            if active {
                current_theme.accent.with_alpha(0.12)
            } else if hovered {
                current_theme.fg_alpha(0.06)
            } else {
                current_theme.fg_alpha(0.025)
            },
        );

        if let Some(grad) = linear_gradient_brush(
            &self.target,
            (preview.left, preview.top),
            (preview.left, preview.bottom),
            &[(0.0, sample.background), (1.0, sample.background_secondary)],
        ) {
            unsafe {
                self.target
                    .FillRoundedRectangle(&preview.to_rounded(5.0), &grad);
            }
        }

        self.fill_rect(
            DipRect::new(
                preview.left + 1.0,
                preview.top + 12.0,
                preview.right - 1.0,
                preview.top + 12.5,
            ),
            sample.border,
        );
        self.fill_round(
            DipRect::xywh(preview.left + 8.0, preview.top + 5.0, 44.0, 3.0),
            1.5,
            sample.fg_alpha(0.55),
        );
        self.fill_round(
            DipRect::new(
                preview.left + 6.0,
                preview.top + 17.0,
                preview.right - 6.0,
                preview.top + 28.0,
            ),
            3.0,
            sample.selection,
        );
        self.fill_round(
            DipRect::xywh(preview.left + 11.0, preview.top + 21.0, 56.0, 3.0),
            1.5,
            sample.text,
        );
        self.fill_circle(preview.right - 12.0, preview.top + 22.5, 3.0, sample.accent);
        self.stroke_round(preview, 5.0, hl, sample.fg_alpha(0.16));

        let fmt = if active {
            self.control_bold_fmt.clone()
        } else {
            self.control_fmt.clone()
        };
        self.draw_text(
            preset.label(),
            &fmt,
            rect.left + 4.0,
            rect.bottom - 19.0,
            rect.width() - 8.0,
            16.0,
            if active {
                current_theme.text
            } else {
                current_theme.text_dim
            },
        );

        if active {
            self.stroke_round(rect, 8.0, 1.6, current_theme.accent);
        } else {
            self.stroke_round(
                rect,
                8.0,
                hl,
                current_theme.fg_alpha(if hovered { 0.22 } else { 0.08 }),
            );
        }
    }

    fn draw_window_mode_card(
        &mut self,
        rect: DipRect,
        compact: bool,
        active: bool,
        hovered: bool,
        theme: &Theme,
        hl: f32,
    ) {
        self.fill_round(
            rect,
            8.0,
            if active {
                theme.accent.with_alpha(0.11)
            } else if hovered {
                theme.fg_alpha(0.06)
            } else {
                theme.fg_alpha(0.03)
            },
        );

        let stage = DipRect::new(
            rect.left + 10.0,
            rect.top + 10.0,
            rect.right - 10.0,
            rect.bottom - 24.0,
        );
        self.fill_round(stage, 5.0, theme.background_secondary);
        self.stroke_round(stage, 5.0, hl, theme.fg_alpha(0.10));

        if compact {
            let bar = DipRect::xywh(
                stage.left + 18.0,
                stage.top + 22.0,
                stage.width() - 36.0,
                14.0,
            );
            self.fill_round(bar, 4.0, theme.fg_alpha(0.12));
            self.stroke_round(bar, 4.0, hl, theme.accent.with_alpha(0.60));
            self.fill_round(
                DipRect::xywh(bar.left + 8.0, bar.top + 5.5, 42.0, 3.0),
                1.5,
                theme.fg_alpha(0.70),
            );
        } else {
            let win = DipRect::xywh(
                stage.left + 18.0,
                stage.top + 7.0,
                stage.width() - 36.0,
                44.0,
            );
            self.fill_round(win, 4.0, theme.fg_alpha(0.09));
            self.stroke_round(win, 4.0, hl, theme.accent.with_alpha(0.60));
            self.fill_rect(
                DipRect::new(
                    win.left + 1.0,
                    win.top + 12.0,
                    win.right - 1.0,
                    win.top + 12.5,
                ),
                theme.fg_alpha(0.15),
            );
            self.fill_round(
                DipRect::xywh(win.left + 6.0, win.top + 16.0, win.width() - 12.0, 8.0),
                2.0,
                theme.selection,
            );
            self.fill_round(
                DipRect::xywh(win.left + 8.0, win.top + 28.0, 52.0, 3.0),
                1.5,
                theme.fg_alpha(0.35),
            );
            self.fill_round(
                DipRect::xywh(win.left + 8.0, win.top + 35.0, 40.0, 3.0),
                1.5,
                theme.fg_alpha(0.25),
            );
        }

        let fmt = if active {
            self.control_bold_fmt.clone()
        } else {
            self.control_fmt.clone()
        };
        self.draw_text(
            if compact { "Compact" } else { "Expanded" },
            &fmt,
            rect.left,
            rect.bottom - 20.0,
            rect.width(),
            16.0,
            if active { theme.text } else { theme.text_dim },
        );

        if active {
            self.stroke_round(rect, 8.0, 1.6, theme.accent);
        } else {
            self.stroke_round(
                rect,
                8.0,
                hl,
                theme.fg_alpha(if hovered { 0.22 } else { 0.08 }),
            );
        }
    }

    fn draw_toggle_switch(
        &mut self,
        rect: DipRect,
        on: bool,
        hovered: bool,
        theme: &Theme,
        hl: f32,
    ) {
        let r = rect.height() * 0.5;
        let track_col = if on {
            theme.accent
        } else if hovered {
            theme.fg_alpha(0.26)
        } else {
            theme.fg_alpha(0.18)
        };
        self.fill_round(rect, r, track_col);
        if !on {
            self.stroke_round(rect, r, hl, theme.fg_alpha(0.26));
        }
        let thumb_r = 5.5_f32;
        let cx = if on {
            rect.right - 3.0 - thumb_r
        } else {
            rect.left + 3.0 + thumb_r
        };
        let thumb_col = if on {
            if theme.accent.relative_luminance() > 0.179 {
                Color::rgb(0x14, 0x14, 0x16)
            } else {
                Color::rgb(0xff, 0xff, 0xff)
            }
        } else {
            theme.fg_alpha(0.90)
        };
        self.fill_circle(cx, rect.center_y(), thumb_r, thumb_col);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_pill_button(
        &mut self,
        rect: DipRect,
        label: &str,
        primary: bool,
        destructive: bool,
        hovered: bool,
        theme: &Theme,
        hl: f32,
    ) {
        let (bg, border, fg) = if primary {
            let fg_on = if theme.accent.relative_luminance() > 0.179 {
                Color::rgb(0x12, 0x12, 0x14)
            } else {
                Color::rgb(0xff, 0xff, 0xff)
            };
            (
                theme.accent.with_alpha(if hovered { 0.96 } else { 0.86 }),
                theme.accent,
                fg_on,
            )
        } else if destructive {
            let red = theme.destructive_color();
            (
                red.with_alpha(if hovered { 0.18 } else { 0.10 }),
                red.with_alpha(0.36),
                red,
            )
        } else {
            (
                theme.fg_alpha(if hovered { 0.12 } else { 0.07 }),
                theme.fg_alpha(if hovered { 0.24 } else { 0.15 }),
                theme.text,
            )
        };
        self.fill_round(rect, 6.0, bg);
        self.stroke_round(rect, 6.0, hl, border);
        let fmt = if primary {
            self.control_bold_fmt.clone()
        } else {
            self.control_fmt.clone()
        };
        self.draw_text(
            label,
            &fmt,
            rect.left + 4.0,
            rect.top + 6.0,
            rect.width() - 8.0,
            16.0,
            fg,
        );
    }

    fn draw_centered_keycaps(
        &mut self,
        shortcut: &str,
        container: DipRect,
        theme: &Theme,
        hl: f32,
    ) {
        let tokens = shortcut_keycap_tokens(shortcut);
        if tokens.is_empty() {
            return;
        }
        let clip = D2D_RECT_F {
            left: container.left + 2.0,
            top: container.top + 1.0,
            right: container.right - 2.0,
            bottom: container.bottom - 1.0,
        };
        unsafe {
            self.target
                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        let widths: Vec<f32> = tokens
            .iter()
            .map(|k| {
                self.layout(k, &self.keycap_fmt, 90.0, 16.0)
                    .map(|l| (measure_width(&l) + 9.0).max(19.0))
                    .unwrap_or(19.0)
            })
            .collect();
        let total_w: f32 =
            widths.iter().sum::<f32>() + (tokens.len().saturating_sub(1) as f32 * 3.0);
        let mut x =
            (container.left + (container.width() - total_w) * 0.5).max(container.left + 4.0);
        let cy = container.center_y();
        let cap_h = 19.0_f32;
        let fmt = self.keycap_fmt.clone();
        for (tok, cw) in tokens.iter().zip(widths) {
            let r = DipRect::xywh(x, cy - cap_h * 0.5, cw, cap_h);
            self.fill_round(r, 4.0, theme.fg_alpha(0.08));
            self.stroke_round(r, 4.0, hl, theme.fg_alpha(0.22));
            self.draw_text(tok, &fmt, r.left, r.top + 2.0, r.width(), 15.0, theme.text);
            x += cw + 3.0;
        }
        unsafe {
            self.target.PopAxisAlignedClip();
        }
    }

    fn draw_scrollbar(
        &mut self,
        vp: DipRect,
        layout: &ContentLayout,
        scroll: f32,
        theme: &Theme,
        hovered: bool,
    ) {
        let track_h = vp.height() - 12.0;
        if track_h <= 20.0 {
            return;
        }
        let max_scroll = (layout.content_height - vp.height()).max(1.0);
        let bar_w = if hovered { 9.0 } else { 5.0 };
        let bar_r = bar_w * 0.5;
        let right = vp.right - 3.0;
        let left = right - bar_w;
        if hovered {
            self.fill_round(
                DipRect::new(left, vp.top + 6.0, right, vp.bottom - 6.0),
                bar_r,
                theme.fg_alpha(0.06),
            );
        }
        let ratio = (vp.height() / layout.content_height.max(1.0)).clamp(0.12, 1.0);
        let thumb_h = (track_h * ratio).max(26.0);
        let progress = (scroll / max_scroll).clamp(0.0, 1.0);
        let top = vp.top + 6.0 + progress * (track_h - thumb_h);
        self.fill_round(
            DipRect::new(left, top, right, top + thumb_h),
            bar_r,
            theme.fg_alpha(if hovered { 0.52 } else { 0.32 }),
        );
    }

    fn draw_close_x(&mut self, cx: f32, cy: f32, color: Color) {
        let r = 4.2;
        self.draw_line(cx - r, cy - r, cx + r, cy + r, 1.35, color);
        self.draw_line(cx + r, cy - r, cx - r, cy + r, 1.35, color);
    }

    fn draw_search_icon(&mut self, cx: f32, cy: f32, color: Color) {
        self.stroke_ellipse(cx - 1.2, cy - 1.2, 4.2, 4.2, 1.35, color);
        self.draw_line(cx + 2.0, cy + 2.0, cx + 5.0, cy + 5.0, 1.35, color);
    }

    /// Clean custom Direct2D vector icons for all 6 sidebar categories.
    fn draw_category_icon(&mut self, cat: SettingsCategory, cx: f32, cy: f32, color: Color) {
        let sw = 1.4_f32;
        match cat {
            SettingsCategory::General => {
                self.stroke_ellipse(cx, cy, 5.4, 5.4, sw, color);
                self.fill_circle(cx, cy, 2.0, color);
            }
            SettingsCategory::Hotkeys => {
                stroke_rounded_d2d(
                    &self.target,
                    &self.solid_brush,
                    DipRect::new(cx - 6.5, cy - 4.4, cx + 6.5, cy + 4.4),
                    1.8,
                    sw,
                    color,
                    self.round_stroke.as_ref(),
                );
                self.draw_line(cx - 3.2, cy + 1.6, cx + 3.2, cy + 1.6, 1.3, color);
                for dx in [-3.4_f32, 0.0, 3.4] {
                    self.fill_circle(cx + dx, cy - 1.4, 0.9, color);
                }
            }
            SettingsCategory::Features => {
                self.draw_line(cx - 6.0, cy - 2.8, cx + 6.0, cy - 2.8, sw, color);
                self.draw_line(cx - 6.0, cy + 2.8, cx + 6.0, cy + 2.8, sw, color);
                self.fill_circle(cx + 2.0, cy - 2.8, 2.0, color);
                self.fill_circle(cx - 2.2, cy + 2.8, 2.0, color);
            }
            SettingsCategory::OcrColor => {
                let (s, arm) = (5.4_f32, 2.6_f32);
                for (sx, sy) in [(-1.0_f32, -1.0_f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                    let (px, py) = (cx + sx * s, cy + sy * s);
                    self.draw_line(px, py, px - sx * arm, py, sw, color);
                    self.draw_line(px, py, px, py - sy * arm, sw, color);
                }
                self.fill_circle(cx, cy, 1.7, color);
            }
            SettingsCategory::Translate => {
                self.stroke_ellipse(cx, cy, 5.8, 5.8, sw, color);
                self.stroke_ellipse(cx, cy, 2.7, 5.8, 1.1, color);
                self.draw_line(cx - 5.5, cy, cx + 5.5, cy, 1.1, color);
            }
            SettingsCategory::DataAbout => {
                self.stroke_ellipse(cx, cy, 5.6, 5.6, sw, color);
                self.fill_circle(cx, cy - 2.3, 0.9, color);
                self.draw_line(cx, cy - 0.2, cx, cy + 3.0, sw, color);
            }
        }
    }

    fn draw_yal_emblem(&mut self, cx: f32, cy: f32, accent: Color) {
        let ring = self.logo_ring.clone();
        let arrow = self.logo_arrow.clone();
        let stroke = self.round_stroke.clone();
        unsafe {
            self.solid_brush.SetColor(&to_d2d(accent));
            self.target.SetTransform(&Matrix3x2::translation(cx, cy));
            if let Some(geo) = ring.as_ref() {
                self.target
                    .DrawGeometry(geo, &self.solid_brush, 2.0, stroke.as_ref());
            }
            if let Some(geo) = arrow.as_ref() {
                self.target
                    .DrawGeometry(geo, &self.solid_brush, 2.0, stroke.as_ref());
            }
            self.target.SetTransform(&Matrix3x2::identity());
        }
    }
}
