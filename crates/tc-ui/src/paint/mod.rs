//! The palette's paint: Direct2D shapes, GPU-cached Windows app icons, and
//! DirectWrite typography in pure 1:1 DIP coordinates.

mod detail;
mod grid;
mod overlay;
mod rows;
#[cfg(test)]
mod tests;

pub use detail::{
    detail_preview_text, detail_text_fingerprint, utf16_slice, word_bounds_utf16, DetailTextState,
};

use std::borrow::Borrow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};

use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::{
    Common::{
        D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW,
        D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F,
        D2D_SIZE_U,
    },
    ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1LinearGradientBrush, ID2D1PathGeometry,
    ID2D1RadialGradientBrush, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE,
    D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_NONE, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, IDWriteTypography, DWRITE_FONT_FEATURE,
    DWRITE_FONT_FEATURE_TAG_SLASHED_ZERO, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
use windows_numerics::{Matrix3x2, Vector2};

use crate::model::{IconBitmap, IconKind, Model, MASTER_SPLIT_RATIO};
use crate::theme::{Appearance, Color, Theme};

/// Primary UI optical variable font on Windows 11 (DirectWrite falls back cleanly
/// to `Segoe UI` on Windows 10).
pub(crate) const FONT_FAMILY: &str = "Segoe UI Variable Text";
/// Display optical variable font for `>= 18 DIP` hero numerals & headings.
pub(crate) const DISPLAY_FONT_FAMILY: &str = "Segoe UI Variable Display";
/// Monospace font for code, JSON, color hex, and OCR previews (falls back to `Consolas`).
const MONO_FONT_FAMILY: &str = "Cascadia Mono";
/// Windows color emoji font for the 2D Emoji & Symbol grid.
const EMOJI_FONT_FAMILY: &str = "Segoe UI Emoji";

/// Maximum GPU-cached application icon bitmaps to keep RAM strictly bounded.
const MAX_CACHED_BITMAPS: usize = 128;

/// Maximum cached DirectWrite text layouts per renderer (cleared cleanly at cap or on DPI change).
const MAX_TEXT_LAYOUT_CACHE: usize = 256;

/// Maximum text byte length eligible for `IDWriteTextLayout` caching.
const MAX_CACHED_TEXT_BYTES: usize = 8192;

const LAYOUT_STYLE_PLAIN: u8 = 0;
const LAYOUT_STYLE_TABULAR: u8 = 1;
const LAYOUT_STYLE_KEYCAP: u8 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
struct TextLayoutCacheKey {
    format_ptr: usize,
    style_tag: u8,
    max_w_bits: u32,
    max_h_bits: u32,
    text: String,
}

trait LayoutCacheKeyRef {
    fn key_parts(&self) -> (usize, u8, u32, u32, &str);
}

impl LayoutCacheKeyRef for TextLayoutCacheKey {
    #[inline]
    fn key_parts(&self) -> (usize, u8, u32, u32, &str) {
        (
            self.format_ptr,
            self.style_tag,
            self.max_w_bits,
            self.max_h_bits,
            self.text.as_str(),
        )
    }
}

struct BorrowedLayoutKey<'a> {
    format_ptr: usize,
    style_tag: u8,
    max_w_bits: u32,
    max_h_bits: u32,
    text: &'a str,
}

impl LayoutCacheKeyRef for BorrowedLayoutKey<'_> {
    #[inline]
    fn key_parts(&self) -> (usize, u8, u32, u32, &str) {
        (
            self.format_ptr,
            self.style_tag,
            self.max_w_bits,
            self.max_h_bits,
            self.text,
        )
    }
}

impl<'a> Borrow<dyn LayoutCacheKeyRef + 'a> for TextLayoutCacheKey {
    fn borrow(&self) -> &(dyn LayoutCacheKeyRef + 'a) {
        self
    }
}

impl PartialEq for dyn LayoutCacheKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.key_parts() == other.key_parts()
    }
}

impl Eq for dyn LayoutCacheKeyRef + '_ {}

impl Hash for dyn LayoutCacheKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key_parts().hash(state);
    }
}

impl Hash for TextLayoutCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key_parts().hash(state);
    }
}

/// Cache key for the window surface's static vertical linear gradient brush:
/// `(top_rgba_bits, bottom_rgba_bits, header_h_bits, height_bits)`.
type SurfaceGradientKey = ([u32; 4], [u32; 4], u32, u32);

#[inline]
fn color_key_bits(c: Color) -> [u32; 4] {
    [
        c.red.to_bits(),
        c.green.to_bits(),
        c.blue.to_bits(),
        c.alpha.to_bits(),
    ]
}

/// `D2DERR_RECREATE_TARGET` (`0x8899000C`) — signals the caller to rebuild the render target.
const D2DERR_RECREATE_TARGET_HRESULT: windows::core::HRESULT =
    windows::core::HRESULT(0x8899_000C_u32 as i32);

/// Cached footer button hit-test box populated during `Renderer::draw_footer`
/// so hover highlights, `WM_NCHITTEST`, and clicks match painted buttons 1:1 on every screen.
#[derive(Clone, Debug)]
pub(crate) struct FooterHitBox {
    pub(crate) index: usize,
    pub(crate) left: f32,
    pub(crate) right: f32,
    pub(crate) keycap: String,
}

/// Draws the palette onto a window in crisp 1:1 DIPs.
pub struct Renderer {
    target: ID2D1HwndRenderTarget,
    dwrite: IDWriteFactory,
    dpi: f32,
    tnum_typography: Option<IDWriteTypography>,
    keycap_typography: Option<IDWriteTypography>,
    name_format: IDWriteTextFormat,
    detail_format: IDWriteTextFormat,
    accessory_format: IDWriteTextFormat,
    section_format: IDWriteTextFormat,
    pill_format: IDWriteTextFormat,
    footer_format: IDWriteTextFormat,
    footer_primary_format: IDWriteTextFormat,
    keycap_format: IDWriteTextFormat,
    icon_format: IDWriteTextFormat,
    calc_expr_format: IDWriteTextFormat,
    calc_expr_med_format: IDWriteTextFormat,
    calc_expr_sm_format: IDWriteTextFormat,
    calc_answer_format: IDWriteTextFormat,
    calc_answer_med_format: IDWriteTextFormat,
    calc_answer_sm_format: IDWriteTextFormat,
    emoji_glyph_format: IDWriteTextFormat,
    emoji_label_format: IDWriteTextFormat,
    detail_body_format: IDWriteTextFormat,
    detail_mono_format: IDWriteTextFormat,
    meta_label_format: IDWriteTextFormat,
    meta_value_format: IDWriteTextFormat,
    ramp_label_format: IDWriteTextFormat,
    action_title_format: IDWriteTextFormat,
    editor_title_format: IDWriteTextFormat,
    round_stroke: Option<ID2D1StrokeStyle>,
    logo_ring: Option<ID2D1PathGeometry>,
    logo_arrow: Option<ID2D1PathGeometry>,
    solid_brush: ID2D1SolidColorBrush,
    effect_brush: ID2D1SolidColorBrush,
    bitmaps: HashMap<String, ID2D1Bitmap>,
    text_layouts: RefCell<HashMap<TextLayoutCacheKey, IDWriteTextLayout>>,
    surface_gradient: Option<(SurfaceGradientKey, ID2D1LinearGradientBrush)>,
    footer_hit_boxes: Vec<FooterHitBox>,
    last_pixel_size: (u32, u32),
}

impl Renderer {
    /// Binds a renderer to a window at the given monitor DPI.
    pub fn new(hwnd: HWND, dpi: f32) -> Result<Self, String> {
        let factory = crate::d2d_shared::shared_d2d_factory()?;
        let dwrite = crate::d2d_shared::shared_dwrite_factory()?;

        let dpi = dpi.max(96.0);
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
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
        let hwnd_properties = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: 1,
                height: 1,
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        let target = unsafe {
            factory
                .CreateHwndRenderTarget(&properties, &hwnd_properties)
                .map_err(|error| format!("the palette could not be bound to its window: {error}"))?
        };

        // Resolve installed Windows font families once so Windows 10 never falls back
        // from `Segoe UI Variable` / `Cascadia Mono` to Arial or proportional Segoe UI.
        let ui_family = resolve_font_family(&dwrite, &[FONT_FAMILY, "Segoe UI"]);
        let display_family =
            resolve_font_family(&dwrite, &[DISPLAY_FONT_FAMILY, FONT_FAMILY, "Segoe UI"]);
        let mono_family =
            resolve_font_family(&dwrite, &[MONO_FONT_FAMILY, "Consolas", "Courier New"]);

        // 1x DPI optical compensation (-0.1 DIP at 96 DPI prevents stem inflation).
        let body_size = if dpi <= 96.0 { 12.9 } else { 13.0 };
        let name_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            body_size,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let detail_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            body_size,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let accessory_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            12.0,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;
        let section_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_MEDIUM,
            11.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let pill_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_MEDIUM,
            11.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let footer_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            12.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let footer_primary_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_MEDIUM,
            12.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let keycap_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_MEDIUM,
            10.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let icon_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            12.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let calc_expr_format = dwrite_format(
            &dwrite,
            display_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            24.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let calc_expr_med_format = dwrite_format(
            &dwrite,
            display_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            19.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let calc_expr_sm_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            15.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let calc_answer_format = dwrite_format(
            &dwrite,
            display_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            24.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let calc_answer_med_format = dwrite_format(
            &dwrite,
            display_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            19.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let calc_answer_sm_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            16.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let emoji_glyph_format = dwrite_format(
            &dwrite,
            EMOJI_FONT_FAMILY,
            DWRITE_FONT_WEIGHT_NORMAL,
            24.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let emoji_label_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            10.0,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let detail_body_format = dwrite_format_wrapped(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            body_size,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let detail_mono_format = dwrite_format_wrapped(
            &dwrite,
            mono_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            12.2,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let meta_label_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            11.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let meta_value_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            11.5,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;
        let ramp_label_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_MEDIUM,
            9.5,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let action_title_format = dwrite_format(
            &dwrite,
            ui_family,
            DWRITE_FONT_WEIGHT_NORMAL,
            body_size,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let editor_title_format = dwrite_format(
            &dwrite,
            display_family,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            16.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;

        let tnum_typography = build_typography(&dwrite, &[DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES]);
        let keycap_typography = build_typography(
            &dwrite,
            &[
                DWRITE_FONT_FEATURE_TAG_SLASHED_ZERO,
                DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
            ],
        );

        let round_stroke = unsafe {
            let props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                ..Default::default()
            };
            factory.CreateStrokeStyle(&props, None).ok()
        };
        let (logo_ring, logo_arrow) = build_launch_ring_geometry(&factory);
        let transparent = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let solid_brush = unsafe {
            target
                .CreateSolidColorBrush(&transparent, None)
                .map_err(|error| format!("solid brush could not be created: {error}"))?
        };
        let effect_brush = unsafe {
            target
                .CreateSolidColorBrush(&transparent, None)
                .map_err(|error| format!("effect brush could not be created: {error}"))?
        };

        let renderer = Self {
            target,
            dwrite,
            dpi,
            tnum_typography,
            keycap_typography,
            name_format,
            detail_format,
            accessory_format,
            section_format,
            pill_format,
            footer_format,
            footer_primary_format,
            keycap_format,
            icon_format,
            calc_expr_format,
            calc_expr_med_format,
            calc_expr_sm_format,
            calc_answer_format,
            calc_answer_med_format,
            calc_answer_sm_format,
            emoji_glyph_format,
            emoji_label_format,
            detail_body_format,
            detail_mono_format,
            meta_label_format,
            meta_value_format,
            ramp_label_format,
            action_title_format,
            editor_title_format,
            round_stroke,
            logo_ring,
            logo_arrow,
            solid_brush,
            effect_brush,
            bitmaps: HashMap::new(),
            text_layouts: RefCell::new(HashMap::with_capacity(64)),
            surface_gradient: None,
            footer_hit_boxes: Vec::new(),
            last_pixel_size: (1, 1),
        };
        renderer.trim_ellipsis()?;
        Ok(renderer)
    }

    fn trim_ellipsis(&self) -> Result<(), String> {
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        for format in [
            &self.name_format,
            &self.detail_format,
            &self.accessory_format,
            &self.section_format,
            &self.footer_format,
            &self.footer_primary_format,
            &self.calc_expr_format,
            &self.calc_expr_med_format,
            &self.calc_expr_sm_format,
            &self.calc_answer_format,
            &self.calc_answer_med_format,
            &self.calc_answer_sm_format,
            &self.emoji_label_format,
            &self.meta_label_format,
            &self.meta_value_format,
            &self.ramp_label_format,
            &self.action_title_format,
            &self.editor_title_format,
        ] {
            unsafe {
                let sign = self
                    .dwrite
                    .CreateEllipsisTrimmingSign(format)
                    .map_err(|error| format!("the ellipsis could not be prepared: {error}"))?;
                format
                    .SetTrimming(&trimming, &sign)
                    .map_err(|error| format!("the text could not be trimmed: {error}"))?;
            }
        }
        Ok(())
    }

    /// Synchronize the render target DPI with the monitor hosting the window.
    pub fn set_dpi(&mut self, dpi: f32) {
        let dpi = dpi.max(96.0);
        if (self.dpi - dpi).abs() > f32::EPSILON {
            self.text_layouts.borrow_mut().clear();
            self.surface_gradient = None;
        }
        self.dpi = dpi;
        unsafe {
            self.target.SetDpi(dpi, dpi);
        }
    }

    /// Physical pixel-snapped hairline thickness (`0.5 DIP` at ≥2× HiDPI, `1.0 DIP` below).
    pub(super) fn hairline(&self) -> f32 {
        Theme::hairline(self.dpi)
    }

    /// Hit-test a DIP X coordinate inside the bottom footer against the exact button
    /// boxes measured during the most recent `draw_footer` pass.
    pub(crate) fn footer_hit_at(&self, x_dip: f32) -> Option<(usize, &str)> {
        self.footer_hit_boxes
            .iter()
            .find(|b| x_dip >= b.left && x_dip <= b.right)
            .map(|b| (b.index, b.keycap.as_str()))
    }

    /// The target's size in device-independent pixels.
    pub fn size(&self) -> (f32, f32) {
        let size = unsafe { self.target.GetSize() };
        (size.width, size.height)
    }

    /// Tells the target that the window changed size (in physical pixels).
    /// Returns `true` when the underlying render target was actually resized.
    pub fn resize(&mut self, width: u32, height: u32) -> bool {
        let clamped = (width.max(1), height.max(1));
        if self.last_pixel_size == clamped {
            return false;
        }
        let size = D2D_SIZE_U {
            width: clamped.0,
            height: clamped.1,
        };
        unsafe {
            if self.target.Resize(&size).is_ok() {
                self.last_pixel_size = clamped;
                return true;
            }
        }
        false
    }

    /// O(1) reusable solid color brush (updates color in place, zero GPU/heap churn).
    fn brush(&mut self, color: Color) -> Option<ID2D1SolidColorBrush> {
        unsafe {
            self.solid_brush.SetColor(&to_d2d(color));
        }
        Some(self.solid_brush.clone())
    }

    /// Secondary reusable solid brush for DirectWrite `SetDrawingEffect` spans
    /// so inline text effects never alias `solid_brush` during `DrawTextLayout`.
    fn effect_brush(&mut self, color: Color) -> Option<ID2D1SolidColorBrush> {
        unsafe {
            self.effect_brush.SetColor(&to_d2d(color));
        }
        Some(self.effect_brush.clone())
    }

    fn cached_bitmap(&mut self, key: &str, image: &IconBitmap) -> Option<ID2D1Bitmap> {
        if let Some(existing) = self.bitmaps.get(key) {
            return Some(existing.clone());
        }
        let (size, pitch) = validate_icon_bitmap(image)?;
        if self.bitmaps.len() >= MAX_CACHED_BITMAPS {
            self.bitmaps.clear();
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let bitmap = unsafe {
            self.target
                .CreateBitmap(
                    size,
                    Some(image.premultiplied_rgba.as_ptr() as *const c_void),
                    pitch,
                    &props,
                )
                .ok()?
        };
        self.bitmaps.insert(key.to_string(), bitmap.clone());
        Some(bitmap)
    }

    /// Draws the complete palette in pure 1:1 DIPs with 2-layer surface gradient,
    /// HiDPI hairlines, scroll edge alpha fades, and optional indeterminate loader beam.
    /// Returns `false` if the Direct2D render target was lost and must be recreated.
    pub fn draw(
        &mut self,
        model: &Model,
        theme: &Theme,
        detail_state: &mut DetailTextState,
    ) -> bool {
        let metrics = theme.metrics;
        let size = unsafe { self.target.GetSize() };
        let width = size.width;
        let height = size.height;
        let layout = model.layout(metrics);
        let pad = metrics.padding;
        let hl = self.hairline();

        unsafe {
            self.target.BeginDraw();
            self.target.Clear(Some(&to_d2d(theme.background)));
        }
        self.draw_window_surface(theme, width, height);

        // Native multi-line text editor surface (e.g. Edit Clipboard Entry).
        if let Some(editor) = model.editor.as_ref() {
            detail_state.reset();
            self.draw_back_button(theme, 14.0, (metrics.field_height - 24.0) / 2.0);
            let title = if editor.title.is_empty() {
                "Edit Text"
            } else {
                editor.title.as_str()
            };
            let title_max_w = (width
                - metrics.field_inset
                - if model.header_badge.is_some() {
                    136.0
                } else {
                    20.0
                })
            .max(40.0);
            if let Some(title_layout) =
                self.layout(title, &self.editor_title_format, title_max_w, 22.0)
            {
                if let Some(brush) = self.brush(theme.text) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: metrics.field_inset,
                                Y: (metrics.field_height - 22.0) / 2.0,
                            },
                            &title_layout,
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }
            self.draw_header_badge(model, theme, width);

            // Full-width subtle header divider hairline.
            self.fill_rect(
                1.0,
                metrics.field_height,
                (width - 1.0).max(1.0),
                metrics.field_height + hl,
                theme.border,
            );

            // Sleek rounded surface card framing the native multi-line `editor_edit` control.
            let card = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: pad + 4.0,
                    top: layout.list_top + 4.0,
                    right: (width - pad - 4.0).max(pad + 12.0),
                    bottom: (layout.list_bottom - 4.0).max(layout.list_top + 12.0),
                },
                radiusX: 8.0,
                radiusY: 8.0,
            };
            if let Some(bg) = self.brush(theme.field) {
                unsafe {
                    self.target.FillRoundedRectangle(&card, &bg);
                }
            }
            if let Some(border) = self.brush(theme.fg_alpha(0.18)) {
                unsafe {
                    self.target.DrawRoundedRectangle(&card, &border, hl, None);
                }
            }

            // Footer bar with subtle elevated lift tint.
            let footer_top = height - metrics.footer_height;
            self.fill_rect(0.0, footer_top, width, height, theme.footer_surface());
            self.fill_rect(
                1.0,
                footer_top,
                (width - 1.0).max(1.0),
                footer_top + hl,
                theme.border,
            );
            self.draw_footer(model, theme, footer_top, width, metrics.footer_height);

            if let Some(menu) = model.action_menu.as_ref() {
                self.draw_action_menu(menu, theme, width, height);
            }

            return unsafe {
                match self.target.EndDraw(None, None) {
                    Ok(()) => true,
                    Err(err) if err.code() == D2DERR_RECREATE_TARGET_HRESULT => false,
                    Err(_) => true,
                }
            };
        }

        // 1. Header leading control: clickable vector `←` back button on sub-screens,
        // or YAL's monochrome Launch Ring mark at root.
        if model.back_button {
            self.draw_back_button(theme, 14.0, (metrics.field_height - 24.0) / 2.0);
        } else {
            self.draw_search_glyph(theme, 16.0, metrics.field_height / 2.0);
        }

        // Optional active inline `Tab` argument pill (e.g. `GitHub Search ▸`) right beside icon.
        if let Some(arg) = model.inline_arg.as_ref() {
            let label = format!("{} ▸", arg.command_name);
            let pill_x = metrics.field_inset;
            let pill_mid_y = metrics.field_height / 2.0;
            self.draw_pill_left(
                &label,
                pill_x,
                pill_mid_y,
                theme.accent.with_alpha(0.16),
                theme.accent.with_alpha(0.38),
                theme.accent,
            );
        }

        // Optional header mode/filter pill on the right (e.g., "Settings", "● Recording…").
        self.draw_header_badge(model, theme, width);

        // Compact single-bar mode: render only the borderless search bar (no divider, list, or footer).
        if model.compact
            && model.action_menu.is_none()
            && model.detail.is_none()
            && model.grid.is_none()
        {
            detail_state.reset();
            return unsafe {
                match self.target.EndDraw(None, None) {
                    Ok(()) => true,
                    Err(err) if err.code() == D2DERR_RECREATE_TARGET_HRESULT => false,
                    Err(_) => true,
                }
            };
        }

        // Full-width subtle header divider hairline (inset 1px from native window border).
        self.fill_rect(
            1.0,
            metrics.field_height,
            (width - 1.0).max(1.0),
            metrics.field_height + hl,
            theme.border,
        );
        if model.loading {
            self.draw_header_loader_beam(theme, width, metrics.field_height);
        }

        // Compute left list bounds (full width normally, or 38% master column in split mode).
        let split_x = if model.detail.is_some() && model.grid.is_none() {
            (width * MASTER_SPLIT_RATIO).round()
        } else {
            width
        };

        // 2. Scrollable list viewport (clipped cleanly between list_top and list_bottom).
        let viewport_clip = D2D_RECT_F {
            left: 0.0,
            top: layout.list_top,
            right: split_x,
            bottom: layout.list_bottom,
        };
        unsafe {
            self.target
                .PushAxisAlignedClip(&viewport_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        let mut scrolled_viewport = false;
        if let Some(grid) = model.grid.as_ref() {
            if grid.cells.is_empty() {
                if let Some(text_layout) = self.layout(
                    "No matching emoji or symbols",
                    &self.footer_format,
                    width - pad * 4.0,
                    20.0,
                ) {
                    if let Some(brush) = self.brush(theme.text_dim) {
                        unsafe {
                            self.target.DrawTextLayout(
                                Vector2 {
                                    X: pad + 12.0,
                                    Y: layout.list_top + 18.0,
                                },
                                &text_layout,
                                &brush,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                        }
                    }
                }
            } else {
                let show_scrollbar = layout.max_scroll() > 1.0;
                scrolled_viewport = show_scrollbar;
                let right_margin = if show_scrollbar { pad + 9.0 } else { pad };
                self.draw_emoji_grid(
                    grid,
                    theme,
                    pad,
                    layout.list_top,
                    width - right_margin,
                    layout.list_bottom,
                    model.scroll_offset,
                );
                if show_scrollbar {
                    self.draw_scrollbar(
                        &layout,
                        model.scroll_offset,
                        width,
                        theme,
                        model.scrollbar_hovered,
                    );
                }
            }
        } else if model.rows.is_empty() {
            let empty_text = if model.query.trim().is_empty() {
                "Start typing to search apps, commands, or calculate…"
            } else {
                "No matching results"
            };
            if let Some(text_layout) =
                self.layout(empty_text, &self.footer_format, split_x - pad * 3.0, 20.0)
            {
                if let Some(brush) = self.brush(theme.text_dim) {
                    unsafe {
                        self.target.DrawTextLayout(
                            Vector2 {
                                X: pad + 12.0,
                                Y: layout.list_top + 18.0,
                            },
                            &text_layout,
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }
        } else {
            let scroll = model.scroll_offset;

            // Section headers (16px left inset matching list_padding_x + item_padding_x).
            for section in &layout.sections {
                let top = layout.list_top + section.y - scroll;
                if top + section.height < layout.list_top || top > layout.list_bottom {
                    continue;
                }
                if let Some(text_layout) = self.layout(
                    &section.title,
                    &self.section_format,
                    (split_x - pad * 2.0 - 16.0).max(40.0),
                    section.height,
                ) {
                    if let Some(brush) = self.brush(theme.text_dim) {
                        unsafe {
                            self.target.DrawTextLayout(
                                Vector2 {
                                    X: pad + 8.0,
                                    Y: top + 5.0,
                                },
                                &text_layout,
                                &brush,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                        }
                    }
                }
            }

            // Rows (standard rows and Calculator hero cards).
            let show_scrollbar = layout.max_scroll() > 1.0;
            scrolled_viewport = show_scrollbar;
            let right_margin = if show_scrollbar { pad + 9.0 } else { pad };

            for item in &layout.rows {
                let top = layout.list_top + item.y - scroll;
                if top + item.height < layout.list_top || top > layout.list_bottom {
                    continue;
                }
                let Some(row) = model.rows.get(item.index) else {
                    continue;
                };
                let is_selected = item.index == model.selected;
                let is_hovered = model.hovered == Some(item.index) && !is_selected;

                if item.is_calculator {
                    self.draw_calculator_card(
                        row,
                        theme,
                        pad,
                        top,
                        split_x - right_margin,
                        item.height,
                        is_selected,
                    );
                } else {
                    self.draw_standard_row(
                        row,
                        theme,
                        pad,
                        top,
                        split_x - right_margin,
                        item.height,
                        is_selected,
                        is_hovered,
                        model.detail.is_some(),
                    );
                }
            }

            // Slim hover-widening overlay scrollbar when content overflows.
            if show_scrollbar {
                self.draw_scrollbar(&layout, scroll, split_x, theme, model.scrollbar_hovered);
            }
        }

        // Dynamic top/bottom scroll-edge alpha fade masks when content extends beyond viewport.
        if scrolled_viewport {
            let fade_right = (split_x - 10.0).max(0.0);
            if model.scroll_offset > 1.0 {
                self.draw_vertical_fade(
                    0.0,
                    layout.list_top,
                    fade_right,
                    layout.list_top + 18.0,
                    theme.background.with_alpha(0.84),
                    theme.background.with_alpha(0.0),
                );
            }
            if model.scroll_offset < layout.max_scroll() - 1.0 {
                self.draw_vertical_fade(
                    0.0,
                    (layout.list_bottom - 18.0).max(layout.list_top),
                    fade_right,
                    layout.list_bottom,
                    theme.background_secondary.with_alpha(0.0),
                    theme.background_secondary.with_alpha(0.84),
                );
            }
        }

        unsafe {
            self.target.PopAxisAlignedClip();
        }

        // 2b. Optional Master-Detail Split Preview & Metadata Pane on the right (465 DIPs).
        if let Some(detail) = model.detail.as_ref() {
            if model.grid.is_none() {
                let pane_top = metrics.field_height + hl;
                let pane_bottom = height - metrics.footer_height;
                self.fill_rect(split_x, pane_top, split_x + hl, pane_bottom, theme.border);
                self.draw_detail_pane(
                    detail,
                    theme,
                    detail_state,
                    split_x + hl,
                    pane_top,
                    width,
                    pane_bottom,
                );
            } else {
                detail_state.reset();
            }
        } else {
            detail_state.reset();
        }

        // 3. Elevated Footer Bar (`5%` subtle tint lift + hairline + Primary Action [↵] | Actions [Ctrl] [K]).
        let footer_top = height - metrics.footer_height;
        self.fill_rect(0.0, footer_top, width, height, theme.footer_surface());
        self.fill_rect(
            1.0,
            footer_top,
            (width - 1.0).max(1.0),
            footer_top + hl,
            theme.border,
        );
        self.draw_footer(model, theme, footer_top, width, metrics.footer_height);

        // 3b. Floating bottom-right `Ctrl+K` Action Panel Popover overlay.
        if let Some(menu) = model.action_menu.as_ref() {
            self.draw_action_menu(menu, theme, width, height);
        }

        unsafe {
            match self.target.EndDraw(None, None) {
                Ok(()) => true,
                Err(err) if err.code() == D2DERR_RECREATE_TARGET_HRESULT => false,
                Err(_) => true,
            }
        }
    }

    /// Paint the 2-layer vertical theme surface gradient (`bg` -> `bg_secondary`) and
    /// subtle top specular edge highlight.
    fn draw_window_surface(&mut self, theme: &Theme, width: f32, height: f32) {
        let header_h = theme.metrics.field_height.min(height);
        if theme.background != theme.background_secondary && height > header_h {
            // Keep the header band solid `theme.background` so the native Win32 `EDIT` control
            // (`theme.field == theme.background`) blends 100% seamlessly, then glide smoothly
            // down into `theme.background_secondary` across the body.
            let key: SurfaceGradientKey = (
                color_key_bits(theme.background),
                color_key_bits(theme.background_secondary),
                header_h.to_bits(),
                height.to_bits(),
            );
            let cache_hit = self
                .surface_gradient
                .as_ref()
                .is_some_and(|(cached_key, _)| *cached_key == key);
            if !cache_hit {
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
                    startPoint: Vector2 {
                        X: 0.0,
                        Y: header_h,
                    },
                    endPoint: Vector2 { X: 0.0, Y: height },
                };
                let built = unsafe {
                    self.target
                        .CreateGradientStopCollection(
                            &stops,
                            D2D1_GAMMA_2_2,
                            D2D1_EXTEND_MODE_CLAMP,
                        )
                        .ok()
                        .and_then(|collection| {
                            self.target
                                .CreateLinearGradientBrush(&props, None, &collection)
                                .ok()
                        })
                };
                self.surface_gradient = built.map(|grad| (key, grad));
            }
            if let Some((_, grad)) = self.surface_gradient.as_ref() {
                let body = D2D_RECT_F {
                    left: 0.0,
                    top: header_h,
                    right: width,
                    bottom: height,
                };
                unsafe {
                    self.target.FillRectangle(&body, grad);
                }
            }
        }
        // Subtle top glass rim specular highlight (`fg@8%` Dark / crisp white Light).
        let hl = self.hairline();
        let top_rim = match theme.appearance {
            Appearance::Dark => theme.fg_alpha(0.08),
            Appearance::Light => Color::rgba(0xff, 0xff, 0xff, 0xb0),
        };
        self.fill_rect(0.0, 0.0, width, hl, top_rim);
    }

    /// Paint a vertical linear alpha gradient rectangle (used for scroll-edge soft fades).
    pub(super) fn draw_vertical_fade(
        &self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        top_color: Color,
        bottom_color: Color,
    ) {
        if right <= left || bottom <= top {
            return;
        }
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: to_d2d(top_color),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: to_d2d(bottom_color),
            },
        ];
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: Vector2 { X: left, Y: top },
            endPoint: Vector2 { X: left, Y: bottom },
        };
        unsafe {
            if let Ok(collection) = self.target.CreateGradientStopCollection(
                &stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) {
                if let Ok(grad) = self
                    .target
                    .CreateLinearGradientBrush(&props, None, &collection)
                {
                    let rect = D2D_RECT_F {
                        left,
                        top,
                        right,
                        bottom,
                    };
                    self.target.FillRectangle(&rect, &grad);
                }
            }
        }
    }

    /// Paint a soft `1px` indeterminate loader beam gliding across the header divider.
    fn draw_header_loader_beam(&self, theme: &Theme, width: f32, divider_y: f32) {
        // Reduce modulo 1500 in integer arithmetic BEFORE casting to `f32` to avoid
        // IEEE-754 significand quantization of Unix epoch milliseconds.
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.as_millis() % 1500) as f32)
            .unwrap_or(0.0);
        // Smooth 1.5s sinusoidal oscillation between 15% and 85% width.
        let t = (ms / 1500.0) * std::f32::consts::TAU;
        let center_frac = 0.5 + 0.35 * t.sin();
        let beam_w = width * 0.42;
        let start_x = width * center_frac - beam_w * 0.5;
        let end_x = start_x + beam_w;
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: to_d2d(theme.loader.with_alpha(0.0)),
            },
            D2D1_GRADIENT_STOP {
                position: 0.5,
                color: to_d2d(theme.loader.with_alpha(0.90)),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: to_d2d(theme.loader.with_alpha(0.0)),
            },
        ];
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: Vector2 {
                X: start_x,
                Y: divider_y,
            },
            endPoint: Vector2 {
                X: end_x,
                Y: divider_y,
            },
        };
        unsafe {
            if let Ok(collection) = self.target.CreateGradientStopCollection(
                &stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) {
                if let Ok(grad) = self
                    .target
                    .CreateLinearGradientBrush(&props, None, &collection)
                {
                    let rect = D2D_RECT_F {
                        left: 1.0,
                        top: divider_y,
                        right: (width - 1.0).max(1.0),
                        bottom: divider_y + 1.5,
                    };
                    self.target.FillRectangle(&rect, &grad);
                }
            }
        }
    }

    /// Paint a soft radial ambient gradient glow (used in the footer toast wash).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_radial_glow(
        &self,
        clip_rect: D2D_RECT_F,
        center_x: f32,
        center_y: f32,
        radius_x: f32,
        radius_y: f32,
        center_color: Color,
    ) {
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: to_d2d(center_color),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: to_d2d(center_color.with_alpha(0.0)),
            },
        ];
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: Vector2 {
                X: center_x,
                Y: center_y,
            },
            gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
            radiusX: radius_x,
            radiusY: radius_y,
        };
        unsafe {
            if let Ok(collection) = self.target.CreateGradientStopCollection(
                &stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) {
                if let Ok(brush) = self
                    .target
                    .CreateRadialGradientBrush(&props, None, &collection)
                {
                    let _: &ID2D1RadialGradientBrush = &brush;
                    self.target.FillRectangle(&clip_rect, &brush);
                }
            }
        }
    }

    fn fill_rect(&mut self, left: f32, top: f32, right: f32, bottom: f32, color: Color) {
        let rect = D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        };
        if let Some(brush) = self.brush(color) {
            unsafe {
                self.target.FillRectangle(&rect, &brush);
            }
        }
    }

    /// YAL's Launch Ring monochrome mark in the left searchbar slot
    /// (250° open reticle ring + 45° launch vector, optically centered at 1:1 DIPs).
    fn draw_search_glyph(&mut self, theme: &Theme, left: f32, middle: f32) {
        let cx = left + 9.2;
        let cy = middle;
        let ring_col = match theme.appearance {
            Appearance::Dark => Color::rgba(0xff, 0xff, 0xff, 0x6c),
            Appearance::Light => Color::rgba(0x00, 0x00, 0x00, 0x62),
        };
        let arrow_col = match theme.appearance {
            Appearance::Dark => Color::rgba(0xff, 0xff, 0xff, 0x98),
            Appearance::Light => Color::rgba(0x00, 0x00, 0x00, 0x8a),
        };
        let stroke = self.round_stroke.clone();
        let ring_geo = self.logo_ring.clone();
        let arrow_geo = self.logo_arrow.clone();

        unsafe {
            let translate = Matrix3x2::translation(cx, cy);
            self.target.SetTransform(&translate);
            if let (Some(geo), Some(brush)) = (ring_geo.as_ref(), self.brush(ring_col)) {
                self.target.DrawGeometry(geo, &brush, 1.8, stroke.as_ref());
            }
            if let (Some(geo), Some(brush)) = (arrow_geo.as_ref(), self.brush(arrow_col)) {
                self.target.DrawGeometry(geo, &brush, 1.8, stroke.as_ref());
            }
            self.target.SetTransform(&Matrix3x2::identity());
        }
    }

    /// Crisp 1:1 DIP Direct2D vector icon drawn centered inside a row's leading tile.
    fn draw_vector_icon(&mut self, kind: IconKind, left: f32, top: f32, size: f32, color: Color) {
        let Some(brush) = self.brush(color) else {
            return;
        };
        let stroke = self.round_stroke.clone();
        let cx = left + size * 0.5;
        let cy = top + size * 0.5;
        let sw = 1.45_f32;

        unsafe {
            match kind {
                IconKind::Text => {
                    // Clean 3-line document glyph
                    let x0 = cx - 5.0;
                    let x1 = cx + 5.0;
                    let x_short = cx + 1.5;
                    self.target.DrawLine(
                        Vector2 { X: x0, Y: cy - 3.6 },
                        Vector2 { X: x1, Y: cy - 3.6 },
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                    self.target.DrawLine(
                        Vector2 { X: x0, Y: cy },
                        Vector2 { X: x1, Y: cy },
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                    self.target.DrawLine(
                        Vector2 { X: x0, Y: cy + 3.6 },
                        Vector2 {
                            X: x_short,
                            Y: cy + 3.6,
                        },
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                }
                IconKind::Link => {
                    // Interlocked diagonal link capsules rotated -45° around (cx, cy)
                    let left_link = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: -5.6,
                            top: -2.3,
                            right: 1.0,
                            bottom: 2.3,
                        },
                        radiusX: 2.3,
                        radiusY: 2.3,
                    };
                    let right_link = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: -1.0,
                            top: -2.3,
                            right: 5.6,
                            bottom: 2.3,
                        },
                        radiusX: 2.3,
                        radiusY: 2.3,
                    };
                    let s = std::f32::consts::FRAC_1_SQRT_2;
                    let transform = Matrix3x2 {
                        M11: s,
                        M12: -s,
                        M21: s,
                        M22: s,
                        M31: cx,
                        M32: cy,
                    };
                    self.target.SetTransform(&transform);
                    self.target
                        .DrawRoundedRectangle(&left_link, &brush, sw, stroke.as_ref());
                    self.target
                        .DrawRoundedRectangle(&right_link, &brush, sw, stroke.as_ref());
                    self.target.SetTransform(&Matrix3x2::identity());
                }
                IconKind::Email => {
                    // Rounded envelope + V flap
                    let env = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: cx - 5.6,
                            top: cy - 4.0,
                            right: cx + 5.6,
                            bottom: cy + 4.0,
                        },
                        radiusX: 1.5,
                        radiusY: 1.5,
                    };
                    self.target
                        .DrawRoundedRectangle(&env, &brush, sw, stroke.as_ref());
                    self.target.DrawLine(
                        Vector2 {
                            X: cx - 4.8,
                            Y: cy - 3.0,
                        },
                        Vector2 { X: cx, Y: cy + 0.6 },
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                    self.target.DrawLine(
                        Vector2 { X: cx, Y: cy + 0.6 },
                        Vector2 {
                            X: cx + 4.8,
                            Y: cy - 3.0,
                        },
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                }
                IconKind::Image => {
                    // Framed landscape photo + sun dot
                    let frame = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: cx - 5.5,
                            top: cy - 4.8,
                            right: cx + 5.5,
                            bottom: cy + 4.8,
                        },
                        radiusX: 1.6,
                        radiusY: 1.6,
                    };
                    self.target
                        .DrawRoundedRectangle(&frame, &brush, sw, stroke.as_ref());
                    let sun = D2D1_ELLIPSE {
                        point: Vector2 {
                            X: cx - 2.3,
                            Y: cy - 1.8,
                        },
                        radiusX: 1.15,
                        radiusY: 1.15,
                    };
                    self.target.FillEllipse(&sun, &brush);
                    self.target.DrawLine(
                        Vector2 {
                            X: cx - 4.2,
                            Y: cy + 3.4,
                        },
                        Vector2 {
                            X: cx - 0.6,
                            Y: cy - 0.2,
                        },
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                    self.target.DrawLine(
                        Vector2 {
                            X: cx - 0.6,
                            Y: cy - 0.2,
                        },
                        Vector2 {
                            X: cx + 1.5,
                            Y: cy + 1.8,
                        },
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                    self.target.DrawLine(
                        Vector2 {
                            X: cx + 1.5,
                            Y: cy + 1.8,
                        },
                        Vector2 {
                            X: cx + 4.2,
                            Y: cy - 0.8,
                        },
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                }
                IconKind::File => {
                    // Clean page outline with top-right corner fold
                    let page = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: cx - 4.5,
                            top: cy - 5.5,
                            right: cx + 4.5,
                            bottom: cy + 5.5,
                        },
                        radiusX: 1.3,
                        radiusY: 1.3,
                    };
                    self.target
                        .DrawRoundedRectangle(&page, &brush, sw, stroke.as_ref());
                    self.target.DrawLine(
                        Vector2 {
                            X: cx - 2.2,
                            Y: cy - 1.2,
                        },
                        Vector2 {
                            X: cx + 2.2,
                            Y: cy - 1.2,
                        },
                        &brush,
                        1.2,
                        stroke.as_ref(),
                    );
                    self.target.DrawLine(
                        Vector2 {
                            X: cx - 2.2,
                            Y: cy + 2.0,
                        },
                        Vector2 {
                            X: cx + 1.2,
                            Y: cy + 2.0,
                        },
                        &brush,
                        1.2,
                        stroke.as_ref(),
                    );
                }
                IconKind::Code => {
                    // Crisp < > brackets
                    self.target.DrawLine(
                        Vector2 {
                            X: cx - 2.0,
                            Y: cy - 3.6,
                        },
                        Vector2 { X: cx - 5.2, Y: cy },
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                    self.target.DrawLine(
                        Vector2 { X: cx - 5.2, Y: cy },
                        Vector2 {
                            X: cx - 2.0,
                            Y: cy + 3.6,
                        },
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                    self.target.DrawLine(
                        Vector2 {
                            X: cx + 2.0,
                            Y: cy - 3.6,
                        },
                        Vector2 { X: cx + 5.2, Y: cy },
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                    self.target.DrawLine(
                        Vector2 { X: cx + 5.2, Y: cy },
                        Vector2 {
                            X: cx + 2.0,
                            Y: cy + 3.6,
                        },
                        &brush,
                        sw,
                        stroke.as_ref(),
                    );
                }
            }
        }
    }

    fn layout_cached(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        width: f32,
        height: f32,
        style_tag: u8,
        typography: Option<&IDWriteTypography>,
    ) -> Option<IDWriteTextLayout> {
        if text.is_empty() || width <= 0.0 {
            return None;
        }
        let cacheable = text.len() <= MAX_CACHED_TEXT_BYTES;
        let format_ptr = format.as_raw() as usize;
        let max_w_bits = width.to_bits();
        let max_h_bits = height.to_bits();
        if cacheable {
            let lookup = BorrowedLayoutKey {
                format_ptr,
                style_tag,
                max_w_bits,
                max_h_bits,
                text,
            };
            if let Some(hit) = self
                .text_layouts
                .borrow()
                .get(&lookup as &dyn LayoutCacheKeyRef)
            {
                return Some(hit.clone());
            }
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        let layout = unsafe {
            self.dwrite
                .CreateTextLayout(&wide, format, width, height)
                .ok()?
        };
        if let Some(typo) = typography {
            let range = DWRITE_TEXT_RANGE {
                startPosition: 0,
                length: wide.len() as u32,
            };
            unsafe {
                let _ = layout.SetTypography(typo, range);
            }
        }
        if cacheable {
            let mut cache = self.text_layouts.borrow_mut();
            if cache.len() >= MAX_TEXT_LAYOUT_CACHE {
                cache.clear();
            }
            cache.insert(
                TextLayoutCacheKey {
                    format_ptr,
                    style_tag,
                    max_w_bits,
                    max_h_bits,
                    text: text.to_string(),
                },
                layout.clone(),
            );
        }
        Some(layout)
    }

    fn layout(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        width: f32,
        height: f32,
    ) -> Option<IDWriteTextLayout> {
        self.layout_cached(text, format, width, height, LAYOUT_STYLE_PLAIN, None)
    }

    pub(super) fn layout_tabular(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        width: f32,
        height: f32,
    ) -> Option<IDWriteTextLayout> {
        self.layout_cached(
            text,
            format,
            width,
            height,
            LAYOUT_STYLE_TABULAR,
            self.tnum_typography.as_ref(),
        )
    }

    pub(super) fn layout_keycap(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        width: f32,
        height: f32,
    ) -> Option<IDWriteTextLayout> {
        self.layout_cached(
            text,
            format,
            width,
            height,
            LAYOUT_STYLE_KEYCAP,
            self.keycap_typography.as_ref(),
        )
    }
}

fn build_typography(
    dwrite: &IDWriteFactory,
    tags: &[windows::Win32::Graphics::DirectWrite::DWRITE_FONT_FEATURE_TAG],
) -> Option<IDWriteTypography> {
    unsafe {
        let typo = dwrite.CreateTypography().ok()?;
        for &name_tag in tags {
            let feature = DWRITE_FONT_FEATURE {
                nameTag: name_tag,
                parameter: 1,
            };
            let _ = typo.AddFontFeature(feature);
        }
        Some(typo)
    }
}

/// Pick the first font family in `candidates` that is actually installed in the
/// Windows DirectWrite system font collection (never silently degrading to Arial or
/// proportional Segoe UI when a Windows 11 font is absent on Windows 10).
pub(crate) fn resolve_font_family<'a>(dwrite: &IDWriteFactory, candidates: &[&'a str]) -> &'a str {
    let mut collection = None;
    let has_collection = unsafe {
        dwrite
            .GetSystemFontCollection(&mut collection, false)
            .is_ok()
    };
    if has_collection {
        if let Some(col) = collection {
            for &family in candidates {
                let wide: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
                let mut idx = 0u32;
                let mut exists = windows::core::BOOL(0);
                let ok = unsafe {
                    col.FindFamilyName(PCWSTR(wide.as_ptr()), &mut idx, &mut exists)
                        .is_ok()
                };
                if ok && exists.as_bool() {
                    return family;
                }
            }
        }
    }
    candidates.last().copied().unwrap_or("Segoe UI")
}

/// Cached process-wide check for whether `Segoe UI Variable Text` is installed (Windows 11+).
pub(crate) fn system_has_segoe_ui_variable() -> bool {
    static HAS_VAR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS_VAR.get_or_init(|| {
        crate::d2d_shared::shared_dwrite_factory()
            .ok()
            .is_some_and(|dwrite| {
                resolve_font_family(&dwrite, &[FONT_FAMILY, "Segoe UI"]) == FONT_FAMILY
            })
    })
}

pub(crate) fn measure_width(layout: &IDWriteTextLayout) -> f32 {
    let mut metrics = DWRITE_TEXT_METRICS::default();
    unsafe {
        if layout.GetMetrics(&mut metrics).is_ok() {
            metrics.widthIncludingTrailingWhitespace
        } else {
            0.0
        }
    }
}

pub(crate) fn measure_height(layout: &IDWriteTextLayout) -> f32 {
    let mut metrics = DWRITE_TEXT_METRICS::default();
    unsafe {
        if layout.GetMetrics(&mut metrics).is_ok() {
            metrics.height
        } else {
            0.0
        }
    }
}

pub(crate) fn dwrite_format_wrapped(
    dwrite: &IDWriteFactory,
    family: &str,
    weight: DWRITE_FONT_WEIGHT,
    size: f32,
    alignment: DWRITE_TEXT_ALIGNMENT,
) -> Result<IDWriteTextFormat, String> {
    let resolved = if family == FONT_FAMILY {
        resolve_font_family(dwrite, &[FONT_FAMILY, "Segoe UI"])
    } else if family == DISPLAY_FONT_FAMILY {
        resolve_font_family(dwrite, &[DISPLAY_FONT_FAMILY, FONT_FAMILY, "Segoe UI"])
    } else {
        family
    };
    let family_wide: Vec<u16> = resolved.encode_utf16().chain(std::iter::once(0)).collect();
    let locale: Vec<u16> = "en-us".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let format = dwrite
            .CreateTextFormat(
                PCWSTR(family_wide.as_ptr()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                PCWSTR(locale.as_ptr()),
            )
            .map_err(|error| format!("the text format could not be created: {error}"))?;
        let _ = format.SetTextAlignment(alignment);
        let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
        Ok(format)
    }
}

pub(crate) fn dwrite_format(
    dwrite: &IDWriteFactory,
    family: &str,
    weight: DWRITE_FONT_WEIGHT,
    size: f32,
    alignment: DWRITE_TEXT_ALIGNMENT,
) -> Result<IDWriteTextFormat, String> {
    let resolved = if family == FONT_FAMILY {
        resolve_font_family(dwrite, &[FONT_FAMILY, "Segoe UI"])
    } else if family == DISPLAY_FONT_FAMILY {
        resolve_font_family(dwrite, &[DISPLAY_FONT_FAMILY, FONT_FAMILY, "Segoe UI"])
    } else {
        family
    };
    let wide_family: Vec<u16> = resolved.encode_utf16().chain(std::iter::once(0)).collect();
    let wide_locale: Vec<u16> = "en-us".encode_utf16().chain(std::iter::once(0)).collect();
    let format = unsafe {
        dwrite
            .CreateTextFormat(
                PCWSTR(wide_family.as_ptr()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                PCWSTR(wide_locale.as_ptr()),
            )
            .map_err(|error| format!("the font {family} could not be prepared: {error}"))?
    };
    unsafe {
        format
            .SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)
            .map_err(|error| format!("the text could not be set to not wrap: {error}"))?;
        format
            .SetTextAlignment(alignment)
            .map_err(|error| format!("the text could not be aligned: {error}"))?;
    }
    Ok(format)
}

pub(crate) fn to_d2d(color: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: color.red,
        g: color.green,
        b: color.blue,
        a: color.alpha,
    }
}

/// Splits standard `+`-joined shortcut chords (`"Ctrl+Alt+T"` -> `["Ctrl", "Alt", "T"]`)
/// while preserving single modifier-tap or status phrases intact (`"Double-Tap Ctrl"`,
/// `"Double Alt"`, `"Disabled"`).
pub(crate) fn shortcut_keycap_tokens(shortcut: &str) -> Vec<String> {
    let trimmed = shortcut.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains('+') {
        let tokens: Vec<String> = trimmed
            .split('+')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if !tokens.is_empty() {
            return tokens;
        }
    }
    vec![trimmed.to_string()]
}

/// Pre-builds YAL's Launch Ring vector mark (centered at `(0, 0)` in DIPs, matching
/// `assets/yal-mark.svg`) once per `Renderer` so painting allocates zero COM objects.
fn build_launch_ring_geometry(
    factory: &ID2D1Factory,
) -> (Option<ID2D1PathGeometry>, Option<ID2D1PathGeometry>) {
    build_launch_ring_geometry_scaled(factory, 0.85_f32)
}

/// Pre-builds YAL's Launch Ring vector mark scaled by `scale` around `(0, 0)` in DIPs.
pub(crate) fn build_launch_ring_geometry_scaled(
    factory: &ID2D1Factory,
    scale: f32,
) -> (Option<ID2D1PathGeometry>, Option<ID2D1PathGeometry>) {
    let r = 7.2 * scale;
    let a_start = 10.0_f32.to_radians();
    let a_end = (-100.0_f32).to_radians();
    let start = Vector2 {
        X: r * a_start.cos(),
        Y: r * a_start.sin(),
    };
    let end = Vector2 {
        X: r * a_end.cos(),
        Y: r * a_end.sin(),
    };

    let ring = unsafe {
        factory.CreatePathGeometry().ok().and_then(|geo| {
            let sink = geo.Open().ok()?;
            sink.BeginFigure(start, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: end,
                size: D2D_SIZE_F {
                    width: r,
                    height: r,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_LARGE,
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close().ok()?;
            Some(geo)
        })
    };

    let arrow = unsafe {
        factory.CreatePathGeometry().ok().and_then(|geo| {
            let sink = geo.Open().ok()?;
            // 45° launch shaft from (-1.6, +1.6) to (+6.4, -6.4) scaled by `scale`.
            sink.BeginFigure(
                Vector2 {
                    X: -1.6 * scale,
                    Y: 1.6 * scale,
                },
                D2D1_FIGURE_BEGIN_HOLLOW,
            );
            sink.AddLine(Vector2 {
                X: 6.4 * scale,
                Y: -6.4 * scale,
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);

            // Crisp 90° launch arrowhead pointing top-right.
            sink.BeginFigure(
                Vector2 {
                    X: 1.8 * scale,
                    Y: -6.4 * scale,
                },
                D2D1_FIGURE_BEGIN_HOLLOW,
            );
            sink.AddLine(Vector2 {
                X: 6.4 * scale,
                Y: -6.4 * scale,
            });
            sink.AddLine(Vector2 {
                X: 6.4 * scale,
                Y: -1.8 * scale,
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);

            sink.Close().ok()?;
            Some(geo)
        })
    };

    (ring, arrow)
}

/// Validates an [`IconBitmap`]'s dimensions and premultiplied RGBA buffer length
/// before passing its raw pointer to Direct2D `CreateBitmap`, returning `(D2D_SIZE_U, pitch)`.
pub(crate) fn validate_icon_bitmap(image: &IconBitmap) -> Option<(D2D_SIZE_U, u32)> {
    if image.width == 0 || image.height == 0 {
        return None;
    }
    let pitch = image.width.checked_mul(4)?;
    let needed = (image.height as usize).checked_mul(pitch as usize)?;
    if image.premultiplied_rgba.len() < needed {
        return None;
    }
    Some((
        D2D_SIZE_U {
            width: image.width,
            height: image.height,
        },
        pitch,
    ))
}

#[cfg(test)]
mod icon_validation_tests {
    use super::*;

    #[test]
    fn validate_icon_bitmap_rejects_zero_dims_overflow_and_truncated_buffers() {
        let valid = IconBitmap {
            width: 16,
            height: 16,
            premultiplied_rgba: vec![0u8; 16 * 16 * 4],
        };
        let (size, pitch) = validate_icon_bitmap(&valid).expect("valid 16x16 icon");
        assert_eq!(size.width, 16);
        assert_eq!(size.height, 16);
        assert_eq!(pitch, 64);

        let zero_w = IconBitmap {
            width: 0,
            height: 16,
            premultiplied_rgba: vec![0u8; 64],
        };
        assert!(validate_icon_bitmap(&zero_w).is_none());

        let zero_h = IconBitmap {
            width: 16,
            height: 0,
            premultiplied_rgba: vec![0u8; 64],
        };
        assert!(validate_icon_bitmap(&zero_h).is_none());

        let truncated = IconBitmap {
            width: 16,
            height: 16,
            premultiplied_rgba: vec![0u8; 16 * 16 * 4 - 1],
        };
        assert!(validate_icon_bitmap(&truncated).is_none());

        let pitch_overflow = IconBitmap {
            width: (u32::MAX / 4) + 1,
            height: 1,
            premultiplied_rgba: vec![0u8; 64],
        };
        assert!(validate_icon_bitmap(&pitch_overflow).is_none());
    }

    use proptest::prelude::*;

    fn arb_icon_dim() -> impl Strategy<Value = u32> {
        prop_oneof![
            2 => Just(0u32),
            6 => 1u32..=64u32,
            1 => Just(u32::MAX / 4),
            1 => Just((u32::MAX / 4) + 1),
            1 => Just(u32::MAX),
            2 => any::<u32>(),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            cases: 512,
            ..ProptestConfig::default()
        })]

        #[test]
        fn validate_icon_bitmap_checks_dimensions_overflow_and_buffer_len(
            width in arb_icon_dim(),
            height in arb_icon_dim(),
            buf_len in 0usize..=1024usize,
        ) {
            let image = IconBitmap {
                width,
                height,
                premultiplied_rgba: vec![0u8; buf_len],
            };
            let result = validate_icon_bitmap(&image);
            let expected_pitch = width.checked_mul(4);
            let expected_needed =
                expected_pitch.and_then(|p| (height as usize).checked_mul(p as usize));
            let should_accept = width > 0
                && height > 0
                && expected_needed.is_some_and(|needed| needed <= buf_len);

            if should_accept {
                let (size, pitch) = result.expect("valid icon dimensions and buffer length");
                prop_assert_eq!(size.width, width);
                prop_assert_eq!(size.height, height);
                prop_assert_eq!(pitch, expected_pitch.unwrap());
            } else {
                prop_assert!(result.is_none());
            }
        }
    }
}
