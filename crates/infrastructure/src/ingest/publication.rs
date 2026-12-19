//! Durable hand-off of a *complete* managed directory to the catalog. Never
//! move a user-supplied source here. Both temporary and final directories
//! belong to the same managed library, including for cross-volume inputs.
use super::{storage, validate, IngestError, SqliteCatalog, StoredMedia};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path};

#[derive(Serialize, Deserialize)]
enum Journal {
    PublishV1 {
        media: StoredMedia,
        staging: String,
        preview_hash: String,
    },
    PublishMasterV1 {
        media: StoredMedia,
        staging: String,
        preview_hash: String,
    },
}

impl Journal {
    fn parts(self) -> Result<(StoredMedia, String, String), IngestError> {
        match self {
            Self::PublishV1 {
                media,
                staging,
                preview_hash,
            } if media.training_master.is_none() => Ok((media, staging, preview_hash)),
            Self::PublishMasterV1 {
                media,
                staging,
                preview_hash,
            } if media
                .training_master
                .as_ref()
                .is_some_and(|r| r.valid_for(&media))
                && media.edit.is_none() =>
            {
                Ok((media, staging, preview_hash))
            }
            _ => Err(IngestError::Integrity),
        }
    }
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
    let normalized = media.training_master.is_none() && media.sha256 != media.source_sha256;
    if let Some(r) = &media.training_master {
        if !r.valid_for(media)
            || !super::present_local_input(&original)?
            || storage(fs::metadata(&original))?.len() != r.master_bytes
            || storage(image::image_dimensions(&original))?
                != (r.master_dimensions[0], r.master_dimensions[1])
        {
            return Err(IngestError::Integrity);
        }
    }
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

fn target(media: &StoredMedia) -> Result<&Path, IngestError> {
    let directory = media.path.parent().ok_or(IngestError::Integrity)?;
    let originals = directory.parent().ok_or(IngestError::Integrity)?;
    let root = originals.parent().ok_or(IngestError::Integrity)?;
    let md5 = &media.post.md5;
    if !root.is_absolute()
        || !present(root, true)?
        || !present(originals, true)?
        || md5.len() != 32
        || !md5.bytes().all(|c| c.is_ascii_hexdigit())
        || originals.file_name().is_none_or(|v| v != "originals")
        || directory != originals.join(md5)
        || !matches!(
            media.post.file_ext.as_str(),
            "jpg" | "jpeg" | "png" | "webp"
        )
        || media.path
            != directory.join(format!(
                "original.{}",
                if media.training_master.is_some() {
                    "jpg"
                } else {
                    &media.post.file_ext
                }
            ))
        || media.thumbnail != directory.join("preview.png")
    {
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
        let journal = if media.training_master.is_some() {
            Journal::PublishMasterV1 {
                media: media.clone(),
                staging: name.into(),
                preview_hash,
            }
        } else {
            Journal::PublishV1 {
                media: media.clone(),
                staging: name.into(),
                preview_hash,
            }
        };
        let token = storage(serde_json::to_string(&journal))?;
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
        if let Ok(journal) = serde_json::from_str::<Journal>(token) {
            let (media, staging, preview_hash) = journal.parts()?;
            if media.post.md5 != md5
                || media.id != 0
                || !staging.strip_prefix(".import-").is_some_and(|suffix| {
                    !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
                })
            {
                return Err(IngestError::Integrity);
            }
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
            return self.commit_media(&media, Some(token), from);
        }

        // v7 wrote bare StoredMedia with no staging identity. Never guess a
        // source by enumerating stray .import-* directories.
        let media: StoredMedia = storage(serde_json::from_str(token))?;
        if media.post.md5 != md5 || media.training_master.is_some() {
            return Err(IngestError::Integrity);
        }
        self.commit_media(&media, Some(token), None)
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
    if let Ok(journal) = serde_json::from_str::<Journal>(token) {
        let (_, _, preview_hash) = journal.parts()?;
        verify_package(directory, media, &preview_hash)?;
    } else {
        verify_legacy_package(directory, media)?;
    }
    sync_dir(originals)?;
    sync_dir(originals.parent().ok_or(IngestError::Integrity)?)
}

#[cfg(test)]
mod tests;
