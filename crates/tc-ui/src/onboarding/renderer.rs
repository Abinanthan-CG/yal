//! Direct2D & DirectWrite chrome, glass cards, machined keycaps, and floating dock renderer.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::{
    Common::{D2D_RECT_F, D2D_SIZE_U},
    ID2D1HwndRenderTarget, ID2D1LinearGradientBrush, ID2D1PathGeometry, ID2D1RadialGradientBrush,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ELLIPSE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows_numerics::{Matrix3x2, Vector2};

use crate::d2d_shared::{
    apply_ellipsis_trimming, build_launch_ring_geometry_scaled, create_hwnd_render_target,
    create_round_stroke_style, create_text_layout, draw_line_d2d, draw_text_d2d, dwrite_format,
    dwrite_format_wrapped, end_draw_ok, fill_ellipse_d2d, fill_rounded_d2d, linear_gradient_brush,
    measure_height, measure_width, radial_gradient_brush, shared_d2d_factory,
    shared_dwrite_factory, shortcut_keycap_tokens, stroke_ellipse_d2d, stroke_rounded_d2d, to_d2d,
    FONT_FAMILY,
};
use crate::theme::{Appearance, Color, Theme};

use super::{
    ConfettiBurst, DipRect, HitTarget, OnboardingState, OnboardingStep, BACK_BTN_RECT, DOCK_RECT,
    PRIMARY_BTN_RECT, SKIP_BTN_RECT, WIZARD_HEIGHT_DIP, WIZARD_WIDTH_DIP,
};

pub(super) struct WizardRenderer {
    pub(super) target: ID2D1HwndRenderTarget,
    pub(super) dwrite: IDWriteFactory,
    pub(super) hero_title_format: IDWriteTextFormat,
    pub(super) step_title_format: IDWriteTextFormat,
    pub(super) editorial_title_format: IDWriteTextFormat,
    pub(super) editorial_body_format: IDWriteTextFormat,
    pub(super) subtitle_format: IDWriteTextFormat,
    pub(super) section_format: IDWriteTextFormat,
    pub(super) card_title_format: IDWriteTextFormat,
    pub(super) card_sub_format: IDWriteTextFormat,
    pub(super) card_sub_wrap_format: IDWriteTextFormat,
    pub(super) button_format: IDWriteTextFormat,
    pub(super) pill_format: IDWriteTextFormat,
    pub(super) keycap_sm_format: IDWriteTextFormat,
    pub(super) hw_key_legend_format: IDWriteTextFormat,
    pub(super) hw_key_symbol_format: IDWriteTextFormat,
    pub(super) caption_center_format: IDWriteTextFormat,
    pub(super) round_stroke: Option<ID2D1StrokeStyle>,
    pub(super) hero_ring: Option<ID2D1PathGeometry>,
    pub(super) hero_arrow: Option<ID2D1PathGeometry>,
    pub(super) solid_brush: ID2D1SolidColorBrush,
}

impl WizardRenderer {
    pub(super) fn new(hwnd: HWND, dpi: f32) -> Result<Self, String> {
        let factory = shared_d2d_factory()?;
        let dwrite = shared_dwrite_factory()?;
        let (target, solid_brush, _) =
            create_hwnd_render_target(&factory, hwnd, dpi.max(96.0), true)?;

        let fmt = |w, sz, al| dwrite_format(&dwrite, FONT_FAMILY, w, sz, al);
        let fmt_wrap = |w, sz, al| dwrite_format_wrapped(&dwrite, FONT_FAMILY, w, sz, al);

        let hero_title_format = fmt(DWRITE_FONT_WEIGHT_BOLD, 38.0, DWRITE_TEXT_ALIGNMENT_CENTER)?;
        let step_title_format = fmt(
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            32.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let editorial_title_format =
            fmt_wrap(DWRITE_FONT_WEIGHT_BOLD, 32.0, DWRITE_TEXT_ALIGNMENT_LEADING)?;
        let editorial_body_format = fmt_wrap(
            DWRITE_FONT_WEIGHT_NORMAL,
            14.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let subtitle_format = fmt_wrap(
            DWRITE_FONT_WEIGHT_NORMAL,
            15.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let section_format = fmt(
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            11.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let card_title_format = fmt(
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            14.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let card_sub_format = fmt(
            DWRITE_FONT_WEIGHT_NORMAL,
            11.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let card_sub_wrap_format = fmt_wrap(
            DWRITE_FONT_WEIGHT_NORMAL,
            12.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let button_format = fmt(
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            13.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let pill_format = fmt(
            DWRITE_FONT_WEIGHT_MEDIUM,
            12.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let keycap_sm_format = fmt(
            DWRITE_FONT_WEIGHT_MEDIUM,
            10.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let hw_key_legend_format = fmt(
            DWRITE_FONT_WEIGHT_NORMAL,
            18.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let hw_key_symbol_format = fmt(
            DWRITE_FONT_WEIGHT_NORMAL,
            16.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let caption_center_format = fmt(
            DWRITE_FONT_WEIGHT_NORMAL,
            13.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;

        let _ = apply_ellipsis_trimming(&dwrite, &[&card_title_format, &card_sub_format]);
        let round_stroke = create_round_stroke_style(&factory);
        let (hero_ring, hero_arrow) = build_launch_ring_geometry_scaled(&factory, 4.2);

        Ok(Self {
            target,
            dwrite,
            hero_title_format,
            step_title_format,
            editorial_title_format,
            editorial_body_format,
            subtitle_format,
            section_format,
            card_title_format,
            card_sub_format,
            card_sub_wrap_format,
            button_format,
            pill_format,
            keycap_sm_format,
            hw_key_legend_format,
            hw_key_symbol_format,
            caption_center_format,
            round_stroke,
            hero_ring,
            hero_arrow,
            solid_brush,
        })
    }

    pub(super) fn set_dpi(&self, dpi: f32) {
        let dpi = dpi.max(96.0);
        unsafe {
            self.target.SetDpi(dpi, dpi);
        }
    }

    pub(super) fn resize(&self, width: u32, height: u32) {
        let size = D2D_SIZE_U {
            width: width.max(1),
            height: height.max(1),
        };
        unsafe {
            let _ = self.target.Resize(&size);
        }
    }

    pub(super) fn brush(&mut self, color: Color) -> Option<ID2D1SolidColorBrush> {
        unsafe {
            self.solid_brush.SetColor(&to_d2d(color));
        }
        Some(self.solid_brush.clone())
    }

    pub(super) fn layout(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        width: f32,
        height: f32,
    ) -> Option<IDWriteTextLayout> {
        create_text_layout(&self.dwrite, format, text, width, height)
    }

    pub(super) fn draw_text_in_rect(
        &mut self,
        text: &str,
        format: &IDWriteTextFormat,
        rect: DipRect,
        color: Color,
        vertical_center: bool,
    ) {
        let Some(layout) = self.layout(text, format, rect.width(), rect.height()) else {
            return;
        };
        let y = if vertical_center {
            rect.top + ((rect.height() - measure_height(&layout)) * 0.5).max(0.0)
        } else {
            rect.top
        };
        draw_text_d2d(
            &self.target,
            &self.solid_brush,
            &layout,
            (rect.left, y),
            color,
            true,
        );
    }

    #[inline]
    pub(super) fn text_box(
        &mut self,
        text: &str,
        format: &IDWriteTextFormat,
        b: [f32; 4],
        color: Color,
        vcenter: bool,
    ) {
        self.draw_text_in_rect(
            text,
            format,
            DipRect::new(b[0], b[1], b[2], b[3]),
            color,
            vcenter,
        );
    }

    pub(super) fn fill_rounded(&mut self, rect: DipRect, radius: f32, color: Color) {
        fill_rounded_d2d(&self.target, &self.solid_brush, rect, radius, color);
    }

    #[inline]
    pub(super) fn fill_box(&mut self, b: [f32; 4], radius: f32, color: Color) {
        self.fill_rounded(DipRect::new(b[0], b[1], b[2], b[3]), radius, color);
    }

    pub(super) fn stroke_rounded(
        &mut self,
        rect: DipRect,
        radius: f32,
        stroke_width: f32,
        color: Color,
    ) {
        stroke_rounded_d2d(
            &self.target,
            &self.solid_brush,
            rect,
            radius,
            stroke_width,
            color,
            self.round_stroke.as_ref(),
        );
    }

    #[inline]
    pub(super) fn stroke_box(&mut self, b: [f32; 4], radius: f32, width: f32, color: Color) {
        self.stroke_rounded(DipRect::new(b[0], b[1], b[2], b[3]), radius, width, color);
    }

    pub(super) fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: Color) {
        fill_ellipse_d2d(
            &self.target,
            &self.solid_brush,
            (cx, cy),
            (radius, radius),
            color,
        );
    }

    pub(super) fn stroke_circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        stroke_width: f32,
        color: Color,
    ) {
        stroke_ellipse_d2d(
            &self.target,
            &self.solid_brush,
            (cx, cy),
            (radius, radius),
            stroke_width,
            color,
            self.round_stroke.as_ref(),
        );
    }

    pub(super) fn draw_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_width: f32,
        color: Color,
    ) {
        draw_line_d2d(
            &self.target,
            &self.solid_brush,
            (x0, y0),
            (x1, y1),
            stroke_width,
            color,
            self.round_stroke.as_ref(),
        );
    }

    pub(super) const fn brand_indigo() -> Color {
        Color::rgb(0x63, 0x66, 0xF1)
    }

    pub(super) const fn brand_periwinkle() -> Color {
        Color::rgb(0x81, 0x8C, 0xF8)
    }

    pub(super) const fn brand_cyan() -> Color {
        Color::rgb(0x38, 0xBD, 0xF8)
    }

    pub(super) fn canvas_bg(theme: &Theme) -> Color {
        match theme.appearance {
            Appearance::Dark => Color::rgb(0x05, 0x05, 0x05),
            Appearance::Light => Color::rgb(0xF5, 0xF6, 0xFA),
        }
    }

    pub(super) fn primary_text(theme: &Theme) -> Color {
        match theme.appearance {
            Appearance::Dark => Color::rgb(0xF2, 0xF4, 0xF8),
            Appearance::Light => Color::rgb(0x11, 0x13, 0x1A),
        }
    }

    pub(super) fn muted_text(theme: &Theme) -> Color {
        match theme.appearance {
            Appearance::Dark => Color::rgb(0x8E, 0x93, 0xA4),
            Appearance::Light => Color::rgb(0x5A, 0x61, 0x73),
        }
    }

    pub(super) fn hairline_border(theme: &Theme) -> Color {
        match theme.appearance {
            Appearance::Dark => Color::rgba(0xFF, 0xFF, 0xFF, 0x16),
            Appearance::Light => Color::rgba(0x0F, 0x17, 0x2A, 0x16),
        }
    }

    pub(super) fn linear_gradient(
        &self,
        start: (f32, f32),
        end: (f32, f32),
        stops: &[(f32, Color)],
    ) -> Option<ID2D1LinearGradientBrush> {
        linear_gradient_brush(&self.target, start, end, stops)
    }

    pub(super) fn radial_gradient(
        &self,
        center: (f32, f32),
        radius: (f32, f32),
        stops: &[(f32, Color)],
    ) -> Option<ID2D1RadialGradientBrush> {
        radial_gradient_brush(&self.target, center, radius, stops)
    }

    pub(super) fn fill_rounded_linear(
        &self,
        rect: DipRect,
        radius: f32,
        start: (f32, f32),
        end: (f32, f32),
        stops: &[(f32, Color)],
    ) {
        if let Some(brush) = self.linear_gradient(start, end, stops) {
            unsafe {
                self.target
                    .FillRoundedRectangle(&rect.to_rounded(radius), &brush);
            }
        }
    }

    pub(super) fn stroke_rounded_linear(
        &self,
        rect: DipRect,
        radius: f32,
        stroke_width: f32,
        start: (f32, f32),
        end: (f32, f32),
        stops: &[(f32, Color)],
    ) {
        if let Some(brush) = self.linear_gradient(start, end, stops) {
            unsafe {
                self.target.DrawRoundedRectangle(
                    &rect.to_rounded(radius),
                    &brush,
                    stroke_width,
                    self.round_stroke.as_ref(),
                );
            }
        }
    }

    pub(super) fn fill_radial_glow(
        &self,
        center: (f32, f32),
        radius: (f32, f32),
        inner: Color,
        mid: Color,
        outer: Color,
    ) {
        if let Some(brush) =
            self.radial_gradient(center, radius, &[(0.0, inner), (0.52, mid), (1.0, outer)])
        {
            let ellipse = D2D1_ELLIPSE {
                point: Vector2 {
                    X: center.0,
                    Y: center.1,
                },
                radiusX: radius.0,
                radiusY: radius.1,
            };
            unsafe {
                self.target.FillEllipse(&ellipse, &brush);
            }
        }
    }

    pub(super) fn draw_top_specular_line(&self, rect: DipRect, inset: f32, alpha: f32) {
        let (x0, x1, y) = (rect.left + inset, rect.right - inset, rect.top + 0.75);
        if x1 <= x0 {
            return;
        }
        let hi = Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(alpha);
        let lo = Color::rgba(0xFF, 0xFF, 0xFF, 0x00);
        if let Some(brush) = self.linear_gradient(
            (x0, y),
            (x1, y),
            &[(0.0, lo), (0.25, hi), (0.75, hi), (1.0, lo)],
        ) {
            unsafe {
                self.target.DrawLine(
                    Vector2 { X: x0, Y: y },
                    Vector2 { X: x1, Y: y },
                    &brush,
                    1.0,
                    None,
                );
            }
        }
    }

    fn draw_backdrop(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        unsafe {
            self.target.Clear(Some(&to_d2d(Self::canvas_bg(theme))));
        }

        match state.step {
            OnboardingStep::Welcome => {
                self.fill_radial_glow(
                    (520.0, 215.0),
                    (520.0, 340.0),
                    Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(if is_dark { 0.11 } else { 0.55 }),
                    Self::brand_indigo().with_alpha(if is_dark { 0.08 } else { 0.06 }),
                    Color::rgb(0x00, 0x00, 0x00).with_alpha(0.0),
                );
            }
            OnboardingStep::Hotkey => {
                let studio_col = if state.recording {
                    Color::rgb(0xF5, 0x9E, 0x0B)
                } else {
                    Color::rgb(0x6E, 0x72, 0x80)
                };
                let inner_a = if state.recording {
                    if is_dark {
                        0.22
                    } else {
                        0.14
                    }
                } else if is_dark {
                    0.20
                } else {
                    0.09
                };
                self.fill_radial_glow(
                    (520.0, 290.0),
                    (490.0, 280.0),
                    studio_col.with_alpha(inner_a),
                    studio_col.with_alpha(if is_dark { 0.06 } else { 0.03 }),
                    studio_col.with_alpha(0.0),
                );
            }
            OnboardingStep::Appearance | OnboardingStep::Tour => {
                self.fill_radial_glow(
                    (660.0, 310.0),
                    (520.0, 390.0),
                    Color::rgb(0x52, 0x56, 0x66).with_alpha(if is_dark { 0.22 } else { 0.08 }),
                    Self::brand_indigo().with_alpha(if is_dark { 0.06 } else { 0.04 }),
                    Color::rgb(0x00, 0x00, 0x00).with_alpha(0.0),
                );
            }
            OnboardingStep::Ready => {
                let (glow_c, glow_a) = if state.celebrating {
                    (
                        Color::rgb(0x10, 0xB9, 0x81),
                        if is_dark { 0.24 } else { 0.12 },
                    )
                } else {
                    (
                        Color::rgb(0x6E, 0x72, 0x80),
                        if is_dark { 0.22 } else { 0.09 },
                    )
                };
                self.fill_radial_glow(
                    (520.0, 300.0),
                    (520.0, 310.0),
                    glow_c.with_alpha(glow_a),
                    Self::brand_cyan().with_alpha(if is_dark { 0.07 } else { 0.03 }),
                    glow_c.with_alpha(0.0),
                );
            }
        }

        let full = DipRect::new(0.0, 0.0, WIZARD_WIDTH_DIP, WIZARD_HEIGHT_DIP);
        self.draw_top_specular_line(full, 28.0, if is_dark { 0.13 } else { 0.70 });
    }

    pub(super) fn card_border_color(theme: &Theme, selected: bool, hovered: bool) -> Color {
        if selected {
            Self::brand_periwinkle()
        } else if hovered {
            match theme.appearance {
                Appearance::Dark => Color::rgba(0xFF, 0xFF, 0xFF, 0x2B),
                Appearance::Light => Color::rgba(0x1E, 0x29, 0x3B, 0x26),
            }
        } else {
            Self::hairline_border(theme)
        }
    }

    pub(super) fn draw_glass_card(
        &mut self,
        rect: DipRect,
        radius: f32,
        selected: bool,
        hovered: bool,
        theme: &Theme,
    ) {
        let is_dark = theme.appearance == Appearance::Dark;
        let (dy_t, dy_b, sh_col) = if is_dark {
            (2.0, 3.0, Color::rgba(0x00, 0x00, 0x00, 0x45))
        } else {
            (1.5, 2.5, Color::rgba(0x0F, 0x17, 0x2A, 0x0C))
        };
        self.fill_rounded(
            DipRect::new(rect.left, rect.top + dy_t, rect.right, rect.bottom + dy_b),
            radius,
            sh_col,
        );

        let (top_col, bot_col) = match (selected, hovered, is_dark) {
            (true, _, true) => (Color::rgb(0x1C, 0x20, 0x34), Color::rgb(0x13, 0x16, 0x24)),
            (true, _, false) => (Color::rgb(0xF3, 0xF6, 0xFF), Color::rgb(0xE8, 0xEE, 0xFF)),
            (false, true, true) => (Color::rgb(0x19, 0x1B, 0x24), Color::rgb(0x13, 0x15, 0x1C)),
            (false, true, false) => (Color::rgb(0xFF, 0xFF, 0xFF), Color::rgb(0xF8, 0xFA, 0xFC)),
            (false, false, true) => (Color::rgb(0x14, 0x16, 0x1E), Color::rgb(0x10, 0x12, 0x18)),
            (false, false, false) => (Color::rgb(0xFF, 0xFF, 0xFF), Color::rgb(0xFA, 0xFB, 0xFE)),
        };

        self.fill_rounded_linear(
            rect,
            radius,
            (rect.left, rect.top),
            (rect.left, rect.bottom),
            &[(0.0, top_col), (1.0, bot_col)],
        );

        if selected {
            self.stroke_rounded_linear(
                rect,
                radius,
                1.6,
                (rect.left, rect.top),
                (rect.right, rect.bottom),
                &[(0.0, Self::brand_periwinkle()), (1.0, Self::brand_cyan())],
            );
        } else {
            self.stroke_rounded(
                rect,
                radius,
                1.0,
                Self::card_border_color(theme, false, hovered),
            );
            if is_dark {
                self.draw_top_specular_line(
                    rect,
                    radius.max(10.0),
                    if hovered { 0.14 } else { 0.08 },
                );
            }
        }
    }

    pub(super) fn draw_focus_ring_if_focused(
        &mut self,
        state: &OnboardingState,
        target: HitTarget,
        rect: DipRect,
        radius: f32,
        _theme: &Theme,
    ) {
        if state.keyboard_focus_visible && state.focused == target {
            self.stroke_rounded(
                rect.expand(3.0),
                radius + 3.0,
                1.6,
                Self::brand_cyan().with_alpha(0.85),
            );
        }
    }

    pub(super) fn draw_check_badge(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        _accent: Color,
        on_accent: Color,
    ) {
        if let Some(brush) = self.linear_gradient(
            (cx - radius, cy - radius),
            (cx + radius, cy + radius),
            &[(0.0, Self::brand_periwinkle()), (1.0, Self::brand_cyan())],
        ) {
            let ellipse = D2D1_ELLIPSE {
                point: Vector2 { X: cx, Y: cy },
                radiusX: radius,
                radiusY: radius,
            };
            unsafe {
                self.target.FillEllipse(&ellipse, &brush);
            }
        }
        let r = radius * 0.44;
        self.draw_line(
            cx - r * 0.85,
            cy + r * 0.05,
            cx - r * 0.15,
            cy + r * 0.75,
            1.8,
            on_accent,
        );
        self.draw_line(
            cx - r * 0.15,
            cy + r * 0.75,
            cx + r * 0.95,
            cy - r * 0.65,
            1.8,
            on_accent,
        );
    }

    pub(super) fn draw_machined_keycap(
        &mut self,
        rect: DipRect,
        label: &str,
        pressed: bool,
        amber_accent: bool,
        theme: &Theme,
    ) {
        let is_dark = theme.appearance == Appearance::Dark;
        let radius = 11.0_f32;
        let dy = if pressed { 2.0_f32 } else { 0.0_f32 };
        let key = DipRect::new(rect.left, rect.top + dy, rect.right, rect.bottom + dy);

        if amber_accent {
            self.fill_rounded(
                key.expand(4.0),
                radius + 4.0,
                Color::rgb(0xF5, 0x9E, 0x0B).with_alpha(if is_dark { 0.18 } else { 0.12 }),
            );
        }

        if !pressed {
            self.fill_rounded(
                DipRect::new(
                    key.left - 1.0,
                    key.top + 3.0,
                    key.right + 1.0,
                    key.bottom + 8.0,
                ),
                radius + 2.0,
                Color::rgb(0x00, 0x00, 0x00).with_alpha(if is_dark { 0.62 } else { 0.16 }),
            );
        }
        self.fill_rounded(
            key.expand(1.2),
            radius + 1.2,
            if is_dark {
                Color::rgb(0x00, 0x00, 0x00)
            } else {
                Color::rgb(0xCB, 0xD2, 0xE0)
            },
        );

        let (face_top, face_bot) = match (is_dark, pressed) {
            (true, true) => (Color::rgb(0x0D, 0x0E, 0x11), Color::rgb(0x0A, 0x0A, 0x0D)),
            (true, false) => (Color::rgb(0x19, 0x1A, 0x1E), Color::rgb(0x11, 0x12, 0x16)),
            (false, true) => (Color::rgb(0xEA, 0xED, 0xF4), Color::rgb(0xE2, 0xE6, 0xEF)),
            (false, false) => (Color::rgb(0xFF, 0xFF, 0xFF), Color::rgb(0xF1, 0xF3, 0xF8)),
        };
        self.fill_rounded_linear(
            key,
            radius,
            (key.left, key.top),
            (key.left, key.bottom),
            &[(0.0, face_top), (1.0, face_bot)],
        );

        let dish_col = if amber_accent {
            Color::rgb(0xF5, 0x9E, 0x0B).with_alpha(if is_dark { 0.22 } else { 0.16 })
        } else if is_dark {
            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(if pressed { 0.08 } else { 0.15 })
        } else {
            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.65)
        };
        if let Some(dish) = self.radial_gradient(
            (key.left + key.width() * 0.45, key.bottom),
            (key.width() * 0.62, key.height() * 0.72),
            &[(0.0, dish_col), (1.0, Color::rgba(0xFF, 0xFF, 0xFF, 0x00))],
        ) {
            unsafe {
                self.target
                    .FillRoundedRectangle(&key.to_rounded(radius), &dish);
            }
        }

        let rim = if amber_accent {
            Color::rgb(0xF5, 0x9E, 0x0B).with_alpha(0.70)
        } else if is_dark {
            Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(if pressed { 0.11 } else { 0.18 })
        } else {
            Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.16)
        };
        self.stroke_rounded(key, radius, 1.0, rim);
        self.draw_top_specular_line(
            key,
            radius,
            if is_dark {
                if pressed {
                    0.12
                } else {
                    0.28
                }
            } else {
                0.95
            },
        );

        let fg = if amber_accent {
            if is_dark {
                Color::rgb(0xFD, 0xBA, 0x74)
            } else {
                Color::rgb(0xB4, 0x53, 0x09)
            }
        } else if is_dark {
            Color::rgb(0xDD, 0xE0, 0xE8)
        } else {
            Color::rgb(0x1E, 0x24, 0x33)
        };

        let top_glyph = match label.to_ascii_lowercase().as_str() {
            "alt" => Some("⌥"),
            "ctrl" => Some("⌃"),
            "shift" => Some("⇧"),
            "win" => Some("⊞"),
            _ => None,
        };
        if let Some(sym) = top_glyph {
            let sym_fmt = self.hw_key_symbol_format.clone();
            self.draw_text_in_rect(
                sym,
                &sym_fmt,
                DipRect::new(
                    key.left + 13.0,
                    key.top + 11.0,
                    key.right - 12.0,
                    key.top + 32.0,
                ),
                fg.with_alpha(0.60),
                false,
            );
        }

        let leg_fmt = self.hw_key_legend_format.clone();
        self.draw_text_in_rect(
            label,
            &leg_fmt,
            DipRect::new(
                key.left + 14.0,
                key.bottom - 34.0,
                key.right - 12.0,
                key.bottom - 10.0,
            ),
            fg,
            false,
        );
    }

    pub(super) fn draw_machined_hardware_keys(
        &mut self,
        shortcut: &str,
        center: (f32, f32),
        max_total_width: f32,
        pressed: bool,
        amber_accent: bool,
        theme: &Theme,
    ) {
        let (center_x, center_y) = center;
        let mut tokens = shortcut_keycap_tokens(shortcut);
        if tokens.is_empty() {
            tokens.push("Alt".to_string());
            tokens.push("Space".to_string());
        }

        let (base_h, plus_gap) = (96.0_f32, 34.0_f32);
        let leg_fmt = self.hw_key_legend_format.clone();

        let mut raw_widths: Vec<f32> = tokens
            .iter()
            .map(|tok| {
                let lower = tok.to_ascii_lowercase();
                if lower == "space" {
                    360.0_f32
                } else if lower == "shift" {
                    137.0_f32
                } else if let Some(l) = self.layout(tok, &leg_fmt, 340.0, 32.0) {
                    (measure_width(&l) + 32.0).max(96.0)
                } else {
                    96.0
                }
            })
            .collect();

        let connectors = tokens.len().saturating_sub(1) as f32;
        let raw_total: f32 = raw_widths.iter().sum::<f32>() + connectors * plus_gap;
        let scale = if raw_total > max_total_width && raw_total > 1.0 {
            (max_total_width / raw_total).clamp(0.55, 1.0)
        } else {
            1.0
        };

        for w in &mut raw_widths {
            *w *= scale;
        }
        let key_h = base_h * scale;
        let gap = plus_gap * scale;
        let total_w: f32 = raw_widths.iter().sum::<f32>() + connectors * gap;

        let mut cursor_x = center_x - total_w * 0.5;
        let top_y = center_y - key_h * 0.5;
        let plus_fmt = self.button_format.clone();
        let plus_col = Self::muted_text(theme).with_alpha(0.55);

        for (idx, (token, &kw)) in tokens.iter().zip(raw_widths.iter()).enumerate() {
            if idx > 0 {
                let plus_rect = DipRect::new(cursor_x - gap, top_y, cursor_x, top_y + key_h);
                self.draw_text_in_rect("+", &plus_fmt, plus_rect, plus_col, true);
            }
            let rect = DipRect::new(cursor_x, top_y, cursor_x + kw, top_y + key_h);
            self.draw_machined_keycap(rect, token, pressed, amber_accent, theme);
            cursor_x += kw + gap;
        }
    }

    pub(super) fn draw_mini_keycaps_right(
        &mut self,
        shortcut: &str,
        right: f32,
        center_y: f32,
        theme: &Theme,
    ) {
        let tokens = shortcut_keycap_tokens(shortcut);
        let is_dark = theme.appearance == Appearance::Dark;
        if tokens.is_empty() || shortcut.trim().eq_ignore_ascii_case("disabled") {
            let pill = DipRect::new(right - 54.0, center_y - 9.5, right, center_y + 9.5);
            let bg = if is_dark {
                Color::rgba(0xFF, 0xFF, 0xFF, 0x08)
            } else {
                Color::rgba(0x0F, 0x17, 0x2A, 0x07)
            };
            self.fill_rounded(pill, 5.0, bg);
            let fmt = self.keycap_sm_format.clone();
            self.draw_text_in_rect("Disabled", &fmt, pill, Self::muted_text(theme), true);
            return;
        }

        let cap_h = 19.0_f32;
        let top = center_y - cap_h * 0.5;
        let fmt = self.keycap_sm_format.clone();
        let widths: Vec<f32> = tokens
            .iter()
            .map(|tok| {
                self.layout(tok, &fmt, 120.0, cap_h)
                    .map(|p| (measure_width(&p) + 10.0).max(20.0))
                    .unwrap_or(22.0)
            })
            .collect();
        let gap = 3.5_f32;
        let total_w: f32 =
            widths.iter().sum::<f32>() + (widths.len().saturating_sub(1) as f32) * gap;
        let mut cursor = right - total_w;

        let (bg_top, bg_bot, border, text_col) = if is_dark {
            (
                Color::rgb(0x20, 0x22, 0x2A),
                Color::rgb(0x16, 0x17, 0x1D),
                Color::rgba(0xFF, 0xFF, 0xFF, 0x1C),
                Color::rgb(0xCE, 0xD3, 0xE0),
            )
        } else {
            (
                Color::rgb(0xFF, 0xFF, 0xFF),
                Color::rgb(0xEE, 0xF1, 0xF7),
                Color::rgba(0x0F, 0x17, 0x2A, 0x1C),
                Color::rgb(0x33, 0x41, 0x55),
            )
        };

        for (i, (tok, &w)) in tokens.iter().zip(widths.iter()).enumerate() {
            if i > 0 {
                cursor += gap;
            }
            let rect = DipRect::new(cursor, top, cursor + w, top + cap_h);
            self.fill_rounded_linear(
                rect,
                4.5,
                (rect.left, rect.top),
                (rect.left, rect.bottom),
                &[(0.0, bg_top), (1.0, bg_bot)],
            );
            self.stroke_rounded(rect, 4.5, 0.9, border);
            self.draw_text_in_rect(tok, &fmt, rect, text_col, true);
            cursor += w;
        }
    }

    pub(super) fn draw_tour_vector_icon(&mut self, idx: usize, badge: DipRect, accent: Color) {
        let (cx, cy) = (badge.center_x(), badge.center_y());
        match idx {
            0 => {
                self.stroke_rounded(
                    DipRect::new(cx - 4.0, cy - 6.5, cx + 6.5, cy + 4.5),
                    2.0,
                    1.5,
                    accent.with_alpha(0.55),
                );
                let front = DipRect::new(cx - 6.5, cy - 4.0, cx + 4.0, cy + 6.5);
                self.fill_rounded(front, 2.0, accent.with_alpha(0.22));
                self.stroke_rounded(front, 2.0, 1.6, accent);
                self.draw_line(cx - 3.5, cy, cx + 1.0, cy, 1.4, accent);
                self.draw_line(cx - 3.5, cy + 3.0, cx + 0.2, cy + 3.0, 1.4, accent);
            }
            1 => {
                let (r, arm) = (6.5_f32, 3.6_f32);
                for (sx, sy) in [(-1.0_f32, -1.0_f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                    let (px, py) = (cx + sx * r, cy + sy * r);
                    self.draw_line(px, py - sy * arm, px, py, 1.7, accent);
                    self.draw_line(px, py, px - sx * arm, py, 1.7, accent);
                }
                self.draw_line(cx - 4.2, cy, cx + 4.2, cy, 1.6, accent);
            }
            2 => {
                self.stroke_circle(cx, cy, 6.4, 1.6, accent);
                self.fill_circle(cx, cy, 2.6, accent);
                self.draw_line(cx + 4.5, cy + 4.5, cx + 7.2, cy + 7.2, 1.8, accent);
            }
            3 => {
                self.draw_line(cx - 5.5, cy - 3.0, cx - 1.5, cy - 3.0, 1.7, accent);
                self.draw_line(cx - 3.5, cy - 5.0, cx - 3.5, cy - 1.0, 1.7, accent);
                self.draw_line(
                    cx + 1.5,
                    cy - 3.0,
                    cx + 5.5,
                    cy - 3.0,
                    1.7,
                    accent.with_alpha(0.75),
                );
                self.draw_line(cx - 5.0, cy + 2.5, cx + 5.0, cy + 2.5, 1.8, accent);
                self.draw_line(cx - 5.0, cy + 5.3, cx + 5.0, cy + 5.3, 1.8, accent);
            }
            4 => {
                let body = DipRect::new(cx - 6.8, cy - 3.5, cx + 6.8, cy + 6.0);
                self.fill_rounded(body, 2.2, accent.with_alpha(0.20));
                self.stroke_rounded(body, 2.2, 1.6, accent);
                self.draw_line(cx - 6.0, cy - 4.8, cx - 1.2, cy - 4.8, 1.8, accent);
            }
            _ => {
                self.stroke_rounded(
                    DipRect::new(cx - 6.8, cy - 5.6, cx + 6.8, cy + 5.6),
                    2.2,
                    1.6,
                    accent,
                );
                self.draw_line(cx - 0.5, cy - 5.0, cx - 0.5, cy + 5.0, 1.5, accent);
                self.draw_line(cx - 0.5, cy, cx + 6.2, cy, 1.5, accent.with_alpha(0.72));
            }
        }
    }

    pub(super) fn draw(
        &mut self,
        state: &OnboardingState,
        theme: &Theme,
        confetti: Option<&ConfettiBurst>,
    ) -> bool {
        let clip = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: WIZARD_WIDTH_DIP,
            bottom: WIZARD_HEIGHT_DIP,
        };
        unsafe {
            self.target.BeginDraw();
            self.target
                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        self.draw_backdrop(state, theme);

        match state.step {
            OnboardingStep::Welcome => self.draw_step_welcome(state, theme),
            OnboardingStep::Hotkey => self.draw_step_hotkey(state, theme),
            OnboardingStep::Appearance => self.draw_step_appearance(state, theme),
            OnboardingStep::Tour => self.draw_step_tour(state, theme),
            OnboardingStep::Ready => self.draw_step_ready(state, theme, confetti),
        }

        if !(state.step == OnboardingStep::Ready && state.celebrating) {
            self.draw_floating_dock(state, theme);
        } else if let Some(burst) = confetti {
            self.draw_confetti(burst);
        }

        unsafe {
            self.target.PopAxisAlignedClip();
        }
        end_draw_ok(&self.target)
    }

    fn draw_floating_dock(&mut self, state: &OnboardingState, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;

        self.fill_rounded(
            DipRect::new(
                DOCK_RECT.left,
                DOCK_RECT.top + 3.0,
                DOCK_RECT.right,
                DOCK_RECT.bottom + 5.0,
            ),
            10.0,
            Color::rgb(0x00, 0x00, 0x00).with_alpha(if is_dark { 0.48 } else { 0.12 }),
        );

        let (dock_bg, dock_rim) = if is_dark {
            (
                Color::rgb(0xD9, 0xD9, 0xD9).with_alpha(0.055),
                Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.10),
            )
        } else {
            (
                Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.88),
                Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.11),
            )
        };
        self.fill_rounded(DOCK_RECT, 10.0, dock_bg);
        self.stroke_rounded(DOCK_RECT, 10.0, 0.9, dock_rim);
        if is_dark {
            self.draw_top_specular_line(DOCK_RECT, 14.0, 0.12);
        }

        let active_idx = state.step.index();
        let (seg_w, seg_h, seg_gap) = (30.0_f32, 4.0_f32, 6.0_f32);
        let seg_top = DOCK_RECT.center_y() - seg_h * 0.5;
        let mut cursor_x = DOCK_RECT.left + 16.0;

        for step in OnboardingStep::ALL {
            let idx = step.index();
            let rect = DipRect::new(cursor_x, seg_top, cursor_x + seg_w, seg_top + seg_h);
            if idx == active_idx {
                self.fill_rounded(
                    rect.expand(3.5),
                    5.5,
                    Self::brand_cyan().with_alpha(if is_dark { 0.34 } else { 0.24 }),
                );
                self.fill_rounded_linear(
                    rect,
                    2.0,
                    (rect.left, rect.top),
                    (rect.right, rect.top),
                    &[(0.0, Self::brand_periwinkle()), (1.0, Self::brand_cyan())],
                );
            } else {
                let col = if idx < active_idx {
                    if is_dark {
                        Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.38)
                    } else {
                        Self::brand_indigo().with_alpha(0.45)
                    }
                } else if is_dark {
                    Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.14)
                } else {
                    Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.14)
                };
                self.fill_rounded(rect, 2.0, col);
            }
            cursor_x += seg_w + seg_gap;
        }

        let skip_hovered = state.hovered == Some(HitTarget::Skip);
        if skip_hovered {
            self.fill_rounded(
                SKIP_BTN_RECT,
                7.0,
                if is_dark {
                    Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.08)
                } else {
                    Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.07)
                },
            );
        }
        let pill_fmt = self.pill_format.clone();
        self.draw_text_in_rect(
            "Skip",
            &pill_fmt,
            SKIP_BTN_RECT,
            if skip_hovered {
                Self::primary_text(theme)
            } else {
                Self::muted_text(theme)
            },
            true,
        );
        self.draw_focus_ring_if_focused(state, HitTarget::Skip, SKIP_BTN_RECT, 7.0, theme);

        let btn_fmt = self.button_format.clone();
        if state.step != OnboardingStep::Welcome {
            let back_hovered = state.hovered == Some(HitTarget::Back);
            if back_hovered {
                self.fill_rounded(
                    BACK_BTN_RECT,
                    7.0,
                    if is_dark {
                        Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.10)
                    } else {
                        Color::rgb(0x0F, 0x17, 0x2A).with_alpha(0.08)
                    },
                );
            }
            self.draw_text_in_rect(
                "Back",
                &btn_fmt,
                BACK_BTN_RECT,
                if back_hovered {
                    Self::primary_text(theme)
                } else {
                    Self::muted_text(theme)
                },
                true,
            );
            self.draw_focus_ring_if_focused(state, HitTarget::Back, BACK_BTN_RECT, 7.0, theme);
        }

        let cta_hovered = state.hovered == Some(HitTarget::PrimaryCta);
        let (cta_top, cta_bot, cta_fg) = match (is_dark, cta_hovered) {
            (true, true) => (
                Color::rgb(0xFF, 0xFF, 0xFF),
                Color::rgb(0xEE, 0xF1, 0xF7),
                Color::rgb(0x05, 0x05, 0x05),
            ),
            (true, false) => (
                Color::rgb(0xF2, 0xF4, 0xF8),
                Color::rgb(0xE0, 0xE4, 0xEE),
                Color::rgb(0x05, 0x05, 0x05),
            ),
            (false, true) => (
                Color::rgb(0x1E, 0x22, 0x2E),
                Color::rgb(0x11, 0x13, 0x1A),
                Color::rgb(0xFF, 0xFF, 0xFF),
            ),
            (false, false) => (
                Color::rgb(0x14, 0x16, 0x1F),
                Color::rgb(0x0A, 0x0B, 0x10),
                Color::rgb(0xFF, 0xFF, 0xFF),
            ),
        };
        self.fill_rounded_linear(
            PRIMARY_BTN_RECT,
            7.0,
            (PRIMARY_BTN_RECT.left, PRIMARY_BTN_RECT.top),
            (PRIMARY_BTN_RECT.left, PRIMARY_BTN_RECT.bottom),
            &[(0.0, cta_top), (1.0, cta_bot)],
        );
        if is_dark {
            self.draw_top_specular_line(PRIMARY_BTN_RECT, 6.0, 0.90);
        }
        self.draw_text_in_rect(
            state.primary_cta_label(),
            &btn_fmt,
            PRIMARY_BTN_RECT,
            cta_fg,
            true,
        );
        self.draw_focus_ring_if_focused(state, HitTarget::PrimaryCta, PRIMARY_BTN_RECT, 7.0, theme);
    }

    pub(super) fn draw_yal_squircle_hero(&mut self, cx: f32, cy: f32, size: f32, theme: &Theme) {
        let is_dark = theme.appearance == Appearance::Dark;
        let half = size * 0.5;
        let rect = DipRect::new(cx - half, cy - half, cx + half, cy + half);
        let radius = size * (54.0 / 224.0);

        self.fill_radial_glow(
            (cx, cy),
            (size * 1.15, size * 0.95),
            Self::brand_indigo().with_alpha(if is_dark { 0.30 } else { 0.16 }),
            Self::brand_cyan().with_alpha(if is_dark { 0.10 } else { 0.05 }),
            Self::brand_indigo().with_alpha(0.0),
        );

        self.fill_rounded(
            DipRect::new(
                rect.left - 2.0,
                rect.top + 8.0,
                rect.right + 2.0,
                rect.bottom + 14.0,
            ),
            radius + 2.0,
            Color::rgb(0x00, 0x00, 0x00).with_alpha(if is_dark { 0.55 } else { 0.22 }),
        );
        self.fill_rounded(
            DipRect::new(rect.left, rect.top + 3.0, rect.right, rect.bottom + 5.0),
            radius,
            Color::rgb(0x00, 0x00, 0x00).with_alpha(if is_dark { 0.45 } else { 0.16 }),
        );

        self.fill_rounded_linear(
            rect,
            radius,
            (rect.left, rect.top),
            (rect.right, rect.bottom),
            &[
                (0.0, Color::rgb(0x20, 0x25, 0x3E)),
                (1.0, Color::rgb(0x11, 0x13, 0x22)),
            ],
        );

        if let Some(brush) = self.radial_gradient(
            (rect.left + size * 0.68, rect.top + size * 0.32),
            (size * 0.56, size * 0.56),
            &[
                (0.0, Self::brand_indigo().with_alpha(0.32)),
                (1.0, Self::brand_indigo().with_alpha(0.0)),
            ],
        ) {
            unsafe {
                self.target
                    .FillRoundedRectangle(&rect.to_rounded(radius), &brush);
            }
        }

        self.stroke_rounded_linear(
            rect.expand(-0.8),
            (radius - 0.8).max(4.0),
            1.6,
            (cx, rect.top),
            (cx, rect.bottom),
            &[
                (0.0, Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.32)),
                (0.45, Color::rgb(0xFF, 0xFF, 0xFF).with_alpha(0.08)),
                (1.0, Color::rgb(0x00, 0x00, 0x00).with_alpha(0.44)),
            ],
        );

        let stroke = self.round_stroke.clone();
        let ring_geo = self.hero_ring.clone();
        let arrow_geo = self.hero_arrow.clone();
        let bolt_grad = self.linear_gradient(
            (-16.0, 16.0),
            (22.0, -22.0),
            &[(0.0, Self::brand_periwinkle()), (1.0, Self::brand_cyan())],
        );

        unsafe {
            self.target.SetTransform(&Matrix3x2::translation(cx, cy));
            if let (Some(arrow), Some(glow)) = (
                arrow_geo.as_ref(),
                self.brush(Self::brand_cyan().with_alpha(0.28)),
            ) {
                self.target
                    .DrawGeometry(arrow, &glow, 10.5, stroke.as_ref());
            }
            if let (Some(ring), Some(brush)) =
                (ring_geo.as_ref(), self.brush(Color::rgb(0xF1, 0xF5, 0xF9)))
            {
                self.target.DrawGeometry(ring, &brush, 5.8, stroke.as_ref());
            }
            if let (Some(arrow), Some(grad)) = (arrow_geo.as_ref(), bolt_grad.as_ref()) {
                self.target.DrawGeometry(arrow, grad, 5.8, stroke.as_ref());
            }
            self.target.SetTransform(&Matrix3x2::identity());
        }
    }
}
