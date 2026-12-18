//! Local, opt-in preview of a possible PNG training master. There is no
//! ingest, filesystem-promotion, source cleanup or database path here.
mod staging;
use super::large_png::{LARGE_PREVIEW, MAX_EDGE};
use crate::volume_budget::{reserve_files, VolumeLease};
use bdm_domain::training::master_downscale_projection;
use png::{BitDepth, ColorType};
use sha2::{Digest, Sha256};
pub use staging::ProjectionStaging;
use staging::{reservation, CappedWriter};
use std::path::Path;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Cursor, Read, Seek, Write},
};
use thiserror::Error;

const MAX_SOURCE_BYTES: u64 = 64 << 20;
const MAX_SOURCE_PIXELS: u64 = 40_000_000;
const DECODER_MEMORY: usize = 4 << 20;

#[derive(Debug, Error)]
pub enum PreviewError {
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    #[error("PNG exceeds the preview budget")]
    Limit,
    #[error("invalid or truncated PNG")]
    Invalid,
    #[error("temporary projection did not verify")]
    Verification,
    #[error("preview decoder is unavailable")]
    Unavailable,
    #[error("PNG output: {0}")]
    Encoding(#[from] png::EncodingError),
    #[error("preview I/O: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug)]
pub struct Source {
    pub sha256: String,
    pub dimensions: [u32; 2],
    pub bytes: u64,
}

#[derive(Debug)]
pub struct Candidate {
    pub sha256: String,
    pub dimensions: [u32; 2],
    pub bytes: u64,
    pub pixel_sha256: String,
}

#[derive(Debug)]
pub struct Preview {
    pub source: Source,
    /// None means the fully decoded original was already within the pixel budget.
    pub candidate: Option<Candidate>,
}

// Restrict the pilot before decoding. A decoder can otherwise ignore metadata
// after IDAT or implicitly expand a palette. Never silently drop color/EXIF,
// animation, text, transparency-key or unknown/private chunks.
fn inspect(bytes: &[u8]) -> Result<([u32; 2], ColorType), PreviewError> {
    let mut rest = bytes
        .strip_prefix(b"\x89PNG\r\n\x1a\n")
        .ok_or(PreviewError::Invalid)?;
    let mut source = None;
    let mut saw_idat = false;
    loop {
        let header = rest.get(..8).ok_or(PreviewError::Invalid)?;
        let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let end = len.checked_add(12).ok_or(PreviewError::Invalid)?;
        let tail = rest.get(end..).ok_or(PreviewError::Invalid)?;
        match &header[4..] {
            b"IHDR" if source.is_none() && len == 13 => {
                let h = &rest[8..21];
                let w = u32::from_be_bytes(h[0..4].try_into().unwrap());
                let height = u32::from_be_bytes(h[4..8].try_into().unwrap());
                if w.min(height) == 0 {
                    return Err(PreviewError::Invalid);
                }
                if w.max(height) > MAX_EDGE || u64::from(w) * u64::from(height) > MAX_SOURCE_PIXELS
                {
                    return Err(PreviewError::Limit);
                }
                let color = match h[9] {
                    2 => ColorType::Rgb,
                    6 => ColorType::Rgba,
                    _ => return Err(PreviewError::Unsupported("only truecolor RGB/RGBA PNG")),
                };
                if h[8] != 8 || h[10..] != [0, 0, 0] {
                    return Err(PreviewError::Unsupported("only non-interlaced 8-bit PNG"));
                }
                source = Some(([w, height], color));
            }
            b"IDAT" if source.is_some() => saw_idat = true,
            b"IEND" if saw_idat && len == 0 && tail.is_empty() => {
                return source.ok_or(PreviewError::Invalid)
            }
            b"IHDR" | b"IDAT" | b"IEND" => return Err(PreviewError::Invalid),
            _ => {
                return Err(PreviewError::Unsupported(
                    "metadata, animation or extra PNG chunks",
                ))
            }
        }
        rest = tail;
    }
}

fn decoder<R: BufRead + Seek>(input: R) -> Result<png::Reader<R>, PreviewError> {
    let mut decoder = png::Decoder::new_with_limits(
        input,
        png::Limits {
            bytes: DECODER_MEMORY,
        },
    );
    decoder.ignore_checksums(false);
    decoder.read_info().map_err(|_| PreviewError::Invalid)
}

fn each_row<R: BufRead + Seek>(
    input: R,
    dims: [u32; 2],
    color: ColorType,
    mut handle: impl FnMut(u32, &[u8]) -> Result<(), PreviewError>,
) -> Result<(), PreviewError> {
    let mut reader = decoder(input)?;
    if (reader.info().width, reader.info().height) != (dims[0], dims[1])
        || reader.output_color_type() != (color, BitDepth::Eight)
    {
        return Err(PreviewError::Invalid);
    }
    for y in 0..dims[1] {
        let row = reader
            .next_row()
            .map_err(|_| PreviewError::Invalid)?
            .ok_or(PreviewError::Invalid)?;
        if row.data().len() != dims[0] as usize * color.samples() {
            return Err(PreviewError::Invalid);
        }
        handle(y, row.data())?;
    }
    if reader
        .next_row()
        .map_err(|_| PreviewError::Invalid)?
        .is_some()
    {
        return Err(PreviewError::Invalid);
    }
    reader.finish().map_err(|_| PreviewError::Invalid)
}

// Exact rectangular coverage in integer coordinates, including fractional
// boundaries. Accumulate RGB premultiplied by alpha in untagged sample space.
// No undocumented gamma or ICC assumption. Each output cell's area is W*H
// units; accumulator <= 255² * MAX_SOURCE_PIXELS, safely inside u64.
fn project<W: Write>(
    bytes: &[u8],
    [width, height]: [u32; 2],
    [w, h]: [u32; 2],
    color: ColorType,
    output: W,
) -> Result<[u8; 32], PreviewError> {
    let channels = color.samples();
    let mut encoder = png::Encoder::new(output, w, h);
    encoder.set_color(color);
    encoder.set_depth(BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    let mut png = writer.stream_writer()?;
    let mut pixel_hash = Sha256::new();
    let mut horizontal = vec![[0u64; 4]; w as usize];
    let mut accum = horizontal.clone();
    let mut output = vec![0u8; w as usize * channels];
    let area = u64::from(width) * u64::from(height);
    each_row(Cursor::new(bytes), [width, height], color, |y, row| {
        for (x, dst) in horizontal.iter_mut().enumerate() {
            let left = x as u32 * width;
            let right = left + width;
            let mut sums = [0u64; 4];
            for sx in left / w..right.div_ceil(w) {
                let weight = u64::from(right.min((sx + 1) * w) - left.max(sx * w));
                let start = sx as usize * channels;
                let pixel = &row[start..start + channels];
                let alpha = u64::from(pixel.get(3).copied().unwrap_or(255)) * weight;
                for c in 0..3 {
                    sums[c] += u64::from(pixel[c]) * alpha;
                }
                sums[3] += alpha;
            }
            *dst = sums;
        }
        let mut top = y * h;
        let bottom = top + h;
        while top < bottom {
            let boundary = (top / height + 1) * height;
            let end = bottom.min(boundary);
            let weight = u64::from(end - top);
            for (dst, part) in accum.iter_mut().zip(&horizontal) {
                for i in 0..4 {
                    dst[i] += part[i] * weight;
                }
            }
            if end == boundary {
                for (pixel, vals) in output.chunks_exact_mut(channels).zip(&mut accum) {
                    let [r, g, b, alpha] = std::mem::take(vals);
                    for (v, o) in [r, g, b].into_iter().zip(pixel.iter_mut()) {
                        *o = ((v + alpha / 2) / alpha.max(1)) as u8;
                    }
                    if channels == 4 {
                        pixel[3] = ((alpha + area / 2) / area) as u8;
                    }
                }
                pixel_hash.update(&output);
                png.write_all(&output)?;
            }
            top = end;
        }
        Ok(())
    })?;
    png.finish()?;
    writer.finish()?;
    Ok(pixel_hash.finalize().into())
}

/// Read the caller's dedicated source handle. Temporary output is admitted
/// against the selected staging volume only if downscaling is needed. Verified
/// bytes are borrowed for the callback; no writable/equivalent file handle
/// or source cleanup authority is handed out. A staging capability can only
/// be acquired on Linux with the supported anonymous allocation path.
pub fn with_png_projection(
    source: File,
    staging: &ProjectionStaging,
    consume: impl FnOnce(&mut dyn Read, &Candidate) -> io::Result<()>,
) -> Result<Preview, PreviewError> {
    with_admission(
        source,
        staging,
        |dir, bytes| reserve_files(dir, dir, &[bytes]),
        consume,
    )
}

fn with_admission(
    mut source: File,
    staging: &ProjectionStaging,
    admit: impl FnOnce(&Path, u64) -> io::Result<VolumeLease>,
    consume: impl FnOnce(&mut dyn Read, &Candidate) -> io::Result<()>,
) -> Result<Preview, PreviewError> {
    let _permit = LARGE_PREVIEW
        .lock()
        .map_err(|_| PreviewError::Unavailable)?;
    let meta = source.metadata()?;
    if !meta.is_file() {
        return Err(PreviewError::Unsupported("regular input file required"));
    }
    if meta.len() > MAX_SOURCE_BYTES {
        return Err(PreviewError::Limit);
    }
    source.rewind()?;
    let mut bytes = Vec::with_capacity((meta.len() + 1) as usize);
    source.take(meta.len() + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() {
        return Err(PreviewError::Invalid);
    }
    let (dims, color) = inspect(&bytes)?;
    let original = Source {
        sha256: format!("{:x}", Sha256::digest(&bytes)),
        dimensions: dims,
        bytes: meta.len(),
    };
    let Some(output) = master_downscale_projection(dims) else {
        each_row(Cursor::new(&bytes), dims, color, |_, _| Ok(()))?;
        return Ok(Preview {
            source: original,
            candidate: None,
        });
    };
    let (cap, peak) = reservation(output, color);
    // Declaration order matters: unwind/early return drops the file before the lease.
    let lease = admit(staging.path(), peak)?;
    let mut file = staging.create(&lease)?;
    let expected = project(
        &bytes,
        dims,
        output,
        color,
        CappedWriter::new(&mut file, cap),
    )?;
    drop(bytes);
    file.rewind()?;
    let mut actual = Sha256::new();
    each_row(BufReader::new(&mut file), output, color, |_, row| {
        actual.update(row);
        Ok(())
    })?;
    let actual = actual.finalize();
    if actual.as_slice() != expected {
        return Err(PreviewError::Verification);
    }
    file.rewind()?;
    let mut digest = Sha256::new();
    let count = io::copy(&mut file, &mut digest)?;
    let candidate = Candidate {
        dimensions: output,
        sha256: format!("{:x}", digest.finalize()),
        bytes: count,
        pixel_sha256: format!("{actual:x}"),
    };
    file.rewind()?;
    // The resampler no longer owns memory/CPU resources. Release before calling
    // external code so a callback can safely start a fresh projection.
    lease.check(staging.path())?;
    drop(_permit);
    consume(&mut file, &candidate)?;
    drop(file);
    drop(lease);
    Ok(Preview {
        source: original,
        candidate: Some(candidate),
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
