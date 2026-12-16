//! Display-only reduced IDCT for oversized 8-bit sequential JPEGs.
//! Progressive frames allocate all original-size coefficient planes even
//! with a reduced output and must be rejected before the first scan.
use super::large_png::{self, LARGE_PREVIEW, MAX_EDGE, MAX_PIXELS};
use bdm_domain::ingest::valid_minimum_short_side;
use bdm_ports::IngestError;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use jpeg_decoder::{CodingProcess, Decoder, PixelFormat};
use std::io::Cursor;

const SCALED_LIMIT: usize = 24 * 1024 * 1024;

pub(crate) fn render(
    bytes: &[u8],
    dims: (u32, u32),
    edge: u32,
) -> Result<DynamicImage, IngestError> {
    if dims.0.min(dims.1) == 0
        || dims.0.max(dims.1) > MAX_EDGE
        || u64::from(dims.0) * u64::from(dims.1) > MAX_PIXELS
        || !(1..=2048).contains(&edge)
        || bytes.len() > 64 * 1024 * 1024
        || !bytes.ends_with(&[0xff, 0xd9])
    {
        return Err(IngestError::InvalidMedia);
    }
    let _permit = LARGE_PREVIEW.lock().map_err(|_| IngestError::Storage)?;
    let mut decoder = Decoder::new(Cursor::new(bytes));
    decoder.set_max_decoding_buffer_size(SCALED_LIMIT);
    decoder.read_info().map_err(|_| IngestError::InvalidMedia)?;
    let info = decoder.info().ok_or(IngestError::InvalidMedia)?;
    if (u32::from(info.width), u32::from(info.height)) != dims
        || info.coding_process != CodingProcess::DctSequential
        || !matches!(info.pixel_format, PixelFormat::RGB24 | PixelFormat::L8)
    {
        return Err(IngestError::InvalidMedia);
    }
    // Decoder.scale chooses the smallest IDCT that meets *either* requested
    // edge. Asking for the same value keeps the longest side above target.
    let (w, h) = decoder
        .scale(edge as u16, edge as u16)
        .map_err(|_| IngestError::InvalidMedia)?;
    let required = usize::from(w)
        .checked_mul(usize::from(h))
        .and_then(|n| n.checked_mul(info.pixel_format.pixel_bytes()))
        .filter(|n| *n <= SCALED_LIMIT)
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
    let scaled = match info.pixel_format {
        PixelFormat::L8 => image::GrayImage::from_raw(w, h, raw).map(DynamicImage::ImageLuma8),
        PixelFormat::RGB24 => image::RgbImage::from_raw(w, h, raw).map(DynamicImage::ImageRgb8),
        _ => None,
    }
    .ok_or(IngestError::InvalidMedia)?;
    let longest = dims.0.max(dims.1);
    let fit = |v: u32| ((v * edge.min(longest) + longest / 2) / longest).max(1);
    let output = (fit(dims.0), fit(dims.1));
    if output.0 > w || output.1 > h {
        return Err(IngestError::Integrity);
    }
    Ok(scaled.thumbnail_exact(output.0, output.1))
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
