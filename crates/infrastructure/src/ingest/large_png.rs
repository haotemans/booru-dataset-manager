//! Strip-decoded previews for static non-interlaced PNG. Keep these pixels
//! separate from all full-resolution edits, source hashes and export paths.
use bdm_domain::{editing::CropRect, ingest::valid_minimum_short_side};
use bdm_ports::IngestError;
use image::{
    DynamicImage, ImageBuffer, ImageDecoder, ImageFormat, ImageReader, Pixel, Rgb, RgbImage, Rgba,
};
use std::{
    io::{BufRead, Cursor, Seek},
    sync::Mutex,
};

pub(crate) const MAX_EDGE: u32 = 32_768;
pub(super) const MAX_PIXELS: u64 = 320_000_000;
pub(crate) const FULL_DECODE_BUDGET: u64 = 256 * 1024 * 1024;
const METADATA_BUDGET: usize = 16 * 1024 * 1024;
pub(super) static LARGE_PREVIEW: Mutex<()> = Mutex::new(());

pub(crate) fn oversized((w, h): (u32, u32), decoded_bytes: u64) -> bool {
    w.max(h) > 16_384 || decoded_bytes > FULL_DECODE_BUDGET
}

pub(crate) fn full((width, height): (u32, u32)) -> CropRect {
    CropRect {
        x: 0,
        y: 0,
        width,
        height,
    }
}

// A single row of premultiplied box sums. Unlike nearest sampling, thin
// marks are not skipped and hidden colors in transparent pixels cannot bleed.
#[derive(Default, Clone, Copy)]
struct Sum {
    rgba: [u64; 4],
    count: u64,
}
impl Sum {
    fn add(&mut self, samples: &[u8], channels: usize) {
        self.count += (samples.len() / channels) as u64;
        for s in samples.chunks_exact(channels) {
            let [r, g, b, a] = match s {
                [y] => [*y, *y, *y, 255],
                [y, a] => [*y, *y, *y, *a],
                [r, g, b] => [*r, *g, *b, 255],
                [r, g, b, a] => [*r, *g, *b, *a],
                _ => unreachable!("PNG channel count checked before iteration"),
            };
            let alpha = u64::from(a);
            self.rgba[0] += u64::from(r) * alpha;
            self.rgba[1] += u64::from(g) * alpha;
            self.rgba[2] += u64::from(b) * alpha;
            self.rgba[3] += alpha;
        }
    }
    fn color(self) -> Rgba<u8> {
        let [r, g, b, a] = self.rgba;
        let channel = |c: u64| ((c + a / 2) / a.max(1)) as u8;
        Rgba([
            channel(r),
            channel(g),
            channel(b),
            ((a + self.count / 2) / self.count) as u8,
        ])
    }
}

/// Always validate the entire stream, even when only a tile is requested.
/// This is bounded sequential decoding, not random access to compressed pixels.
pub(crate) fn render<R: BufRead + Seek>(
    input: R,
    dims: (u32, u32),
    rect: CropRect,
    edge: u32,
    require_opaque: bool,
) -> Result<DynamicImage, IngestError> {
    if !rect.valid(dims) || dims.0.max(dims.1) > MAX_EDGE || !(1..=2048).contains(&edge) {
        return Err(IngestError::InvalidMedia);
    }
    let longest = rect.width.max(rect.height);
    let fit = |v: u32| ((v * edge.min(longest) + longest / 2) / longest).max(1);
    render_rows(
        input,
        dims,
        rect,
        (fit(rect.width), fit(rect.height)),
        require_opaque,
        |p| p,
    )
    .map(DynamicImage::ImageRgba8)
}

/// The caller has checked that the file is a plain RGB8 PNG. Decode every
/// source row and validate the trailer, but only own a master-size RGB image.
pub(super) fn training_rgb(
    bytes: &[u8],
    dims: (u32, u32),
    out: [u32; 2],
) -> Result<RgbImage, IngestError> {
    if u64::from(out[0]) * u64::from(out[1]) > bdm_domain::training::MASTER_PIXEL_BUDGET {
        return Err(IngestError::InvalidMedia);
    }
    render_rows(
        Cursor::new(bytes),
        dims,
        full(dims),
        (out[0], out[1]),
        true,
        |p| Rgb([p[0], p[1], p[2]]),
    )
}

fn render_rows<R: BufRead + Seek, P: Pixel<Subpixel = u8> + 'static>(
    input: R,
    dims: (u32, u32),
    rect: CropRect,
    out: (u32, u32),
    require_opaque: bool,
    convert: impl Fn(Rgba<u8>) -> P,
) -> Result<ImageBuffer<P, Vec<u8>>, IngestError> {
    let (width, height) = dims;
    let (w, h) = out;
    if !rect.valid(dims)
        || width.max(height) > MAX_EDGE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
        || w == 0
        || h == 0
        || w > rect.width
        || h > rect.height
    {
        return Err(IngestError::InvalidMedia);
    }
    let _permit = LARGE_PREVIEW.lock().map_err(|_| IngestError::Storage)?;
    let mut decoder = png::Decoder::new_with_limits(
        input,
        png::Limits {
            bytes: METADATA_BUDGET,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|_| IngestError::InvalidMedia)?;
    let info = reader.info();
    let (color, bits) = reader.output_color_type();
    let channels = color.samples();
    // Do not infer opacity by dropping low-order alpha bits.
    let loses_alpha = info.bit_depth == png::BitDepth::Sixteen && matches!(channels, 2 | 4);
    if (info.width, info.height) != dims
        || info.interlaced
        || info.animation_control.is_some()
        || info.frame_control.is_some()
        || bits != png::BitDepth::Eight
        || color == png::ColorType::Indexed
        || !(1..=4).contains(&channels)
        || (require_opaque && loses_alpha)
    {
        return Err(IngestError::InvalidMedia);
    }
    let mut image = ImageBuffer::<P, Vec<u8>>::new(w, h);
    let mut sums = vec![Sum::default(); w as usize];
    let bounds: Vec<usize> = (0..=w)
        .map(|i| (rect.x + i * rect.width / w) as usize * channels)
        .collect();
    let mut dy = 0;
    for y in 0..height {
        let row = reader
            .next_row()
            .map_err(|_| IngestError::InvalidMedia)?
            .ok_or(IngestError::InvalidMedia)?;
        let bytes = row.data();
        if bytes.len() != width as usize * channels
            || (require_opaque
                && matches!(channels, 2 | 4)
                && bytes[channels - 1..]
                    .iter()
                    .step_by(channels)
                    .any(|&a| a != 255))
        {
            return Err(IngestError::InvalidMedia);
        }
        if y < rect.y || y >= rect.y + rect.height {
            continue;
        }
        for (sum, x) in sums.iter_mut().zip(bounds.windows(2)) {
            sum.add(&bytes[x[0]..x[1]], channels);
        }
        if y + 1 == rect.y + (dy + 1) * rect.height / h {
            for (x, sum) in sums.iter_mut().enumerate() {
                image.put_pixel(x as u32, dy, convert(std::mem::take(sum).color()));
            }
            dy += 1;
        }
    }
    if dy != h
        || reader
            .next_row()
            .map_err(|_| IngestError::InvalidMedia)?
            .is_some()
    {
        return Err(IngestError::InvalidMedia);
    }
    reader.finish().map_err(|_| IngestError::InvalidMedia)?;
    Ok(image)
}

/// Input bytes are already subject to the ingest cap. Small images still use
/// the regular decoder and transparency policy, including interlaced PNG.
pub(crate) fn import_preview(
    bytes: &[u8],
    dims: (u32, u32),
    minimum: u32,
    flatten: bool,
) -> Result<Option<DynamicImage>, IngestError> {
    if dims.0.max(dims.1) <= 16_384
        && u64::from(dims.0) * u64::from(dims.1) <= FULL_DECODE_BUDGET / 8
    {
        return Ok(None);
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some(METADATA_BUDGET as u64);
    reader.limits(limits);
    let decoder = reader
        .into_decoder()
        .map_err(|_| IngestError::InvalidMedia)?;
    if decoder.dimensions() != dims
        || !valid_minimum_short_side(minimum)
        || dims.0.min(dims.1) < minimum
    {
        return Err(IngestError::InvalidMedia);
    }
    if !oversized(dims, decoder.total_bytes()) {
        return Ok(None);
    }
    drop(decoder);
    render(Cursor::new(bytes), dims, full(dims), 384, flatten).map(Some)
}

/// Preserve native channel values (even RGB under zero alpha). Unlike a view,
/// a crop must never be made by scaling an existing thumbnail or dropping bits.
pub(crate) fn native_crop(
    path: &std::path::Path,
    dims: (u32, u32),
    rect: CropRect,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Option<DynamicImage>, IngestError> {
    use super::storage;
    use image::ImageBuffer;
    use std::sync::atomic::Ordering;

    let (width, height) = dims;
    let pixels = u64::from(width) * u64::from(height);
    if !rect.valid(dims) || width.max(height) > MAX_EDGE || pixels > MAX_PIXELS {
        return Err(IngestError::InvalidMedia);
    }
    if width.max(height) <= 16_384 && pixels <= FULL_DECODE_BUDGET / 8 {
        return Ok(None);
    }
    let _permit = LARGE_PREVIEW.lock().map_err(|_| IngestError::Storage)?;
    let input = std::io::BufReader::new(storage(std::fs::File::open(path))?);
    let mut decoder = png::Decoder::new_with_limits(
        input,
        png::Limits {
            bytes: METADATA_BUDGET,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(|_| IngestError::InvalidMedia)?;
    let info = reader.info();
    if (info.width, info.height) != dims {
        return Err(IngestError::Integrity);
    }
    let (color, bits) = reader.output_color_type();
    let channels = color.samples();
    let bytes = pixels * channels as u64 * if bits == png::BitDepth::Sixteen { 2 } else { 1 };
    if !oversized(dims, bytes) {
        return Ok(None);
    }
    let (w, h) = (rect.width, rect.height);
    let size = u64::from(w) * u64::from(h) * channels as u64;
    // The existing apply transaction must still be able to reload, encode and
    // verify the result. A large source does not justify an unbounded result.
    if size > FULL_DECODE_BUDGET
        || info.interlaced
        || info.animation_control.is_some()
        || info.frame_control.is_some()
        || bits != png::BitDepth::Eight
        || color == png::ColorType::Indexed
    {
        return Err(IngestError::InvalidMedia);
    }
    let mut raw = Vec::with_capacity(size as usize);
    let start = rect.x as usize * channels;
    let end = start + w as usize * channels;
    for y in 0..height {
        if cancel.load(Ordering::Relaxed) {
            return Err(IngestError::Cancelled);
        }
        let row = reader
            .next_row()
            .map_err(|_| IngestError::InvalidMedia)?
            .ok_or(IngestError::InvalidMedia)?;
        if row.data().len() != width as usize * channels {
            return Err(IngestError::InvalidMedia);
        }
        if y >= rect.y && y < rect.y + h {
            raw.extend_from_slice(&row.data()[start..end]);
        }
    }
    if reader
        .next_row()
        .map_err(|_| IngestError::InvalidMedia)?
        .is_some()
    {
        return Err(IngestError::InvalidMedia);
    }
    reader.finish().map_err(|_| IngestError::InvalidMedia)?;
    let crop = match channels {
        1 => ImageBuffer::from_raw(w, h, raw).map(DynamicImage::ImageLuma8),
        2 => ImageBuffer::from_raw(w, h, raw).map(DynamicImage::ImageLumaA8),
        3 => ImageBuffer::from_raw(w, h, raw).map(DynamicImage::ImageRgb8),
        4 => ImageBuffer::from_raw(w, h, raw).map(DynamicImage::ImageRgba8),
        _ => None,
    };
    crop.ok_or(IngestError::InvalidMedia).map(Some)
}
