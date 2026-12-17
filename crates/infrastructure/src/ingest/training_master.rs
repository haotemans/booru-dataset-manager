//! Bounded preparation of a single PNG working master in isolated fixture runs.
//! The raw source is never inferred from its resized working pixels.
use super::{storage, IngestError, SourcePost, StoredMedia};
use bdm_domain::ingest::TrainingMaster;
use image::{DynamicImage, GenericImageView, ImageFormat};
use sha2::{Digest, Sha256};
use std::{io::Cursor, path::Path};

pub(super) const METHOD: &str = "png-rgb8-lanczos3-2048-area-v1";
const PIXELS: u64 = 2048 * 2048;
// Original RGB bytes, before allocating the resampler's float scratch.
const MAX_PILOT_DECODED: usize = 96 * 1024 * 1024;
// The vertical pass stores one RGBA32F pixel for each input-x/output-y pair.
const MAX_PILOT_SCRATCH: u64 = 192 * 1024 * 1024;

fn size(width: u32, height: u32) -> Option<[u32; 2]> {
    let count = u64::from(width) * u64::from(height);
    if count <= PIXELS {
        return None;
    }
    let ratio = (PIXELS as f64 / count as f64).sqrt();
    let scale = |v: u32| ((f64::from(v) * ratio).floor() as u32).max(1);
    let output = [scale(width), scale(height)];
    (u64::from(output[0]) * u64::from(output[1]) <= PIXELS).then_some(output)
}

/// Reject all ancillary chunks for the pilot. In particular, converting a
/// tagged pixel array without carrying its color/EXIF interpretation is not safe.
fn simple_png(mut bytes: &[u8]) -> bool {
    let Some(rest) = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n") else {
        return false;
    };
    bytes = rest;
    while let Some(header) = bytes.get(..8) {
        let size = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let Some(tail) = size.checked_add(12).and_then(|n| bytes.get(n..)) else {
            return false;
        };
        match &header[4..8] {
            b"IHDR" | b"IDAT" => bytes = tail,
            b"IEND" => return size == 0 && tail.is_empty(),
            _ => return false,
        }
    }
    false
}

pub(super) struct Prepared {
    pub pixels: DynamicImage,
    pub bytes: Vec<u8>,
    pub record: TrainingMaster,
}

pub(super) fn prepare(
    bytes: &[u8],
    post: &SourcePost,
    decoded: &DynamicImage,
    minimum_short_side: u32,
) -> Result<Option<Prepared>, IngestError> {
    let Some([width, height]) = size(post.image_width, post.image_height) else {
        return Ok(None);
    };
    if width.min(height) < minimum_short_side
        || post.file_ext != "png"
        || decoded.as_rgb8().is_none()
        || decoded.as_bytes().len() > MAX_PILOT_DECODED
        || (u64::from(post.image_width) * u64::from(height) * 16) > MAX_PILOT_SCRATCH
        || !simple_png(bytes)
    {
        return Ok(None);
    }
    // Bound extra buffers to one concurrent resize, and do not re-decode the
    // original. The caller already applied the native pixel/byte/format checks.
    let _permit = super::large_png::LARGE_PREVIEW
        .lock()
        .map_err(|_| IngestError::Storage)?;
    let output = decoded.resize_exact(width, height, image::imageops::FilterType::Lanczos3);
    let mut encoded = Cursor::new(Vec::new());
    storage(output.write_to(&mut encoded, ImageFormat::Png))?;
    let encoded = encoded.into_inner();
    if encoded.len() >= bytes.len() {
        return Ok(None);
    }
    let (format, check) = super::decode_static_image(&encoded, Some(ImageFormat::Png), 1)?;
    if format != ImageFormat::Png
        || check.dimensions() != (width, height)
        || check.as_rgb8() != output.as_rgb8()
    {
        return Err(IngestError::Integrity);
    }
    let record = TrainingMaster {
        dimensions: [width, height],
        sha256: format!("{:x}", Sha256::digest(&encoded)),
        transform: METHOD.into(),
    };
    Ok(Some(Prepared {
        pixels: output,
        bytes: encoded,
        record,
    }))
}

/// Only the original, unedited working master may attest to safe remote reuse.
/// This is not sufficient evidence for a local import to clean its source.
pub(super) fn verify(media: &StoredMedia, path: &Path) -> Result<(), IngestError> {
    let master = media
        .training_master
        .as_ref()
        .ok_or(IngestError::Integrity)?;
    let directory = path.parent().ok_or(IngestError::Integrity)?;
    if !super::publication::present(directory, true)?
        || media.edit.is_some()
        || media.post.file_ext != "png"
        || master.transform != METHOD
        || master.sha256 != media.sha256
        || media.source_sha256 == media.sha256
        || media.source_sha256.len() != 64
        || !media.source_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || size(media.post.image_width, media.post.image_height) != Some(master.dimensions)
        || !super::present_local_input(path)?
    {
        return Err(IngestError::Integrity);
    }
    let data = super::read_capped_bytes(path)?;
    if !super::publication::present(directory, true)?
        || !super::present_local_input(path)?
        || data.len() as u64 >= media.post.file_size
        || format!("{:x}", Sha256::digest(&data)) != master.sha256
        || super::import_dimensions(&data, ImageFormat::Png)?
            != (master.dimensions[0], master.dimensions[1])
    {
        return Err(IngestError::Integrity);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
