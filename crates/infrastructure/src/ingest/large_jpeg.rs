//! Bounded reduced IDCT for oversized 8-bit sequential JPEGs.
//! Progressive frames allocate all original-size coefficient planes even
//! with a reduced output and must be rejected before the first scan.
use super::large_png::{self, LARGE_PREVIEW, MAX_EDGE, MAX_PIXELS};
use bdm_domain::ingest::valid_minimum_short_side;
use bdm_ports::IngestError;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use jpeg_decoder::{CodingProcess, Decoder, PixelFormat};
use std::io::Cursor;

const SCALED_LIMIT: usize = 24 * 1024 * 1024;
// The next decoder scale is at most 2x the target on either dimension.
// A rounded master can be up to 4 MiPixels, so allow a bounded intermediate.
const MASTER_SCALED_LIMIT: usize = 48 * 1024 * 1024;

pub(crate) fn render(
    bytes: &[u8],
    dims: (u32, u32),
    edge: u32,
) -> Result<DynamicImage, IngestError> {
    if !(1..=2048).contains(&edge) {
        return Err(IngestError::InvalidMedia);
    }
    let _permit = LARGE_PREVIEW.lock().map_err(|_| IngestError::Storage)?;
    // Decoder.scale accepts either requested axis; equal requests keep the
    // longest axis above target even for narrow views.
    let scaled = decode_scaled(bytes, dims, (edge as u16, edge as u16), SCALED_LIMIT)?;
    let longest = dims.0.max(dims.1);
    let fit = |v: u32| ((v * edge.min(longest) + longest / 2) / longest).max(1);
    let output = (fit(dims.0), fit(dims.1));
    if output.0 > scaled.width() || output.1 > scaled.height() {
        return Err(IngestError::Integrity);
    }
    Ok(scaled.thumbnail_exact(output.0, output.1))
}

pub(super) fn training_rgb(
    bytes: &[u8],
    dims: (u32, u32),
    out: [u32; 2],
) -> Result<image::RgbImage, IngestError> {
    if out[0] == 0
        || out[1] == 0
        || out[0] > dims.0
        || out[1] > dims.1
        || u64::from(out[0]) * u64::from(out[1]) > bdm_domain::training::MASTER_PIXEL_BUDGET
    {
        return Err(IngestError::InvalidMedia);
    }
    let scaled = decode_scaled(
        bytes,
        dims,
        (out[0] as u16, out[1] as u16),
        MASTER_SCALED_LIMIT,
    )?;
    let DynamicImage::ImageRgb8(rgb) = scaled else {
        return Err(IngestError::InvalidMedia);
    };
    if rgb.width() < out[0] || rgb.height() < out[1] {
        return Err(IngestError::Integrity);
    }
    // Average into only an output-size buffer, not a native f32 intermediate.
    if (rgb.width(), rgb.height()) == (out[0], out[1]) {
        Ok(rgb)
    } else {
        Ok(image::imageops::thumbnail(&rgb, out[0], out[1]))
    }
}

fn decode_scaled(
    bytes: &[u8],
    dims: (u32, u32),
    requested: (u16, u16),
    limit: usize,
) -> Result<DynamicImage, IngestError> {
    if dims.0.min(dims.1) == 0
        || dims.0.max(dims.1) > MAX_EDGE
        || u64::from(dims.0) * u64::from(dims.1) > MAX_PIXELS
        || bytes.len() > 64 * 1024 * 1024
        || !bytes.ends_with(&[0xff, 0xd9])
    {
        return Err(IngestError::InvalidMedia);
    }
    let mut decoder = Decoder::new(Cursor::new(bytes));
    decoder.set_max_decoding_buffer_size(limit);
    decoder.read_info().map_err(|_| IngestError::InvalidMedia)?;
    let info = decoder.info().ok_or(IngestError::InvalidMedia)?;
    if (u32::from(info.width), u32::from(info.height)) != dims
        || info.coding_process != CodingProcess::DctSequential
        || !matches!(info.pixel_format, PixelFormat::RGB24 | PixelFormat::L8)
    {
        return Err(IngestError::InvalidMedia);
    }
    let (w, h) = decoder
        .scale(requested.0, requested.1)
        .map_err(|_| IngestError::InvalidMedia)?;
    let required = usize::from(w)
        .checked_mul(usize::from(h))
        .and_then(|n| n.checked_mul(info.pixel_format.pixel_bytes()))
        .filter(|n| *n <= limit)
        .ok_or(IngestError::InvalidMedia)?;
    // Keep the rayon decoder on one private CPU worker. Its sequential
    // path consumes MCU rows immediately (no asynchronous row queue).
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .map_err(|_| IngestError::Storage)?;
    let raw = pool
        .install(|| decoder.decode())
        .map_err(|_| IngestError::InvalidMedia)?;
    if raw.len() != required {
        return Err(IngestError::Integrity);
    }
    let (w, h) = (u32::from(w), u32::from(h));
    match info.pixel_format {
        PixelFormat::L8 => image::GrayImage::from_raw(w, h, raw).map(DynamicImage::ImageLuma8),
        PixelFormat::RGB24 => image::RgbImage::from_raw(w, h, raw).map(DynamicImage::ImageRgb8),
        _ => None,
    }
    .ok_or(IngestError::InvalidMedia)
}

pub(crate) fn import_preview(
    bytes: &[u8],
    dims: (u32, u32),
    minimum: u32,
) -> Result<Option<DynamicImage>, IngestError> {
    if dims.0.max(dims.1) <= 16_384
        && u64::from(dims.0) * u64::from(dims.1) <= large_png::FULL_DECODE_BUDGET / 4
    {
        return Ok(None);
    }
    if !valid_minimum_short_side(minimum) || dims.0.min(dims.1) < minimum {
        return Err(IngestError::InvalidMedia);
    }
    let decoder = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Jpeg)
        .into_decoder()
        .map_err(|_| IngestError::InvalidMedia)?;
    if decoder.dimensions() != dims {
        return Err(IngestError::Integrity);
    }
    if !large_png::oversized(dims, decoder.total_bytes()) {
        return Ok(None);
    }
    drop(decoder);
    render(bytes, dims, 384).map(Some)
}
