//! Standard result row and calculator hero card rendering for `Renderer`.

use windows::core::{IUnknown, Interface};
use windows::Win32::Graphics::Direct2D::{
    Common::D2D_RECT_F, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_RANGE;
use windows_numerics::Vector2;

use crate::model::Row;
use crate::theme::{Appearance, Color, Theme};

use super::{measure_width, Renderer};

impl Renderer {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_standard_row(
        &mut self,
        row: &Row,
        theme: &Theme,
        left: f32,
        top: f32,
        right: f32,
        row_height: f32,
        is_selected: bool,
        is_hovered: bool,
        compact_master: bool,
    ) {
        let metrics = theme.metrics;
        let row_rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top: top + 1.0,
                right,
                bottom: top + row_height - 1.0,
            },
            radiusX: metrics.radius,
            radiusY: metrics.radius,
        };

        // Pure borderless neutral fill (Raycast Windows 2.13: no outline, no accent bar).
        if is_selected {
            let fill = if row.recording {
                match theme.appearance {
                    Appearance::Dark => Color::rgba(0xf9, 0x73, 0x16, 0x1e),
                    Appearance::Light => Color::rgba(0xf9, 0x73, 0x16, 0x14),
                }
            } else {
                theme.selection
            };
            if let Some(sel) = self.brush(fill) {
                unsafe {
                    self.target.FillRoundedRectangle(&row_rect, &sel);
                }
            }
            if row.recording {
                let border = match theme.appearance {
                    Appearance::Dark => Color::rgba(0xf9, 0x73, 0x16, 0x99),
                    Appearance::Light => Color::rgba(0xea, 0x58, 0x0c, 0x80),
                };
                if let Some(ring) = self.brush(border) {
                    unsafe {
                        self.target
                            .DrawRoundedRectangle(&row_rect, &ring, 1.2, None);
                    }
                }
            }
        } else if is_hovered {
            if let Some(hover) = self.brush(theme.hover) {
                unsafe {
                    self.target.FillRoundedRectangle(&row_rect, &hover);
                }
            }
        }

        // Row Icon: color swatch (for clipboard colors), real Windows GPU-cached bitmap,
        // or calm rounded-square glyph badge.
        let icon_size = metrics.icon_size;
        let icon_left = left + 8.0;
        let icon_top = top + (row_height - icon_size) / 2.0;
        let mut drew_bitmap = false;

        if let Some([r, g, b, a]) = row.color_swatch {
            let swatch = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: icon_left,
                    top: icon_top,
                    right: icon_left + icon_size,
                    bottom: icon_top + icon_size,
                },
                radiusX: 5.0,
                radiusY: 5.0,
            };
            if let Some(fill) = self.brush(Color::rgba(r, g, b, a)) {
                unsafe {
                    self.target.FillRoundedRectangle(&swatch, &fill);
                }
            }
            if let Some(ring) = self.brush(theme.border) {
                unsafe {
                    self.target.DrawRoundedRectangle(&swatch, &ring, 1.0, None);
                }
            }
            drew_bitmap = true;
        }

        if !drew_bitmap {
            if let (Some(key), Some(bitmap_data)) = (row.icon_key.as_deref(), row.bitmap.as_deref())
            {
                if let Some(gpu_bitmap) = self.cached_bitmap(key, bitmap_data) {
                    let is_thumb = key.starts_with("clip-row:");
                    let dest = D2D_RECT_F {
                        left: icon_left,
                        top: icon_top,
                        right: icon_left + icon_size,
                        bottom: icon_top + icon_size,
                    };
                    unsafe {
                        self.target.DrawBitmap(
                            &gpu_bitmap,
                            Some(&dest),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                    if is_thumb {
                        let frame = D2D1_ROUNDED_RECT {
                            rect: dest,
                            radiusX: 3.0,
                            radiusY: 3.0,
                        };
                        if let Some(ring) = self.brush(theme.border) {
                            unsafe {
                                self.target.DrawRoundedRectangle(&frame, &ring, 1.0, None);
                            }
                        }
                    }
                    drew_bitmap = true;
                }
            }
        }

        if !drew_bitmap {
            let (glyph, tint, vector_kind) = match row.icon.as_ref() {
                Some(icon) => (icon.letter.as_str(), icon.color, icon.kind),
                None => ("·", theme.text_dim, None),
            };
            let tile = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: icon_left,
                    top: icon_top,
                    right: icon_left + icon_size,
                    bottom: icon_top + icon_size,
                },
                radiusX: 5.0,
                radiusY: 5.0,
            };
            let fill_alpha = match theme.appearance {
                Appearance::Dark => 0.16,
                Appearance::Light => 0.12,
            };
            if let Some(bg) = self.brush(tint.with_alpha(fill_alpha)) {
                unsafe {
                    self.target.FillRoundedRectangle(&tile, &bg);
                }
            }
            if let Some(kind) = vector_kind {
                self.draw_vector_icon(kind, icon_left, icon_top, icon_size, tint);
            } else if let Some(layout) = self.layout(glyph, &self.icon_format, icon_size, icon_size)
            {
                if let Some(fg) = self.brush(tint) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: icon_left,
                                Y: icon_top + (icon_size - 16.0) / 2.0,
                            },
                            &layout,
                            &fg,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }
        }

        // Right-aligned shortcut / setting value badge and/or muted type accessory.
        let mut cursor_right = right - 10.0;
        if !row.shortcut.is_empty() {
            if row.recording {
                let (pill_bg, pill_border, pill_fg) = match theme.appearance {
                    Appearance::Dark => (
                        Color::rgba(0xf9, 0x73, 0x16, 0x30),
                        Color::rgba(0xf9, 0x73, 0x16, 0xb0),
                        Color::rgb(0xfb, 0x92, 0x3c),
                    ),
                    Appearance::Light => (
                        Color::rgba(0xf9, 0x73, 0x16, 0x20),
                        Color::rgba(0xea, 0x58, 0x0c, 0x90),
                        Color::rgb(0xc2, 0x41, 0x0c),
                    ),
                };
                let pill_w = self.draw_pill_right(
                    &row.shortcut,
                    cursor_right,
                    top + row_height / 2.0,
                    pill_bg,
                    pill_border,
                    pill_fg,
                );
                cursor_right -= pill_w + 10.0;
            } else if row.shortcut.contains('+') {
                let kc_w = self.draw_shortcut_keycaps(
                    &row.shortcut,
                    cursor_right,
                    top + row_height / 2.0,
                    theme,
                    false,
                );
                cursor_right -= kc_w + 10.0;
            } else if row.shortcut == "On" || row.shortcut == "Off" {
                let sw_w = self.draw_windows_toggle_switch(
                    row.shortcut == "On",
                    cursor_right,
                    top + row_height / 2.0,
                    theme,
                );
                cursor_right -= sw_w + 10.0;
            } else {
                let pill_bg = theme.fg_alpha(match theme.appearance {
                    Appearance::Dark => 0.09,
                    Appearance::Light => 0.07,
                });
                let pill_fg = if is_selected {
                    theme.text
                } else {
                    theme.text_dim
                };
                let pill_w = self.draw_pill_right(
                    &row.shortcut,
                    cursor_right,
                    top + row_height / 2.0,
                    pill_bg,
                    Color::rgba(0, 0, 0, 0),
                    pill_fg,
                );
                cursor_right -= pill_w + 10.0;
            }
        }

        if !compact_master && !row.accessory.is_empty() {
            let max_acc = 110.0_f32;
            if let Some(acc_layout) =
                self.layout(&row.accessory, &self.accessory_format, max_acc, 20.0)
            {
                let acc_w = measure_width(&acc_layout).min(max_acc);
                if let Some(brush) = self.brush(theme.text_dim) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: cursor_right - max_acc,
                                Y: top + (row_height - 18.0) / 2.0,
                            },
                            &acc_layout,
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
                cursor_right -= acc_w + 16.0;
            }
        }

        // Raycast inline row layout: Title followed immediately (+10px) by muted Subtitle.
        let text_left = icon_left + icon_size + 12.0;
        let available = (cursor_right - text_left).max(0.0);
        let has_inline_detail = !compact_master && !row.detail.is_empty() && available > 110.0;

        let max_title_w = if has_inline_detail {
            // Leave room for inline subtitle if the title is very long, while letting
            // short/medium titles measure at their exact natural width.
            available.min((available * 0.68).max(160.0))
        } else {
            available
        };

        let mut title_used = 0.0_f32;
        if let Some(layout) = self.layout(&row.name, &self.name_format, max_title_w, 22.0) {
            title_used = measure_width(&layout).min(max_title_w);
            if let Some(brush) = self.brush(theme.text) {
                unsafe {
                    self.target.DrawTextLayout(
                        Vector2 {
                            X: text_left,
                            Y: top + (row_height - 18.5) / 2.0,
                        },
                        &layout,
                        &brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }
        }

        if has_inline_detail {
            let detail_left = text_left + title_used + 10.0;
            let detail_w = (cursor_right - detail_left).max(0.0);
            if detail_w >= 28.0 {
                if let Some(layout) = self.layout(&row.detail, &self.detail_format, detail_w, 20.0)
                {
                    let detail_col = if row.recording {
                        match theme.appearance {
                            Appearance::Dark => Color::rgb(0xfd, 0xba, 0x74),
                            Appearance::Light => Color::rgb(0x9a, 0x34, 0x12),
                        }
                    } else {
                        theme.text_dim
                    };
                    if let Some(brush) = self.brush(detail_col) {
                        unsafe {
                            self.target.DrawTextLayout(
                                Vector2 {
                                    X: detail_left,
                                    Y: top + (row_height - 18.0) / 2.0,
                                },
                                &layout,
                                &brush,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_calculator_card(
        &mut self,
        row: &Row,
        theme: &Theme,
        left: f32,
        top: f32,
        right: f32,
        height: f32,
        is_selected: bool,
    ) {
        let card = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top: top + 1.0,
                right,
                bottom: top + height - 1.0,
            },
            radiusX: theme.metrics.radius,
            radiusY: theme.metrics.radius,
        };
        let fill = if is_selected {
            theme.selection
        } else {
            theme.selection.with_alpha(0.03)
        };
        if let Some(bg) = self.brush(fill) {
            unsafe {
                self.target.FillRoundedRectangle(&card, &bg);
            }
        }

        // Full-height subtle hairline vertical divider interrupted cleanly by a vector `→` arrow.
        let hl = self.hairline();
        let mid_x = (left + (right - left) * 0.50).round();
        let mid_y = top + height * 0.50;
        let div_col = if is_selected {
            theme.fg_alpha(0.11)
        } else {
            theme.fg_alpha(0.055)
        };
        self.fill_rect(mid_x, top + 1.0, mid_x + hl, mid_y - 14.0, div_col);
        self.fill_rect(mid_x, mid_y + 14.0, mid_x + hl, top + height - 1.0, div_col);
        self.draw_calc_arrow(mid_x + hl * 0.5, mid_y, theme, is_selected);

        // Neutral borderless token pills on BOTH left and right halves (`fg @ 10%`).
        let pill_bg = theme.fg_alpha(0.10);
        let pill_border = Color::rgba(0, 0, 0, 0);
        let pill_fg = theme.fg_alpha(0.82);
        let dim_token_col = theme.text_tertiary();

        // Left half: optional Color Swatch + syntax-dimmed centered expression + bottom pill.
        let mut lhs_left = left + 16.0;
        let lhs_right = mid_x - 16.0;
        if let Some([r, g, b, a]) = row.color_swatch {
            let sw = 44.0_f32;
            let sw_top = top + (height - sw) / 2.0;
            let swatch_rect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: lhs_left,
                    top: sw_top,
                    right: lhs_left + sw,
                    bottom: sw_top + sw,
                },
                radiusX: 10.0,
                radiusY: 10.0,
            };
            if a < 255 {
                if let Some(base) = self.brush(Color::rgb(0x40, 0x40, 0x40)) {
                    unsafe {
                        self.target.FillRoundedRectangle(&swatch_rect, &base);
                    }
                }
                let cell = sw / 4.0;
                if let Some(light) = self.brush(Color::rgb(0x76, 0x76, 0x76)) {
                    for gy in 0..4 {
                        for gx in 0..4 {
                            if (gx + gy) % 2 == 0 {
                                let tile = D2D_RECT_F {
                                    left: lhs_left + gx as f32 * cell + 2.0,
                                    top: sw_top + gy as f32 * cell + 2.0,
                                    right: (lhs_left + (gx + 1) as f32 * cell - 1.0)
                                        .min(lhs_left + sw - 2.0),
                                    bottom: (sw_top + (gy + 1) as f32 * cell - 1.0)
                                        .min(sw_top + sw - 2.0),
                                };
                                unsafe {
                                    self.target.FillRectangle(&tile, &light);
                                }
                            }
                        }
                    }
                }
            }
            if let Some(fill) = self.brush(Color::rgba(r, g, b, a)) {
                unsafe {
                    self.target.FillRoundedRectangle(&swatch_rect, &fill);
                }
            }
            let swatch_border = super::detail::color_ramp_border([r, g, b, a], theme.appearance);
            if let Some(ring) = self.brush(swatch_border) {
                unsafe {
                    self.target
                        .DrawRoundedRectangle(&swatch_rect, &ring, self.hairline(), None);
                }
            }
            lhs_left += sw + 12.0;
        }

        let expr_w = (lhs_right - lhs_left).max(0.0);
        let lhs_center = lhs_left + expr_w / 2.0;
        let (formatted_expr, dim_ranges) = format_calc_expression_spans(&row.detail);
        let (expr_fmt, expr_y_off) = {
            let probe = self.layout_tabular(&formatted_expr, &self.calc_expr_format, 2000.0, 38.0);
            if probe.as_ref().is_some_and(|l| measure_width(l) <= expr_w) {
                (&self.calc_expr_format, 32.0_f32)
            } else {
                let probe_med =
                    self.layout_tabular(&formatted_expr, &self.calc_expr_med_format, 2000.0, 34.0);
                if probe_med
                    .as_ref()
                    .is_some_and(|l| measure_width(l) <= expr_w)
                {
                    (&self.calc_expr_med_format, 35.0_f32)
                } else {
                    (&self.calc_expr_sm_format, 38.0_f32)
                }
            }
        };
        if let Some(layout) = self.layout_tabular(&formatted_expr, expr_fmt, expr_w, 38.0) {
            if !dim_ranges.is_empty() {
                if let Some(dim_brush) = self.effect_brush(dim_token_col) {
                    if let Ok(effect) = dim_brush.cast::<IUnknown>() {
                        for (start, len) in dim_ranges {
                            let range = DWRITE_TEXT_RANGE {
                                startPosition: start,
                                length: len,
                            };
                            unsafe {
                                let _ = layout.SetDrawingEffect(&effect, range);
                            }
                        }
                    }
                }
            }
            if let Some(brush) = self.brush(theme.text) {
                unsafe {
                    self.target.DrawTextLayout(
                        Vector2 {
                            X: lhs_left,
                            Y: top + expr_y_off,
                        },
                        &layout,
                        &brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }
        }
        let src_badge = if row.source_badge.is_empty() {
            "Expression"
        } else {
            row.source_badge.as_str()
        };
        self.draw_pill_centered(
            src_badge,
            lhs_center,
            top + height - 28.0,
            pill_bg,
            pill_border,
            pill_fg,
        );

        // Right half: symmetric 24px SemiBold answer with tabular figures + neutral bottom pill.
        let ans_left = mid_x + 16.0;
        let ans_right = right - 16.0;
        let ans_w = (ans_right - ans_left).max(0.0);
        let rhs_center = ans_left + ans_w / 2.0;
        let (ans_format, ans_y_offset) = {
            let probe = self.layout_tabular(&row.name, &self.calc_answer_format, 2000.0, 38.0);
            if probe.as_ref().is_some_and(|l| measure_width(l) <= ans_w) {
                (&self.calc_answer_format, 32.0_f32)
            } else {
                let probe_med =
                    self.layout_tabular(&row.name, &self.calc_answer_med_format, 2000.0, 34.0);
                if probe_med
                    .as_ref()
                    .is_some_and(|l| measure_width(l) <= ans_w)
                {
                    (&self.calc_answer_med_format, 35.0_f32)
                } else {
                    (&self.calc_answer_sm_format, 38.0_f32)
                }
            }
        };
        if let Some(layout) = self.layout_tabular(&row.name, ans_format, ans_w, 38.0) {
            if let Some(brush) = self.brush(theme.text) {
                unsafe {
                    self.target.DrawTextLayout(
                        Vector2 {
                            X: ans_left,
                            Y: top + ans_y_offset,
                        },
                        &layout,
                        &brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }
        }
        let dst_badge = if row.badge.is_empty() {
            "Result"
        } else {
            row.badge.as_str()
        };
        self.draw_pill_centered(
            dst_badge,
            rhs_center,
            top + height - 28.0,
            pill_bg,
            pill_border,
            pill_fg,
        );
    }

    /// Precision Direct2D vector `→` arrow centered in the split hero card divider.
    fn draw_calc_arrow(&mut self, cx: f32, cy: f32, theme: &Theme, is_selected: bool) {
        let col = if is_selected {
            theme.text
        } else {
            theme.text_dim
        };
        let stroke = self.round_stroke.clone();
        if let Some(brush) = self.brush(col) {
            unsafe {
                self.target.DrawLine(
                    Vector2 { X: cx - 5.5, Y: cy },
                    Vector2 { X: cx + 5.0, Y: cy },
                    &brush,
                    1.5,
                    stroke.as_ref(),
                );
                self.target.DrawLine(
                    Vector2 {
                        X: cx + 1.5,
                        Y: cy - 3.6,
                    },
                    Vector2 { X: cx + 5.2, Y: cy },
                    &brush,
                    1.5,
                    stroke.as_ref(),
                );
                self.target.DrawLine(
                    Vector2 {
                        X: cx + 1.5,
                        Y: cy + 3.6,
                    },
                    Vector2 { X: cx + 5.2, Y: cy },
                    &brush,
                    1.5,
                    stroke.as_ref(),
                );
            }
        }
    }

    /// Native Windows `28 × 16` Direct2D toggle switch rendered on boolean Settings rows.
    fn draw_windows_toggle_switch(
        &mut self,
        on: bool,
        right: f32,
        center_y: f32,
        theme: &Theme,
    ) -> f32 {
        let w = 28.0_f32;
        let h = 16.0_f32;
        let left = right - w;
        let top = center_y - h * 0.5;
        let track = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top,
                right,
                bottom: top + h,
            },
            radiusX: h * 0.5,
            radiusY: h * 0.5,
        };
        let track_col = if on {
            theme.accent
        } else {
            theme.fg_alpha(0.18)
        };
        if let Some(b) = self.brush(track_col) {
            unsafe {
                self.target.FillRoundedRectangle(&track, &b);
            }
        }
        if !on {
            let hl = self.hairline();
            if let Some(border) = self.brush(theme.fg_alpha(0.24)) {
                unsafe {
                    self.target.DrawRoundedRectangle(&track, &border, hl, None);
                }
            }
        }
        let thumb_r = 5.0_f32;
        let thumb_cx = if on {
            right - 3.0 - thumb_r
        } else {
            left + 3.0 + thumb_r
        };
        let shadow = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
            point: Vector2 {
                X: thumb_cx,
                Y: center_y + 0.6,
            },
            radiusX: thumb_r + 0.4,
            radiusY: thumb_r + 0.4,
        };
        if let Some(sh) = self.brush(Color::rgba(0x00, 0x00, 0x00, 0x36)) {
            unsafe {
                self.target.FillEllipse(&shadow, &sh);
            }
        }
        let thumb = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
            point: Vector2 {
                X: thumb_cx,
                Y: center_y,
            },
            radiusX: thumb_r,
            radiusY: thumb_r,
        };
        let thumb_col = if on {
            // Choose crisp dark or white thumb based on active track luminance (>= 4.5:1 even on bright orange accents).
            if theme.accent.relative_luminance() > 0.36 {
                Color::rgb(0x16, 0x16, 0x18)
            } else {
                Color::rgb(0xff, 0xff, 0xff)
            }
        } else {
            theme.fg_alpha(0.88)
        };
        if let Some(tb) = self.brush(thumb_col) {
            unsafe {
                self.target.FillEllipse(&thumb, &tb);
            }
        }
        w
    }
}

/// Connector words, prepositions, and prose fillers rendered in Raycast's dimmed
/// tertiary color (`rgba(255,255,255,0.40)`) inside the Calculator expression card.
fn is_dimmed_calc_word(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "till"
            | "until"
            | "til"
            | "'til"
            | "since"
            | "between"
            | "and"
            | "in"
            | "to"
            | "into"
            | "from"
            | "of"
            | "at"
            | "on"
            | "by"
            | "for"
            | "with"
            | "as"
            | "per"
            | "before"
            | "after"
            | "left"
            | "remaining"
            | "how"
            | "many"
            | "what"
            | "when"
            | "is"
            | "are"
            | "off"
            | "plus"
            | "minus"
            | "times"
            | "divided"
            | "over"
            | "mod"
            | "or"
            | "xor"
    )
}

/// Format a Calculator input expression for the left half of the split hero card
/// (substituting standalone `*` -> `×`, `/` -> `÷`, `-` -> `−`) and return the
/// UTF-16 `(start, length)` ranges that should be rendered dimmed (operators,
/// parentheses, and connector words like `till`, `to`, `in`, `of`, `between`).
pub(super) fn format_calc_expression_spans(expr: &str) -> (String, Vec<(u32, u32)>) {
    let chars: Vec<char> = expr.chars().collect();
    let mut out = String::with_capacity(expr.len() + 4);
    let mut dimmed: Vec<(u32, u32)> = Vec::new();
    let mut utf16_pos: u32 = 0;
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            out.push(ch);
            utf16_pos += ch.len_utf16() as u32;
            i += 1;
            continue;
        }

        // Alphabetic / apostrophe word tokens (e.g. `hours`, `till`, `'til`, `nov`).
        if ch.is_alphabetic() || (ch == '\'' && chars.get(i + 1).is_some_and(|c| c.is_alphabetic()))
        {
            let start_i = i;
            i += 1;
            while i < chars.len() && (chars[i].is_alphabetic() || chars[i] == '\'') {
                i += 1;
            }
            let word: String = chars[start_i..i].iter().collect();
            let start_u16 = utf16_pos;
            let len_u16 = word.encode_utf16().count() as u32;
            out.push_str(&word);
            utf16_pos += len_u16;
            if is_dimmed_calc_word(&word) {
                dimmed.push((start_u16, len_u16));
            }
            continue;
        }

        // Numeric / hex / color / date literal runs stay bright (`27`, `3:45pm`, `29/11`, `2026-11-27`, `#ff5500`).
        if ch.is_ascii_digit() || ch == '#' {
            let start_i = i;
            i += 1;
            while i < chars.len() {
                let c = chars[i];
                let prev = chars[i - 1];
                let next_is_digit = chars.get(i + 1).is_some_and(|n| n.is_ascii_digit());
                if c.is_ascii_alphanumeric()
                    || c == '.'
                    || c == ','
                    || c == ':'
                    || c == '%'
                    || ((c == '/' || c == '-') && prev.is_ascii_digit() && next_is_digit)
                {
                    i += 1;
                } else {
                    break;
                }
            }
            let lit: String = chars[start_i..i].iter().collect();
            utf16_pos += lit.encode_utf16().count() as u32;
            out.push_str(&lit);
            continue;
        }

        // Operators and punctuation.
        let prev_ws = i == 0 || chars[i - 1].is_whitespace();
        let next_ws = chars.get(i + 1).is_none_or(|c| c.is_whitespace());
        let (mapped, is_dim) = match ch {
            '*' => ('×', true),
            '/' => ('÷', true),
            '-' if prev_ws && next_ws => ('−', true),
            '+' | '^' | '=' | '(' | ')' | '×' | '÷' | '−' | '&' | '|' | '<' | '>' | ',' => {
                (ch, true)
            }
            _ => (ch, false),
        };
        let start_u16 = utf16_pos;
        let len_u16 = mapped.len_utf16() as u32;
        out.push(mapped);
        utf16_pos += len_u16;
        if is_dim {
            dimmed.push((start_u16, len_u16));
        }
        i += 1;
    }

    (out, dimmed)
}
