//! 2D emoji/symbol grid with double-inset contrast selection rings and hover-widening overlay scrollbar.

use windows::Win32::Graphics::Direct2D::{
    Common::D2D_RECT_F, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_ELLIPSE, D2D1_ROUNDED_RECT,
};
use windows_numerics::Vector2;

use crate::model::{GridModel, GRID_CELL_HEIGHT};
use crate::theme::Theme;

use super::Renderer;

impl Renderer {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_emoji_grid(
        &mut self,
        grid: &GridModel,
        theme: &Theme,
        left: f32,
        list_top: f32,
        right: f32,
        list_bottom: f32,
        scroll: f32,
    ) {
        let cols = grid.cols();
        let cell_w = ((right - left) / cols as f32).max(28.0);
        let first_row = (scroll / GRID_CELL_HEIGHT).floor().max(0.0) as usize;
        let visible_rows = (((list_bottom - list_top) / GRID_CELL_HEIGHT).ceil() as usize) + 2;
        let total_rows = grid.row_count();
        let end_row = (first_row + visible_rows).min(total_rows);

        for r in first_row..end_row {
            let cell_top = list_top + r as f32 * GRID_CELL_HEIGHT - scroll;
            if cell_top + GRID_CELL_HEIGHT < list_top || cell_top > list_bottom {
                continue;
            }
            for c in 0..cols {
                let idx = r * cols + c;
                let Some(cell) = grid.cells.get(idx) else {
                    break;
                };
                let cell_left = left + c as f32 * cell_w;
                let tile_rect = D2D_RECT_F {
                    left: cell_left + 3.0,
                    top: cell_top + 3.0,
                    right: cell_left + cell_w - 3.0,
                    bottom: cell_top + GRID_CELL_HEIGHT - 3.0,
                };
                let tile = D2D1_ROUNDED_RECT {
                    rect: tile_rect,
                    radiusX: 8.0,
                    radiusY: 8.0,
                };
                let is_selected = idx == grid.selected;
                let is_hovered = grid.hovered == Some(idx) && !is_selected;

                if is_selected {
                    if let Some(bg) = self.brush(theme.selection) {
                        unsafe {
                            self.target.FillRoundedRectangle(&tile, &bg);
                        }
                    }
                    // Double-inset contrast ring: 2px high-contrast selection stroke + 1px inner background gap
                    // so vivid yellow/red emojis never visually blend into the focus outline.
                    let outer_ring = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: tile_rect.left + 1.0,
                            top: tile_rect.top + 1.0,
                            right: tile_rect.right - 1.0,
                            bottom: tile_rect.bottom - 1.0,
                        },
                        radiusX: 7.0,
                        radiusY: 7.0,
                    };
                    let inner_gap = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: tile_rect.left + 2.5,
                            top: tile_rect.top + 2.5,
                            right: tile_rect.right - 2.5,
                            bottom: tile_rect.bottom - 2.5,
                        },
                        radiusX: 5.5,
                        radiusY: 5.5,
                    };
                    if let Some(gap) = self.brush(theme.background.with_alpha(0.75)) {
                        unsafe {
                            self.target
                                .DrawRoundedRectangle(&inner_gap, &gap, 1.0, None);
                        }
                    }
                    if let Some(ring) = self.brush(theme.fg_alpha(0.80)) {
                        unsafe {
                            self.target
                                .DrawRoundedRectangle(&outer_ring, &ring, 1.8, None);
                        }
                    }
                } else if is_hovered {
                    if let Some(bg) = self.brush(theme.hover) {
                        unsafe {
                            self.target.FillRoundedRectangle(&tile, &bg);
                        }
                    }
                    let hover_ring = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: tile_rect.left + 0.75,
                            top: tile_rect.top + 0.75,
                            right: tile_rect.right - 0.75,
                            bottom: tile_rect.bottom - 0.75,
                        },
                        radiusX: 7.25,
                        radiusY: 7.25,
                    };
                    if let Some(ring) = self.brush(theme.fg_alpha(0.28)) {
                        unsafe {
                            self.target
                                .DrawRoundedRectangle(&hover_ring, &ring, 1.2, None);
                        }
                    }
                } else if let Some(idle_bg) = self.brush(theme.fg_alpha(0.03)) {
                    unsafe {
                        self.target.FillRoundedRectangle(&tile, &idle_bg);
                    }
                }

                // True GPU Color Emoji rendering via Direct2D COLOR_FONT flag.
                if let Some(glyph_layout) =
                    self.layout(&cell.glyph, &self.emoji_glyph_format, cell_w - 6.0, 34.0)
                {
                    if let Some(fg) = self.brush(theme.text) {
                        unsafe {
                            self.target.DrawTextLayout(
                                Vector2 {
                                    X: cell_left + 3.0,
                                    Y: cell_top + 6.0,
                                },
                                &glyph_layout,
                                &fg,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP
                                    | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                            );
                        }
                    }
                }

                // Crisp micro-label under the emoji.
                if let Some(label_layout) =
                    self.layout(&cell.name, &self.emoji_label_format, cell_w - 10.0, 14.0)
                {
                    let fg_col = if is_selected {
                        theme.text
                    } else {
                        theme.text_dim
                    };
                    if let Some(fg) = self.brush(fg_col) {
                        unsafe {
                            self.target.DrawTextLayout(
                                Vector2 {
                                    X: cell_left + 5.0,
                                    Y: cell_top + GRID_CELL_HEIGHT - 19.0,
                                },
                                &label_layout,
                                &fg,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                        }
                    }
                }

                // Subtle pinned indicator dot in top-right corner.
                if cell.pinned {
                    let dot = D2D1_ELLIPSE {
                        point: Vector2 {
                            X: cell_left + cell_w - 10.0,
                            Y: cell_top + 10.0,
                        },
                        radiusX: 2.8,
                        radiusY: 2.8,
                    };
                    if let Some(accent) = self.brush(theme.accent) {
                        unsafe {
                            self.target.FillEllipse(&dot, &accent);
                        }
                    }
                }
            }
        }
    }

    /// Slim overlay scrollbar: `5px` pill (`fg@34%`) at rest, widening cleanly to `9px`
    /// (`fg@52%` over `fg@6%` pill track) when hovered.
    pub(super) fn draw_scrollbar(
        &mut self,
        layout: &crate::model::PaletteLayout,
        scroll: f32,
        width: f32,
        theme: &Theme,
        hovered: bool,
    ) {
        let track_h = layout.viewport_height() - 8.0;
        if track_h <= 20.0 {
            return;
        }
        let bar_w = if hovered { 9.0_f32 } else { 5.0_f32 };
        let bar_r = bar_w * 0.5;
        let right = width - 2.5;
        let left = right - bar_w;

        if hovered {
            let track = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left,
                    top: layout.list_top + 4.0,
                    right,
                    bottom: layout.list_top + 4.0 + track_h,
                },
                radiusX: bar_r,
                radiusY: bar_r,
            };
            if let Some(tb) = self.brush(theme.fg_alpha(0.06)) {
                unsafe {
                    self.target.FillRoundedRectangle(&track, &tb);
                }
            }
        }

        let ratio = (layout.viewport_height() / layout.content_height).clamp(0.12, 1.0);
        let thumb_h = (track_h * ratio).max(24.0);
        let progress = (scroll / layout.max_scroll()).clamp(0.0, 1.0);
        let thumb_top = layout.list_top + 4.0 + progress * (track_h - thumb_h);
        let bar = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top: thumb_top,
                right,
                bottom: thumb_top + thumb_h,
            },
            radiusX: bar_r,
            radiusY: bar_r,
        };
        let thumb_alpha = if hovered { 0.52 } else { 0.34 };
        if let Some(brush) = self.brush(theme.fg_alpha(thumb_alpha)) {
            unsafe {
                self.target.FillRoundedRectangle(&bar, &brush);
            }
        }
    }
}
