//! Standard result row and calculator hero card rendering for `Renderer`.

use windows::core::{IUnknown, Interface};
use windows::Win32::Graphics::Direct2D::D2D1_BITMAP_INTERPOLATION_MODE_LINEAR;
use windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_RANGE;

use crate::d2d_shared::d2d_rect;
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
        let (rt, rb, r_rad) = (top + 1.0, top + row_height - 1.0, metrics.radius);

        if is_selected {
            let fill = if row.recording {
                match theme.appearance {
                    Appearance::Dark => Color::rgba(0xf9, 0x73, 0x16, 0x1e),
                    Appearance::Light => Color::rgba(0xf9, 0x73, 0x16, 0x14),
                }
            } else {
                theme.selection
            };
            self.fill_round(left, rt, right, rb, r_rad, fill);
            if row.recording {
                let border = match theme.appearance {
                    Appearance::Dark => Color::rgba(0xf9, 0x73, 0x16, 0x99),
                    Appearance::Light => Color::rgba(0xea, 0x58, 0x0c, 0x80),
                };
                self.stroke_round(left, rt, right, rb, r_rad, 1.2, border);
            }
        } else if is_hovered {
            self.fill_round(left, rt, right, rb, r_rad, theme.hover);
        }

        let icon_size = metrics.icon_size;
        let icon_left = left + 8.0;
        let icon_top = top + (row_height - icon_size) / 2.0;
        let (icon_r, icon_b) = (icon_left + icon_size, icon_top + icon_size);
        let mut drew_bitmap = false;

        if let Some([r, g, b, a]) = row.color_swatch {
            self.fill_round(
                icon_left,
                icon_top,
                icon_r,
                icon_b,
                5.0,
                Color::rgba(r, g, b, a),
            );
            self.stroke_round(icon_left, icon_top, icon_r, icon_b, 5.0, 1.0, theme.border);
            drew_bitmap = true;
        }

        if !drew_bitmap {
            if let (Some(key), Some(bitmap_data)) = (row.icon_key.as_deref(), row.bitmap.as_deref())
            {
                if let Some(gpu_bitmap) = self.cached_bitmap(key, bitmap_data) {
                    let dest = d2d_rect(icon_left, icon_top, icon_r, icon_b);
                    unsafe {
                        self.target.DrawBitmap(
                            &gpu_bitmap,
                            Some(&dest),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                    if key.starts_with("clip-row:") {
                        self.stroke_round(
                            icon_left,
                            icon_top,
                            icon_r,
                            icon_b,
                            3.0,
                            1.0,
                            theme.border,
                        );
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
            let fill_alpha = match theme.appearance {
                Appearance::Dark => 0.16,
                Appearance::Light => 0.12,
            };
            self.fill_round(
                icon_left,
                icon_top,
                icon_r,
                icon_b,
                5.0,
                tint.with_alpha(fill_alpha),
            );
            if let Some(kind) = vector_kind {
                self.draw_vector_icon(kind, icon_left, icon_top, icon_size, tint);
            } else if let Some(layout) = self.layout(glyph, &self.icon_format, icon_size, icon_size)
            {
                self.draw_layout(
                    &layout,
                    icon_left,
                    icon_top + (icon_size - 16.0) / 2.0,
                    tint,
                );
            }
        }

        let mut cursor_right = right - 10.0;
        let mid_y = top + row_height / 2.0;
        if !row.shortcut.is_empty() {
            let used_w = if row.recording {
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
                self.draw_pill_right(
                    &row.shortcut,
                    cursor_right,
                    mid_y,
                    pill_bg,
                    pill_border,
                    pill_fg,
                )
            } else if row.shortcut.contains('+') {
                self.draw_shortcut_keycaps(&row.shortcut, cursor_right, mid_y, theme, false)
            } else if row.shortcut == "On" || row.shortcut == "Off" {
                self.draw_windows_toggle_switch(row.shortcut == "On", cursor_right, mid_y, theme)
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
                self.draw_pill_right(
                    &row.shortcut,
                    cursor_right,
                    mid_y,
                    pill_bg,
                    Color::rgba(0, 0, 0, 0),
                    pill_fg,
                )
            };
            cursor_right -= used_w + 10.0;
        }

        if !compact_master && !row.accessory.is_empty() {
            let max_acc = 110.0_f32;
            if let Some(acc_layout) =
                self.layout(&row.accessory, &self.accessory_format, max_acc, 20.0)
            {
                let acc_w = measure_width(&acc_layout).min(max_acc);
                self.draw_layout(
                    &acc_layout,
                    cursor_right - max_acc,
                    top + (row_height - 18.0) / 2.0,
                    theme.text_dim,
                );
                cursor_right -= acc_w + 16.0;
            }
        }

        let text_left = icon_left + icon_size + 12.0;
        let available = (cursor_right - text_left).max(0.0);
        let has_inline_detail = !compact_master && !row.detail.is_empty() && available > 110.0;
        let max_title_w = if has_inline_detail {
            available.min((available * 0.68).max(160.0))
        } else {
            available
        };

        let mut title_used = 0.0_f32;
        if let Some(layout) = self.layout(&row.name, &self.name_format, max_title_w, 22.0) {
            title_used = measure_width(&layout).min(max_title_w);
            self.draw_layout(
                &layout,
                text_left,
                top + (row_height - 18.5) / 2.0,
                theme.text,
            );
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
                    self.draw_layout(
                        &layout,
                        detail_left,
                        top + (row_height - 18.0) / 2.0,
                        detail_col,
                    );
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
        let fill = if is_selected {
            theme.selection
        } else {
            theme.selection.with_alpha(0.03)
        };
        self.fill_round(
            left,
            top + 1.0,
            right,
            top + height - 1.0,
            theme.metrics.radius,
            fill,
        );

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

        let pill_bg = theme.fg_alpha(0.10);
        let pill_border = Color::rgba(0, 0, 0, 0);
        let pill_fg = theme.fg_alpha(0.82);
        let dim_token_col = theme.text_tertiary();

        let mut lhs_left = left + 16.0;
        let lhs_right = mid_x - 16.0;
        if let Some([r, g, b, a]) = row.color_swatch {
            let sw = 44.0_f32;
            let sw_top = top + (height - sw) / 2.0;
            let (sw_r, sw_b) = (lhs_left + sw, sw_top + sw);
            if a < 255 {
                self.fill_round(
                    lhs_left,
                    sw_top,
                    sw_r,
                    sw_b,
                    10.0,
                    Color::rgb(0x40, 0x40, 0x40),
                );
                let cell = sw / 4.0;
                for gy in 0..4 {
                    for gx in 0..4 {
                        if (gx + gy) % 2 == 0 {
                            self.fill_rect(
                                lhs_left + gx as f32 * cell + 2.0,
                                sw_top + gy as f32 * cell + 2.0,
                                (lhs_left + (gx + 1) as f32 * cell - 1.0).min(sw_r - 2.0),
                                (sw_top + (gy + 1) as f32 * cell - 1.0).min(sw_b - 2.0),
                                Color::rgb(0x76, 0x76, 0x76),
                            );
                        }
                    }
                }
            }
            self.fill_round(lhs_left, sw_top, sw_r, sw_b, 10.0, Color::rgba(r, g, b, a));
            let swatch_border = super::detail::color_ramp_border([r, g, b, a], theme.appearance);
            self.stroke_round(lhs_left, sw_top, sw_r, sw_b, 10.0, hl, swatch_border);
            lhs_left += sw + 12.0;
        }

        let expr_w = (lhs_right - lhs_left).max(0.0);
        let lhs_center = lhs_left + expr_w / 2.0;
        let (formatted_expr, dim_ranges) = format_calc_expression_spans(&row.detail);
        let expr_y_off = if self
            .layout_tabular(&formatted_expr, &self.calc_expr_format, 2000.0, 38.0)
            .is_some_and(|l| measure_width(&l) <= expr_w)
        {
            32.0_f32
        } else if self
            .layout_tabular(&formatted_expr, &self.calc_expr_med_format, 2000.0, 34.0)
            .is_some_and(|l| measure_width(&l) <= expr_w)
        {
            35.0_f32
        } else {
            38.0_f32
        };
        let expr_fmt = if expr_y_off == 32.0 {
            self.calc_expr_format.clone()
        } else if expr_y_off == 35.0 {
            self.calc_expr_med_format.clone()
        } else {
            self.calc_expr_sm_format.clone()
        };
        if let Some(layout) = self.layout_tabular(&formatted_expr, &expr_fmt, expr_w, 38.0) {
            if !dim_ranges.is_empty() {
                if let Some(dim_brush) = self.effect_brush(dim_token_col) {
                    if let Ok(effect) = dim_brush.cast::<IUnknown>() {
                        for (start, len) in dim_ranges {
                            unsafe {
                                let _ = layout.SetDrawingEffect(
                                    &effect,
                                    DWRITE_TEXT_RANGE {
                                        startPosition: start,
                                        length: len,
                                    },
                                );
                            }
                        }
                    }
                }
            }
            self.draw_layout(&layout, lhs_left, top + expr_y_off, theme.text);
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

        let ans_left = mid_x + 16.0;
        let ans_w = (right - 16.0 - ans_left).max(0.0);
        let rhs_center = ans_left + ans_w / 2.0;
        let ans_y_offset = if self
            .layout_tabular(&row.name, &self.calc_answer_format, 2000.0, 38.0)
            .is_some_and(|l| measure_width(&l) <= ans_w)
        {
            32.0_f32
        } else if self
            .layout_tabular(&row.name, &self.calc_answer_med_format, 2000.0, 34.0)
            .is_some_and(|l| measure_width(&l) <= ans_w)
        {
            35.0_f32
        } else {
            38.0_f32
        };
        let ans_format = if ans_y_offset == 32.0 {
            self.calc_answer_format.clone()
        } else if ans_y_offset == 35.0 {
            self.calc_answer_med_format.clone()
        } else {
            self.calc_answer_sm_format.clone()
        };
        if let Some(layout) = self.layout_tabular(&row.name, &ans_format, ans_w, 38.0) {
            self.draw_layout(&layout, ans_left, top + ans_y_offset, theme.text);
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

    fn draw_calc_arrow(&mut self, cx: f32, cy: f32, theme: &Theme, is_selected: bool) {
        let col = if is_selected {
            theme.text
        } else {
            theme.text_dim
        };
        self.draw_line_seg(cx - 5.5, cy, cx + 5.0, cy, 1.5, col);
        self.draw_line_seg(cx + 1.5, cy - 3.6, cx + 5.2, cy, 1.5, col);
        self.draw_line_seg(cx + 1.5, cy + 3.6, cx + 5.2, cy, 1.5, col);
    }

    fn draw_windows_toggle_switch(
        &mut self,
        on: bool,
        right: f32,
        center_y: f32,
        theme: &Theme,
    ) -> f32 {
        let (w, h) = (28.0_f32, 16.0_f32);
        let (left, top) = (right - w, center_y - h * 0.5);
        let track_col = if on {
            theme.accent
        } else {
            theme.fg_alpha(0.18)
        };
        self.fill_round(left, top, right, top + h, h * 0.5, track_col);
        if !on {
            self.stroke_round(
                left,
                top,
                right,
                top + h,
                h * 0.5,
                self.hairline(),
                theme.fg_alpha(0.24),
            );
        }
        let thumb_r = 5.0_f32;
        let thumb_cx = if on {
            right - 3.0 - thumb_r
        } else {
            left + 3.0 + thumb_r
        };
        self.fill_ellipse(
            thumb_cx,
            center_y + 0.6,
            thumb_r + 0.4,
            thumb_r + 0.4,
            Color::rgba(0x00, 0x00, 0x00, 0x36),
        );
        let thumb_col = if on {
            if theme.accent.relative_luminance() > 0.36 {
                Color::rgb(0x16, 0x16, 0x18)
            } else {
                Color::rgb(0xff, 0xff, 0xff)
            }
        } else {
            theme.fg_alpha(0.88)
        };
        self.fill_ellipse(thumb_cx, center_y, thumb_r, thumb_r, thumb_col);
        w
    }
}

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

        if ch.is_ascii_digit() || ch == '#' {
            let start_i = i;
            i += 1;
            while i < chars.len() {
                let c = chars[i];
                let prev = chars[i - 1];
                let next_is_digit = chars.get(i + 1).is_some_and(|n| n.is_ascii_digit());
                if c.is_ascii_alphanumeric()
                    || matches!(c, '.' | ',' | ':' | '%')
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
