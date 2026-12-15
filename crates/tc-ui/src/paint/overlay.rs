//! Header chrome, footer bar with ambient toast glow, shortcut keycaps, badges/pills,
//! and double-bevel floating bottom-filter Action Panel popover.

use windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE;

use crate::d2d_shared::d2d_rect;
use crate::model::{ActionMenuModel, Model, ToastKind, ACTION_MENU_HEADER_H, ACTION_MENU_ROW_H};
use crate::theme::{Appearance, Color, Theme};

use super::{measure_width, shortcut_keycap_tokens, FooterHitBox, Renderer};

impl Renderer {
    pub(super) fn draw_footer(
        &mut self,
        model: &Model,
        theme: &Theme,
        top: f32,
        width: f32,
        height: f32,
    ) {
        let mid_y = top + height / 2.0;
        let left_x = 14.0;

        if let Some(toast) = model.toast.as_ref() {
            let dot_col = match toast.kind {
                ToastKind::Success => theme.success_color(),
                ToastKind::Info => theme.accent,
                ToastKind::Error => theme.destructive_color(),
            };
            let glow_clip = d2d_rect(
                0.0,
                top + self.hairline(),
                (width * 0.62).max(220.0),
                top + height,
            );
            self.draw_radial_glow(
                glow_clip,
                left_x + 42.0,
                mid_y + 4.0,
                190.0,
                46.0,
                dot_col.with_alpha(match theme.appearance {
                    Appearance::Dark => 0.22,
                    Appearance::Light => 0.16,
                }),
            );
            self.fill_ellipse(left_x + 5.0, mid_y, 6.2, 6.2, dot_col.with_alpha(0.26));
            self.fill_ellipse(left_x + 5.0, mid_y, 3.1, 3.1, dot_col);
            if let Some(layout) = self.layout(&toast.message, &self.footer_format, 340.0, 18.0) {
                self.draw_layout(&layout, left_x + 18.0, mid_y - 8.5, theme.text);
            }
        } else if let Some(active_emoji) = model.grid.as_ref().and_then(|g| g.active_cell()) {
            let status = if active_emoji.pinned {
                format!("{}  ·  Pinned", active_emoji.name)
            } else {
                active_emoji.name.clone()
            };
            let sprite_rect =
                crate::d2d_shared::DipRect::xywh(left_x - 3.0, mid_y - 9.0, 24.0, 18.0);
            if self.draw_emoji_sprite_sized(&active_emoji.glyph, sprite_rect, theme.text) {
                if let Some(layout) = self.layout(&status, &self.footer_format, 296.0, 18.0) {
                    self.draw_layout(&layout, left_x + 22.0, mid_y - 8.5, theme.text_dim);
                }
            } else {
                let full_status = format!("{}  {status}", active_emoji.glyph);
                if let Some(layout) = self.layout(&full_status, &self.footer_format, 320.0, 18.0) {
                    self.draw_layout_color_font(&layout, left_x, mid_y - 8.5, theme.text_dim);
                }
            }
        } else {
            let bar_col = theme.text_dim.with_alpha(0.62);
            self.fill_round(
                left_x,
                mid_y - 3.5,
                left_x + 13.0,
                mid_y - 2.0,
                0.75,
                bar_col,
            );
            self.fill_round(
                left_x,
                mid_y + 1.5,
                left_x + 9.0,
                mid_y + 3.0,
                0.75,
                bar_col,
            );
        }

        self.footer_hit_boxes.clear();
        let mut cursor_right = width - 10.0;
        let sep_color = theme.fg_alpha(0.18);
        let total = model.footer_hints.len();

        for (rev_idx, (idx, (keycap, label))) in
            model.footer_hints.iter().enumerate().rev().enumerate()
        {
            if rev_idx > 0 {
                let next_idx = idx + 1;
                let adjacent_active = model.footer_hovered == Some(idx)
                    || model.footer_hovered == Some(next_idx)
                    || (model.action_menu.is_some()
                        && (keycap.eq_ignore_ascii_case("Ctrl+K")
                            || model
                                .footer_hints
                                .get(next_idx)
                                .is_some_and(|(k, _)| k.eq_ignore_ascii_case("Ctrl+K"))));
                cursor_right -= 6.0;
                if !adjacent_active {
                    self.fill_round(
                        cursor_right - 1.5,
                        mid_y - 6.0,
                        cursor_right,
                        mid_y + 6.0,
                        0.75,
                        sep_color,
                    );
                }
                cursor_right -= 9.5;
            }

            let is_primary = idx == 0 && total >= 1 && keycap == "↵";
            let is_actions_open =
                model.action_menu.is_some() && keycap.eq_ignore_ascii_case("Ctrl+K");
            let is_clickable = is_clickable_footer_keycap(keycap);
            let is_hovered = is_clickable && model.footer_hovered == Some(idx);

            let fmt = if is_primary {
                self.footer_primary_format.clone()
            } else {
                self.footer_format.clone()
            };
            let label_layout = self.layout(label, &fmt, 150.0, 18.0);
            let label_w = label_layout.as_ref().map(measure_width).unwrap_or(0.0);
            let cap_w = self.measure_shortcut_keycaps_width(keycap);
            let btn_right = cursor_right;
            let btn_left = btn_right - (4.0 + label_w + 8.0 + cap_w + 4.0);

            if is_clickable {
                self.footer_hit_boxes.push(FooterHitBox {
                    index: idx,
                    left: btn_left,
                    right: btn_right,
                    keycap: keycap.clone(),
                });
            }

            if is_hovered || is_actions_open {
                let pill_bg = theme.fg_alpha(if is_actions_open { 0.10 } else { 0.055 });
                self.fill_round(
                    btn_left,
                    mid_y - 13.0,
                    btn_right,
                    mid_y + 13.0,
                    6.0,
                    pill_bg,
                );
            }

            let cap_right = btn_right - 4.0;
            let drawn_cap_w =
                self.draw_shortcut_keycaps(keycap, cap_right, mid_y, theme, is_primary);

            if let Some(layout) = label_layout {
                let label_col = if is_primary || is_hovered || is_actions_open {
                    theme.text
                } else {
                    theme.text_dim
                };
                self.draw_layout(
                    &layout,
                    cap_right - drawn_cap_w - 8.0 - label_w,
                    mid_y - 8.5,
                    label_col,
                );
            }
            cursor_right = btn_left - 2.0;
        }
    }

    fn measure_shortcut_keycaps_width(&self, shortcut: &str) -> f32 {
        let keys = shortcut_keycap_tokens(shortcut);
        if keys.is_empty() {
            return 0.0;
        }
        let mut total = 0.0_f32;
        for (i, key) in keys.iter().enumerate() {
            if i > 0 {
                total += 2.5;
            }
            let cap_w = self
                .layout_keycap(key, &self.keycap_format, 80.0, 16.0)
                .map_or(18.0, |p| (measure_width(&p) + 8.0).max(18.0));
            total += cap_w;
        }
        total
    }

    pub(super) fn draw_shortcut_keycaps(
        &mut self,
        shortcut: &str,
        right: f32,
        center_y: f32,
        theme: &Theme,
        prominent: bool,
    ) -> f32 {
        let keys = shortcut_keycap_tokens(shortcut);
        if keys.is_empty() {
            return 0.0;
        }
        let hl = self.hairline();
        let border_col = theme.fg_alpha(0.20);
        let fill_col = theme.fg_alpha(0.11);
        let fg_col = if prominent {
            theme.text
        } else {
            theme.text_dim
        };
        let keycap_fmt = self.keycap_format.clone();
        let mut cursor = right;
        let start_right = right;
        for (i, key) in keys.iter().rev().enumerate() {
            if i > 0 {
                cursor -= 2.5;
            }
            let cap_w = self
                .layout_keycap(key, &keycap_fmt, 80.0, 16.0)
                .map_or(18.0, |p| (measure_width(&p) + 8.0).max(18.0));
            let cap_h = 18.0_f32;
            let cap_left = cursor - cap_w;
            let cap_top = center_y - cap_h / 2.0;
            if prominent {
                self.fill_round(cap_left, cap_top, cursor, cap_top + cap_h, 4.0, fill_col);
            } else {
                self.stroke_round(
                    cap_left,
                    cap_top,
                    cursor,
                    cap_top + cap_h,
                    4.0,
                    hl,
                    border_col,
                );
            }
            if let Some(centered) = self.layout_keycap(key, &keycap_fmt, cap_w, 16.0) {
                let y_nudge = if key.as_str() == "↵" { 1.0 } else { 2.0 };
                self.draw_layout(&centered, cap_left, cap_top + y_nudge, fg_col);
            }
            cursor = cap_left;
        }
        (start_right - cursor).max(0.0)
    }

    pub(super) fn draw_header_badge(&mut self, model: &Model, theme: &Theme, width: f32) {
        if let Some(badge) = model.header_badge.as_deref() {
            if !badge.is_empty() {
                let (badge_bg, badge_border, badge_fg) = if badge.contains("Recording") {
                    let orange = theme.palette[1];
                    (orange.with_alpha(0.16), orange.with_alpha(0.55), orange)
                } else {
                    (theme.fg_alpha(0.09), Color::rgba(0, 0, 0, 0), theme.text)
                };
                self.draw_pill_right(
                    badge,
                    width - 16.0,
                    theme.metrics.field_height / 2.0,
                    badge_bg,
                    badge_border,
                    badge_fg,
                );
            }
        }
    }

    pub(super) fn draw_back_button(&mut self, theme: &Theme, left: f32, top: f32) {
        let size = 24.0_f32;
        self.fill_round(
            left,
            top,
            left + size,
            top + size,
            6.0,
            theme.fg_alpha(0.06),
        );
        self.stroke_round(
            left,
            top,
            left + size,
            top + size,
            6.0,
            self.hairline(),
            theme.fg_alpha(0.12),
        );
        let (cx, cy, fg) = (left + size * 0.5, top + size * 0.5, theme.fg_alpha(0.86));
        self.draw_line_seg(cx - 4.2, cy, cx + 4.4, cy, 1.5, fg);
        self.draw_line_seg(cx - 0.6, cy - 3.6, cx - 4.4, cy, 1.5, fg);
        self.draw_line_seg(cx - 0.6, cy + 3.6, cx - 4.4, cy, 1.5, fg);
    }

    pub(super) fn draw_pill_left(
        &mut self,
        text: &str,
        left: f32,
        center_y: f32,
        bg: Color,
        border: Color,
        fg: Color,
    ) -> f32 {
        let Some(probe) = self.layout(text, &self.pill_format, 220.0, 18.0) else {
            return 0.0;
        };
        let pill_w = (measure_width(&probe) + 18.0).clamp(44.0, 210.0);
        let pill_h = 24.0;
        self.paint_pill(
            text,
            left,
            center_y - pill_h / 2.0,
            pill_w,
            pill_h,
            bg,
            border,
            fg,
        );
        pill_w
    }

    pub(super) fn draw_action_menu(
        &mut self,
        menu: &ActionMenuModel,
        theme: &Theme,
        width: f32,
        height: f32,
    ) {
        let metrics = theme.metrics;
        let hl = self.hairline();
        let scrim = match theme.appearance {
            Appearance::Dark => Color::rgba(0x00, 0x00, 0x00, 0x4c),
            Appearance::Light => Color::rgba(0x0f, 0x17, 0x2a, 0x1e),
        };
        self.fill_rect(
            0.0,
            metrics.field_height + hl,
            width,
            height - metrics.footer_height,
            scrim,
        );

        let (left, top, right, bottom) = menu.rect(metrics, height);
        let panel_w = right - left;

        let shadow_passes: [(f32, f32, f32); 3] = match theme.appearance {
            Appearance::Dark => [(10.0, 8.0, 0.14), (5.0, 4.0, 0.22), (2.0, 1.5, 0.30)],
            Appearance::Light => [(10.0, 8.0, 0.06), (5.0, 4.0, 0.10), (2.0, 1.5, 0.14)],
        };
        for (spread, dy, alpha) in shadow_passes {
            self.fill_round(
                left - spread * 0.45,
                top + dy - spread * 0.25,
                right + spread * 0.45,
                bottom + dy + spread * 0.45,
                8.0 + spread * 0.35,
                Color::rgba(0x00, 0x00, 0x00, (alpha * 255.0) as u8),
            );
        }

        self.fill_round(left, top, right, bottom, 8.0, theme.popover_surface());

        let (outer_keyline, inner_rim) = match theme.appearance {
            Appearance::Dark => (Color::rgba(0x00, 0x00, 0x00, 0xd8), theme.fg_alpha(0.14)),
            Appearance::Light => (
                Color::rgba(0x00, 0x00, 0x00, 0x22),
                Color::rgba(0xff, 0xff, 0xff, 0xd8),
            ),
        };
        self.stroke_round(left, top, right, bottom, 8.0, 1.0, outer_keyline);
        self.stroke_round(
            left + 1.0,
            top + 1.0,
            right - 1.0,
            bottom - 1.0,
            7.0,
            hl,
            inner_rim,
        );

        let filtered = menu.filtered_indices();
        let rows_top = top + 6.0;
        let filter_top = bottom - ACTION_MENU_HEADER_H;
        let rows_bottom = (filter_top - 6.0).max(rows_top);

        if filtered.is_empty() {
            if let Some(empty) = self.layout(
                "No matching actions",
                &self.footer_format,
                panel_w - 24.0,
                18.0,
            ) {
                self.draw_layout(&empty, left + 14.0, rows_top + 6.0, theme.text_dim);
            }
        } else {
            let slots = menu.visible_slots(metrics, height);
            let start = menu.scroll_start_for_slots(filtered.len(), slots);
            let mut last_sec: Option<&str> = None;
            let destructive_col = theme.destructive_color();

            let rows_clip = d2d_rect(left + 2.0, rows_top, right - 2.0, rows_bottom);
            unsafe {
                self.target
                    .PushAxisAlignedClip(&rows_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }

            let icon_fmt = self.icon_format.clone();
            let action_title_fmt = self.action_title_format.clone();
            for (slot, (filtered_idx, &raw_idx)) in filtered
                .iter()
                .enumerate()
                .skip(start)
                .take(slots)
                .enumerate()
            {
                let Some(item) = menu.items.get(raw_idx) else {
                    continue;
                };
                let ry = rows_top + slot as f32 * ACTION_MENU_ROW_H;
                if slot > 0 && last_sec.is_some() && last_sec != Some(item.section.as_str()) {
                    self.fill_rect(left + 10.0, ry, right - 10.0, ry + hl, theme.fg_alpha(0.08));
                }
                last_sec = Some(item.section.as_str());

                let is_sel = filtered_idx == menu.selected;
                let is_hov = menu.hovered == Some(filtered_idx) && !is_sel;
                if is_sel || is_hov {
                    let fill = if item.destructive {
                        destructive_col.with_alpha(if is_sel { 0.15 } else { 0.08 })
                    } else if is_sel {
                        theme.selection
                    } else {
                        theme.hover
                    };
                    self.fill_round(
                        left + 6.0,
                        ry + 1.5,
                        right - 6.0,
                        ry + ACTION_MENU_ROW_H - 1.5,
                        6.0,
                        fill,
                    );
                }

                let fg_col = if item.destructive {
                    destructive_col
                } else {
                    theme.text
                };
                if let Some(gl) = self.layout(&item.glyph, &icon_fmt, 18.0, 18.0) {
                    let gcol = if item.destructive {
                        destructive_col
                    } else if is_sel {
                        theme.text
                    } else {
                        theme.text_dim
                    };
                    self.draw_layout(&gl, left + 12.0, ry + 7.5, gcol);
                }

                let mut shortcut_reserve = 14.0_f32;
                if !item.shortcut.is_empty() {
                    let sc_w = self.draw_shortcut_keycaps(
                        &item.shortcut,
                        right - 12.0,
                        ry + ACTION_MENU_ROW_H / 2.0,
                        theme,
                        false,
                    );
                    shortcut_reserve = sc_w + 20.0;
                }
                let title_w = (panel_w - 36.0 - shortcut_reserve).max(40.0);
                if let Some(tl) = self.layout(&item.title, &action_title_fmt, title_w, 20.0) {
                    self.draw_layout(&tl, left + 34.0, ry + 7.0, fg_col);
                }
            }

            unsafe {
                self.target.PopAxisAlignedClip();
            }
        }

        self.fill_rect(
            left + 2.0,
            filter_top,
            right - 2.0,
            filter_top + hl,
            theme.border,
        );
        let filter_mid_y = filter_top + ACTION_MENU_HEADER_H * 0.5;
        self.draw_mini_search_icon(left + 18.0, filter_mid_y, theme.text_tertiary());

        let (filter_text, filter_col) = if menu.query.trim().is_empty() {
            let ph = if menu.title.is_empty() {
                "Search for actions…".to_string()
            } else {
                format!("Search actions for {}…", menu.title)
            };
            (ph, theme.text_tertiary())
        } else {
            (menu.query.clone(), theme.text)
        };
        let filter_w = (panel_w - 44.0).max(40.0);
        if let Some(fl) = self.layout(&filter_text, &self.footer_format.clone(), filter_w, 18.0) {
            self.draw_layout(&fl, left + 32.0, filter_mid_y - 8.5, filter_col);
            if !menu.query.trim().is_empty() {
                let caret_x = (left + 32.0 + measure_width(&fl) + 1.5).min(right - 12.0);
                self.fill_rect(
                    caret_x,
                    filter_mid_y - 7.0,
                    caret_x + 1.5,
                    filter_mid_y + 7.0,
                    theme.accent,
                );
            }
        }
    }

    fn draw_mini_search_icon(&mut self, cx: f32, cy: f32, color: Color) {
        self.stroke_ellipse(cx - 1.2, cy - 1.2, 4.0, 4.0, 1.35, color);
        self.draw_line_seg(cx + 1.8, cy + 1.8, cx + 4.8, cy + 4.8, 1.35, color);
    }

    pub(super) fn draw_pill_right(
        &mut self,
        text: &str,
        right: f32,
        center_y: f32,
        bg: Color,
        border: Color,
        fg: Color,
    ) -> f32 {
        let Some(probe) = self.layout(text, &self.pill_format, 200.0, 18.0) else {
            return 0.0;
        };
        let pill_w = (measure_width(&probe) + 18.0).max(32.0);
        let pill_h = 22.0;
        self.paint_pill(
            text,
            right - pill_w,
            center_y - pill_h / 2.0,
            pill_w,
            pill_h,
            bg,
            border,
            fg,
        );
        pill_w
    }

    pub(super) fn draw_pill_centered(
        &mut self,
        text: &str,
        center_x: f32,
        center_y: f32,
        bg: Color,
        border: Color,
        fg: Color,
    ) -> f32 {
        let Some(probe) = self.layout(text, &self.pill_format, 240.0, 18.0) else {
            return 0.0;
        };
        let pill_w = (measure_width(&probe) + 16.0).max(34.0);
        let pill_h = 20.0;
        self.paint_pill(
            text,
            center_x - pill_w / 2.0,
            center_y - pill_h / 2.0,
            pill_w,
            pill_h,
            bg,
            border,
            fg,
        );
        pill_w
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_pill(
        &mut self,
        text: &str,
        left: f32,
        top: f32,
        width: f32,
        height: f32,
        bg: Color,
        border: Color,
        fg: Color,
    ) {
        if bg.alpha > 0.0 {
            self.fill_round(left, top, left + width, top + height, 5.0, bg);
        }
        if border.alpha > 0.0 {
            self.stroke_round(
                left,
                top,
                left + width,
                top + height,
                5.0,
                self.hairline(),
                border,
            );
        }
        if let Some(layout) = self.layout(text, &self.pill_format.clone(), width, height) {
            self.draw_layout(&layout, left, top + (height - 15.0) / 2.0, fg);
        }
    }
}

fn is_clickable_footer_keycap(keycap: &str) -> bool {
    matches!(
        keycap.trim().to_ascii_lowercase().as_str(),
        "↵" | "enter"
            | "ctrl+k"
            | "esc"
            | "tab"
            | "ctrl+i"
            | "ctrl+p"
            | "ctrl+e"
            | "ctrl+d"
            | "ctrl+r"
            | "ctrl+h"
            | "ctrl+↵"
            | "alt+↵"
    )
}
