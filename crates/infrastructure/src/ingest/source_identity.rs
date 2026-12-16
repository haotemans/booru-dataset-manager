//! The v7 primary key names a provider item, not the stored bytes. Never
//! silently rebind it to a different media row during promotion or recovery.
use super::{storage, IngestError, MediaId, SourcePost, SqliteCatalog, StoredMedia};
use bdm_domain::sources::{SourceItemKey, SourceProvider};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn checked_post(
    provider: &str,
    post_id: i64,
    json: &str,
) -> Result<(SourceItemKey, SourcePost), IngestError> {
    let post: SourcePost = serde_json::from_str(json).map_err(|_| IngestError::Integrity)?;
    let key = post.source_key().ok_or(IngestError::Integrity)?;
    if key.provider().key() != provider || key.post_id() != post_id {
        return Err(IngestError::Integrity);
    }
    Ok((key, post))
}

pub(super) fn lookup(
    db: &Connection,
    key: SourceItemKey,
) -> Result<Option<(MediaId, SourcePost)>, IngestError> {
    let row: Option<(i64, String)> = storage(
        db.query_row(
            "SELECT media_id,metadata FROM media_sources WHERE provider=?1 AND post_id=?2",
            params![key.provider().key(), key.post_id()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional(),
    )?;
    let Some((id, json)) = row else {
        return Ok(None);
    };
    if id <= 0 {
        return Err(IngestError::Integrity);
    }
    let (_, post) = checked_post(key.provider().key(), key.post_id(), &json)?;
    Ok(Some((MediaId(id), post)))
}

impl SqliteCatalog {
    /// Read-only lookup: unlike has_source, never adds collection links.
    pub fn source_binding(
        &self,
        key: SourceItemKey,
    ) -> Result<Option<(MediaId, SourcePost)>, IngestError> {
        lookup(&self.connection, key)
    }

    /// Read the current media and *all* source bindings at one SQLite snapshot.
    /// Strict for external use: unlike a local lookup, no inferred provider or
    /// opaque page may stand in for a reviewable origin. This is not a license.
    pub(crate) fn verified_origin_snapshot(
        &self,
        media: &StoredMedia,
    ) -> Result<(Vec<SourceItemKey>, [u8; 32]), IngestError> {
        const MAX_ORIGINS: usize = 256;
        const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;
        // SourcePost defaults pre-v6 records to Danbooru for local browsing.
        // A provenance review instead requires an explicit provider.
        #[derive(serde::Deserialize)]
        struct Origin {
            provider: SourceProvider,
        }
        let primary = media.post.source_key().ok_or(IngestError::Integrity)?;
        let tx = storage(self.connection.unchecked_transaction())?;
        if media.id <= 0
            || media.post.md5.len() != 32
            || !media.post.md5.bytes().all(|b| b.is_ascii_hexdigit())
            || self.media_by_id(media.id)?.as_ref() != Some(media)
        {
            return Err(IngestError::Integrity);
        }
        let mut origins = BTreeMap::new();
        {
            // Read one row at a time. Reject over-limit data rather than
            // presenting a partial list or copying arbitrary text to the host.
            let mut stmt = storage(tx.prepare(
                "SELECT s.provider,s.post_id,s.metadata FROM media_sources s
                 JOIN media m ON m.id=s.media_id WHERE m.id=?1 AND m.md5=?2 LIMIT ?3",
            ))?;
            let mut rows = storage(stmt.query(params![media.id, media.post.md5, MAX_ORIGINS + 1]))?;
            let mut remaining = MAX_TOTAL_BYTES;
            while let Some(row) = storage(rows.next())? {
                if origins.len() >= MAX_ORIGINS {
                    return Err(IngestError::Integrity);
                }
                let json = storage(storage(row.get_ref(2))?.as_str())?;
                remaining = remaining
                    .checked_sub(json.len())
                    .ok_or(IngestError::Integrity)?;
                let provider = storage(storage(row.get_ref(0))?.as_str())?;
                let origin: Origin =
                    serde_json::from_str(json).map_err(|_| IngestError::Integrity)?;
                let (key, post) = checked_post(provider, storage(row.get(1))?, json)?;
                if origin.provider != key.provider()
                    || key.work_page().is_none()
                    || post.is_deleted
                    || post.md5 != media.post.md5
                    || post.file_size != media.post.file_size
                    || post.image_width != media.post.image_width
                    || post.image_height != media.post.image_height
                    || (key == primary && post != media.post)
                {
                    return Err(IngestError::Integrity);
                }
                // Include fields newer than our typed reader. A metadata refresh
                // must invalidate earlier approval even if all IDs are unchanged.
                if origins.insert(key, Sha256::digest(json)).is_some() {
                    return Err(IngestError::Integrity);
                }
            }
        }
        if !origins.contains_key(&primary) {
            return Err(IngestError::Integrity);
        }
        storage(tx.commit())?;
        // Sort only bounded keys and fixed-size hashes, not the raw metadata.
        let mut revision = Sha256::new();
        for digest in origins.values() {
            revision.update(digest);
        }
        Ok((origins.into_keys().collect(), revision.finalize().into()))
    }
}

pub(super) fn bind(
    tx: &Transaction<'_>,
    media: MediaId,
    post: &SourcePost,
) -> Result<(), IngestError> {
    if post.id == 0 && post.provider == SourceProvider::Danbooru && post.file_url.is_none() {
        // The old local-file sentinel is never a provider identity.
        return Ok(());
    }
    let key = post.source_key().ok_or(IngestError::Integrity)?;
    let inserted = storage(tx.execute(
        "INSERT INTO media_sources(provider,post_id,media_id,metadata) VALUES(?1,?2,?3,?4)
         ON CONFLICT(provider,post_id) DO NOTHING",
        params![
            key.provider().key(),
            key.post_id(),
            media.0,
            storage(serde_json::to_string(post))?
        ],
    ))?;
    if inserted == 0 {
        let (owner, original) = lookup(tx, key)?.ok_or(IngestError::Integrity)?;
        if owner != media || original.md5 != post.md5 {
            return Err(IngestError::Integrity);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_tests::fixture;
    use bdm_domain::media::BlobId;
    use bdm_ports::IngestRepository;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn provider_and_page_keys_survive_reopen_without_duplicating_identical_files() {
        let mut f = fixture();
        let root = f.directory.path().join("library");
        let cancel = AtomicBool::new(false);
        let keys = [
            SourceItemKey::pixiv_page(123, 0).unwrap(),
            SourceItemKey::pixiv_page(123, 1).unwrap(),
            SourceItemKey::pixiv_page(123, 2).unwrap(),
            SourceItemKey::from_post_id(SourceProvider::Danbooru, 1_230_000).unwrap(),
            SourceItemKey::from_post_id(SourceProvider::Gelbooru, 1_230_000).unwrap(),
        ];
        for (i, key) in keys.iter().enumerate() {
            let mut post = f.post.clone();
            post.id = key.post_id();
            post.provider = key.provider();
            post.tag_string.push_str(&format!(" test_{i}"));
            if post.provider == SourceProvider::Pixiv {
                post.file_size = 0;
                post.md5.clear();
            }
            assert_eq!(
                f.repo
                    .import(&post, &root, f.collection, 800, &cancel, &f.provider)
                    .unwrap(),
                i == 0
            );
        }
        drop(f.repo);
        let mut repo = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
        let media = repo.list_media().unwrap();
        assert_eq!(media.len(), 1);
        assert_eq!(
            std::fs::read_dir(root.join("originals")).unwrap().count(),
            1
        );
        assert_eq!(media[0].post.source_key(), Some(keys[0]));
        let mut ordered = keys;
        ordered.sort();
        let snapshot = repo.verified_origin_snapshot(&media[0]).unwrap();
        assert_eq!(snapshot.0, ordered);
        let blob =
            BlobId::from_sha256_hex(&media[0].sha256, f.provider.bytes.len() as u64).unwrap();
        assert_eq!(media[0].source_blob_id(), Some(blob));
        for (i, key) in keys.iter().enumerate() {
            let (id, post) = repo.source_binding(*key).unwrap().unwrap();
            assert_eq!(id, MediaId(media[0].id));
            assert_eq!(post.source_key(), Some(*key));
            assert!(post.tag_string.ends_with(&format!(" test_{i}")));
            assert!(!repo
                .import(&post, &root, f.collection, 800, &cancel, &f.provider)
                .unwrap());
        }
        assert_eq!(f.provider.calls.get(), 5);
        assert_eq!(repo.verified_origin_snapshot(&media[0]).unwrap(), snapshot);
        assert!(repo
            .source_binding(SourceItemKey::pixiv_page(123, 3).unwrap())
            .unwrap()
            .is_none());
    }

    #[test]
    fn stale_promotion_rolls_back_without_rebinding_or_replacing_primary_metadata() {
        let mut f = fixture();
        let root = f.directory.path().join("library");
        f.repo
            .import(
                &f.post,
                &root,
                f.collection,
                800,
                &AtomicBool::new(false),
                &f.provider,
            )
            .unwrap();
        let original = f.repo.list_media().unwrap().remove(0);
        // A newly staged media row racing a different source owner.
        let mut other = original.clone();
        other.id = 0;
        other.post.md5 = "ab".repeat(16);
        assert_eq!(
            f.repo.commit_media(&other, None, None),
            Err(IngestError::Integrity)
        );
        // A newly staged media row racing the same MD5.
        other.post.md5.clone_from(&original.post.md5);
        other.post.tag_string = "must_not_overwrite".to_owned();
        assert_eq!(
            f.repo.commit_media(&other, None, None),
            Err(IngestError::Integrity)
        );
        assert_eq!(f.repo.list_media().unwrap(), vec![original.clone()]);
        let key = f.post.source_key().unwrap();
        assert_eq!(
            f.repo.source_binding(key).unwrap(),
            Some((MediaId(original.id), original.post))
        );
    }

    #[test]
    fn invalid_or_inconsistent_provider_identity_never_triggers_a_transfer() {
        let mut f = fixture();
        let root = f.directory.path().join("library");
        let cancel = AtomicBool::new(false);
        let mut invalid = f.post.clone();
        invalid.id = 0;
        assert!(invalid.source_key().is_none());
        assert_eq!(
            f.repo
                .import(&invalid, &root, f.collection, 800, &cancel, &f.provider),
            Err(IngestError::InvalidMedia)
        );
        assert_eq!(f.provider.calls.get(), 0);
        f.repo
            .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
            .unwrap();
        let media = f.repo.list_media().unwrap().remove(0);
        assert!(f.repo.verified_origin_snapshot(&media).is_ok());
        f.repo
            .connection
            .execute(
                "UPDATE media_sources SET metadata=json_set(metadata,'$.provider','gelbooru')",
                [],
            )
            .unwrap();
        assert_eq!(
            f.repo
                .import(&f.post, &root, f.collection, 800, &cancel, &f.provider),
            Err(IngestError::Integrity)
        );
        assert_eq!(f.provider.calls.get(), 1);
        assert_eq!(
            f.repo.verified_origin_snapshot(&media),
            Err(IngestError::Integrity)
        );
    }

    #[test]
    fn legacy_defaults_are_for_local_lookup_only() {
        let mut f = fixture();
        f.repo
            .import(
                &f.post,
                &f.directory.path().join("library"),
                f.collection,
                800,
                &AtomicBool::new(false),
                &f.provider,
            )
            .unwrap();
        let media = f.repo.list_media().unwrap().remove(0);
        let key = media.post.source_key().unwrap();
        f.repo.connection.execute(
            "UPDATE media_sources SET metadata=json_remove(metadata,'$.provider') WHERE media_id=?1",
            [media.id],
        ).unwrap();
        assert_eq!(
            f.repo.source_binding(key).unwrap(),
            Some((MediaId(media.id), media.post.clone()))
        );
        assert_eq!(
            f.repo.verified_origin_snapshot(&media),
            Err(IngestError::Integrity)
        );
        assert_eq!(f.repo.media_by_id(media.id).unwrap(), Some(media));
    }

    #[test]
    fn editing_preserves_media_and_source_identity_but_a_discarded_original_is_unknown() {
        use bdm_domain::editing::CropRect;
        let mut f = fixture();
        let root = f.directory.path().join("library");
        let cancel = AtomicBool::new(false);
        f.repo
            .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
            .unwrap();
        let original = f.repo.list_media().unwrap().remove(0);
        let blob = original.source_blob_id().unwrap();
        let preview = crate::editing::crop_preview(
            &original,
            CropRect {
                x: 10,
                y: 20,
                width: 500,
                height: 400,
            },
            &cancel,
        )
        .unwrap();
        let cropped = f.repo.commit_repair(original.id, &preview).unwrap();
        assert_ne!(cropped.sha256, original.sha256);
        assert_eq!(cropped.source_blob_id(), Some(blob));
        let replaced = f
            .repo
            .commit_current_edit_overwrite(cropped.id, &cropped.sha256)
            .unwrap();
        assert_eq!(replaced.id, original.id);
        assert_eq!(replaced.source_blob_id(), None);
        assert_eq!(
            f.repo
                .source_binding(f.post.source_key().unwrap())
                .unwrap()
                .unwrap()
                .0,
            MediaId(original.id)
        );
        let mut other = f.post.clone();
        other.provider = SourceProvider::Gelbooru;
        assert_eq!(
            f.repo
                .import(&other, &root, f.collection, 800, &cancel, &f.provider),
            Err(IngestError::Integrity)
        );
        assert!(f
            .repo
            .source_binding(other.source_key().unwrap())
            .unwrap()
            .is_none());
    }
}
