//! Oversized, opaque, simple VP8 only. The reduced route is never passed
//! to editing: a native crop has a separate, unscaled decoder request.
use super::{large_png, read_capped_bytes};
use bdm_domain::{editing::CropRect, ingest::valid_minimum_short_side};
use bdm_ports::IngestError;
use image::{DynamicImage, RgbImage};
use std::path::Path;

fn decode(
    bytes: &[u8],
    dims: (u32, u32),
    rect: CropRect,
    output: (u32, u32),
) -> Result<DynamicImage, IngestError> {
    let raw = bdm_webp_preview::decode(
        bytes,
        dims,
        [rect.x, rect.y, rect.width, rect.height],
        output,
    )
    .ok_or(IngestError::InvalidMedia)?;
    RgbImage::from_raw(output.0, output.1, raw)
        .map(DynamicImage::ImageRgb8)
        .ok_or(IngestError::Integrity)
}

// libwebp snaps crop origins to even positions for 4:2:0 chroma. Include
// neighboring chroma samples and trim the unscaled result to the exact ROI.
// The wrapper rejects a packed output larger than 64 MiB *before* allocation.
fn exact(bytes: &[u8], dims: (u32, u32), rect: CropRect) -> Result<DynamicImage, IngestError> {
    if !rect.valid(dims) || dims.0.max(dims.1) > 16383 {
        return Err(IngestError::InvalidMedia);
    }
    let x = rect.x.saturating_sub(2) & !1;
    let y = rect.y.saturating_sub(2) & !1;
    let width = (rect.x + rect.width + 2).min(dims.0) - x;
    let height = (rect.y + rect.height + 2).min(dims.1) - y;
    let image = decode(
        bytes,
        dims,
        CropRect {
            x,
            y,
            width,
            height,
        },
        (width, height),
    )?;
    Ok(image.crop_imm(rect.x - x, rect.y - y, rect.width, rect.height))
}

pub(crate) fn render(
    bytes: &[u8],
    dims: (u32, u32),
    rect: CropRect,
    edge: u32,
) -> Result<DynamicImage, IngestError> {
    if !rect.valid(dims) || dims.0.max(dims.1) > 16383 || !(1..=2048).contains(&edge) {
        return Err(IngestError::InvalidMedia);
    }
    let _permit = large_png::LARGE_PREVIEW
        .lock()
        .map_err(|_| IngestError::Storage)?;
    let longest = rect.width.max(rect.height);
    let fit = |v: u32| ((v * edge.min(longest) + longest / 2) / longest).max(1);
    let output = (fit(rect.width), fit(rect.height));
    if rect.x & 1 != 0 || rect.y & 1 != 0 || longest <= edge {
        let image = exact(bytes, dims, rect)?;
        return Ok(if longest <= edge {
            image
        } else {
            image.thumbnail_exact(output.0, output.1)
        });
    }
    decode(bytes, dims, rect, output)
}

pub(crate) fn import_preview(
    bytes: &[u8],
    dims: (u32, u32),
    minimum: u32,
) -> Result<Option<DynamicImage>, IngestError> {
    if u64::from(dims.0) * u64::from(dims.1) <= large_png::FULL_DECODE_BUDGET / 3 {
        return Ok(None);
    }
    if !valid_minimum_short_side(minimum) || dims.0.min(dims.1) < minimum {
        return Err(IngestError::InvalidMedia);
    }
    render(bytes, dims, large_png::full(dims), 384).map(Some)
}

pub(crate) fn native_crop(
    path: &Path,
    dims: (u32, u32),
    rect: CropRect,
) -> Result<Option<DynamicImage>, IngestError> {
    if u64::from(dims.0) * u64::from(dims.1) <= large_png::FULL_DECODE_BUDGET / 3 {
        return Ok(None);
    }
    let _permit = large_png::LARGE_PREVIEW
        .lock()
        .map_err(|_| IngestError::Storage)?;
    exact(&read_capped_bytes(path)?, dims, rect).map(Some)
}
