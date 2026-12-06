//! Pure Direct2D + DirectWrite renderer for YAL's standalone Settings window.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::{
    Common::{
        D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
        D2D_RECT_F, D2D_SIZE_U,
    },
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1PathGeometry,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_NONE, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows_numerics::{Matrix3x2, Vector2};

use crate::model::ToastKind;
use crate::paint::{
    build_launch_ring_geometry_scaled, dwrite_format, dwrite_format_wrapped, measure_width,
    shortcut_keycap_tokens, to_d2d, DISPLAY_FONT_FAMILY, FONT_FAMILY,
};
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

const D2DERR_RECREATE_TARGET_HRESULT: windows::core::HRESULT =
    windows::core::HRESULT(0x8899_000C_u32 as i32);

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
        let factory: ID2D1Factory = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|e| format!("Direct2D failed: {e}"))?
        };
        let dwrite: IDWriteFactory = unsafe {
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DirectWrite failed: {e}"))?
        };

        let dpi = dpi.max(96.0);
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut client) };
        let px_w = (client.right - client.left).max(1) as u32;
        let px_h = (client.bottom - client.top).max(1) as u32;

        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: px_w,
                height: px_h,
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        let target = unsafe {
            factory
                .CreateHwndRenderTarget(&props, &hwnd_props)
                .map_err(|e| format!("Settings render target failed: {e}"))?
        };

        let titlebar_fmt = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            13.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let nav_fmt = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            13.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let nav_active_fmt = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_MEDIUM,
            13.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let section_fmt = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            11.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let row_title_fmt = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_MEDIUM,
            13.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let row_sub_fmt = dwrite_format(
            &dwrite,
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
        let control_fmt = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            11.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let control_bold_fmt = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_MEDIUM,
            11.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let keycap_fmt = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_MEDIUM,
            10.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let micro_fmt = dwrite_format(
            &dwrite,
            FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            10.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let about_title_fmt = dwrite_format(
            &dwrite,
            DISPLAY_FONT_FAMILY,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            16.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;

        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        for fmt in [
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
        ] {
            unsafe {
                if let Ok(sign) = dwrite.CreateEllipsisTrimmingSign(fmt) {
                    let _ = fmt.SetTrimming(&trimming, &sign);
                }
            }
        }

        let round_stroke = unsafe {
            let sp = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                ..Default::default()
            };
            factory.CreateStrokeStyle(&sp, None).ok()
        };
        let (logo_ring, logo_arrow) = build_launch_ring_geometry_scaled(&factory, 1.35);
        let transparent = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let solid_brush = unsafe {
            target
                .CreateSolidColorBrush(&transparent, None)
                .map_err(|e| format!("Settings solid brush failed: {e}"))?
        };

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
            last_px: (px_w, px_h),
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

    fn brush(&mut self, color: Color) -> ID2D1SolidColorBrush {
        unsafe {
            self.solid_brush.SetColor(&to_d2d(color));
        }
        self.solid_brush.clone()
    }

    fn layout(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        w: f32,
        h: f32,
    ) -> Option<IDWriteTextLayout> {
        if text.is_empty() || w <= 1.0 {
            return None;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe { self.dwrite.CreateTextLayout(&wide, fmt, w, h).ok() }
    }

    fn fill_rect(&mut self, rect: DipRect, color: Color) {
        let b = self.brush(color);
        unsafe {
            self.target.FillRectangle(
                &D2D_RECT_F {
                    left: rect.left,
                    top: rect.top,
                    right: rect.right,
                    bottom: rect.bottom,
                },
                &b,
            );
        }
    }

    fn fill_round(&mut self, rect: DipRect, radius: f32, color: Color) {
        let b = self.brush(color);
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            },
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.target.FillRoundedRectangle(&rr, &b);
        }
    }

    fn stroke_round(&mut self, rect: DipRect, radius: f32, width: f32, color: Color) {
        let b = self.brush(color);
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            },
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.target.DrawRoundedRectangle(&rr, &b, width, None);
        }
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
            let b = self.brush(color);
            unsafe {
                self.target.DrawTextLayout(
                    Vector2 { X: x, Y: y },
                    &tl,
                    &b,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }
        }
    }

    pub(super) fn draw(
        &mut self,
        view: &SettingsViewState,
        layout: &ContentLayout,
        theme: &Theme,
    ) -> bool {
        let size = unsafe { self.target.GetSize() };
        let w = size.width;
        let h = size.height;
        let hl = Theme::hairline(self.dpi);

        unsafe {
            self.target.BeginDraw();
            self.target.Clear(Some(&to_d2d(theme.background)));
        }

        // 1. 2-layer vertical theme surface gradient across the window.
        self.draw_surface_gradient(theme, w, h);

        // 2. Left Sidebar surface (`fg@2.5%` subtle tint) + right hairline separator.
        self.fill_rect(
            DipRect::new(0.0, 0.0, SIDEBAR_WIDTH_DIP, h),
            theme.fg_alpha(0.025),
        );
        self.fill_rect(
            DipRect::new(SIDEBAR_WIDTH_DIP, 0.0, SIDEBAR_WIDTH_DIP + hl, h),
            theme.border,
        );

        // 3. Top Titlebar strip (`fg@4%` tint + bottom hairline + top specular rim).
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

        // Sidebar title ("Settings")
        self.draw_text(
            "Settings",
            &self.titlebar_fmt.clone(),
            18.0,
            (TITLEBAR_HEIGHT_DIP - 18.0) * 0.5,
            SIDEBAR_WIDTH_DIP - 28.0,
            20.0,
            theme.text_dim,
        );

        // Right breadcrumb header (Category name or Search Results + optional toast badge).
        let header_title = if view.search_query.trim().is_empty() {
            view.category.label().to_string()
        } else {
            format!("Search: \"{}\"", view.search_query.trim())
        };
        let titlebar_fmt = self.titlebar_fmt.clone();
        self.draw_text(
            &header_title,
            &titlebar_fmt,
            SIDEBAR_WIDTH_DIP + 24.0,
            (TITLEBAR_HEIGHT_DIP - 18.0) * 0.5,
            260.0,
            20.0,
            theme.text,
        );

        // Optional status toast in the right header bar with ambient glow.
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
            let dot = D2D1_ELLIPSE {
                point: Vector2 {
                    X: toast_rect.left + 12.0,
                    Y: (toast_rect.top + toast_rect.bottom) * 0.5,
                },
                radiusX: 3.0,
                radiusY: 3.0,
            };
            let db = self.brush(dot_col);
            unsafe {
                self.target.FillEllipse(&dot, &db);
            }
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

        // Top-right close `×` button.
        let close_r = SettingsViewState::close_btn_rect();
        let close_hov = view.hovered == Some(SettingsHitTarget::CloseWindow);
        if close_hov {
            self.fill_rect(close_r, Color::rgb(0xc4, 0x2b, 0x1c));
        }
        self.draw_close_x(
            (close_r.left + close_r.right) * 0.5,
            (close_r.top + close_r.bottom) * 0.5,
            if close_hov {
                Color::rgb(0xff, 0xff, 0xff)
            } else {
                theme.text_dim
            },
        );

        // 4. Sidebar Search Box Frame (exact same opaque surface as `WM_CTLCOLOREDIT`).
        let search_r = SettingsViewState::sidebar_search_rect();
        self.fill_round(search_r, 6.0, search_surface_color(theme));
        self.stroke_round(search_r, 6.0, hl, theme.fg_alpha(0.16));
        self.draw_search_icon(
            search_r.left + 13.0,
            (search_r.top + search_r.bottom) * 0.5,
            theme.text_tertiary(),
        );

        // 5. Sidebar Navigation Tabs with crisp Direct2D vector icons.
        let searching = !view.search_query.trim().is_empty();
        for (cat, rect) in SettingsViewState::sidebar_item_rects() {
            let active = !searching && view.category == cat;
            let hov = view.hovered == Some(SettingsHitTarget::SidebarCategory(cat));
            if active {
                self.fill_round(rect, 6.0, theme.selection);
                // Crisp 3×16px accent left pill indicator.
                let bar = DipRect::xywh(rect.left + 2.0, rect.top + 9.0, 3.0, 16.0);
                self.fill_round(bar, 1.5, theme.accent);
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
            self.draw_category_icon(
                cat,
                rect.left + 20.0,
                (rect.top + rect.bottom) * 0.5,
                icon_col,
            );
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

        // Sidebar footer version caption.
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

        // 6. Right Scrollable Content Viewport.
        let vp = SettingsViewState::viewport_rect();
        let vp_clip = D2D_RECT_F {
            left: vp.left,
            top: vp.top,
            right: vp.right,
            bottom: vp.bottom,
        };
        unsafe {
            self.target
                .PushAxisAlignedClip(&vp_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        let dy = vp.top - view.scroll_offset;
        for block in &layout.blocks {
            self.draw_block(block, view, theme, dy, hl);
        }

        // Scroll-edge soft alpha fades when overflowing.
        let max_scroll = view.max_scroll(layout);
        if max_scroll > 1.0 {
            let fade_r = (vp.right - 12.0).max(vp.left);
            if view.scroll_offset > 1.0 {
                self.draw_vertical_fade(
                    DipRect::new(vp.left, vp.top, fade_r, vp.top + 18.0),
                    theme.background.with_alpha(0.86),
                    theme.background.with_alpha(0.0),
                );
            }
            if view.scroll_offset < max_scroll - 1.0 {
                self.draw_vertical_fade(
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

        unsafe {
            match self.target.EndDraw(None, None) {
                Ok(()) => true,
                Err(err) if err.code() == D2DERR_RECREATE_TARGET_HRESULT => false,
                Err(_) => true,
            }
        }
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
                let cr = rect.translated_y(dy);
                self.fill_round(cr, 8.0, theme.fg_alpha(0.03));
                self.stroke_round(cr, 8.0, hl, theme.fg_alpha(0.08));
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
                let cr = card_rect.translated_y(dy);
                self.fill_round(cr, 8.0, theme.fg_alpha(0.03));
                self.stroke_round(cr, 8.0, hl, theme.fg_alpha(0.08));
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
                self.fill_round(cr, 8.0, theme.fg_alpha(0.03));
                self.stroke_round(cr, 8.0, hl, theme.fg_alpha(0.08));
                let c_r = compact_rect.translated_y(dy);
                let e_r = expanded_rect.translated_y(dy);
                let c_hov = view.hovered == Some(SettingsHitTarget::WindowModeCard(true));
                let e_hov = view.hovered == Some(SettingsHitTarget::WindowModeCard(false));
                self.draw_window_mode_card(c_r, true, *is_compact, c_hov, theme, hl);
                self.draw_window_mode_card(e_r, false, !*is_compact, e_hov, theme, hl);

                // Side explanatory text in the right portion of the Window Mode card (wrapped).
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
                let cr = card_rect.translated_y(dy);
                self.fill_round(cr, 8.0, theme.fg_alpha(0.03));
                self.stroke_round(cr, 8.0, hl, theme.fg_alpha(0.08));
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
                self.fill_round(cr, 8.0, theme.fg_alpha(0.03));
                self.stroke_round(cr, 8.0, hl, theme.fg_alpha(0.08));
                // YAL Launch Ring emblem on the left.
                let cx = cr.left + 40.0;
                let cy = (cr.top + cr.bottom) * 0.5;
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
        // Compute leftmost control edge so title & subtitle never collide with controls.
        let mut control_left = rr.right - 14.0;
        for ctrl in &row.controls {
            let l = match ctrl {
                ControlVisual::ToggleSwitch { rect, .. } => rect.left,
                ControlVisual::Segmented { outer, .. } => outer.left,
                ControlVisual::PillButton { rect, .. } => rect.left,
                ControlVisual::HotkeyRecorder { keycap_rect, .. } => keycap_rect.left,
                ControlVisual::Badge { rect, .. } => rect.left,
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
                            (cr.left + cr.right) * 0.5,
                            (cr.top + cr.bottom) * 0.5,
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

        // Recessed frame around the native Win32 child `EDIT` slot.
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

        // Mini preview box fills top 44px; label sits cleanly below.
        let preview = DipRect::new(
            rect.left + 4.0,
            rect.top + 4.0,
            rect.right - 4.0,
            rect.bottom - 22.0,
        );

        // Card outer container.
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

        // Mini theme gradient surface inside preview box.
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: to_d2d(sample.background),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: to_d2d(sample.background_secondary),
            },
        ];
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: Vector2 {
                X: preview.left,
                Y: preview.top,
            },
            endPoint: Vector2 {
                X: preview.left,
                Y: preview.bottom,
            },
        };
        unsafe {
            if let Ok(col) = self.target.CreateGradientStopCollection(
                &stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) {
                if let Ok(grad) = self.target.CreateLinearGradientBrush(&props, None, &col) {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: preview.left,
                            top: preview.top,
                            right: preview.right,
                            bottom: preview.bottom,
                        },
                        radiusX: 5.0,
                        radiusY: 5.0,
                    };
                    self.target.FillRoundedRectangle(&rr, &grad);
                }
            }
        }

        // Miniature launcher chrome inside preview (search bar + selected row + accent dot).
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
        let accent_dot = D2D1_ELLIPSE {
            point: Vector2 {
                X: preview.right - 12.0,
                Y: preview.top + 22.5,
            },
            radiusX: 3.0,
            radiusY: 3.0,
        };
        let ab = self.brush(sample.accent);
        unsafe {
            self.target.FillEllipse(&accent_dot, &ab);
        }
        self.stroke_round(preview, 5.0, hl, sample.fg_alpha(0.16));

        // Preset name caption.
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

        // Mini desktop backdrop + miniature YAL window preview.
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
        let cy = (rect.top + rect.bottom) * 0.5;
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
        let ell = D2D1_ELLIPSE {
            point: Vector2 { X: cx, Y: cy },
            radiusX: thumb_r,
            radiusY: thumb_r,
        };
        let tb = self.brush(thumb_col);
        unsafe {
            self.target.FillEllipse(&ell, &tb);
        }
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
            // WCAG 2.1 midpoint luminance (`0.179`) guarantees >= 4.5:1 text contrast on all accents.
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
        let cy = (container.top + container.bottom) * 0.5;
        let cap_h = 19.0_f32;
        for (tok, cw) in tokens.iter().zip(widths) {
            let r = DipRect::xywh(x, cy - cap_h * 0.5, cw, cap_h);
            self.fill_round(r, 4.0, theme.fg_alpha(0.08));
            self.stroke_round(r, 4.0, hl, theme.fg_alpha(0.22));
            let fmt = self.keycap_fmt.clone();
            self.draw_text(tok, &fmt, r.left, r.top + 2.0, r.width(), 15.0, theme.text);
            x += cw + 3.0;
        }
        unsafe {
            self.target.PopAxisAlignedClip();
        }
    }

    fn draw_surface_gradient(&mut self, theme: &Theme, w: f32, h: f32) {
        if theme.background == theme.background_secondary {
            return;
        }
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: to_d2d(theme.background),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: to_d2d(theme.background_secondary),
            },
        ];
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: Vector2 { X: 0.0, Y: 0.0 },
            endPoint: Vector2 { X: 0.0, Y: h },
        };
        unsafe {
            if let Ok(col) = self.target.CreateGradientStopCollection(
                &stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) {
                if let Ok(grad) = self.target.CreateLinearGradientBrush(&props, None, &col) {
                    let full = D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: w,
                        bottom: h,
                    };
                    self.target.FillRectangle(&full, &grad);
                }
            }
        }
    }

    fn draw_vertical_fade(&self, rect: DipRect, top: Color, bottom: Color) {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: to_d2d(top),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: to_d2d(bottom),
            },
        ];
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: Vector2 {
                X: rect.left,
                Y: rect.top,
            },
            endPoint: Vector2 {
                X: rect.left,
                Y: rect.bottom,
            },
        };
        unsafe {
            if let Ok(col) = self.target.CreateGradientStopCollection(
                &stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) {
                if let Ok(grad) = self.target.CreateLinearGradientBrush(&props, None, &col) {
                    self.target.FillRectangle(
                        &D2D_RECT_F {
                            left: rect.left,
                            top: rect.top,
                            right: rect.right,
                            bottom: rect.bottom,
                        },
                        &grad,
                    );
                }
            }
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
        let b = self.brush(color);
        let stroke = self.round_stroke.clone();
        let r = 4.2;
        unsafe {
            self.target.DrawLine(
                Vector2 {
                    X: cx - r,
                    Y: cy - r,
                },
                Vector2 {
                    X: cx + r,
                    Y: cy + r,
                },
                &b,
                1.35,
                stroke.as_ref(),
            );
            self.target.DrawLine(
                Vector2 {
                    X: cx + r,
                    Y: cy - r,
                },
                Vector2 {
                    X: cx - r,
                    Y: cy + r,
                },
                &b,
                1.35,
                stroke.as_ref(),
            );
        }
    }

    fn draw_search_icon(&mut self, cx: f32, cy: f32, color: Color) {
        let b = self.brush(color);
        let stroke = self.round_stroke.clone();
        let ell = D2D1_ELLIPSE {
            point: Vector2 {
                X: cx - 1.2,
                Y: cy - 1.2,
            },
            radiusX: 4.2,
            radiusY: 4.2,
        };
        unsafe {
            self.target.DrawEllipse(&ell, &b, 1.35, stroke.as_ref());
            self.target.DrawLine(
                Vector2 {
                    X: cx + 2.0,
                    Y: cy + 2.0,
                },
                Vector2 {
                    X: cx + 5.0,
                    Y: cy + 5.0,
                },
                &b,
                1.35,
                stroke.as_ref(),
            );
        }
    }

    /// Clean custom Direct2D vector icons for all 6 sidebar categories (zero Unicode fallback boxes).
    fn draw_category_icon(&mut self, cat: SettingsCategory, cx: f32, cy: f32, color: Color) {
        let b = self.brush(color);
        let stroke = self.round_stroke.clone();
        let sw = 1.4_f32;
        unsafe {
            match cat {
                SettingsCategory::General => {
                    // Gear / concentric control ring
                    let outer = D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy },
                        radiusX: 5.4,
                        radiusY: 5.4,
                    };
                    let inner = D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy },
                        radiusX: 2.0,
                        radiusY: 2.0,
                    };
                    self.target.DrawEllipse(&outer, &b, sw, stroke.as_ref());
                    self.target.FillEllipse(&inner, &b);
                }
                SettingsCategory::Hotkeys => {
                    // Keyboard frame + key dots
                    let kb = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: cx - 6.5,
                            top: cy - 4.4,
                            right: cx + 6.5,
                            bottom: cy + 4.4,
                        },
                        radiusX: 1.8,
                        radiusY: 1.8,
                    };
                    self.target
                        .DrawRoundedRectangle(&kb, &b, sw, stroke.as_ref());
                    self.target.DrawLine(
                        Vector2 {
                            X: cx - 3.2,
                            Y: cy + 1.6,
                        },
                        Vector2 {
                            X: cx + 3.2,
                            Y: cy + 1.6,
                        },
                        &b,
                        1.3,
                        stroke.as_ref(),
                    );
                    for dx in [-3.4_f32, 0.0, 3.4] {
                        let dot = D2D1_ELLIPSE {
                            point: Vector2 {
                                X: cx + dx,
                                Y: cy - 1.4,
                            },
                            radiusX: 0.9,
                            radiusY: 0.9,
                        };
                        self.target.FillEllipse(&dot, &b);
                    }
                }
                SettingsCategory::Features => {
                    // Dual horizontal sliders
                    self.target.DrawLine(
                        Vector2 {
                            X: cx - 6.0,
                            Y: cy - 2.8,
                        },
                        Vector2 {
                            X: cx + 6.0,
                            Y: cy - 2.8,
                        },
                        &b,
                        sw,
                        stroke.as_ref(),
                    );
                    self.target.DrawLine(
                        Vector2 {
                            X: cx - 6.0,
                            Y: cy + 2.8,
                        },
                        Vector2 {
                            X: cx + 6.0,
                            Y: cy + 2.8,
                        },
                        &b,
                        sw,
                        stroke.as_ref(),
                    );
                    let k1 = D2D1_ELLIPSE {
                        point: Vector2 {
                            X: cx + 2.0,
                            Y: cy - 2.8,
                        },
                        radiusX: 2.0,
                        radiusY: 2.0,
                    };
                    let k2 = D2D1_ELLIPSE {
                        point: Vector2 {
                            X: cx - 2.2,
                            Y: cy + 2.8,
                        },
                        radiusX: 2.0,
                        radiusY: 2.0,
                    };
                    self.target.FillEllipse(&k1, &b);
                    self.target.FillEllipse(&k2, &b);
                }
                SettingsCategory::OcrColor => {
                    // Viewfinder scan brackets + focus dot
                    let s = 5.4_f32;
                    let arm = 2.6_f32;
                    for (sx, sy) in [(-1.0_f32, -1.0_f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                        let px = cx + sx * s;
                        let py = cy + sy * s;
                        self.target.DrawLine(
                            Vector2 { X: px, Y: py },
                            Vector2 {
                                X: px - sx * arm,
                                Y: py,
                            },
                            &b,
                            sw,
                            stroke.as_ref(),
                        );
                        self.target.DrawLine(
                            Vector2 { X: px, Y: py },
                            Vector2 {
                                X: px,
                                Y: py - sy * arm,
                            },
                            &b,
                            sw,
                            stroke.as_ref(),
                        );
                    }
                    let dot = D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy },
                        radiusX: 1.7,
                        radiusY: 1.7,
                    };
                    self.target.FillEllipse(&dot, &b);
                }
                SettingsCategory::Translate => {
                    // Clean globe meridian + equator
                    let g = D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy },
                        radiusX: 5.8,
                        radiusY: 5.8,
                    };
                    let m = D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy },
                        radiusX: 2.7,
                        radiusY: 5.8,
                    };
                    self.target.DrawEllipse(&g, &b, sw, stroke.as_ref());
                    self.target.DrawEllipse(&m, &b, 1.1, stroke.as_ref());
                    self.target.DrawLine(
                        Vector2 { X: cx - 5.5, Y: cy },
                        Vector2 { X: cx + 5.5, Y: cy },
                        &b,
                        1.1,
                        stroke.as_ref(),
                    );
                }
                SettingsCategory::DataAbout => {
                    // Shield / info circle
                    let c = D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy },
                        radiusX: 5.6,
                        radiusY: 5.6,
                    };
                    self.target.DrawEllipse(&c, &b, sw, stroke.as_ref());
                    let dot = D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy - 2.3 },
                        radiusX: 0.9,
                        radiusY: 0.9,
                    };
                    self.target.FillEllipse(&dot, &b);
                    self.target.DrawLine(
                        Vector2 { X: cx, Y: cy - 0.2 },
                        Vector2 { X: cx, Y: cy + 3.0 },
                        &b,
                        sw,
                        stroke.as_ref(),
                    );
                }
            }
        }
    }

    fn draw_yal_emblem(&mut self, cx: f32, cy: f32, accent: Color) {
        let ring = self.logo_ring.clone();
        let arrow = self.logo_arrow.clone();
        let stroke = self.round_stroke.clone();
        let b = self.brush(accent);
        unsafe {
            let tr = Matrix3x2::translation(cx, cy);
            self.target.SetTransform(&tr);
            if let Some(geo) = ring.as_ref() {
                self.target.DrawGeometry(geo, &b, 2.0, stroke.as_ref());
            }
            if let Some(geo) = arrow.as_ref() {
                self.target.DrawGeometry(geo, &b, 2.0, stroke.as_ref());
            }
            self.target.SetTransform(&Matrix3x2::identity());
        }
    }

    #[allow(dead_code)]
    fn _ensure_radial_import_clean() {
        let _ = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES::default();
    }
}
