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
const MAX_INPUT_PIXELS: u64 = 24_000_000;
const MAX_EDGE: u32 = 16_384;
const MAX_JPEG_BYTES: usize = 16 << 20;
pub(super) const RESERVE: u64 = (MAX_JPEG_BYTES + (2 << 20)) as u64;
static ENCODE: Mutex<()> = Mutex::new(());

fn unsupported() -> IngestError {
    IngestError::Feedback {
        code: "training_master_unsupported",
        message: "训练母版仅接受预算内无透明、无附加元数据的普通 RGB8 PNG 或基线 JPEG；源文件未改动。请改用保留原件。",
        next: None,
    }
}

fn plain_png(bytes: &[u8]) -> bool {
    let Some(mut rest) = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n") else {
        return false;
    };
    let mut header = false;
    let mut data = false;
    while rest.len() >= 12 {
        let count = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        let Some(tail) = count.checked_add(12).and_then(|end| rest.get(end..)) else {
            return false;
        };
        match &rest[4..8] {
            b"IHDR" if !header && count == 13 && rest[16..21] == [8, 2, 0, 0, 0] => header = true,
            b"IDAT" if header => data = true,
            b"IEND" => return data && count == 0 && tail.is_empty(),
            _ => return false,
        }
        rest = tail;
    }
    false
}

// Single baseline scan only. Accept a plain JFIF marker with no thumbnail;
// APP/COM, trailing frames, multi-picture and color transforms are excluded.
fn plain_jpeg(bytes: &[u8]) -> bool {
    let Some(mut rest) = bytes.strip_prefix(&[0xff, 0xd8]) else {
        return false;
    };
    let mut frame = false;
    let mut jfif = false;
    while rest.len() >= 4 && rest[0] == 0xff {
        let marker = rest[1];
        let len = usize::from(u16::from_be_bytes([rest[2], rest[3]]));
        if len < 2 || rest.len() < 2 + len {
            return false;
        }
        let p = &rest[4..2 + len];
        rest = &rest[2 + len..];
        match marker {
            0xe0 if !jfif
                && !frame
                && p.len() == 14
                && p.starts_with(b"JFIF\0")
                && p[12..] == [0, 0] =>
            {
                jfif = true
            }
            0xc0 if !frame && p.len() == 15 && p[0] == 8 && p[5] == 3 => frame = true,
            0xdb | 0xc4 | 0xdd => {}
            0xda if frame => {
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
                        Some(0xd9) => return i + 1 == rest.len(),
                        _ => return false,
                    }
                }
                return false;
            }
            _ => return false,
        }
    }
    false
}

pub(super) fn inspect(bytes: &[u8], dims: [u32; 2]) -> Result<Option<[u32; 2]>, IngestError> {
    let Some(out) = master_downscale_projection(dims) else {
        return Ok(None);
    };
    if dims.into_iter().max().unwrap() > MAX_EDGE
        || u64::from(dims[0]) * u64::from(dims[1]) > MAX_INPUT_PIXELS
        || !(plain_png(bytes) || plain_jpeg(bytes))
    {
        return Err(unsupported());
    }
    Ok(Some(out))
}

pub(super) fn prepare(
    bytes: &[u8],
    post: &SourcePost,
    minimum: u32,
    retention: MasterRetention,
) -> Result<Option<(Vec<u8>, DynamicImage, TrainingMaster)>, IngestError> {
    let dims = [post.image_width, post.image_height];
    let Some(out) = inspect(bytes, dims)? else {
        return Ok(None);
    };
    if out.into_iter().min().unwrap() < minimum {
        return Err(unsupported());
    }
    let _permit = ENCODE.lock().map_err(|_| IngestError::Storage)?;
    let image = super::validate(bytes, post, minimum)?;
    if image.color() != image::ColorType::Rgb8 {
        return Err(unsupported());
    }
    let resized = image.resize_exact(out[0], out[1], image::imageops::FilterType::Triangle);
    drop(image);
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

impl super::SqliteCatalog {
    pub(crate) fn check_training_plan(
        &self,
        plan: &mut super::LocalImportPreview,
        root: &std::path::Path,
        minimum: u32,
    ) -> Result<(), IngestError> {
        use super::LocalDisposition::*;
        for item in &mut plan.items {
            let Some(dims) = item.dimensions else {
                continue;
            };
            if master_downscale_projection(dims).is_none() {
                continue;
            }
            let bytes = super::read_capped_bytes(&item.path)?;
            let digest = format!("{:x}", Sha256::digest(&bytes));
            if item.source_sha256.as_deref() != Some(&digest) {
                return Err(IngestError::Integrity);
            }
            let eligible = inspect(&bytes, dims)
                .ok()
                .flatten()
                .is_some_and(|out| out.into_iter().min().unwrap() >= minimum);
            if !eligible && matches!(item.status, New | BatchDuplicate) {
                item.status = InvalidImage;
            } else if eligible && item.status == UnverifiedOriginal {
                use rusqlite::OptionalExtension;
                let md5 = format!("{:x}", md5::Md5::digest(&bytes));
                let id: Option<i64> = storage(
                    self.connection
                        .query_row("SELECT id FROM media WHERE md5=?1", [&md5], |r| r.get(0))
                        .optional(),
                )?;
                if let Some(id) = id {
                    let m = self.media_by_id(id)?.ok_or(IngestError::Integrity)?;
                    if m.path == root.join("originals").join(&md5).join("original.jpg")
                        && m.source_sha256 == digest
                        && verify_current(&m).is_ok()
                    {
                        item.status = ManagedDuplicate;
                        item.media_id = Some(id);
                    }
                }
            }
        }
        plan.new_count = plan.items.iter().filter(|i| i.status == New).count();
        plan.new_source_bytes = plan
            .items
            .iter()
            .filter(|i| i.status == New)
            .filter_map(|i| i.source_bytes)
            .sum();
        plan.duplicate_count = plan
            .items
            .iter()
            .filter(|i| matches!(i.status, ManagedDuplicate | BatchDuplicate))
            .count();
        plan.blocked_count = plan.items.len() - plan.new_count - plan.duplicate_count;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
