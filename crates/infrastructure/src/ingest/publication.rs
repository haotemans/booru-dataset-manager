//! Durable hand-off of a *complete* managed directory to the catalog. Never
//! move a user-supplied source here. Both temporary and final directories
//! belong to the same managed library, including for cross-volume inputs.
use super::{storage, validate, IngestError, SqliteCatalog, StoredMedia};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Journal {
    PublishV1 {
        media: StoredMedia,
        staging: String,
        preview_hash: String,
    },
}

enum ReplayRecord {
    Staged {
        media: StoredMedia,
        staging: String,
        preview_hash: String,
    },
    Legacy(StoredMedia),
}

fn unsupported_intent() -> IngestError {
    IngestError::StorageDetails(
        "图库存在当前版本无法确认的导入日志。请保留原日志并使用兼容版本恢复。".into(),
    )
}

// Freeze the bare v7 envelope independently of future StoredMedia fields.
// Missing historical attributes still use the typed reader's old defaults.
const V7_MEDIA_FIELDS: &[&str] = &[
    "id",
    "post",
    "path",
    "thumbnail",
    "sha256",
    "source_sha256",
    "collections",
    "artist_scope",
    "character_override",
    "keep",
    "minimum_short_side",
    "flatten_transparency",
    "edit",
];

fn known_fields(raw: &Value, expected: &Value) -> bool {
    match raw {
        Value::Object(fields) => expected.as_object().is_some_and(|object| {
            fields
                .iter()
                .all(|(key, value)| object.get(key).is_some_and(|v| known_fields(value, v)))
        }),
        // Sets may serialize in a different order or deduplicate scalar
        // members. Ordered structured collections preserve their positions.
        Value::Array(items) if items.iter().any(|v| v.is_object() || v.is_array()) => {
            expected.as_array().is_some_and(|values| {
                values.len() == items.len()
                    && items
                        .iter()
                        .zip(values)
                        .all(|(value, expected)| known_fields(value, expected))
            })
        }
        _ => true,
    }
}

fn check_media_vocabulary(raw: &Value, media: &StoredMedia) -> Result<(), IngestError> {
    if raw.as_object().is_none_or(|fields| {
        fields
            .keys()
            .any(|key| !V7_MEDIA_FIELDS.contains(&key.as_str()))
    }) {
        return Err(unsupported_intent());
    }

    // The typed reader is authoritative for values and duplicate fields.
    // Its serialization supplies the nested vocabulary; add known defaults
    // omitted by skip_serializing_if so explicit historical empties survive.
    let mut known = serde_json::to_value(media).map_err(|_| unsupported_intent())?;
    if known["character_override"].is_null() {
        known["character_override"] = serde_json::json!({});
    }
    for key in ["keep_bases", "drop_bases"] {
        if known["character_override"][key].is_null() {
            known["character_override"][key] = serde_json::json!([]);
        }
    }
    if let Some(edit) = known["edit"].as_object_mut() {
        edit.entry("source_crop").or_insert(Value::Null);
    }
    if !known_fields(raw, &known) {
        return Err(unsupported_intent());
    }
    Ok(())
}

fn decode_replay(md5: &str, token: &str) -> Result<ReplayRecord, IngestError> {
    // This JSON tree is only for vocabulary checks, not semantic decoding.
    // Both typed readers parse the original token so duplicates still fail.
    let raw: Value = serde_json::from_str(token).map_err(|_| unsupported_intent())?;
    if let Ok(Journal::PublishV1 {
        media,
        staging,
        preview_hash,
    }) = serde_json::from_str(token)
    {
        check_media_vocabulary(&raw["PublishV1"]["media"], &media)?;
        if media.post.md5 != md5
            || media.id != 0
            || target_shape(&media).is_err()
            || !staging.strip_prefix(".import-").is_some_and(|suffix| {
                !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
            })
        {
            return Err(unsupported_intent());
        }
        return Ok(ReplayRecord::Staged {
            media,
            staging,
            preview_hash,
        });
    }

    // A partially understood versioned envelope must never fall through
    // as a legacy bare StoredMedia.
    let media: StoredMedia = serde_json::from_str(token).map_err(|_| unsupported_intent())?;
    check_media_vocabulary(&raw, &media)?;
    if media.post.md5 != md5 || target_shape(&media).is_err() {
        return Err(unsupported_intent());
    }
    Ok(ReplayRecord::Legacy(media))
}

pub(super) fn check_intent_shape(md5: &str, token: &str) -> Result<(), IngestError> {
    decode_replay(md5, token).map(|_| ())
}

/// Classify every intent before a batch or a new publish can touch any
/// shared import directories. No file access, replay or cleanup occurs here.
pub(super) fn ensure_supported(conn: &rusqlite::Connection) -> Result<(), IngestError> {
    let mut query = storage(conn.prepare("SELECT md5,metadata FROM import_journal"))?;
    let rows = storage(query.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }))?;
    for row in rows {
        let (md5, token) = storage(row)?;
        decode_replay(&md5, &token)?;
    }
    Ok(())
}

// Reject directory junctions as well as ordinary symlinks. A missing volume
// is not evidence that a pending import can be discarded.
pub(crate) fn present(path: &Path, directory: bool) -> Result<bool, IngestError> {
    let metadata = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        result => storage(result)?,
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(IngestError::Integrity);
        }
    }
    #[cfg(unix)]
    if !directory {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(IngestError::Integrity);
        }
    }
    if (directory && metadata.is_dir()) || (!directory && metadata.is_file()) {
        Ok(true)
    } else {
        Err(IngestError::Integrity)
    }
}

fn hash(path: &Path) -> Result<String, IngestError> {
    if !present(path, false)? {
        return Err(IngestError::Integrity);
    }
    let mut file = storage(fs::File::open(path))?;
    let mut digest = Sha256::new();
    storage(io::copy(&mut file, &mut digest))?;
    Ok(format!("{:x}", digest.finalize()))
}

fn sync_dir(_directory: &Path) -> Result<(), IngestError> {
    #[cfg(unix)]
    storage(fs::File::open(_directory).and_then(|d| d.sync_all()))?;
    Ok(())
}

// POSIX rename can replace an empty directory even if it appeared after
// preflight. Do not fall back to that behavior on an unsupported filesystem.
pub(crate) fn promote(from: &Path, to: &Path) -> Result<(), IngestError> {
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        storage(renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(io::Error::from))
    }
    #[cfg(windows)]
    {
        storage(bdm_windows_fs::rename_directory_noreplace(from, to))
    }
    #[cfg(not(any(
        windows,
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple"
    )))]
    {
        let _ = (from, to);
        Err(IngestError::Storage)
    }
}

fn verify_package(directory: &Path, media: &StoredMedia, preview: &str) -> Result<(), IngestError> {
    let name = media.path.file_name().ok_or(IngestError::Integrity)?;
    let original = directory.join(name);
    let empty = format!("{:x}", Sha256::digest(b""));
    let raw = format!("{:x}", Sha256::digest(media.post.tag_string.as_bytes()));
    let normalized = media.sha256 != media.source_sha256;
    if hash(&original)? != media.sha256
        || hash(&directory.join("preview.png"))? != preview
        || hash(&original.with_extension("raw_tags.txt"))? != raw
        || hash(&original.with_extension("tags.txt"))? != empty
        || hash(&original.with_extension("txt"))? != empty
        || (normalized
            && hash(&directory.join(format!("downloaded-original.{}", media.post.file_ext)))?
                != media.source_sha256)
    {
        return Err(IngestError::Integrity);
    }
    // Unknown extras must not be moved, registered, or removed automatically.
    if storage(fs::read_dir(directory))?.count() != 5 + usize::from(normalized) {
        return Err(IngestError::Integrity);
    }
    Ok(())
}

fn verify_legacy_package(directory: &Path, media: &StoredMedia) -> Result<(), IngestError> {
    if !present(&media.path, false)? || !present(&media.thumbnail, false)? {
        return Err(IngestError::Integrity);
    }
    let bytes = super::read_capped_bytes(&media.path)?;
    if format!("{:x}", Sha256::digest(&bytes)) != media.sha256
        || validate(&bytes, &media.post, media.minimum_short_side).is_err()
    {
        return Err(IngestError::Integrity);
    }
    let archive = directory.join(format!("downloaded-original.{}", media.post.file_ext));
    if media.source_sha256.is_empty() {
        // Old records without a source hash can attest only to an
        // unmodified working file. Never infer that the flattened image
        // is the source, or trust an unverified archive by its name.
        if present(&archive, false)? || format!("{:x}", md5::Md5::digest(&bytes)) != media.post.md5
        {
            return Err(IngestError::Integrity);
        }
    } else if (media.source_sha256 != media.sha256 || present(&archive, false)?)
        && hash(&archive)? != media.source_sha256
    {
        return Err(IngestError::Integrity);
    }
    Ok(())
}

// Lexical checks do not require an online volume. A well-formed record
// on a disconnected volume can be held independently of other packages.
fn target_shape(media: &StoredMedia) -> Result<&Path, IngestError> {
    let directory = media.path.parent().ok_or(IngestError::Integrity)?;
    let originals = directory.parent().ok_or(IngestError::Integrity)?;
    let root = originals.parent().ok_or(IngestError::Integrity)?;
    let md5 = &media.post.md5;
    if !root.is_absolute()
        || md5.len() != 32
        || !md5.bytes().all(|c| c.is_ascii_hexdigit())
        || originals.file_name().is_none_or(|v| v != "originals")
        || directory != originals.join(md5)
        || !matches!(
            media.post.file_ext.as_str(),
            "jpg" | "jpeg" | "png" | "webp"
        )
        || media.path != directory.join(format!("original.{}", media.post.file_ext))
        || media.thumbnail != directory.join("preview.png")
    {
        return Err(IngestError::Integrity);
    }
    Ok(directory)
}

fn target(media: &StoredMedia) -> Result<&Path, IngestError> {
    let directory = target_shape(media)?;
    let originals = directory.parent().ok_or(IngestError::Integrity)?;
    let root = originals.parent().ok_or(IngestError::Integrity)?;
    if !present(root, true)? || !present(originals, true)? {
        return Err(IngestError::Integrity);
    }
    Ok(directory)
}

impl SqliteCatalog {
    // Caller owns the inter-process media lock. The journal only takes
    // ownership once all bytes have been prepared and flushed.
    pub(super) fn publish_import(
        &mut self,
        media: &StoredMedia,
        staging: tempfile::TempDir,
    ) -> Result<(), IngestError> {
        let directory = target(media)?;
        if present(directory, true)? {
            return Err(IngestError::Integrity);
        }
        let stage = staging.path();
        let root = stage.parent().ok_or(IngestError::Integrity)?;
        let name = stage
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or(IngestError::Integrity)?;
        if !present(stage, true)? || directory != root.join("originals").join(&media.post.md5) {
            return Err(IngestError::Integrity);
        }
        let preview_hash = hash(&stage.join("preview.png"))?;
        sync_dir(stage)?;
        sync_dir(root)?;
        let token = storage(serde_json::to_string(&Journal::PublishV1 {
            media: media.clone(),
            staging: name.into(),
            preview_hash,
        }))?;
        storage(self.connection.execute(
            "INSERT INTO import_journal(md5,metadata) VALUES(?1,?2)",
            params![media.post.md5, token],
        ))?;
        // Errors from here on must leave the staged package available to
        // restart; TempDir::drop would otherwise recursively delete it.
        let path = staging.keep();
        self.commit_media(media, Some(&token), Some(&path))
    }

    pub(super) fn replay_import(&mut self, md5: &str, token: &str) -> Result<(), IngestError> {
        match decode_replay(md5, token)? {
            ReplayRecord::Staged {
                media,
                staging,
                preview_hash,
            } => {
                let directory = target(&media)?;
                let root = directory.ancestors().nth(2).ok_or(IngestError::Integrity)?;
                let stage = root.join(staging);
                let from = match (present(&stage, true)?, present(directory, true)?) {
                    (true, false) => Some(stage.as_path()),
                    (false, true) => None,
                    // Both or neither: ambiguous ownership or unavailable storage.
                    _ => return Err(IngestError::Integrity),
                };
                if let Some(stage) = from {
                    verify_package(stage, &media, &preview_hash)?;
                }
                self.commit_media(&media, Some(token), from)
            }
            // Legacy has no staging identity; never guess by enumerating
            // stray .import-* packages.
            ReplayRecord::Legacy(media) => self.commit_media(&media, Some(token), None),
        }
    }
}

/// Only run inside the immediate transaction after the exact journal token
/// has been claimed. If SQL fails after the rename, the rolled back journal
/// points to a complete, verifiable final directory.
pub(super) fn finish(
    media: &StoredMedia,
    staging: Option<&Path>,
    token: &str,
) -> Result<(), IngestError> {
    let directory = target(media)?;
    let originals = directory.parent().ok_or(IngestError::Integrity)?;
    if let Some(stage) = staging {
        if !present(stage, true)? {
            return Err(IngestError::Integrity);
        }
        #[cfg(test)]
        tests::interrupt_at("claimed");
        promote(stage, directory)?;
        #[cfg(test)]
        tests::interrupt_at("promoted");
    }
    if !present(directory, true)? {
        return Err(IngestError::Integrity);
    }
    if let Ok(Journal::PublishV1 { preview_hash, .. }) = serde_json::from_str(token) {
        verify_package(directory, media, &preview_hash)?;
    } else {
        verify_legacy_package(directory, media)?;
    }
    sync_dir(originals)?;
    sync_dir(originals.parent().ok_or(IngestError::Integrity)?)
}

#[cfg(test)]
mod tests;
