//! Master-detail preview pane, scrollable selectable text, and color ramp strip.

use windows::core::BOOL;
use windows::Win32::Graphics::Direct2D::{
    Common::D2D_RECT_F, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS;
use windows_numerics::Vector2;

use crate::model::DetailPane;
use crate::theme::{Appearance, Color, Theme};

use super::{measure_height, Renderer};

/// Layout constants for the horizontal tint/shade color ramp strip in `DetailPane`.
pub(super) const COLOR_RAMP_TILE_HEIGHT: f32 = 28.0;
pub(super) const COLOR_RAMP_TILE_GAP: f32 = 4.0;
const COLOR_RAMP_TILE_RADIUS: f32 = 5.0;
pub(super) const COLOR_RAMP_LABEL_GAP: f32 = 3.0;
const COLOR_RAMP_LABEL_HEIGHT: f32 = 13.0;
const COLOR_RAMP_TOTAL_HEIGHT: f32 =
    COLOR_RAMP_TILE_HEIGHT + COLOR_RAMP_LABEL_GAP + COLOR_RAMP_LABEL_HEIGHT;

/// Geometry for one swatch tile and its centered label in a horizontal color ramp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ColorRampTile {
    pub(super) left: f32,
    pub(super) top: f32,
    pub(super) right: f32,
    pub(super) bottom: f32,
    pub(super) label_top: f32,
}

/// Interactive scroll & text-selection state for the right-hand Master-Detail preview pane.
#[derive(Debug, Clone, Default)]
pub struct DetailTextState {
    pub scroll_offset: f32,
    pub content_height: f32,
    pub viewport_rect: Option<(f32, f32, f32, f32)>,
    pub text_origin: (f32, f32),
    pub text_width: f32,
    pub selection: Option<(u32, u32)>,
    pub dragging: bool,
    pub last_body_hash: u64,
}

impl DetailTextState {
    pub fn sync_body(&mut self, text: &str) {
        let hash = detail_text_fingerprint(text);
        if hash != self.last_body_hash {
            self.last_body_hash = hash;
            self.scroll_offset = 0.0;
            self.selection = None;
            self.dragging = false;
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn viewport_height(&self) -> f32 {
        match self.viewport_rect {
            Some((_, t, _, b)) => (b - t).max(0.0),
            None => 0.0,
        }
    }

    pub fn max_scroll(&self) -> f32 {
        (self.content_height - self.viewport_height()).max(0.0)
    }

    pub fn clamp_scroll(&mut self) {
        self.scroll_offset = self.scroll_offset.clamp(0.0, self.max_scroll());
    }

    pub fn scroll_by(&mut self, delta_dip: f32) {
        self.scroll_offset = (self.scroll_offset + delta_dip).clamp(0.0, self.max_scroll());
    }

    pub fn contains_point(&self, x_dip: f32, y_dip: f32) -> bool {
        match self.viewport_rect {
            Some((l, t, r, b)) => x_dip >= l && x_dip <= r && y_dip >= t && y_dip <= b,
            None => false,
        }
    }

    pub fn selected_range(&self) -> Option<(u32, u32)> {
        let (a, b) = self.selection?;
        if a == b {
            None
        } else {
            Some((a.min(b), a.max(b)))
        }
    }
}

/// Returns the active text string displayed inside a `DetailPane`'s scrollable text area.
pub fn detail_preview_text(detail: &DetailPane) -> &str {
    if detail.color_swatch.is_some() {
        detail.body.as_str()
    } else if detail.image_key.is_some() && detail.image.is_some() {
        ""
    } else if detail.body.trim().is_empty() {
        detail.title.as_str()
    } else {
        detail.body.as_str()
    }
}

/// Fast FNV-1a 64-bit fingerprint mixed with string byte length.
pub fn detail_text_fingerprint(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^ (text.len() as u64).rotate_left(32)
}

/// Safely extracts a UTF-16 code unit range `[min(a,b)..max(a,b)]` from `text` without
/// ever splitting UTF-16 surrogate pairs or panicking on out-of-range offsets.
pub fn utf16_slice(text: &str, a: u32, b: u32) -> String {
    let start = a.min(b);
    let end = a.max(b);
    if start == end || text.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let mut pos: u32 = 0;
    for ch in text.chars() {
        let len = ch.len_utf16() as u32;
        let next = pos.saturating_add(len);
        if next > start && pos < end {
            out.push(ch);
        }
        if pos >= end {
            break;
        }
        pos = next;
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharClass {
    Word,
    Whitespace,
    Punct,
}

fn classify_char(ch: char) -> CharClass {
    if ch.is_alphanumeric() || ch == '_' {
        CharClass::Word
    } else if ch.is_whitespace() {
        CharClass::Whitespace
    } else {
        CharClass::Punct
    }
}

/// Expands a UTF-16 code unit offset to the surrounding contiguous run of matching
/// character class (`Word`, `Whitespace`, or `Punct`) without splitting surrogate pairs.
pub fn word_bounds_utf16(text: &str, utf16_pos: u32) -> (u32, u32) {
    if text.is_empty() {
        return (0, 0);
    }
    let mut spans: Vec<(u32, u32, CharClass)> = Vec::new();
    let mut pos: u32 = 0;
    for ch in text.chars() {
        let len = ch.len_utf16() as u32;
        let next = pos.saturating_add(len);
        spans.push((pos, next, classify_char(ch)));
        pos = next;
    }
    let total_u16 = pos;
    let clamped = utf16_pos.min(total_u16.saturating_sub(1));
    let idx = spans
        .iter()
        .position(|&(s, e, _)| clamped >= s && clamped < e)
        .unwrap_or(spans.len() - 1);
    let target_class = spans[idx].2;

    let mut left_idx = idx;
    while left_idx > 0 && spans[left_idx - 1].2 == target_class {
        left_idx -= 1;
    }
    let mut right_idx = idx;
    while right_idx + 1 < spans.len() && spans[right_idx + 1].2 == target_class {
        right_idx += 1;
    }
    (spans[left_idx].0, spans[right_idx].1)
}

impl Renderer {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_detail_pane(
        &mut self,
        detail: &DetailPane,
        theme: &Theme,
        detail_state: &mut DetailTextState,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
    ) {
        let pad = 16.0_f32;
        let pane_w = (right - left).max(40.0);
        let content_w = (pane_w - pad * 2.0).max(20.0);
        let clip = D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        };
        unsafe {
            self.target
                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        // Reserve bottom space for `28px`-row key-value metadata data-list.
        let hl = self.hairline();
        let meta_row_h = 28.0_f32;
        let meta_count = detail.metadata.len().min(6);
        let meta_total_h = if meta_count > 0 {
            meta_count as f32 * meta_row_h + 24.0
        } else {
            0.0
        };
        let preview_top = top + 14.0;
        let preview_bottom = (bottom - meta_total_h - 10.0).max(preview_top + 48.0);
        let preview_h = (preview_bottom - preview_top).max(40.0);

        // Top preview surface: Color banner > Preview bitmap > Multi-line wrapped text.
        if let Some([r, g, b, a]) = detail.color_swatch {
            let sw_h = if detail.color_ramp.is_empty() {
                (preview_h * 0.58).clamp(72.0, 132.0)
            } else {
                let ramp_section_h = 10.0 + COLOR_RAMP_TOTAL_HEIGHT;
                let body_reserve = if detail.body.is_empty() { 4.0 } else { 28.0 };
                let max_sw = (preview_h - ramp_section_h - body_reserve).max(48.0);
                (preview_h * 0.44).clamp(48.0, 108.0).min(max_sw)
            };
            let sw_rect = D2D_RECT_F {
                left: left + pad,
                top: preview_top,
                right: right - pad,
                bottom: preview_top + sw_h,
            };
            let card = D2D1_ROUNDED_RECT {
                rect: sw_rect,
                radiusX: 8.0,
                radiusY: 8.0,
            };
            // Render crisp 8px alpha checkerboard behind semi-transparent swatches.
            if a < 255 {
                let (ck_dark, ck_light) = match theme.appearance {
                    Appearance::Dark => {
                        (Color::rgb(0x2e, 0x2e, 0x30), Color::rgb(0x46, 0x46, 0x4a))
                    }
                    Appearance::Light => {
                        (Color::rgb(0xd4, 0xd4, 0xd8), Color::rgb(0xee, 0xee, 0xf0))
                    }
                };
                if let Some(base) = self.brush(ck_dark) {
                    unsafe {
                        self.target.FillRoundedRectangle(&card, &base);
                    }
                }
                let cell = 8.0_f32;
                let inset_clip = D2D_RECT_F {
                    left: sw_rect.left + 2.0,
                    top: sw_rect.top + 2.0,
                    right: sw_rect.right - 2.0,
                    bottom: sw_rect.bottom - 2.0,
                };
                unsafe {
                    self.target
                        .PushAxisAlignedClip(&inset_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                }
                if let Some(light) = self.brush(ck_light) {
                    let cols = ((inset_clip.right - inset_clip.left) / cell).ceil() as i32;
                    let rows = ((inset_clip.bottom - inset_clip.top) / cell).ceil() as i32;
                    for gy in 0..rows {
                        for gx in 0..cols {
                            if (gx + gy) % 2 == 0 {
                                let tile = D2D_RECT_F {
                                    left: inset_clip.left + gx as f32 * cell,
                                    top: inset_clip.top + gy as f32 * cell,
                                    right: inset_clip.left + (gx + 1) as f32 * cell,
                                    bottom: inset_clip.top + (gy + 1) as f32 * cell,
                                };
                                unsafe {
                                    self.target.FillRectangle(&tile, &light);
                                }
                            }
                        }
                    }
                }
                unsafe {
                    self.target.PopAxisAlignedClip();
                }
            }
            if let Some(fill) = self.brush(Color::rgba(r, g, b, a)) {
                unsafe {
                    self.target.FillRoundedRectangle(&card, &fill);
                }
            }
            let sw_border = color_ramp_border([r, g, b, a], theme.appearance);
            if let Some(ring) = self.brush(sw_border) {
                unsafe {
                    self.target.DrawRoundedRectangle(&card, &ring, hl, None);
                }
            }
            let body_top = if detail.color_ramp.is_empty() {
                preview_top + sw_h + 12.0
            } else {
                let mut cursor_y = preview_top + sw_h + 10.0;
                let ramp_h = self.draw_color_ramp(
                    &detail.color_ramp,
                    theme,
                    left + pad,
                    cursor_y,
                    content_w,
                );
                cursor_y += ramp_h + 10.0;
                cursor_y
            };
            if !detail.body.is_empty() && preview_bottom > body_top + 8.0 {
                self.draw_scrollable_detail_text(
                    &detail.body,
                    theme,
                    detail_state,
                    (left + pad, body_top, right - pad, preview_bottom),
                    0.0,
                    0.0,
                    false,
                );
            } else {
                detail_state.reset();
            }
        } else if let (Some(key), Some(img)) =
            (detail.image_key.as_deref(), detail.image.as_deref())
        {
            detail_state.reset();
            if let Some(bmp) = self.cached_bitmap(key, img) {
                let aspect = (img.width.max(1) as f32) / (img.height.max(1) as f32);
                let max_w = content_w;
                let max_h = (preview_h - 12.0).max(40.0);
                let (draw_w, draw_h) = if max_w / max_h > aspect {
                    let h = max_h.min((img.height as f32).max(96.0));
                    (h * aspect, h)
                } else {
                    let w = max_w.min((img.width as f32).max(96.0));
                    (w, w / aspect)
                };
                let dx = left + pad + (content_w - draw_w) / 2.0;
                let dy = preview_top + (preview_h - draw_h) / 2.0;
                let dest = D2D_RECT_F {
                    left: dx,
                    top: dy,
                    right: dx + draw_w,
                    bottom: dy + draw_h,
                };
                unsafe {
                    self.target.DrawBitmap(
                        &bmp,
                        Some(&dest),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
            }
        } else {
            let mut cursor_y = preview_top;
            if !detail.color_ramp.is_empty() {
                let ramp_h = self.draw_color_ramp(
                    &detail.color_ramp,
                    theme,
                    left + pad,
                    cursor_y,
                    content_w,
                );
                cursor_y += ramp_h + 10.0;
            }
            if preview_bottom > cursor_y + 20.0 {
                // Subtle inner preview card for text/code/notes/clipboard body.
                let card_rect = D2D_RECT_F {
                    left: left + pad,
                    top: cursor_y,
                    right: right - pad,
                    bottom: preview_bottom,
                };
                let card = D2D1_ROUNDED_RECT {
                    rect: card_rect,
                    radiusX: 8.0,
                    radiusY: 8.0,
                };
                if let Some(bg) = self.brush(theme.fg_alpha(0.03)) {
                    unsafe {
                        self.target.FillRoundedRectangle(&card, &bg);
                    }
                }
                if let Some(border) = self.brush(theme.border) {
                    unsafe {
                        self.target.DrawRoundedRectangle(&card, &border, hl, None);
                    }
                }
                let text_content = detail_preview_text(detail);
                self.draw_scrollable_detail_text(
                    text_content,
                    theme,
                    detail_state,
                    (
                        card_rect.left + 1.0,
                        card_rect.top + 1.0,
                        card_rect.right - 1.0,
                        card_rect.bottom - 1.0,
                    ),
                    12.0,
                    10.0,
                    true,
                );
            } else {
                detail_state.reset();
            }
        }

        // Bottom metadata data-list (`Information` header + `28px` hairline rows with `tnum` values).
        if meta_count > 0 {
            let mut y = bottom - meta_total_h;
            self.fill_rect(left + pad, y, right - pad, y + hl, theme.border);
            y += 7.0;
            if let Some(hdr) = self.layout("Information", &self.section_format, content_w, 16.0) {
                if let Some(dim) = self.brush(theme.text_tertiary()) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: left + pad,
                                Y: y,
                            },
                            &hdr,
                            &dim,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }
            y += 17.0;

            for (i, (label, val)) in detail.metadata.iter().take(6).enumerate() {
                if i > 0 {
                    self.fill_rect(left + pad, y, right - pad, y + hl, theme.fg_alpha(0.065));
                }
                let label_w = (content_w * 0.34).min(115.0);
                let val_w = (content_w - label_w - 8.0).max(40.0);
                if let Some(l_layout) = self.layout(label, &self.meta_label_format, label_w, 18.0) {
                    if let Some(dim) = self.brush(theme.fg_alpha(0.48)) {
                        unsafe {
                            self.target.DrawTextLayout(
                                Vector2 {
                                    X: left + pad,
                                    Y: y + 6.0,
                                },
                                &l_layout,
                                &dim,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                        }
                    }
                }
                if let Some(v_layout) =
                    self.layout_tabular(val, &self.meta_value_format, val_w, 18.0)
                {
                    if let Some(fg) = self.brush(theme.text) {
                        unsafe {
                            self.target.DrawTextLayout(
                                Vector2 {
                                    X: right - pad - val_w,
                                    Y: y + 6.0,
                                },
                                &v_layout,
                                &fg,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                        }
                    }
                }
                y += meta_row_h;
            }
        }

        unsafe {
            self.target.PopAxisAlignedClip();
        }
    }

    /// Paints scrollable, selectable multi-line text inside the Master-Detail pane
    /// with selection highlight rectangles and an overlay scrollbar when overflowing.
    #[allow(clippy::too_many_arguments)]
    fn draw_scrollable_detail_text(
        &mut self,
        text: &str,
        theme: &Theme,
        detail_state: &mut DetailTextState,
        clip_rect: (f32, f32, f32, f32),
        pad_x: f32,
        pad_y: f32,
        on_card: bool,
    ) {
        detail_state.sync_body(text);
        let (clip_l, clip_t, clip_r, clip_b) = clip_rect;
        let viewport_w = clip_r - clip_l;
        let viewport_h = clip_b - clip_t;
        let base_text_w = viewport_w - pad_x * 2.0;
        let inner_h = viewport_h - pad_y * 2.0;
        if text.is_empty() || base_text_w <= 4.0 || inner_h <= 4.0 {
            detail_state.viewport_rect = None;
            detail_state.content_height = 0.0;
            detail_state.scroll_offset = 0.0;
            return;
        }

        let mut text_w = base_text_w.max(20.0);
        let body_fmt = if looks_like_code_or_mono(text) {
            &self.detail_mono_format
        } else {
            &self.detail_body_format
        };
        let Some(mut layout) = self.layout(text, body_fmt, text_w, 100_000.0) else {
            detail_state.viewport_rect = None;
            detail_state.content_height = 0.0;
            detail_state.scroll_offset = 0.0;
            return;
        };
        let mut content_h = measure_height(&layout);
        if content_h > inner_h + 1.0 {
            let narrower_w = (base_text_w - 10.0).max(20.0);
            if let Some(narrower) = self.layout(text, body_fmt, narrower_w, 100_000.0) {
                text_w = narrower_w;
                content_h = measure_height(&narrower);
                layout = narrower;
            }
        }

        detail_state.viewport_rect = Some((clip_l, clip_t, clip_r, clip_b));
        detail_state.text_origin = (clip_l + pad_x, clip_t + pad_y);
        detail_state.text_width = text_w;
        detail_state.content_height = content_h + pad_y * 2.0;
        detail_state.clamp_scroll();

        let (text_x, text_y) = detail_state.text_origin;
        let scroll = detail_state.scroll_offset;
        let clip = D2D_RECT_F {
            left: clip_l,
            top: clip_t,
            right: clip_r,
            bottom: clip_b,
        };
        unsafe {
            self.target
                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        // Paint text selection highlight rects underneath the glyphs.
        if let Some((sel_start, sel_end)) = detail_state.selected_range() {
            let sel_len = sel_end.saturating_sub(sel_start);
            if sel_len > 0 {
                let mut actual_count: u32 = 0;
                unsafe {
                    let _ = layout.HitTestTextRange(
                        sel_start,
                        sel_len,
                        text_x,
                        text_y - scroll,
                        None,
                        &mut actual_count,
                    );
                }
                let count = (actual_count as usize).min(4096);
                if count > 0 {
                    let mut buf = vec![DWRITE_HIT_TEST_METRICS::default(); count];
                    let mut written: u32 = 0;
                    let ok = unsafe {
                        layout
                            .HitTestTextRange(
                                sel_start,
                                sel_len,
                                text_x,
                                text_y - scroll,
                                Some(&mut buf),
                                &mut written,
                            )
                            .is_ok()
                    };
                    if ok {
                        let draw_count = (written as usize).min(buf.len());
                        if let Some(sel_brush) = self.brush(theme.accent.with_alpha(0.36)) {
                            for m in &buf[..draw_count] {
                                let rr = D2D1_ROUNDED_RECT {
                                    rect: D2D_RECT_F {
                                        left: m.left,
                                        top: m.top,
                                        right: m.left + m.width.max(4.0),
                                        bottom: m.top + m.height,
                                    },
                                    radiusX: 2.0,
                                    radiusY: 2.0,
                                };
                                unsafe {
                                    self.target.FillRoundedRectangle(&rr, &sel_brush);
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(fg) = self.brush(theme.text) {
            unsafe {
                self.target.DrawTextLayout(
                    Vector2 {
                        X: text_x,
                        Y: text_y - scroll,
                    },
                    &layout,
                    &fg,
                    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                );
            }
        }

        // Subtle top/bottom scroll-edge fade matching the local vertical surface gradient.
        if detail_state.max_scroll() > 1.0 {
            let win_h = unsafe { self.target.GetSize().height }.max(1.0);
            let hdr_h = theme.metrics.field_height;
            let surface_at = |y: f32| -> Color {
                let denom = (win_h - hdr_h).max(1.0);
                let t = ((y - hdr_h) / denom).clamp(0.0, 1.0);
                let base = Color {
                    red: theme.background.red
                        + (theme.background_secondary.red - theme.background.red) * t,
                    green: theme.background.green
                        + (theme.background_secondary.green - theme.background.green) * t,
                    blue: theme.background.blue
                        + (theme.background_secondary.blue - theme.background.blue) * t,
                    alpha: 1.0,
                };
                if on_card {
                    theme.fg_alpha(0.03).blend_over(base)
                } else {
                    base
                }
            };
            let fade_r = (clip_r - 10.0).max(clip_l);
            if detail_state.scroll_offset > 1.0 {
                let top_bg = surface_at(clip_t);
                self.draw_vertical_fade(
                    clip_l,
                    clip_t,
                    fade_r,
                    (clip_t + 14.0).min(clip_b),
                    top_bg.with_alpha(0.86),
                    top_bg.with_alpha(0.0),
                );
            }
            if detail_state.scroll_offset < detail_state.max_scroll() - 1.0 {
                let bot_bg = surface_at(clip_b);
                self.draw_vertical_fade(
                    clip_l,
                    (clip_b - 14.0).max(clip_t),
                    fade_r,
                    clip_b,
                    bot_bg.with_alpha(0.0),
                    bot_bg.with_alpha(0.86),
                );
            }
        }

        unsafe {
            self.target.PopAxisAlignedClip();
        }

        // Thin overlay vertical scrollbar when text overflows the viewport.
        let max_scroll = detail_state.max_scroll();
        if max_scroll > 1.0 {
            let track_top = clip_t + 4.0;
            let track_bottom = (clip_b - 4.0).max(track_top);
            if let Some((thumb_top, thumb_h)) = compute_detail_scrollbar_thumb(
                track_top,
                track_bottom,
                detail_state.viewport_height(),
                detail_state.content_height,
                detail_state.scroll_offset,
                max_scroll,
            ) {
                let bar_left = (clip_r - 7.0).max(clip_l);
                let bar_right = (clip_r - 3.5).max(bar_left + 1.0);
                let track_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: bar_left,
                        top: track_top,
                        right: bar_right,
                        bottom: track_bottom,
                    },
                    radiusX: 1.75,
                    radiusY: 1.75,
                };
                if let Some(track_brush) = self.brush(theme.text_dim.with_alpha(0.10)) {
                    unsafe {
                        self.target.FillRoundedRectangle(&track_rr, &track_brush);
                    }
                }
                let thumb_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: bar_left,
                        top: thumb_top,
                        right: bar_right,
                        bottom: thumb_top + thumb_h,
                    },
                    radiusX: 1.75,
                    radiusY: 1.75,
                };
                if let Some(thumb_brush) = self.brush(theme.text_dim.with_alpha(0.42)) {
                    unsafe {
                        self.target.FillRoundedRectangle(&thumb_rr, &thumb_brush);
                    }
                }
            }
        }
    }

    /// Maps a local DIP coordinate inside the detail preview text into a UTF-16 code unit offset.
    pub fn hit_test_detail_text(
        &self,
        text: &str,
        text_width: f32,
        local_x: f32,
        local_y: f32,
    ) -> Option<u32> {
        if text.is_empty() || text_width <= 0.0 {
            return None;
        }
        let body_fmt = if looks_like_code_or_mono(text) {
            &self.detail_mono_format
        } else {
            &self.detail_body_format
        };
        let layout = self.layout(text, body_fmt, text_width, 100_000.0)?;
        let mut is_trailing = BOOL(0);
        let mut is_inside = BOOL(0);
        let mut metrics = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            layout
                .HitTestPoint(
                    local_x,
                    local_y,
                    &mut is_trailing,
                    &mut is_inside,
                    &mut metrics,
                )
                .ok()?;
        }
        let pos = if is_trailing.as_bool() {
            metrics.textPosition.saturating_add(metrics.length)
        } else {
            metrics.textPosition
        };
        Some(pos)
    }

    /// Paint a horizontal row of rounded tint/shade swatch tiles with tiny centered labels below.
    /// Returns the total vertical DIP height consumed (`0.0` when `ramp` is empty).
    fn draw_color_ramp(
        &mut self,
        ramp: &[([u8; 4], String)],
        theme: &Theme,
        left: f32,
        top: f32,
        width: f32,
    ) -> f32 {
        if ramp.is_empty() {
            return 0.0;
        }
        let tiles = compute_color_ramp_rects(left, top, width, ramp.len());
        if tiles.is_empty() {
            return 0.0;
        }
        for (tile, (rgba, label)) in tiles.iter().zip(ramp.iter()) {
            let [r, g, b, a] = *rgba;
            let card = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: tile.left,
                    top: tile.top,
                    right: tile.right,
                    bottom: tile.bottom,
                },
                radiusX: COLOR_RAMP_TILE_RADIUS,
                radiusY: COLOR_RAMP_TILE_RADIUS,
            };
            if let Some(fill) = self.brush(Color::rgba(r, g, b, a)) {
                unsafe {
                    self.target.FillRoundedRectangle(&card, &fill);
                }
            }
            let border_color = color_ramp_border(*rgba, theme.appearance);
            if let Some(ring) = self.brush(border_color) {
                unsafe {
                    self.target.DrawRoundedRectangle(&card, &ring, 1.0, None);
                }
            }
            if !label.is_empty() {
                let tile_w = (tile.right - tile.left).max(1.0);
                if let Some(layout) = self.layout(
                    label,
                    &self.ramp_label_format,
                    tile_w,
                    COLOR_RAMP_LABEL_HEIGHT,
                ) {
                    if let Some(dim) = self.brush(theme.text_dim) {
                        unsafe {
                            self.target.DrawTextLayout(
                                Vector2 {
                                    X: tile.left,
                                    Y: tile.label_top,
                                },
                                &layout,
                                &dim,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                        }
                    }
                }
            }
        }
        COLOR_RAMP_TOTAL_HEIGHT
    }
}

/// Compute evenly spaced horizontal tile rects and label Y anchors for a color ramp strip.
pub(super) fn compute_color_ramp_rects(
    left: f32,
    top: f32,
    width: f32,
    count: usize,
) -> Vec<ColorRampTile> {
    if count == 0 || width <= 0.0 {
        return Vec::new();
    }
    let gaps = count.saturating_sub(1) as f32;
    let gap = if gaps > 0.0 && gaps * COLOR_RAMP_TILE_GAP >= width {
        0.0
    } else {
        COLOR_RAMP_TILE_GAP
    };
    let tile_w = (width - gaps * gap) / count as f32;
    let bottom = top + COLOR_RAMP_TILE_HEIGHT;
    let label_top = bottom + COLOR_RAMP_LABEL_GAP;
    let max_right = left + width;

    (0..count)
        .map(|i| {
            let tile_left = left + i as f32 * (tile_w + gap);
            let tile_right = if i + 1 == count {
                max_right
            } else {
                (tile_left + tile_w).min(max_right)
            };
            ColorRampTile {
                left: tile_left,
                top,
                right: tile_right,
                bottom,
                label_top,
            }
        })
        .collect()
}

/// Choose a subtle contrasting 1px hairline border for a color ramp tile based on swatch luminance.
pub(super) fn color_ramp_border(rgba: [u8; 4], appearance: Appearance) -> Color {
    let [r, g, b, _] = rgba;
    let luma = (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) / 255.0;
    if luma >= 0.60 {
        match appearance {
            Appearance::Dark => Color::rgba(0x00, 0x00, 0x00, 0x45),
            Appearance::Light => Color::rgba(0x0f, 0x17, 0x2a, 0x33),
        }
    } else if luma <= 0.30 {
        match appearance {
            Appearance::Dark => Color::rgba(0xff, 0xff, 0xff, 0x38),
            Appearance::Light => Color::rgba(0xff, 0xff, 0xff, 0x30),
        }
    } else {
        match appearance {
            Appearance::Dark => Color::rgba(0xff, 0xff, 0xff, 0x24),
            Appearance::Light => Color::rgba(0x0f, 0x17, 0x2a, 0x1f),
        }
    }
}

/// Heuristic to pick `Cascadia Mono` / `Consolas` for code, JSON, CLI commands,
/// hex color literals, or structured syntax while keeping prose & notes proportional.
pub(super) fn looks_like_code_or_mono(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || (trimmed.starts_with('#')
            && matches!(trimmed.len(), 4 | 5 | 7 | 9)
            && trimmed[1..].chars().all(|c| c.is_ascii_hexdigit()))
    {
        return true;
    }
    // Single-line CLI invocations (`cargo ...`, `git ...`, `curl ...`, `npm ...`, `docker ...`).
    if !trimmed.contains('\n') {
        for cli in [
            "cargo ",
            "git ",
            "curl ",
            "npm ",
            "npx ",
            "pnpm ",
            "docker ",
            "kubectl ",
            "python ",
            "uv ",
            "powershell ",
            "winget ",
        ] {
            if trimmed.starts_with(cli) {
                return true;
            }
        }
    }
    // High-signal programming syntax markers (avoid common English words like "let "/"class ").
    let code_markers = [
        "fn ",
        "pub fn ",
        "const ",
        "impl ",
        "struct ",
        "enum ",
        "async fn ",
        "function ",
        "SELECT ",
        "CREATE TABLE",
        "=>",
        "->",
        "::",
        "===",
        "!==",
        "&&",
        "||",
        "#!/",
    ];
    let mut hits = 0usize;
    for marker in code_markers {
        if trimmed.contains(marker) {
            hits += 1;
            if hits >= 2 {
                return true;
            }
        }
    }
    let mut punct = 0usize;
    let mut total = 0usize;
    for ch in trimmed.chars().take(240) {
        total += 1;
        if matches!(
            ch,
            '{' | '}' | '[' | ']' | ';' | '<' | '>' | '=' | '_' | '\\' | '|' | '`'
        ) {
            punct += 1;
        }
    }
    total >= 12 && (punct as f32 / total as f32) >= 0.14
}

/// Computes `(thumb_top, thumb_h)` for the detail pane's vertical scrollbar track,
/// or returns `None` when the track is shorter than `18.0` DIP or inputs are non-finite.
pub(super) fn compute_detail_scrollbar_thumb(
    track_top: f32,
    track_bottom: f32,
    viewport_height: f32,
    content_height: f32,
    scroll_offset: f32,
    max_scroll: f32,
) -> Option<(f32, f32)> {
    let track_h = track_bottom - track_top;
    if !track_h.is_finite() || track_h < 18.0 || !max_scroll.is_finite() || max_scroll <= 1.0 {
        return None;
    }
    let safe_vp = if viewport_height.is_finite() {
        viewport_height.max(0.0)
    } else {
        0.0
    };
    let safe_content = if content_height.is_finite() {
        content_height.max(1.0)
    } else {
        1.0
    };
    let ratio = (safe_vp / safe_content).clamp(0.12, 1.0);
    let min_thumb = 18.0_f32.min(track_h);
    let thumb_h = (track_h * ratio).clamp(min_thumb, track_h);
    let raw_progress = if scroll_offset.is_finite() {
        scroll_offset / max_scroll
    } else {
        0.0
    };
    let progress = raw_progress.clamp(0.0, 1.0);
    let thumb_top = track_top + progress * (track_h - thumb_h);
    Some((thumb_top, thumb_h))
}

#[cfg(test)]
mod scrollbar_tests {
    use super::*;

    #[test]
    fn compute_detail_scrollbar_thumb_never_panics_on_short_tracks_or_nan() {
        // Tracks shorter than 18.0 DIP (including the old 12.0..18.0 panic zone) return None cleanly.
        for h in [0.0_f32, 5.0, 12.5, 15.0, 17.99] {
            assert_eq!(
                compute_detail_scrollbar_thumb(10.0, 10.0 + h, 100.0, 400.0, 20.0, 300.0),
                None
            );
        }

        // Tracks >= 18.0 DIP compute bounded thumb geometry without panicking.
        for h in [18.0_f32, 18.5, 22.0, 25.0, 180.0] {
            let (top, thumb_h) =
                compute_detail_scrollbar_thumb(10.0, 10.0 + h, 20.0, 500.0, 250.0, 480.0)
                    .expect("valid track >= 18.0 DIP");
            assert!(thumb_h >= 18.0 && thumb_h <= h);
            assert!(top >= 10.0 && top + thumb_h <= 10.0 + h + 1e-4);
        }

        // Zero content height, negative scroll offset, and NaN inputs never panic.
        let (top0, h0) =
            compute_detail_scrollbar_thumb(0.0, 100.0, 50.0, 0.0, -10.0, 50.0).unwrap();
        assert_eq!(top0, 0.0);
        assert_eq!(h0, 100.0);

        assert_eq!(
            compute_detail_scrollbar_thumb(0.0, f32::NAN, 50.0, 200.0, 10.0, 150.0),
            None
        );
        assert_eq!(
            compute_detail_scrollbar_thumb(0.0, 100.0, 50.0, 200.0, 10.0, f32::NAN),
            None
        );
    }
}
