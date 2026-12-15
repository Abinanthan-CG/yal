//! Software-rasterized GPU sprite atlas for color emojis and monochrome symbols.
//!
//! Windows 11's `Segoe UI Emoji` (`seguiemj.ttf`) encodes 3D Fluent emojis as
//! multi-layer `COLRv1` vector scenes with dozens of overlapping gradients per
//! glyph. Drawing 48+ emojis per frame directly onto a hardware Direct2D
//! `ID2D1HwndRenderTarget` causes the GPU driver to re-tessellate ~1,200 vector
//! gradient paths on every frame and spike transient commit by >350 MiB.
//!
//! Instead, missing emojis/symbols are rasterized in batches of up to 8 inside a
//! single `BeginDraw`/`EndDraw` pass on a tiny reusable `D2D1_RENDER_TARGET_TYPE_SOFTWARE`
//! horizontal strip DIB (~124 KiB at 144 DPI) and uploaded into a bounded `16x16`
//! GPU `ID2D1Bitmap` atlas (~3.8 MiB at 144 DPI). Subsequent frames blit cached
//! sprites in <1 ms with zero GPU tessellation churn and crisp DPI-native quality.

use std::collections::HashMap;
use std::ffi::c_void;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_RECT_U,
    D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1DCRenderTarget, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{IDWriteFactory, IDWriteTextFormat};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HGDIOBJ,
};
use windows_numerics::Vector2;

use crate::d2d_shared::{d2d_rect, shared_d2d_factory, to_d2d};
use crate::theme::Color;
use crate::win32_host::{OwnedBitmap, OwnedDc};

pub(super) const EMOJI_TILE_W_DIP: f32 = 48.0;
pub(super) const EMOJI_TILE_H_DIP: f32 = 36.0;
pub(super) const STRIP_BATCH_SIZE: usize = 8;
const ATLAS_COLS: usize = 16;
const ATLAS_ROWS: usize = 16;
const ATLAS_CAPACITY: usize = ATLAS_COLS * ATLAS_ROWS;

/// Computes exact native pixel dimensions and matching DIP dimensions for one
/// emoji tile at `dpi`.
#[inline]
pub(super) fn tile_metrics_for_dpi(dpi: f32) -> (u32, u32, f32, f32) {
    let clamped_dpi = if dpi.is_finite() {
        dpi.clamp(96.0, 384.0)
    } else {
        96.0
    };
    let scale = clamped_dpi / 96.0;
    let w_px = (EMOJI_TILE_W_DIP * scale).round().clamp(48.0, 256.0) as u32;
    let h_px = (EMOJI_TILE_H_DIP * scale).round().clamp(36.0, 192.0) as u32;
    (w_px, h_px, w_px as f32 / scale, h_px as f32 / scale)
}

/// Pure ring-buffered slot allocator for the `16x16` emoji sprite atlas.
#[derive(Debug)]
pub(super) struct AtlasSlotTable {
    lookup: HashMap<String, usize>,
    slot_keys: Vec<Option<String>>,
    next_slot: usize,
    capacity: usize,
}

impl AtlasSlotTable {
    pub(super) fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            lookup: HashMap::with_capacity(cap.min(ATLAS_CAPACITY)),
            slot_keys: vec![None; cap],
            next_slot: 0,
            capacity: cap,
        }
    }

    #[inline]
    pub(super) fn get(&self, glyph: &str) -> Option<usize> {
        self.lookup.get(glyph).copied()
    }

    pub(super) fn allocate(&mut self, glyph: &str) -> usize {
        if let Some(&existing) = self.lookup.get(glyph) {
            return existing;
        }
        let slot = self.next_slot;
        self.next_slot = (self.next_slot + 1) % self.capacity;
        if let Some(evicted) = self.slot_keys[slot].take() {
            self.lookup.remove(&evicted);
        }
        let owned = glyph.to_string();
        self.slot_keys[slot] = Some(owned.clone());
        self.lookup.insert(owned, slot);
        slot
    }

    pub(super) fn clear(&mut self) {
        self.lookup.clear();
        self.slot_keys.fill(None);
        self.next_slot = 0;
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.lookup.len()
    }
}

#[inline]
fn slot_pixel_rect(slot: usize, tile_w_px: u32, tile_h_px: u32) -> D2D_RECT_U {
    let col = (slot % ATLAS_COLS) as u32;
    let row = (slot / ATLAS_COLS) as u32;
    let left = col * tile_w_px;
    let top = row * tile_h_px;
    D2D_RECT_U {
        left,
        top,
        right: left + tile_w_px,
        bottom: top + tile_h_px,
    }
}

#[inline]
fn slot_dip_rect(slot: usize, tile_w_dip: f32, tile_h_dip: f32) -> D2D_RECT_F {
    let col = (slot % ATLAS_COLS) as f32;
    let row = (slot / ATLAS_COLS) as f32;
    let left = col * tile_w_dip;
    let top = row * tile_h_dip;
    d2d_rect(left, top, left + tile_w_dip, top + tile_h_dip)
}

#[inline]
fn color_bits(c: Color) -> [u32; 4] {
    [
        c.red.to_bits(),
        c.green.to_bits(),
        c.blue.to_bits(),
        c.alpha.to_bits(),
    ]
}

/// Reusable software Direct2D DC render target + top-down 32bpp horizontal strip
/// DIB section (`STRIP_BATCH_SIZE` tiles wide) for batch-rasterizing up to 8 emoji
/// tiles in a single `BeginDraw`/`EndDraw` pass without touching hardware D3D11.
struct SoftwareEmojiRasterizer {
    dc_target: Option<ID2D1DCRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    prev_obj: HGDIOBJ,
    dib: Option<OwnedBitmap>,
    dc: OwnedDc,
    bits: *const u8,
    strip_byte_len: usize,
    strip_w_px: u32,
    tile_w_px: u32,
    tile_h_px: u32,
    dpi: f32,
    tile_rgba_scratch: Vec<u8>,
}

impl SoftwareEmojiRasterizer {
    fn new(tile_w_px: u32, tile_h_px: u32, dpi: f32) -> Option<Self> {
        let factory = shared_d2d_factory().ok()?;
        let strip_w_px = tile_w_px.checked_mul(STRIP_BATCH_SIZE as u32)?;
        let strip_byte_len = (strip_w_px as usize)
            .checked_mul(tile_h_px as usize)?
            .checked_mul(4)?;
        let tile_byte_len = (tile_w_px as usize)
            .checked_mul(tile_h_px as usize)?
            .checked_mul(4)?;
        if strip_byte_len == 0 || tile_byte_len == 0 {
            return None;
        }

        // SAFETY: Creates a private memory DC and top-down 32bpp DIB owned exclusively here.
        let (dc, dib, prev_obj, bits) = unsafe {
            let mem_dc = CreateCompatibleDC(None);
            if mem_dc.is_invalid() {
                return None;
            }
            let dc = OwnedDc(mem_dc);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: strip_w_px as i32,
                    biHeight: -(tile_h_px as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits_ptr: *mut c_void = std::ptr::null_mut();
            let Ok(hbm) =
                CreateDIBSection(Some(dc.0), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            else {
                return None;
            };
            if hbm.is_invalid() || bits_ptr.is_null() {
                return None;
            }
            let dib = OwnedBitmap(hbm);
            let prev_obj = SelectObject(dc.0, dib.0.into());
            if prev_obj.is_invalid() {
                return None;
            }
            (dc, dib, prev_obj, bits_ptr as *const u8)
        };

        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let bind_rc = RECT {
            left: 0,
            top: 0,
            right: strip_w_px as i32,
            bottom: tile_h_px as i32,
        };
        // SAFETY: `factory`, `dc.0`, and `bind_rc` are valid for the lifetime of this struct.
        let (dc_target, brush) = unsafe {
            let rt = factory.CreateDCRenderTarget(&props).ok()?;
            rt.BindDC(dc.0, &bind_rc).ok()?;
            rt.SetDpi(dpi, dpi);
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = rt
                .CreateSolidColorBrush(&to_d2d(Color::rgba(255, 255, 255, 255)), None)
                .ok()?;
            (rt, brush)
        };

        Some(Self {
            dc_target: Some(dc_target),
            brush: Some(brush),
            prev_obj,
            dib: Some(dib),
            dc,
            bits,
            strip_byte_len,
            strip_w_px,
            tile_w_px,
            tile_h_px,
            dpi,
            tile_rgba_scratch: vec![0u8; tile_byte_len],
        })
    }

    /// Rasterizes up to `STRIP_BATCH_SIZE` glyphs in one `BeginDraw`/`EndDraw` pass.
    fn rasterize_strip(
        &mut self,
        dwrite: &IDWriteFactory,
        format: &IDWriteTextFormat,
        glyphs: &[&str],
        text_color: Color,
    ) -> bool {
        if glyphs.is_empty() || glyphs.len() > STRIP_BATCH_SIZE {
            return false;
        }
        let Some(rt) = self.dc_target.as_ref() else {
            return false;
        };
        let Some(brush) = self.brush.as_ref() else {
            return false;
        };
        let scale = self.dpi / 96.0;
        let w_dip = self.tile_w_px as f32 / scale;
        let h_dip = self.tile_h_px as f32 / scale;
        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };

        let mut layouts = Vec::with_capacity(glyphs.len());
        let mut wide = Vec::with_capacity(16);
        for &glyph in glyphs {
            wide.clear();
            wide.extend(glyph.encode_utf16());
            let layout = if wide.is_empty() {
                None
            } else {
                // SAFETY: `wide` and `format` are valid DirectWrite inputs.
                unsafe { dwrite.CreateTextLayout(&wide, format, w_dip, h_dip).ok() }
            };
            layouts.push(layout);
        }

        // SAFETY: `rt`, `brush`, and `layouts` are valid COM objects bound to `self.dc`.
        unsafe {
            brush.SetColor(&to_d2d(text_color));
            let draw_all = || {
                rt.BeginDraw();
                rt.Clear(Some(&clear));
                for (i, layout) in layouts.iter().enumerate() {
                    if let Some(layout) = layout {
                        rt.DrawTextLayout(
                            Vector2 {
                                X: i as f32 * w_dip,
                                Y: 1.0,
                            },
                            layout,
                            brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                        );
                    }
                }
                rt.EndDraw(None, None)
            };
            if draw_all().is_err() {
                let bind_rc = RECT {
                    left: 0,
                    top: 0,
                    right: self.strip_w_px as i32,
                    bottom: self.tile_h_px as i32,
                };
                if rt.BindDC(self.dc.0, &bind_rc).is_err() || draw_all().is_err() {
                    return false;
                }
            }
        }
        true
    }

    /// Extracts tile `index` (`0..STRIP_BATCH_SIZE`) from the last rasterized strip
    /// into `self.tile_rgba_scratch` as tightly packed RGBA pixels.
    fn extract_tile_rgba(&mut self, index: usize) -> Option<&[u8]> {
        if index >= STRIP_BATCH_SIZE {
            return None;
        }
        let strip_stride = self.strip_w_px as usize * 4;
        let tile_stride = self.tile_w_px as usize * 4;
        let x_off = index * tile_stride;
        // SAFETY: `self.bits` points to `self.strip_byte_len` bytes owned by `self.dib`.
        let strip_bgra = unsafe { std::slice::from_raw_parts(self.bits, self.strip_byte_len) };
        for y in 0..self.tile_h_px as usize {
            let src_start = y * strip_stride + x_off;
            let dst_start = y * tile_stride;
            let src_row = strip_bgra.get(src_start..src_start + tile_stride)?;
            let dst_row = self
                .tile_rgba_scratch
                .get_mut(dst_start..dst_start + tile_stride)?;
            let (dst_px, _) = dst_row.as_chunks_mut::<4>();
            let (src_px, _) = src_row.as_chunks::<4>();
            for (dst, src) in dst_px.iter_mut().zip(src_px.iter()) {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = src[3];
            }
        }
        Some(&self.tile_rgba_scratch)
    }
}

impl Drop for SoftwareEmojiRasterizer {
    fn drop(&mut self) {
        // Release Direct2D COM resources before deselecting/destroying the GDI DIB & DC.
        self.brush = None;
        self.dc_target = None;
        if !self.prev_obj.is_invalid() && !self.dc.0.is_invalid() {
            // SAFETY: Restores the original GDI bitmap before dropping `self.dib`.
            unsafe {
                let _ = SelectObject(self.dc.0, self.prev_obj);
            }
            self.prev_obj = HGDIOBJ::default();
        }
        self.dib = None;
    }
}

pub(super) struct EmojiGlyphAtlas {
    bitmap: ID2D1Bitmap,
    rasterizer: SoftwareEmojiRasterizer,
    slots: AtlasSlotTable,
    tile_w_px: u32,
    tile_h_px: u32,
    tile_w_dip: f32,
    tile_h_dip: f32,
    dpi: f32,
    text_color_bits: [u32; 4],
}

impl EmojiGlyphAtlas {
    pub(super) fn new(target: &ID2D1HwndRenderTarget, dpi: f32, text_color: Color) -> Option<Self> {
        let clamped_dpi = if dpi.is_finite() {
            dpi.clamp(96.0, 384.0)
        } else {
            96.0
        };
        let (tile_w_px, tile_h_px, tile_w_dip, tile_h_dip) = tile_metrics_for_dpi(clamped_dpi);
        let rasterizer = SoftwareEmojiRasterizer::new(tile_w_px, tile_h_px, clamped_dpi)?;
        let atlas_w = tile_w_px.checked_mul(ATLAS_COLS as u32)?;
        let atlas_h = tile_h_px.checked_mul(ATLAS_ROWS as u32)?;
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: clamped_dpi,
            dpiY: clamped_dpi,
        };
        // SAFETY: Creating an uninitialized GPU atlas texture; each slot is fully written via
        // `CopyFromMemory` before being sampled.
        let bitmap = unsafe {
            target
                .CreateBitmap(
                    D2D_SIZE_U {
                        width: atlas_w,
                        height: atlas_h,
                    },
                    None,
                    0,
                    &props,
                )
                .ok()?
        };
        Some(Self {
            bitmap,
            rasterizer,
            slots: AtlasSlotTable::new(ATLAS_CAPACITY),
            tile_w_px,
            tile_h_px,
            tile_w_dip,
            tile_h_dip,
            dpi: clamped_dpi,
            text_color_bits: color_bits(text_color),
        })
    }

    fn sync_color(&mut self, text_color: Color) {
        let wanted_bits = color_bits(text_color);
        if self.text_color_bits != wanted_bits {
            self.slots.clear();
            self.text_color_bits = wanted_bits;
        }
    }

    /// Ensures every distinct missing glyph in `glyphs` is rasterized into the atlas
    /// in horizontal strips of up to `STRIP_BATCH_SIZE` glyphs per software D2D pass.
    pub(super) fn ensure_glyphs_batch(
        &mut self,
        dwrite: &IDWriteFactory,
        format: &IDWriteTextFormat,
        glyphs: &[&str],
        text_color: Color,
    ) {
        self.sync_color(text_color);
        let mut chunk: [&str; STRIP_BATCH_SIZE] = [""; STRIP_BATCH_SIZE];
        let mut count = 0usize;

        for &glyph in glyphs {
            if glyph.is_empty()
                || self.slots.get(glyph).is_some()
                || chunk[..count].contains(&glyph)
            {
                continue;
            }
            chunk[count] = glyph;
            count += 1;
            if count == STRIP_BATCH_SIZE {
                self.rasterize_and_upload_chunk(dwrite, format, &chunk[..count], text_color);
                count = 0;
            }
        }
        if count > 0 {
            self.rasterize_and_upload_chunk(dwrite, format, &chunk[..count], text_color);
        }
    }

    fn rasterize_and_upload_chunk(
        &mut self,
        dwrite: &IDWriteFactory,
        format: &IDWriteTextFormat,
        chunk: &[&str],
        text_color: Color,
    ) {
        if !self
            .rasterizer
            .rasterize_strip(dwrite, format, chunk, text_color)
        {
            return;
        }
        let pitch = self.tile_w_px * 4;
        for (i, &glyph) in chunk.iter().enumerate() {
            let Some(rgba) = self.rasterizer.extract_tile_rgba(i) else {
                continue;
            };
            let slot = self.slots.allocate(glyph);
            let dst = slot_pixel_rect(slot, self.tile_w_px, self.tile_h_px);
            // SAFETY: `rgba` has exact size `tile_w_px * tile_h_px * 4` matching `dst` and `pitch`.
            let _ = unsafe {
                self.bitmap
                    .CopyFromMemory(Some(&dst), rgba.as_ptr() as *const c_void, pitch)
            };
        }
    }

    pub(super) fn ensure_glyph(
        &mut self,
        dwrite: &IDWriteFactory,
        format: &IDWriteTextFormat,
        glyph: &str,
        text_color: Color,
    ) -> Option<D2D_RECT_F> {
        self.sync_color(text_color);
        if let Some(slot) = self.slots.get(glyph) {
            return Some(slot_dip_rect(slot, self.tile_w_dip, self.tile_h_dip));
        }
        if glyph.is_empty() {
            return None;
        }
        self.rasterize_and_upload_chunk(dwrite, format, &[glyph], text_color);
        let slot = self.slots.get(glyph)?;
        Some(slot_dip_rect(slot, self.tile_w_dip, self.tile_h_dip))
    }

    pub(super) fn draw_glyph(
        &mut self,
        target: &ID2D1HwndRenderTarget,
        dwrite: &IDWriteFactory,
        format: &IDWriteTextFormat,
        glyph: &str,
        dest: D2D_RECT_F,
        text_color: Color,
    ) -> bool {
        let Some(src) = self.ensure_glyph(dwrite, format, glyph, text_color) else {
            return false;
        };
        // SAFETY: `self.bitmap` belongs to `target` and `src` is inside its DIP bounds.
        unsafe {
            target.DrawBitmap(
                &self.bitmap,
                Some(&dest),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                Some(&src),
            );
        }
        true
    }

    #[inline]
    pub(super) fn tile_dip_size(&self) -> (f32, f32) {
        (self.tile_w_dip, self.tile_h_dip)
    }

    #[inline]
    pub(super) fn dpi(&self) -> f32 {
        self.dpi
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atlas_slot_table_reuses_hits_and_ring_evicts_oldest_entries() {
        let mut table = AtlasSlotTable::new(4);
        assert_eq!(table.allocate("😀"), 0);
        assert_eq!(table.allocate("🔥"), 1);
        assert_eq!(table.allocate("😭"), 2);
        assert_eq!(table.allocate("💀"), 3);
        assert_eq!(table.len(), 4);
        // Existing hits keep their exact slot without advancing ring cursor.
        assert_eq!(table.allocate("🔥"), 1);
        assert_eq!(table.get("😀"), Some(0));

        // 5th distinct emoji evicts slot 0 ("😀") while keeping slots 1..=3 intact.
        assert_eq!(table.allocate("🚀"), 0);
        assert_eq!(table.get("😀"), None);
        assert_eq!(table.get("🚀"), Some(0));
        assert_eq!(table.get("🔥"), Some(1));
        assert_eq!(table.get("😭"), Some(2));
        assert_eq!(table.get("💀"), Some(3));
        assert_eq!(table.len(), 4);

        table.clear();
        assert_eq!(table.len(), 0);
        assert_eq!(table.allocate("😀"), 0);
    }

    #[test]
    fn tile_metrics_scale_cleanly_across_dpis_and_sanitize_non_finite() {
        let (w96, h96, wd96, hd96) = tile_metrics_for_dpi(96.0);
        assert_eq!((w96, h96), (48, 36));
        assert!((wd96 - 48.0).abs() < 1e-3);
        assert!((hd96 - 36.0).abs() < 1e-3);

        let (w144, h144, wd144, hd144) = tile_metrics_for_dpi(144.0);
        assert_eq!((w144, h144), (72, 54));
        assert!((wd144 - 48.0).abs() < 1e-3);
        assert!((hd144 - 36.0).abs() < 1e-3);

        let (wnan, hnan, _, _) = tile_metrics_for_dpi(f32::NAN);
        assert_eq!((wnan, hnan), (48, 36));
    }
}
