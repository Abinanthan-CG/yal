//! Header chrome, footer bar with ambient toast glow, shortcut keycaps, badges/pills,
//! and double-bevel floating bottom-filter Action Panel popover.

use windows::Win32::Graphics::Direct2D::{
    Common::D2D_RECT_F, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_ROUNDED_RECT,
};
use windows_numerics::Vector2;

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
            // Subtle elliptical radial ambient wash behind the left footer slot (`opacity: 0.22`).
            let glow_clip = D2D_RECT_F {
                left: 0.0,
                top: top + self.hairline(),
                right: (width * 0.62).max(220.0),
                bottom: top + height,
            };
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

            let halo = D2D1_ELLIPSE {
                point: Vector2 {
                    X: left_x + 5.0,
                    Y: mid_y,
                },
                radiusX: 6.2,
                radiusY: 6.2,
            };
            let dot = D2D1_ELLIPSE {
                point: Vector2 {
                    X: left_x + 5.0,
                    Y: mid_y,
                },
                radiusX: 3.1,
                radiusY: 3.1,
            };
            if let Some(b) = self.brush(dot_col.with_alpha(0.26)) {
                unsafe {
                    self.target.FillEllipse(&halo, &b);
                }
            }
            if let Some(b) = self.brush(dot_col) {
                unsafe {
                    self.target.FillEllipse(&dot, &b);
                }
            }
            if let Some(layout) = self.layout(&toast.message, &self.footer_format, 340.0, 18.0) {
                if let Some(brush) = self.brush(theme.text) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: left_x + 18.0,
                                Y: mid_y - 8.5,
                            },
                            &layout,
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }
        } else if let Some(active_emoji) = model.grid.as_ref().and_then(|g| g.active_cell()) {
            let status = if active_emoji.pinned {
                format!("{}  {}  ·  Pinned", active_emoji.glyph, active_emoji.name)
            } else {
                format!("{}  {}", active_emoji.glyph, active_emoji.name)
            };
            if let Some(layout) = self.layout(&status, &self.footer_format, 320.0, 18.0) {
                if let Some(brush) = self.brush(theme.text_dim) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: left_x,
                                Y: mid_y - 8.5,
                            },
                            &layout,
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                        );
                    }
                }
            }
        } else {
            // Subtle minimal dual-bar footer mark on the left.
            let bar_col = theme.text_dim.with_alpha(0.62);
            let top_bar = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: left_x,
                    top: mid_y - 3.5,
                    right: left_x + 13.0,
                    bottom: mid_y - 2.0,
                },
                radiusX: 0.75,
                radiusY: 0.75,
            };
            let bot_bar = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: left_x,
                    top: mid_y + 1.5,
                    right: left_x + 9.0,
                    bottom: mid_y + 3.0,
                },
                radiusX: 0.75,
                radiusY: 0.75,
            };
            if let Some(b) = self.brush(bar_col) {
                unsafe {
                    self.target.FillRoundedRectangle(&top_bar, &b);
                    self.target.FillRoundedRectangle(&bot_bar, &b);
                }
            }
        }

        // Right: action bar — `Primary [↵]  |  Actions [Ctrl] [K]` (with measured hit boxes).
        self.footer_hit_boxes.clear();
        let mut cursor_right = width - 10.0;
        let sep_color = theme.fg_alpha(0.18);
        let total = model.footer_hints.len();

        for (rev_idx, (idx, (keycap, label))) in
            model.footer_hints.iter().enumerate().rev().enumerate()
        {
            if rev_idx > 0 {
                // Vertical 2×12px separator pill — hides cleanly when either adjacent button is hovered/open.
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
                    let sep = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: cursor_right - 1.5,
                            top: mid_y - 6.0,
                            right: cursor_right,
                            bottom: mid_y + 6.0,
                        },
                        radiusX: 0.75,
                        radiusY: 0.75,
                    };
                    if let Some(b) = self.brush(sep_color) {
                        unsafe {
                            self.target.FillRoundedRectangle(&sep, &b);
                        }
                    }
                }
                cursor_right -= 9.5;
            }

            let is_primary = idx == 0 && total >= 1 && keycap == "↵";
            let is_actions_open =
                model.action_menu.is_some() && keycap.eq_ignore_ascii_case("Ctrl+K");
            let is_clickable = is_clickable_footer_keycap(keycap);
            let is_hovered = is_clickable && model.footer_hovered == Some(idx);

            let fmt = if is_primary {
                &self.footer_primary_format
            } else {
                &self.footer_format
            };
            let label_layout = self.layout(label, fmt, 150.0, 18.0);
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
                let pill_bg = if is_actions_open {
                    theme.fg_alpha(0.10)
                } else {
                    theme.fg_alpha(0.055)
                };
                let btn_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: btn_left,
                        top: mid_y - 13.0,
                        right: btn_right,
                        bottom: mid_y + 13.0,
                    },
                    radiusX: 6.0,
                    radiusY: 6.0,
                };
                if let Some(b) = self.brush(pill_bg) {
                    unsafe {
                        self.target.FillRoundedRectangle(&btn_rr, &b);
                    }
                }
            }

            // 1. Separated individual keycaps (Primary `↵` uses prominent fg@10% fill; secondary framed).
            let cap_right = btn_right - 4.0;
            let drawn_cap_w =
                self.draw_shortcut_keycaps(keycap, cap_right, mid_y, theme, is_primary);

            // 2. Action label immediately to the left of its keycaps.
            let label_col = if is_primary || is_hovered || is_actions_open {
                theme.text
            } else {
                theme.text_dim
            };
            if let Some(layout) = label_layout {
                let label_x = cap_right - drawn_cap_w - 8.0 - label_w;
                if let Some(brush) = self.brush(label_col) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: label_x,
                                Y: mid_y - 8.5,
                            },
                            &layout,
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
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
            let cap_w =
                if let Some(probe) = self.layout_keycap(key, &self.keycap_format, 80.0, 16.0) {
                    (measure_width(&probe) + 8.0).max(18.0)
                } else {
                    18.0
                };
            total += cap_w;
        }
        total
    }

    /// Draw separated keycaps (`"Ctrl+K"` -> `[Ctrl]` `2.5px` `[K]`),
    /// right-aligned at `right`, returning total width consumed.
    /// When `prominent` is `true`, uses filled `fg@10%` badge styling with crisp `theme.text` ink;
    /// otherwise uses framed `hairline` `fg@20%` border with `theme.text_dim` ink.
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
        let mut cursor = right;
        let start_right = right;
        for (i, key) in keys.iter().rev().enumerate() {
            if i > 0 {
                cursor -= 2.5;
            }
            let cap_w =
                if let Some(probe) = self.layout_keycap(key, &self.keycap_format, 80.0, 16.0) {
                    (measure_width(&probe) + 8.0).max(18.0)
                } else {
                    18.0
                };
            let cap_h = 18.0_f32;
            let cap_left = cursor - cap_w;
            let cap_top = center_y - cap_h / 2.0;
            let cap_rect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: cap_left,
                    top: cap_top,
                    right: cursor,
                    bottom: cap_top + cap_h,
                },
                radiusX: 4.0,
                radiusY: 4.0,
            };
            if prominent {
                if let Some(fill) = self.brush(fill_col) {
                    unsafe {
                        self.target.FillRoundedRectangle(&cap_rect, &fill);
                    }
                }
            } else if let Some(border) = self.brush(border_col) {
                unsafe {
                    self.target
                        .DrawRoundedRectangle(&cap_rect, &border, hl, None);
                }
            }
            if let Some(centered) = self.layout_keycap(key, &self.keycap_format, cap_w, 16.0) {
                let y_nudge = if key.as_str() == "↵" { 1.0 } else { 2.0 };
                if let Some(fg) = self.brush(fg_col) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: cap_left,
                                Y: cap_top + y_nudge,
                            },
                            &centered,
                            &fg,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }
            cursor = cap_left;
        }
        (start_right - cursor).max(0.0)
    }

    pub(super) fn draw_header_badge(&mut self, model: &Model, theme: &Theme, width: f32) {
        if let Some(badge) = model.header_badge.as_deref() {
            if !badge.is_empty() {
                let metrics = theme.metrics;
                let is_recording = badge.contains("Recording");
                let (badge_bg, badge_border, badge_fg) = if is_recording {
                    let orange = theme.palette[1];
                    (orange.with_alpha(0.16), orange.with_alpha(0.55), orange)
                } else {
                    (theme.fg_alpha(0.09), Color::rgba(0, 0, 0, 0), theme.text)
                };
                self.draw_pill_right(
                    badge,
                    width - 16.0,
                    metrics.field_height / 2.0,
                    badge_bg,
                    badge_border,
                    badge_fg,
                );
            }
        }
    }

    /// Clean `24 × 24` rounded header back button with a precision Direct2D vector `←` arrow.
    pub(super) fn draw_back_button(&mut self, theme: &Theme, left: f32, top: f32) {
        let size = 24.0_f32;
        let hl = self.hairline();
        let rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top,
                right: left + size,
                bottom: top + size,
            },
            radiusX: 6.0,
            radiusY: 6.0,
        };
        if let Some(bg) = self.brush(theme.fg_alpha(0.06)) {
            unsafe {
                self.target.FillRoundedRectangle(&rect, &bg);
            }
        }
        if let Some(border) = self.brush(theme.fg_alpha(0.12)) {
            unsafe {
                self.target.DrawRoundedRectangle(&rect, &border, hl, None);
            }
        }
        let cx = left + size * 0.5;
        let cy = top + size * 0.5;
        let stroke = self.round_stroke.clone();
        if let Some(fg) = self.brush(theme.fg_alpha(0.86)) {
            unsafe {
                self.target.DrawLine(
                    Vector2 { X: cx - 4.2, Y: cy },
                    Vector2 { X: cx + 4.4, Y: cy },
                    &fg,
                    1.5,
                    stroke.as_ref(),
                );
                self.target.DrawLine(
                    Vector2 {
                        X: cx - 0.6,
                        Y: cy - 3.6,
                    },
                    Vector2 { X: cx - 4.4, Y: cy },
                    &fg,
                    1.5,
                    stroke.as_ref(),
                );
                self.target.DrawLine(
                    Vector2 {
                        X: cx - 0.6,
                        Y: cy + 3.6,
                    },
                    Vector2 { X: cx - 4.4, Y: cy },
                    &fg,
                    1.5,
                    stroke.as_ref(),
                );
            }
        }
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
        let text_w = measure_width(&probe);
        let pill_w = (text_w + 18.0).clamp(44.0, 210.0);
        let pill_h = 24.0;
        let top = center_y - pill_h / 2.0;
        self.paint_pill(text, left, top, pill_w, pill_h, bg, border, fg);
        pill_w
    }

    /// Paint the floating bottom-right double-bevel `Ctrl+K` Action Panel Popover
    /// (`344 DIP` wide, `8px` radius, multi-pass shadow, grouped `32px` action rows above
    /// a `38px` bottom filter bar).
    pub(super) fn draw_action_menu(
        &mut self,
        menu: &ActionMenuModel,
        theme: &Theme,
        width: f32,
        height: f32,
    ) {
        let metrics = theme.metrics;
        let hl = self.hairline();
        // Soft backdrop scrim over the list so the Action Panel floats with clear depth.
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

        // Multi-pass soft elevation shadow beneath the floating popover.
        let shadow_passes: [(f32, f32, f32); 3] = match theme.appearance {
            Appearance::Dark => [(10.0, 8.0, 0.14), (5.0, 4.0, 0.22), (2.0, 1.5, 0.30)],
            Appearance::Light => [(10.0, 8.0, 0.06), (5.0, 4.0, 0.10), (2.0, 1.5, 0.14)],
        };
        for (spread, dy, alpha) in shadow_passes {
            let shadow_rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: left - spread * 0.45,
                    top: top + dy - spread * 0.25,
                    right: right + spread * 0.45,
                    bottom: bottom + dy + spread * 0.45,
                },
                radiusX: 8.0 + spread * 0.35,
                radiusY: 8.0 + spread * 0.35,
            };
            if let Some(sb) = self.brush(Color::rgba(0x00, 0x00, 0x00, (alpha * 255.0) as u8)) {
                unsafe {
                    self.target.FillRoundedRectangle(&shadow_rr, &sb);
                }
            }
        }

        let card = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top,
                right,
                bottom,
            },
            radiusX: 8.0,
            radiusY: 8.0,
        };
        let panel_bg = theme.popover_surface();
        if let Some(bg) = self.brush(panel_bg) {
            unsafe {
                self.target.FillRoundedRectangle(&card, &bg);
            }
        }

        // Double-bevel rim: crisp outer dark keyline + inner specular rim (`fg@14%` Dark / crisp white Light).
        let outer_keyline = match theme.appearance {
            Appearance::Dark => Color::rgba(0x00, 0x00, 0x00, 0xd8),
            Appearance::Light => Color::rgba(0x00, 0x00, 0x00, 0x22),
        };
        let inner_rim = match theme.appearance {
            Appearance::Dark => theme.fg_alpha(0.14),
            Appearance::Light => Color::rgba(0xff, 0xff, 0xff, 0xd8),
        };
        let inner_card = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: left + 1.0,
                top: top + 1.0,
                right: right - 1.0,
                bottom: bottom - 1.0,
            },
            radiusX: 7.0,
            radiusY: 7.0,
        };
        if let Some(border) = self.brush(outer_keyline) {
            unsafe {
                self.target.DrawRoundedRectangle(&card, &border, 1.0, None);
            }
        }
        if let Some(rim) = self.brush(inner_rim) {
            unsafe {
                self.target
                    .DrawRoundedRectangle(&inner_card, &rim, hl, None);
            }
        }

        // Grouped action rows (top region above the `38px` bottom filter bar).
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
                if let Some(b) = self.brush(theme.text_dim) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: left + 14.0,
                                Y: rows_top + 6.0,
                            },
                            &empty,
                            &b,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }
        } else {
            let slots = menu.visible_slots(metrics, height);
            let start = menu.scroll_start_for_slots(filtered.len(), slots);
            let visible = filtered.iter().enumerate().skip(start).take(slots);
            let mut last_sec: Option<&str> = None;
            let destructive_col = theme.destructive_color();

            let rows_clip = D2D_RECT_F {
                left: left + 2.0,
                top: rows_top,
                right: right - 2.0,
                bottom: rows_bottom,
            };
            unsafe {
                self.target
                    .PushAxisAlignedClip(&rows_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }

            for (slot, (filtered_idx, &raw_idx)) in visible.enumerate() {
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
                let row_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: left + 6.0,
                        top: ry + 1.5,
                        right: right - 6.0,
                        bottom: ry + ACTION_MENU_ROW_H - 1.5,
                    },
                    radiusX: 6.0,
                    radiusY: 6.0,
                };
                if is_sel {
                    let sel_fill = if item.destructive {
                        destructive_col.with_alpha(0.15)
                    } else {
                        theme.selection
                    };
                    if let Some(b) = self.brush(sel_fill) {
                        unsafe {
                            self.target.FillRoundedRectangle(&row_rr, &b);
                        }
                    }
                } else if is_hov {
                    let hov_fill = if item.destructive {
                        destructive_col.with_alpha(0.08)
                    } else {
                        theme.hover
                    };
                    if let Some(b) = self.brush(hov_fill) {
                        unsafe {
                            self.target.FillRoundedRectangle(&row_rr, &b);
                        }
                    }
                }

                let fg_col = if item.destructive {
                    destructive_col
                } else {
                    theme.text
                };
                if let Some(gl) = self.layout(&item.glyph, &self.icon_format, 18.0, 18.0) {
                    let gcol = if item.destructive {
                        destructive_col
                    } else if is_sel {
                        theme.text
                    } else {
                        theme.text_dim
                    };
                    if let Some(b) = self.brush(gcol) {
                        unsafe {
                            self.target.DrawTextLayout(
                                Vector2 {
                                    X: left + 12.0,
                                    Y: ry + 7.5,
                                },
                                &gl,
                                &b,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                        }
                    }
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
                if let Some(tl) = self.layout(&item.title, &self.action_title_format, title_w, 20.0)
                {
                    if let Some(b) = self.brush(fg_col) {
                        unsafe {
                            self.target.DrawTextLayout(
                                Vector2 {
                                    X: left + 34.0,
                                    Y: ry + 7.0,
                                },
                                &tl,
                                &b,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                        }
                    }
                }
            }

            unsafe {
                self.target.PopAxisAlignedClip();
            }
        }

        // Bottom `38px` upward-layout filter bar (`Search for actions…` + crisp top hairline).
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
        if let Some(fl) = self.layout(&filter_text, &self.footer_format, filter_w, 18.0) {
            if let Some(b) = self.brush(filter_col) {
                unsafe {
                    self.target.DrawTextLayout(
                        Vector2 {
                            X: left + 32.0,
                            Y: filter_mid_y - 8.5,
                        },
                        &fl,
                        &b,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }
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

    /// Tiny crisp Direct2D vector magnifying glass for the Action Panel bottom filter bar.
    fn draw_mini_search_icon(&mut self, cx: f32, cy: f32, color: Color) {
        let stroke = self.round_stroke.clone();
        if let Some(b) = self.brush(color) {
            let lens = D2D1_ELLIPSE {
                point: Vector2 {
                    X: cx - 1.2,
                    Y: cy - 1.2,
                },
                radiusX: 4.0,
                radiusY: 4.0,
            };
            unsafe {
                self.target.DrawEllipse(&lens, &b, 1.35, stroke.as_ref());
                self.target.DrawLine(
                    Vector2 {
                        X: cx + 1.8,
                        Y: cy + 1.8,
                    },
                    Vector2 {
                        X: cx + 4.8,
                        Y: cy + 4.8,
                    },
                    &b,
                    1.35,
                    stroke.as_ref(),
                );
            }
        }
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
        let text_w = measure_width(&probe);
        let pill_w = (text_w + 18.0).max(32.0);
        let pill_h = 22.0;
        let left = right - pill_w;
        let top = center_y - pill_h / 2.0;
        self.paint_pill(text, left, top, pill_w, pill_h, bg, border, fg);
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
        let text_w = measure_width(&probe);
        let pill_w = (text_w + 16.0).max(34.0);
        let pill_h = 20.0;
        let left = center_x - pill_w / 2.0;
        let top = center_y - pill_h / 2.0;
        self.paint_pill(text, left, top, pill_w, pill_h, bg, border, fg);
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
        let hl = self.hairline();
        let rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top,
                right: left + width,
                bottom: top + height,
            },
            radiusX: 5.0,
            radiusY: 5.0,
        };
        if bg.alpha > 0.0 {
            if let Some(brush) = self.brush(bg) {
                unsafe {
                    self.target.FillRoundedRectangle(&rect, &brush);
                }
            }
        }
        if border.alpha > 0.0 {
            if let Some(brush) = self.brush(border) {
                unsafe {
                    self.target.DrawRoundedRectangle(&rect, &brush, hl, None);
                }
            }
        }
        if let Some(layout) = self.layout(text, &self.pill_format, width, height) {
            if let Some(brush) = self.brush(fg) {
                unsafe {
                    self.target.DrawTextLayout(
                        Vector2 {
                            X: left,
                            Y: top + (height - 15.0) / 2.0,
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

/// Only footer hints that map directly to a concrete palette action are interactive buttons
/// (informational legends such as `"↑↓"` / `"↑↓←→"` stay non-interactive).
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
