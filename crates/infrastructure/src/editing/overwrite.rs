use super::*;
use bdm_ports::CatalogError;

// The metadata change and all bytes needed to finish it commit together.
// Never mutate live files before commit. A failed replay retains its row.
pub(super) fn enqueue(
    tx: &rusqlite::Transaction<'_>,
    previous: &StoredMedia,
    image: Option<&[u8]>,
    thumbnail: &[u8],
) -> Result<(), IngestError> {
    enqueue_bytes(
        tx,
        previous.id,
        &storage(serde_json::to_string(previous))?,
        image,
        thumbnail,
    )
}

fn enqueue_bytes(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    previous: &str,
    image: Option<&[u8]>,
    thumbnail: &[u8],
) -> Result<(), IngestError> {
    storage(tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS overwrite_journal(
            media_id INTEGER PRIMARY KEY REFERENCES media(id),
            previous TEXT NOT NULL, image BLOB, thumbnail BLOB NOT NULL
        );",
    ))?;
    storage(tx.execute(
        "INSERT INTO overwrite_journal(media_id,previous,image,thumbnail) VALUES(?1,?2,?3,?4)",
        params![id, previous, image, thumbnail],
    ))?;
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize)]
struct RestoreV1 {
    restore_previous: StoredMedia,
    discard_archives: bool,
    /// Bytes at the end of the existing image BLOB are the source download.
    source_length: usize,
}

pub(super) fn enqueue_restore(
    tx: &rusqlite::Transaction<'_>,
    previous: &StoredMedia,
    image: &[u8],
    thumbnail: &[u8],
    discard_archives: bool,
    source: Option<&[u8]>,
) -> Result<(), IngestError> {
    let payload = if let Some(source) = source {
        std::borrow::Cow::Owned([image, source].concat())
    } else {
        std::borrow::Cow::Borrowed(image)
    };
    let plan = RestoreV1 {
        restore_previous: previous.clone(),
        discard_archives,
        source_length: source.map_or(0, <[u8]>::len),
    };
    enqueue_bytes(
        tx,
        previous.id,
        &storage(serde_json::to_string(&plan))?,
        Some(&payload),
        thumbnail,
    )
}

// Never replay a legacy conflicting write into a held directory. Keep both
// intents intact for reconciliation without blocking unrelated catalog opens.
const REPLAYABLE: &str = "SELECT o.media_id FROM overwrite_journal o
    WHERE NOT EXISTS(SELECT 1 FROM deletion_journal d WHERE d.media_id=o.media_id)";

impl SqliteCatalog {
    fn has_overwrite_journal(&self) -> Result<bool, IngestError> {
        storage(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master
             WHERE type='table' AND name='overwrite_journal')",
            [],
            |row| row.get(0),
        ))
    }

    /// Caller holds the cross-process media lock. Never follow a link when
    /// checking for recovery data; an unexpected entry is also a conflict.
    pub(crate) fn require_no_pending_edit(&self, media: &StoredMedia) -> Result<(), IngestError> {
        match fs::symlink_metadata(media.path.with_file_name(".repair-journal.json")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return storage(Err(e)),
            Ok(_) => return Err(IngestError::Integrity),
        }
        if self.has_overwrite_journal()?
            && storage(self.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM overwrite_journal WHERE media_id=?1)",
                [media.id],
                |row| row.get::<_, bool>(0),
            ))?
        {
            return Err(IngestError::Integrity);
        }
        Ok(())
    }

    fn pending_overwrites(&self) -> Result<bool, IngestError> {
        if !self.has_overwrite_journal()? {
            return Ok(false);
        }
        storage(
            self.connection
                .query_row(&format!("SELECT EXISTS({REPLAYABLE})"), [], |row| {
                    row.get(0)
                }),
        )
    }

    pub(crate) fn recover_overwrites_on_open(&self, read_only: bool) -> Result<(), CatalogError> {
        if !self
            .pending_overwrites()
            .map_err(|_| CatalogError::Storage)?
        {
            return Ok(());
        }
        if read_only {
            return Err(CatalogError::Storage);
        }
        let _guard = self.media_lock.lock().map_err(|_| CatalogError::Storage)?;
        self.recover_overwrites_locked()
            .map_err(|_| CatalogError::Storage)
    }

    pub(crate) fn recover_overwrites_locked(&self) -> Result<(), IngestError> {
        if !self.pending_overwrites()? {
            return Ok(());
        }
        let ids: Vec<i64> = {
            let mut stmt = storage(self.connection.prepare(REPLAYABLE))?;
            let rows = storage(stmt.query_map([], |row| row.get(0)))?;
            storage(rows.collect::<rusqlite::Result<Vec<_>>>())?
        };
        for id in ids {
            self.finish_overwrite(id)?;
        }
        Ok(())
    }

    pub(super) fn finish_committed_overwrite(&self, id: i64) -> Result<(), IngestError> {
        self.finish_overwrite(id).map_err(|error| {
            IngestError::StorageDetails(format!(
                "图片 {id} 的覆盖已提交，文件处理尚未完成。请解除文件占用并重新打开图库以恢复。{error}"
            ))
        })
    }

    fn finish_overwrite(&self, id: i64) -> Result<(), IngestError> {
        let (json, image, thumbnail): (String, Option<Vec<u8>>, Vec<u8>) =
            storage(self.connection.query_row(
                "SELECT previous,image,thumbnail FROM overwrite_journal WHERE media_id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ))?;
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Intent {
            Restore(RestoreV1),
            Overwrite(StoredMedia),
        }
        let (previous, keep_archives, source_len) = match storage(serde_json::from_str(&json))? {
            Intent::Restore(plan) => (
                plan.restore_previous,
                !plan.discard_archives,
                plan.source_length,
            ),
            Intent::Overwrite(previous) => (previous, false, 0),
        };
        let media = self.media_by_id(id)?.ok_or(IngestError::Integrity)?;
        let directory = media.path.parent().ok_or(IngestError::Storage)?;
        if previous.id != id
            || previous.path.parent() != Some(directory)
            || media.thumbnail.parent() != Some(directory)
            || directory.join(".repair-journal.json").exists()
        {
            return Err(IngestError::Integrity);
        }
        let image = image.as_deref();
        let (image, archive) = if source_len > 0 {
            let bytes = image.ok_or(IngestError::Integrity)?;
            let split = bytes
                .len()
                .checked_sub(source_len)
                .ok_or(IngestError::Integrity)?;
            let (image, archive) = bytes.split_at(split);
            if format!("{:x}", Sha256::digest(archive)) != media.source_sha256 {
                return Err(IngestError::Integrity);
            }
            (Some(image), Some(archive))
        } else {
            (image, None)
        };
        let downloaded_after = archive.map(|_| media.source_sha256.as_str());
        verify_recovery_files(&previous, downloaded_after)?;
        let moved = previous.path != media.path;
        if moved && present(&previous.path, false)? && hash(&previous.path)? != previous.sha256 {
            return Err(IngestError::Integrity);
        }
        if let Some(bytes) = image {
            if format!("{:x}", Sha256::digest(bytes)) != media.sha256 {
                return Err(IngestError::Integrity);
            }
            // Replay may see the old image, the already published result or
            // a vacant target. A different file belongs to neither side.
            let current = if present(&media.path, false)? {
                let digest = hash(&media.path)?;
                if digest != media.sha256 && (moved || digest != previous.sha256) {
                    return Err(IngestError::Integrity);
                }
                Some(digest)
            } else {
                None
            };
            if let Some(archive) = archive {
                let target =
                    directory.join(format!("downloaded-original.{}", previous.post.file_ext));
                if present(&target, false)? {
                    if hash(&target)? != media.source_sha256 {
                        return Err(IngestError::Integrity);
                    }
                } else {
                    publish_new(&target, archive)?;
                }
            }
            match current {
                Some(digest) if digest == media.sha256 => {}
                Some(_) => persist_atomic(directory, &media.path, bytes)?,
                None => publish_new(&media.path, bytes)?,
            }
        }
        if !present(&media.path, false)? || hash(&media.path)? != media.sha256 {
            return Err(IngestError::Integrity);
        }
        persist_atomic(directory, &media.thumbnail, &thumbnail)?;
        if image.is_some() {
            let receipt = directory.join(".png-output.json");
            if media.path.extension().is_some_and(|ext| ext == "png") {
                let data = serde_json::json!({
                    "media_id": id, "path": media.path, "sha256": media.sha256
                });
                persist_atomic(directory, &receipt, &storage(serde_json::to_vec(&data))?)?;
            } else if receipt.is_file() {
                storage(fs::remove_file(receipt))?;
            }
            let mask = directory.join("inpainting-mask.png");
            if mask.is_file() {
                storage(fs::remove_file(mask))?;
            }
            if moved && present(&previous.path, false)? {
                if hash(&previous.path)? != previous.sha256 {
                    return Err(IngestError::Integrity);
                }
                storage(fs::remove_file(&previous.path))?;
            }
        }
        cleanup_after_overwrite(&previous, &media.path, keep_archives, downloaded_after)?;
        storage(
            self.connection
                .execute("DELETE FROM overwrite_journal WHERE media_id=?1", [id]),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_tests::{fixture, Fixture};
    use bdm_ports::IngestRepository;

    fn imported() -> (Fixture, StoredMedia) {
        let mut f = fixture();
        let root = f.directory.path().join("library");
        let cancel = AtomicBool::new(false);
        f.repo
            .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
            .unwrap();
        let media = f.repo.list_media().unwrap().remove(0);
        (f, media)
    }

    #[test]
    fn rejected_transaction_leaves_original_thumbnail_and_archive_unchanged() {
        let (mut f, m) = imported();
        let source = f.directory.path().join("replacement.png");
        image::RgbImage::new(96, 64).save(&source).unwrap();
        let thumb = hash(&m.thumbnail).unwrap();
        let archive = m.path.with_file_name("downloaded-original.png");
        fs::copy(&m.path, &archive).unwrap();
        f.repo
            .connection
            .execute_batch(
                "CREATE TEMP TRIGGER abort_overwrite BEFORE INSERT ON audit_log
                 WHEN NEW.action='media_overwrite' BEGIN SELECT RAISE(ABORT,'stop'); END;",
            )
            .unwrap();
        assert!(f
            .repo
            .overwrite_media_from_file(m.id, &m.sha256, &source, 1, false)
            .is_err());
        let result = f.repo.commit_current_edit_overwrite(m.id, &m.sha256);
        assert!(result.is_err());
        assert_eq!(hash(&m.path).unwrap(), m.sha256);
        assert_eq!(hash(&m.thumbnail).unwrap(), thumb);
        assert_eq!(hash(&archive).unwrap(), m.sha256);
        assert!(!f.repo.pending_overwrites().unwrap());
    }

    #[test]
    fn reopen_replays_interrupted_image_and_thumbnail_without_external_input() {
        for ext in ["png", "jpg"] {
            let (mut f, m) = imported();
            let db = f.directory.path().join("catalog.sqlite3");
            let source = f.directory.path().join(format!("replacement.{ext}"));
            image::RgbImage::new(96, 64).save(&source).unwrap();
            let expected = hash(&source).unwrap();
            let original = fs::read(&m.path).unwrap();
            // Interrupt after the main image is promoted but before thumbnail replacement.
            fs::remove_file(&m.thumbnail).unwrap();
            fs::create_dir(&m.thumbnail).unwrap();
            assert!(f
                .repo
                .overwrite_media_from_file(m.id, &m.sha256, &source, 1, false)
                .is_err());
            assert!(f.repo.pending_overwrites().unwrap());
            drop(f.repo);
            assert!(SqliteCatalog::connect_existing(&db, true).is_err());
            fs::remove_file(source).unwrap();
            fs::remove_dir(&m.thumbnail).unwrap();
            if ext == "png" {
                // Also exercise recovery with the original bytes still in place.
                fs::write(&m.path, original).unwrap();
            }
            let repo = SqliteCatalog::open(&db).unwrap();
            let saved = repo.media_by_id(m.id).unwrap().unwrap();
            assert_eq!(saved.sha256, expected);
            assert_eq!(hash(&saved.path).unwrap(), expected);
            assert!(image::open(&saved.thumbnail).is_ok());
            assert_eq!(m.path.exists(), ext == "png");
            assert!(!repo.pending_overwrites().unwrap());
            drop(repo);
            let reopened = SqliteCatalog::open(&db).unwrap();
            assert!(!reopened.pending_overwrites().unwrap());
            assert_eq!(hash(&saved.path).unwrap(), expected);
        }
    }

    #[test]
    fn committed_edit_replays_cleanup_once_without_duplicate_audit() {
        let (mut f, m) = imported();
        let db = f.directory.path().join("catalog.sqlite3");
        let archive = m.path.with_file_name("downloaded-original.png");
        fs::copy(&m.path, &archive).unwrap();
        fs::remove_file(&m.thumbnail).unwrap();
        fs::create_dir(&m.thumbnail).unwrap();
        let result = f.repo.commit_current_edit_overwrite(m.id, &m.sha256);
        assert!(result.is_err());
        assert!(archive.is_file());
        assert!(f.repo.pending_overwrites().unwrap());
        f.repo
            .connection
            .execute_batch(
                "CREATE TEMP TRIGGER interrupt_cleanup BEFORE DELETE ON overwrite_journal
                 BEGIN SELECT RAISE(ABORT,'stop'); END;",
            )
            .unwrap();
        fs::remove_dir(&m.thumbnail).unwrap();
        assert!(f.repo.recover_repairs().is_err());
        assert!(!archive.exists());
        drop(f.repo);
        let repo = SqliteCatalog::connect_existing(&db, false).unwrap();
        assert!(!repo.pending_overwrites().unwrap());
        assert_eq!(hash(&m.path).unwrap(), m.sha256);
        assert!(image::open(&m.thumbnail).is_ok());
        let sql = "SELECT COUNT(*) FROM audit_log WHERE action='media_overwrite'";
        let count: i64 = repo.connection.query_row(sql, [], |r| r.get(0)).unwrap();
        assert_eq!(count, 1);
    }
}
