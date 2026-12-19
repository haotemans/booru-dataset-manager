//! The area cap is a storage policy, not a trainer bucket or a longest-edge cap.
//! Never transcode alpha, animation, or an unhandled metadata/color profile.
use super::{storage, IngestError, SourcePost};
use bdm_domain::ingest::{MasterRetention, TrainingMaster};
use bdm_domain::training::master_downscale_projection;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageFormat};
use sha2::{Digest, Sha256};
use std::sync::Mutex;

const QUALITY: u8 = 92;
// Separate CPU/input coverage and output allocation limits. 8192² is
// intentionally admitted; codec work-buffer bounds still apply independently.
const MAX_INPUT_PIXELS: u64 = 64 * 1024 * 1024;
const MAX_EDGE: u32 = 16_384;
const MAX_JPEG_BYTES: usize = 16 << 20;
pub(super) const RESERVE: u64 = (MAX_JPEG_BYTES + (2 << 20)) as u64;
static ENCODE: Mutex<()> = Mutex::new(());
// At most one master operation owns up to the ingest input-byte cap at a time.
// This also covers ordinary (small, passthrough) files under master mode.
static SOURCE_BYTES: Mutex<()> = Mutex::new(());

pub(super) fn source_slot() -> Result<std::sync::MutexGuard<'static, ()>, IngestError> {
    SOURCE_BYTES.lock().map_err(|_| IngestError::Storage)
}

fn unsupported() -> IngestError {
    IngestError::Feedback {
        code: "training_master_unsupported",
        message: "训练母版仅接受预算内无透明、无附加元数据的普通 RGB8 PNG 或基线 JPEG；源文件未改动。请改用保留原件。",
        next: None,
    }
}

fn plain_png(bytes: &[u8]) -> Option<[u32; 2]> {
    let mut rest = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    let mut dims = None;
    let mut data = false;
    while rest.len() >= 12 {
        let count = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        let tail = rest.get(count.checked_add(12)?..)?;
        match &rest[4..8] {
            b"IHDR" if dims.is_none() && count == 13 && rest[16..21] == [8, 2, 0, 0, 0] => {
                dims = Some([
                    u32::from_be_bytes(rest[8..12].try_into().unwrap()),
                    u32::from_be_bytes(rest[12..16].try_into().unwrap()),
                ]);
            }
            b"IDAT" if dims.is_some() => data = true,
            b"IEND" if data && count == 0 && tail.is_empty() => return dims,
            _ => return None,
        }
        rest = tail;
    }
    None
}

// Single interleaved baseline scan only. Accept a plain JFIF marker with no
// thumbnail; APP/COM, trailing frames and other color transforms are excluded.
fn plain_jpeg(bytes: &[u8]) -> Option<[u32; 2]> {
    let mut rest = bytes.strip_prefix(&[0xff, 0xd8])?;
    let mut dims = None;
    let mut jfif = false;
    while rest.len() >= 4 && rest[0] == 0xff {
        let marker = rest[1];
        let len = usize::from(u16::from_be_bytes([rest[2], rest[3]]));
        if len < 2 || rest.len() < 2 + len {
            return None;
        }
        let p = &rest[4..2 + len];
        rest = &rest[2 + len..];
        match marker {
            0xe0 if !jfif
                && dims.is_none()
                && p.len() == 14
                && p.starts_with(b"JFIF\0")
                && p[12..] == [0, 0] =>
            {
                jfif = true;
            }
            0xc0 if dims.is_none() && p.len() == 15 && p[0] == 8 && p[5] == 3 => {
                dims = Some([
                    u32::from(u16::from_be_bytes([p[3], p[4]])),
                    u32::from(u16::from_be_bytes([p[1], p[2]])),
                ]);
            }
            0xdb | 0xc4 | 0xdd => {}
            0xda if dims.is_some() && p.len() == 10 && p[0] == 3 && p[7..] == [0, 63, 0] => {
                let mut i = 0;
                while i < rest.len() {
                    if rest[i] != 0xff {
                        i += 1;
                        continue;
                    }
                    i += 1;
                    while rest.get(i) == Some(&0xff) {
                        i += 1;
                    }
                    match rest.get(i) {
                        Some(0 | 0xd0..=0xd7) => i += 1,
                        Some(0xd9) if i + 1 == rest.len() => return dims,
                        _ => return None,
                    }
                }
                return None;
            }
            _ => return None,
        }
    }
    None
}

pub(super) fn source_dimensions(
    bytes: &[u8],
    format: ImageFormat,
) -> Result<(u32, u32), IngestError> {
    // For the large supported profiles, do not allocate another complete
    // encoded file just to get dimensions from the ImageReader JPEG decoder.
    let plain = match format {
        ImageFormat::Png => plain_png(bytes),
        ImageFormat::Jpeg => plain_jpeg(bytes),
        _ => None,
    };
    match plain {
        Some([w, h]) if w > 0 && h > 0 => Ok((w, h)),
        _ => super::import_dimensions(bytes, format),
    }
}

fn render(
    bytes: &[u8],
    dims: [u32; 2],
    minimum: u32,
    format: ImageFormat,
) -> Result<Option<image::RgbImage>, IngestError> {
    let Some(out) = master_downscale_projection(dims) else {
        return Ok(None);
    };
    if !bdm_domain::ingest::valid_minimum_short_side(minimum)
        || out.into_iter().min().unwrap() < minimum
        || dims.into_iter().max().unwrap() > MAX_EDGE
        || u64::from(dims[0]) * u64::from(dims[1]) > MAX_INPUT_PIXELS
    {
        return Err(unsupported());
    }
    let wh = (dims[0], dims[1]);
    let result = match format {
        ImageFormat::Png if plain_png(bytes) == Some(dims) => {
            super::large_png::training_rgb(bytes, wh, out)
        }
        ImageFormat::Jpeg if plain_jpeg(bytes) == Some(dims) => {
            super::large_jpeg::training_rgb(bytes, wh, out)
        }
        _ => return Err(unsupported()),
    };
    result.map(Some).map_err(|err| {
        if matches!(err, IngestError::InvalidMedia) {
            unsupported()
        } else {
            err
        }
    })
}

pub(super) fn validate_pixels(
    bytes: &[u8],
    dims: [u32; 2],
    minimum: u32,
    format: ImageFormat,
) -> Result<bool, IngestError> {
    match render(bytes, dims, minimum, format) {
        Ok(Some(_)) => Ok(true),
        Ok(None) => Ok(false),
        Err(IngestError::Feedback {
            code: "training_master_unsupported",
            ..
        }) => Err(IngestError::InvalidMedia),
        Err(e) => Err(e),
    }
}

pub(super) fn prepare(
    bytes: &[u8],
    post: &SourcePost,
    minimum: u32,
    retention: MasterRetention,
) -> Result<Option<(Vec<u8>, DynamicImage, TrainingMaster)>, IngestError> {
    let dims = [post.image_width, post.image_height];
    let format = match post.file_ext.as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        _ if master_downscale_projection(dims).is_none() => return Ok(None),
        _ => return Err(unsupported()),
    };
    let _permit = ENCODE.lock().map_err(|_| IngestError::Storage)?;
    let Some(resized) = render(bytes, dims, minimum, format)? else {
        return Ok(None);
    };
    let out = [resized.width(), resized.height()];
    let mut output = Vec::new();
    struct Bounded<'a>(&'a mut Vec<u8>);
    impl std::io::Write for Bounded<'_> {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if buf.len() > MAX_JPEG_BYTES.saturating_sub(self.0.len()) {
                return Err(std::io::Error::other("master limit"));
            }
            self.0.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    JpegEncoder::new_with_quality(Bounded(&mut output), QUALITY)
        .encode_image(&resized)
        .map_err(|_| unsupported())?;
    drop(resized);
    if output.len() >= bytes.len() {
        return Err(IngestError::Feedback {
            code: "training_master_no_savings",
            message: "母版不比原件小，未入库。可改用保留原件。",
            next: None,
        });
    }
    // Validate what will actually be published, not just the resize buffer.
    let (_, actual) = super::decode_static_image(&output, Some(ImageFormat::Jpeg), minimum)?;
    if [actual.width(), actual.height()] != out {
        return Err(IngestError::Integrity);
    }
    let receipt = TrainingMaster {
        version: 1,
        retention,
        source_sha256: format!("{:x}", Sha256::digest(bytes)),
        source_bytes: bytes.len() as u64,
        source_dimensions: dims,
        master_sha256: format!("{:x}", Sha256::digest(&output)),
        master_bytes: output.len() as u64,
        master_dimensions: out,
        jpeg_quality: QUALITY,
    };
    Ok(Some((output, actual, receipt)))
}

pub(super) fn verify_current(media: &super::StoredMedia) -> Result<(), IngestError> {
    let r = media
        .training_master
        .as_ref()
        .ok_or(IngestError::Integrity)?;
    if !r.valid_for(media) || media.edit.is_some() || !super::present_local_input(&media.path)? {
        return Err(IngestError::Integrity);
    }
    let mut file = storage(std::fs::File::open(&media.path))?;
    let mut digest = Sha256::new();
    if storage(std::io::copy(&mut file, &mut digest))? != r.master_bytes
        || format!("{:x}", digest.finalize()) != r.master_sha256
    {
        return Err(IngestError::Integrity);
    }
    Ok(())
}

impl super::SqliteCatalog {
    /// A checksum recorded in SQLite alone is not proof of a healthy master.
    /// Check both identities, current managed bytes and the immutable source binding.
    pub(super) fn reuse_training_master(
        &mut self,
        root: &std::path::Path,
        post: &SourcePost,
        bytes: &[u8],
        collection: i64,
    ) -> Result<Option<super::StoredMedia>, IngestError> {
        use rusqlite::OptionalExtension;
        let lock = self.media_lock.clone();
        let _hold = lock.lock().map_err(|_| IngestError::Storage)?;
        let id: Option<i64> = storage(
            self.connection
                .query_row("SELECT id FROM media WHERE md5=?1", [&post.md5], |r| {
                    r.get(0)
                })
                .optional(),
        )?;
        let Some(id) = id else {
            return Ok(None);
        };
        crate::agent::recycle::require_active(&self.connection, id)?;
        let m = self.media_by_id(id)?.ok_or(IngestError::Integrity)?;
        let sha = format!("{:x}", Sha256::digest(bytes));
        if m.post.file_size != bytes.len() as u64
            || m.post.image_width != post.image_width
            || m.post.image_height != post.image_height
            || m.post.file_ext != post.file_ext
        {
            return Err(IngestError::Integrity);
        }
        if m.training_master.is_some() {
            let expected = root.join("originals").join(&post.md5);
            if m.path != expected.join("original.jpg")
                || !super::publication::present(&root.join("originals"), true)?
                || !super::publication::present(&expected, true)?
                || m.source_sha256 != sha
            {
                return Err(IngestError::Integrity);
            }
            verify_current(&m)?;
        } else {
            // Never "upgrade" an existing managed original to a lossy master.
            // Verify the full archive, then attach it without even invoking the encoder.
            super::local_preflight::verify_reuse(self, root, &m, bytes, &sha, &post.md5)?;
        }
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        if storage(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=?1)",
            [id],
            |r| r.get::<_, bool>(0),
        ))? {
            return Err(IngestError::Integrity);
        }
        if post.id != 0 {
            super::source_identity::bind(&tx, super::MediaId(id), post)?;
        }
        storage(tx.execute(
            "INSERT OR IGNORE INTO collection_media VALUES(?1,?2)",
            rusqlite::params![collection, id],
        ))?;
        storage(tx.commit())?;
        self.media_by_id(id)
    }
}

pub(super) fn matches_training_master(
    media: &super::StoredMedia,
    root: &std::path::Path,
    digest: &str,
    md5: &str,
    dims: [u32; 2],
    bytes: usize,
) -> bool {
    let originals = root.join("originals");
    let expected = originals.join(md5);
    media.path == expected.join("original.jpg")
        && super::publication::present(&originals, true).unwrap_or(false)
        && super::publication::present(&expected, true).unwrap_or(false)
        && media.source_sha256 == digest
        && [media.post.image_width, media.post.image_height] == dims
        && media.post.file_size == bytes as u64
        && verify_current(media).is_ok()
}

#[cfg(test)]
mod tests;
