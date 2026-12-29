pub(crate) mod large_jpeg;
pub(crate) mod large_png;
pub(crate) mod large_webp;
pub(crate) mod publication;

use crate::catalog::SqliteCatalog;
use bdm_domain::ingest::{valid_minimum_short_side, IngestJob, SourcePost, StoredMedia};
use bdm_domain::media::{BlobId, MediaId};
use bdm_ports::{IngestError, IngestRepository, MediaProvider};
use image::ImageReader;
use md5::Md5;
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufReader, Cursor, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

/// Distinct from a successful import: held rows remain pending and continue
/// to block relocation and complete backups until reconciled.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ImportRecovery {
    pub recovered: usize,
    pub held: usize,
}
pub(crate) mod deleted;
mod source_identity;
mod source_reuse;
mod training_master;

pub(crate) fn storage<T, E: std::fmt::Debug + 'static>(
    result: Result<T, E>,
) -> Result<T, IngestError> {
    result.map_err(|error| {
        let value = &error as &dyn std::any::Any;
        // The shared volume ledger bridges errors through io::Error. Preserve
        // the SQLite classification without exposing its message or any path.
        let io_error = value.downcast_ref::<std::io::Error>();
        let sqlite_error = value.downcast_ref::<rusqlite::Error>().or_else(|| {
            io_error
                .and_then(std::io::Error::get_ref)
                .and_then(|source| source.downcast_ref::<rusqlite::Error>())
        });
        if let Some(rusqlite::Error::SqliteFailure(code, _)) = sqlite_error {
            if code.code == rusqlite::ErrorCode::DiskFull {
                return IngestError::DiskFull;
            }
            if matches!(
                code.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ) {
                return IngestError::DatabaseBusy;
            }
            return IngestError::StorageDetails(format!(
                "SQLite {:?}/{}",
                code.code, code.extended_code
            ));
        }
        if let Some(error) = io_error {
            if matches!(
                error.kind(),
                std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
            ) {
                return IngestError::DiskFull;
            }
            return IngestError::StorageDetails(format!(
                "文件 {:?}，系统码 {:?}",
                error.kind(),
                error.raw_os_error()
            ));
        }
        IngestError::Storage
    })
}

/// Full-resolution paths must not accidentally bypass the import budget
/// when encountering a source admitted via a reduced display decoder.
pub(crate) fn open_bounded(path: &Path) -> Result<image::DynamicImage, IngestError> {
    let mut reader = storage(ImageReader::open(path))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(large_png::FULL_DECODE_BUDGET);
    reader.limits(limits);
    reader.decode().map_err(|_| IngestError::InvalidMedia)
}

pub(crate) fn decode_static_image(
    bytes: &[u8],
    expected_format: Option<image::ImageFormat>,
    minimum_short_side: u32,
) -> Result<(image::ImageFormat, image::DynamicImage), IngestError> {
    let format = image::guess_format(bytes).map_err(|_| IngestError::InvalidMedia)?;
    if expected_format.is_some_and(|expected| expected != format) {
        return Err(IngestError::InvalidMedia);
    }
    match format {
        image::ImageFormat::Png => {
            let decoder = image::codecs::png::PngDecoder::new(Cursor::new(bytes))
                .map_err(|_| IngestError::InvalidMedia)?;
            if decoder.is_apng().map_err(|_| IngestError::InvalidMedia)? {
                return Err(IngestError::InvalidMedia);
            }
        }
        image::ImageFormat::WebP => {
            let decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
                .map_err(|_| IngestError::InvalidMedia)?;
            // This path requires full native pixels, not a scaled preview.
            // Fail closed before requesting an oversized native buffer.
            use image::ImageDecoder;
            if decoder.has_animation()
                || large_png::oversized(decoder.dimensions(), decoder.total_bytes())
            {
                return Err(IngestError::InvalidMedia);
            }
        }
        image::ImageFormat::Jpeg => {}
        _ => return Err(IngestError::InvalidMedia),
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| IngestError::InvalidMedia)?;
    if !valid_minimum_short_side(minimum_short_side)
        || decoded.width() < minimum_short_side
        || decoded.height() < minimum_short_side
    {
        return Err(IngestError::InvalidMedia);
    }
    Ok((format, decoded))
}

pub(crate) fn validate(
    bytes: &[u8],
    post: &SourcePost,
    minimum_short_side: u32,
) -> Result<image::DynamicImage, IngestError> {
    let expected = match post.file_ext.as_str() {
        "png" => image::ImageFormat::Png,
        "jpg" | "jpeg" => image::ImageFormat::Jpeg,
        "webp" => image::ImageFormat::WebP,
        _ => return Err(IngestError::InvalidMedia),
    };
    let (_, decoded) = decode_static_image(bytes, Some(expected), minimum_short_side)?;
    if decoded.width() != post.image_width || decoded.height() != post.image_height {
        return Err(IngestError::InvalidMedia);
    }
    Ok(decoded)
}

fn durable_write(path: &Path, bytes: &[u8]) -> Result<(), IngestError> {
    use std::io::Write;
    let mut file = storage(fs::File::create_new(path))?;
    storage(file.write_all(bytes))?;
    storage(file.sync_all())
}

pub(crate) fn has_transparency(image: &image::DynamicImage) -> bool {
    image.to_rgba8().pixels().any(|pixel| pixel[3] < 255)
}

pub(crate) fn flatten_on_white(image: &image::DynamicImage) -> image::DynamicImage {
    let rgba = image.to_rgba8();
    let rgb = image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let pixel = rgba.get_pixel(x, y).0;
        let alpha = u32::from(pixel[3]);
        image::Rgb([0, 1, 2].map(|channel| {
            ((u32::from(pixel[channel]) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
        }))
    });
    image::DynamicImage::ImageRgb8(rgb)
}

impl SqliteCatalog {
    pub fn media_source_providers(
        &self,
    ) -> Result<
        std::collections::BTreeMap<usize, BTreeSet<bdm_domain::sources::SourceProvider>>,
        IngestError,
    > {
        let mut query = storage(
            self.connection
                .prepare("SELECT media_id,provider FROM media_sources"),
        )?;
        let mut providers: std::collections::BTreeMap<
            usize,
            BTreeSet<bdm_domain::sources::SourceProvider>,
        > = Default::default();
        for row in storage(query.query_map([], |row| {
            Ok((row.get::<_, usize>(0)?, row.get::<_, String>(1)?))
        }))? {
            let (id, provider) = storage(row)?;
            let provider = match provider.as_str() {
                "danbooru" => bdm_domain::sources::SourceProvider::Danbooru,
                "gelbooru" => bdm_domain::sources::SourceProvider::Gelbooru,
                "pixiv" => bdm_domain::sources::SourceProvider::Pixiv,
                _ => return Err(IngestError::Storage),
            };
            providers.entry(id).or_default().insert(provider);
        }
        Ok(providers)
    }
    pub fn media_by_id(&self, id: i64) -> Result<Option<StoredMedia>, IngestError> {
        let row: Option<(String, bool)> = storage(
            self.connection
                .query_row("SELECT metadata,keep FROM media WHERE id=?1", [id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional(),
        )?;
        row.map(|(json, keep)| {
            let mut media: StoredMedia = storage(serde_json::from_str(&json))?;
            media.id = id;
            media.keep = keep;
            let mut query = storage(
                self.connection
                    .prepare("SELECT collection_id FROM collection_media WHERE media_id=?1"),
            )?;
            media.collections = storage(
                query
                    .query_map([id], |r| r.get(0))
                    .and_then(|rows| rows.collect()),
            )?;
            Ok(media)
        })
        .transpose()
    }
    pub fn pending_analysis(&self) -> Result<Vec<i64>, IngestError> {
        let mut query = storage(self.connection.prepare(
            "SELECT media_id FROM analysis_jobs WHERE state IN ('pending','needs_model') AND NOT EXISTS(SELECT 1 FROM agent_reviews WHERE media_id=analysis_jobs.media_id AND decision='recycled') ORDER BY media_id DESC",
        ))?;
        storage(
            query
                .query_map([], |r| r.get(0))
                .and_then(|rows| rows.collect()),
        )
    }
    /// Oldest actionable IDs first. A request is capped at 256; callers drain
    /// further pages as their results advance the persisted job states.
    pub fn pending_analysis_batch(
        &self,
        limit: usize,
        model_available: bool,
    ) -> Result<Vec<i64>, IngestError> {
        // Keep the predicates identical to the partial indexes. A parameterized
        // OR forces a scan of completed jobs even when only a few are pending.
        let sql = if model_available {
            "SELECT media_id FROM analysis_jobs WHERE state IN ('pending','needs_model') AND NOT EXISTS(SELECT 1 FROM agent_reviews WHERE media_id=analysis_jobs.media_id AND decision='recycled') ORDER BY media_id LIMIT ?1"
        } else {
            "SELECT media_id FROM analysis_jobs WHERE state='pending' AND NOT EXISTS(SELECT 1 FROM agent_reviews WHERE media_id=analysis_jobs.media_id AND decision='recycled') ORDER BY media_id LIMIT ?1"
        };
        let mut query = storage(self.connection.prepare(sql))?;
        storage(
            query
                .query_map([limit.min(256)], |r| r.get(0))
                .and_then(|rows| rows.collect()),
        )
    }
    pub fn list_media(&self) -> Result<Vec<StoredMedia>, IngestError> {
        let mut associations: std::collections::BTreeMap<i64, BTreeSet<i64>> = Default::default();
        let mut links = storage(
            self.connection
                .prepare("SELECT media_id, collection_id FROM collection_media ORDER BY media_id"),
        )?;
        for row in
            storage(links.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))))?
        {
            let (media, collection) = storage(row)?;
            associations.entry(media).or_default().insert(collection);
        }
        let mut query = storage(
            self.connection
                .prepare("SELECT id, metadata, keep FROM media ORDER BY id"),
        )?;
        let rows = storage(query.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
            ))
        }))?;
        let mut result = Vec::new();
        for row in rows {
            let (id, metadata, keep) = storage(row)?;
            let mut item: StoredMedia = storage(serde_json::from_str(&metadata))?;
            item.id = id;
            item.keep = keep;
            item.collections = associations.remove(&id).unwrap_or_default();
            result.push(item);
        }
        Ok(result)
    }

    pub fn set_media_keep(&mut self, id: i64, keep: bool) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        let tx = storage(self.connection.transaction())?;
        crate::agent::recycle::require_active(&tx, id)?;
        if storage(tx.execute(
            "UPDATE media SET keep=?2 WHERE id=?1 AND keep IS NOT ?2",
            params![id, keep],
        ))? == 0
            && !storage(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM media WHERE id=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            ))?
        {
            return Err(IngestError::Storage);
        }
        let decision = if keep { "keep" } else { "defer" };
        if Self::record_curation_override(&tx, id, decision)? {
            return storage(tx.commit());
        }
        let changed=storage(tx.execute("UPDATE agent_reviews SET decision=?2,survivor_id=NULL,survivor_sha256=NULL WHERE media_id=?1",params![id,decision]))?;
        if changed > 0 {
            storage(tx.execute(
                "INSERT INTO audit_log(action,metadata) VALUES('agent_review_override',?1)",
                [id.to_string()],
            ))?;
        }
        storage(tx.commit())?;
        Ok(())
    }

    pub fn list_jobs(&self) -> Result<Vec<IngestJob>, IngestError> {
        let mut query = storage(
            self.connection
                .prepare("SELECT metadata FROM ingest_jobs ORDER BY id DESC"),
        )?;
        let rows = storage(query.query_map([], |row| row.get::<_, String>(0)))?;
        rows.map(|row| storage(serde_json::from_str(&storage(row)?)))
            .collect()
    }

    pub fn download_skip_reasons(&self, job: i64) -> Result<Vec<(String, u64)>, IngestError> {
        let mut stmt=storage(self.connection.prepare("SELECT outcome,count(*) FROM ingest_outcomes
        WHERE job_id=?1 AND outcome NOT IN ('imported','duplicate','failed') GROUP BY outcome ORDER BY count(*) DESC,outcome"))?;
        let rows = storage(stmt.query_map([job], |r| Ok((r.get(0)?, r.get(1)?))))?;
        storage(rows.collect::<Result<Vec<_>, _>>())
    }

    pub fn download_skip_counts(&self, job: i64) -> Result<(u64, u64), IngestError> {
        storage(self.connection.query_row(
            "SELECT count(*) FILTER (WHERE outcome='resolution_below_minimum'),
                    count(*) FILTER (WHERE outcome='source_unavailable')
             FROM ingest_outcomes WHERE job_id=?1",
            [job],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ))
    }

    pub fn new_job(
        &mut self,
        collection_id: i64,
        tag: String,
        root: PathBuf,
        minimum_short_side: u32,
    ) -> Result<IngestJob, IngestError> {
        self.new_job_with_transparency(
            collection_id,
            tag,
            root,
            minimum_short_side,
            bdm_domain::ingest::default_flatten_transparency(),
        )
    }

    pub fn new_job_with_transparency(
        &mut self,
        collection_id: i64,
        tag: String,
        root: PathBuf,
        minimum_short_side: u32,
        flatten_transparency: bool,
    ) -> Result<IngestJob, IngestError> {
        if !valid_minimum_short_side(minimum_short_side) {
            return Err(IngestError::InvalidMedia);
        }
        if !root.is_absolute() {
            return Err(IngestError::Storage);
        }
        storage(fs::create_dir_all(&root))?;
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        storage(tx.execute(
            "INSERT INTO ingest_jobs(collection_id, metadata) VALUES(?1,'{}')",
            [collection_id],
        ))?;
        let job = IngestJob {
            submission: None,
            batch_paused: false,
            training_master_only: false,
            pixiv_max_works: None,
            provider: bdm_domain::sources::SourceProvider::Danbooru,
            source_mode: bdm_domain::sources::DownloadSource::Automatic,
            primary_before_id: None,
            fallback_reason: None,
            dismissed: false,
            id: tx.last_insert_rowid(),
            collection_id,
            tag,
            root,
            minimum_short_side,
            flatten_transparency,
            before_id: None,
            state: "queued".into(),
            progress: Default::default(),
            error: None,
            failed_posts: Vec::new(),
        };
        storage(tx.execute(
            "UPDATE ingest_jobs SET metadata=?2 WHERE id=?1",
            params![job.id, storage(serde_json::to_string(&job))?],
        ))?;
        storage(tx.commit())?;
        Ok(job)
    }

    fn associations(
        &self,
        post: &SourcePost,
        collection: i64,
        artist_scope: &BTreeSet<String>,
    ) -> Result<BTreeSet<i64>, IngestError> {
        let mut ids = BTreeSet::from([collection]);
        let rules = self.tag_rules()?;
        let mut query = storage(self.connection.prepare_cached(
            "SELECT id FROM collections WHERE provider=?3 AND tag=?1 AND category=?2",
        ))?;
        for (tags, category) in [
            (&post.tag_string_artist, 1),
            (&post.tag_string_character, 4),
        ] {
            for name in tags.split_whitespace() {
                if category == 1 && !artist_scope.is_empty() {
                    continue;
                }
                if category == 1 && rules.is_excluded_artist(name) {
                    continue;
                }
                for row in storage(
                    query.query_map(params![name, category, post.provider.key()], |row| {
                        row.get::<_, i64>(0)
                    }),
                )? {
                    ids.insert(storage(row)?);
                }
            }
        }
        Ok(ids)
    }

    fn artist_scope_for_collection(
        &self,
        collection: i64,
    ) -> Result<BTreeSet<String>, IngestError> {
        let (category, tag): (u8, String) = storage(self.connection.query_row(
            "SELECT category,tag FROM collections WHERE id=?1",
            [collection],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ))?;
        Ok(if category == 1 {
            BTreeSet::from([tag])
        } else {
            BTreeSet::new()
        })
    }

    fn commit_media(
        &mut self,
        media: &StoredMedia,
        journal: Option<&str>,
        staging: Option<&Path>,
    ) -> Result<(), IngestError> {
        let metadata = storage(serde_json::to_string(media))?;
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        if let Some(token) = journal {
            if storage(tx.execute(
                "DELETE FROM import_journal WHERE md5=?1 AND metadata=?2",
                params![media.post.md5, token],
            ))? != 1
            {
                return Err(IngestError::Integrity);
            }
            publication::finish(media, staging, token)?;
        }
        let inserted = storage(tx.execute(
            "INSERT INTO media(md5,metadata,keep) VALUES(?1,?2,?3) ON CONFLICT(md5) DO NOTHING",
            params![media.post.md5, metadata, media.keep],
        ))?;
        if media.id == 0 && inserted == 0 {
            // A stale import must never replace an existing catalog row.
            return Err(IngestError::Integrity);
        }
        let id: i64 = storage(tx.query_row(
            "SELECT id FROM media WHERE md5=?1",
            [&media.post.md5],
            |row| row.get(0),
        ))?;
        let mut persisted = media.clone();
        persisted.id = id;
        // The original media metadata remains immutable when adding source provenance.
        if inserted == 1 {
            storage(tx.execute(
                "UPDATE media SET metadata=?2 WHERE id=?1",
                params![id, storage(serde_json::to_string(&persisted))?],
            ))?;
        } else {
            // A raced insert or a stale journal must not replace an existing row.
            if media.id != id {
                return Err(IngestError::Integrity);
            }
            let json: String =
                storage(
                    tx.query_row("SELECT metadata FROM media WHERE id=?1", [id], |r| r.get(0)),
                )?;
            let original: StoredMedia = storage(serde_json::from_str(&json))?;
            if original.path != media.path || original.sha256 != media.sha256 {
                return Err(IngestError::Integrity);
            }
            persisted.artist_scope.extend(original.artist_scope);
            storage(tx.execute("UPDATE media SET metadata=json_set(metadata,'$.artist_scope',json(?2)) WHERE id=?1",params![id,storage(serde_json::to_string(&persisted.artist_scope))?]))?;
        }
        source_identity::bind(&tx, MediaId(id), &media.post)?;
        for collection in &media.collections {
            storage(tx.execute(
                "INSERT OR IGNORE INTO collection_media VALUES(?1,?2)",
                params![collection, id],
            ))?;
        }
        attach_post_collections(&tx, &media.post, id, &persisted.artist_scope)?;
        storage(tx.execute(
            "INSERT OR IGNORE INTO analysis_jobs(media_id) VALUES(?1)",
            [id],
        ))?;
        storage(tx.commit())
    }

    /// Complete promoted imports; preserve damaged/uncommitted files for recovery.
    pub fn recover_imports(&mut self) -> Result<(), IngestError> {
        let report = self.recover_imports_report()?;
        if report.held != 0 {
            return Err(IngestError::Integrity);
        }
        Ok(())
    }

    /// A disconnected volume or changed package must not prevent unrelated
    /// verified packages from recovering. Actual database errors still fail.
    pub fn recover_imports_report(&mut self) -> Result<ImportRecovery, IngestError> {
        let mut report = ImportRecovery::default();
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        let pending: Vec<(String, String)> = {
            let mut query = storage(
                self.connection
                    .prepare("SELECT md5, metadata FROM import_journal ORDER BY md5"),
            )?;
            storage(
                query
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                    .and_then(|rows| rows.collect()),
            )?
        };
        for (md5, token) in pending {
            match self.replay_import(&md5, &token) {
                Ok(()) => report.recovered += 1,
                Err(IngestError::Integrity) => report.held += 1,
                Err(error) => return Err(error),
            }
        }
        // Legacy GUI jobs require explicit resume. Managed downloads belong to
        // the daemon, which checks their worker expiry before changing state.
        storage(self.connection.execute(
            "UPDATE ingest_jobs SET metadata=json_set(metadata,'$.state','interrupted')
             WHERE json_extract(metadata,'$.state') IN ('running','queued')
             AND NOT EXISTS(SELECT 1 FROM agent_downloads WHERE agent_downloads.id=ingest_jobs.id)",
            [],
        ))?;
        Ok(report)
    }

    pub fn attach_known_collections(&mut self) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        backfill_artist_scopes(&tx)?;
        {
            let mut query = storage(
                tx.prepare("SELECT s.media_id,s.metadata,m.metadata FROM media_sources s JOIN media m ON s.media_id=m.id
                 WHERE NOT EXISTS (SELECT 1 FROM agent_reviews r WHERE r.media_id=m.id AND r.decision='recycled')
                 ORDER BY s.media_id"),
            )?;
            for row in storage(query.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            }))? {
                let (id, json, metadata) = storage(row)?;
                let post: SourcePost = storage(serde_json::from_str(&json))?;
                let media: StoredMedia = storage(serde_json::from_str(&metadata))?;
                attach_post_collections(&tx, &post, id, &media.artist_scope)?;
            }
        }
        storage(tx.commit())
    }

    /// Finish local tags after a crash/error between media commit and tag materialization.
    pub fn recover_import_tags(&mut self) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        let mut after = 0_i64;
        loop {
            let ids: Vec<i64> = {
                let mut query = storage(self.connection.prepare_cached(
                    // A pending legacy delete may already have moved its text rows.
                    // Its remaining sidecars may now be the only copy of manual edits.
                    "SELECT m.id FROM media m
                     WHERE m.id>?1
                       AND NOT EXISTS (SELECT 1 FROM deletion_journal j WHERE j.media_id=m.id)
                       AND NOT EXISTS (SELECT 1 FROM agent_reviews r WHERE r.media_id=m.id AND r.decision='recycled')
                       AND NOT EXISTS (SELECT 1 FROM text_artifacts a WHERE a.media_id=m.id AND a.kind='tags' AND a.is_current=1)
                     ORDER BY m.id LIMIT 128",
                ))?;
                storage(
                    query
                        .query_map([after], |row| row.get(0))
                        .and_then(|rows| rows.collect()),
                )?
            };
            if ids.is_empty() {
                break;
            }
            for id in ids {
                after = id;
                if let Some(media) = self.media_by_id(id)? {
                    self.finish_import_tags(&media)?;
                }
            }
        }
        Ok(())
    }

    fn finish_import_tags(&mut self, media: &StoredMedia) -> Result<(), IngestError> {
        let post = &media.post;
        let mut rules = self.tag_rules()?;
        let mut changed = false;
        for (tags, category) in [
            (&post.tag_string_general, 0),
            (&post.tag_string_artist, 1),
            (&post.tag_string_copyright, 3),
            (&post.tag_string_character, 4),
            (&post.tag_string_meta, 5),
        ] {
            for name in tags.split_whitespace() {
                if post.provider == bdm_domain::sources::SourceProvider::Gelbooru
                    && rules.categories.contains_key(name)
                {
                    continue;
                }
                changed |= rules.categories.insert(name.into(), category) != Some(category);
            }
        }
        if changed {
            self.save_tag_rules(&rules)?;
        }
        self.normalize_media_locked(media)?;
        Ok(())
    }
}

/// Discover artists from authoritative post categories, without fabricating remote IDs/counts.
/// All associations and discovered records belong to the caller's media transaction.
fn attach_post_collections(
    tx: &rusqlite::Transaction<'_>,
    post: &SourcePost,
    media: i64,
    artist_scope: &BTreeSet<String>,
) -> Result<(), IngestError> {
    let json: String = storage(tx.query_row(
        "SELECT metadata FROM tag_rules WHERE id=1",
        [],
        |r| r.get(0),
    ))?;
    let rules: bdm_domain::tags::TagRules = storage(serde_json::from_str(&json))?;
    let mut insert = storage(tx.prepare_cached(
        "INSERT OR IGNORE INTO collections(provider, category, tag) VALUES(?2, 1, ?1)",
    ))?;
    for name in post.tag_string_artist.split_whitespace() {
        if !artist_scope.is_empty() || rules.is_excluded_artist(name) {
            continue;
        }
        storage(insert.execute(params![name, post.provider.key()]))?;
    }
    let mut attach = storage(tx.prepare_cached("INSERT OR IGNORE INTO collection_media(collection_id,media_id) SELECT id,?1 FROM collections WHERE provider=?4 AND category=?2 AND tag=?3"))?;
    for (tags, category) in [
        (&post.tag_string_artist, 1),
        (&post.tag_string_character, 4),
    ] {
        for name in tags.split_whitespace() {
            if category == 1 && (!artist_scope.is_empty() || rules.is_excluded_artist(name)) {
                continue;
            }
            storage(attach.execute(params![media, category, name, post.provider.key()]))?;
        }
    }
    // Queries group existing and future imports, independently of the source artist.
    let mut queries = storage(tx.prepare_cached(
        "SELECT id,tag FROM collections WHERE provider='danbooru' AND category=0",
    ))?;
    let mut attach_query = storage(tx.prepare_cached(
        "INSERT OR IGNORE INTO collection_media(collection_id,media_id) VALUES(?1,?2)",
    ))?;
    for row in storage(queries.query_map([], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    }))? {
        let (collection, query) = storage(row)?;
        if bdm_domain::catalog::matches_download_query(&query, &post.tag_string) {
            storage(attach_query.execute(params![collection, media]))?;
        }
    }
    if !artist_scope.is_empty() {
        let mut query=storage(tx.prepare("SELECT c.id,c.tag FROM collection_media cm JOIN collections c ON cm.collection_id=c.id WHERE cm.media_id=?1 AND c.category=1"))?;
        let rows: Vec<(i64, String)> = storage(
            query
                .query_map([media], |r| Ok((r.get(0)?, r.get(1)?)))
                .and_then(|rows| rows.collect()),
        )?;
        drop(query);
        for (id, tag) in rows {
            if artist_scope.contains(&tag) {
                continue;
            }
            storage(tx.execute(
                "DELETE FROM collection_media WHERE collection_id=?1 AND media_id=?2",
                params![id, media],
            ))?;
            storage(tx.execute("DELETE FROM collections WHERE id=?1 AND source_tag_id IS NULL AND NOT EXISTS(SELECT 1 FROM collection_media WHERE collection_id=?1) AND NOT EXISTS(SELECT 1 FROM ingest_jobs WHERE collection_id=?1)",[id]))?;
        }
    }
    Ok(())
}

/// Upgrade only attribution proven by an actual artist download job, not by a
/// source-discovered card or a coincidental co-occurring artist name.
fn backfill_artist_scopes(tx: &rusqlite::Transaction<'_>) -> Result<(), IngestError> {
    let mut scopes: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();
    let mut query=storage(tx.prepare("SELECT DISTINCT s.media_id,c.tag FROM ingest_outcomes o JOIN ingest_jobs j ON j.id=o.job_id JOIN collections c ON c.id=j.collection_id JOIN media_sources s ON s.provider=o.provider AND s.post_id=o.post_id JOIN media m ON m.id=s.media_id WHERE c.category=1 AND o.outcome IN ('imported','duplicate')
        AND NOT EXISTS(SELECT 1 FROM agent_reviews r WHERE r.media_id=m.id AND r.decision='recycled')
        AND NOT EXISTS(SELECT 1 FROM json_each(m.metadata,'$.artist_scope') a WHERE a.value=c.tag)"))?;
    for row in storage(query.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))))?
    {
        let (id, tag) = storage(row)?;
        scopes.entry(id).or_default().insert(tag);
    }
    drop(query);
    for (id, scope) in scopes {
        let json: String =
            storage(tx.query_row("SELECT metadata FROM media WHERE id=?1", [id], |r| r.get(0)))?;
        let mut media: StoredMedia = storage(serde_json::from_str(&json))?;
        media.artist_scope.extend(scope);
        storage(tx.execute(
            "UPDATE media SET metadata=json_set(metadata,'$.artist_scope',json(?2)) WHERE id=?1",
            params![id, storage(serde_json::to_string(&media.artist_scope))?],
        ))?;
        storage(tx.execute(
            "INSERT INTO audit_log(action,metadata) VALUES('artist_scope_backfill',?1)",
            [serde_json::json!({"media_id":id,"artist_scope":media.artist_scope}).to_string()],
        ))?;
    }
    Ok(())
}

impl IngestRepository for SqliteCatalog {
    fn save_job(&mut self, job: &IngestJob) -> Result<(), IngestError> {
        let metadata = storage(serde_json::to_string(job))?;
        if storage(self.connection.execute(
            "UPDATE ingest_jobs SET metadata=?2 WHERE id=?1",
            params![job.id, metadata],
        ))? != 1
        {
            return Err(IngestError::Storage);
        }
        Ok(())
    }

    fn record_outcome(&mut self, job: i64, post: i64, outcome: &str) -> Result<(), IngestError> {
        storage(self.connection.execute(
            "INSERT OR REPLACE INTO ingest_outcomes(job_id,post_id,outcome) VALUES(?1,?2,?3)",
            params![job, post, outcome],
        ))?;
        Ok(())
    }

    fn record_source_outcome(
        &mut self,
        job: i64,
        post: &SourcePost,
        outcome: &str,
    ) -> Result<(), IngestError> {
        storage(self.connection.execute(
            "INSERT OR REPLACE INTO ingest_outcomes(job_id,post_id,outcome,provider) VALUES(?1,?2,?3,?4)",
            params![job,post.id,outcome,post.provider.key()]
        ))?;
        Ok(())
    }

    fn has_source(&mut self, post: &SourcePost, collection: i64) -> Result<bool, IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        Ok(self.has_source_locked(post, collection, None)?.is_some())
    }

    fn import(
        &mut self,
        post: &SourcePost,
        root: &Path,
        collection: i64,
        minimum_short_side: u32,
        cancel: &AtomicBool,
        provider: &dyn MediaProvider,
    ) -> Result<bool, IngestError> {
        self.import_post(
            post,
            root,
            collection,
            minimum_short_side,
            bdm_domain::ingest::default_flatten_transparency(),
            cancel,
            provider,
            false,
        )
    }

    fn import_with_options(
        &mut self,
        post: &SourcePost,
        root: &Path,
        collection: i64,
        minimum_short_side: u32,
        flatten_transparency: bool,
        cancel: &AtomicBool,
        provider: &dyn MediaProvider,
    ) -> Result<bool, IngestError> {
        self.import_post(
            post,
            root,
            collection,
            minimum_short_side,
            flatten_transparency,
            cancel,
            provider,
            false,
        )
    }
    fn import_training_master(
        &mut self,
        post: &SourcePost,
        root: &Path,
        collection: i64,
        minimum: u32,
        cancel: &AtomicBool,
        provider: &dyn MediaProvider,
    ) -> Result<bool, IngestError> {
        self.import_post(
            post, root, collection, minimum, false, cancel, provider, true,
        )
    }
}

impl SqliteCatalog {
    fn has_source_locked(
        &mut self,
        post: &SourcePost,
        collection: i64,
        incoming: Option<&[u8]>,
    ) -> Result<Option<MediaId>, IngestError> {
        let key = post.source_key().ok_or(IngestError::InvalidMedia)?;
        let Some((MediaId(id), source)) = self.source_binding(key)? else {
            return Ok(None);
        };
        let metadata: String = storage(
            self.connection
                .query_row(
                    "SELECT metadata FROM media WHERE id=?1 AND md5=?2",
                    params![id, source.md5],
                    |row| row.get(0),
                )
                .optional(),
        )?
        .ok_or(IngestError::Integrity)?;
        let mut media: StoredMedia = storage(serde_json::from_str(&metadata))?;
        if media.id != 0 && media.id != id {
            return Err(IngestError::Integrity);
        }
        media.id = id;
        source_reuse::verify(self, &media, &source, post, incoming)?;
        let old_scope = media.artist_scope.clone();
        media
            .artist_scope
            .extend(self.artist_scope_for_collection(collection)?);
        let associations = self.associations(post, collection, &media.artist_scope)?;
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        // Hash outside the SQLite writer transaction under the catalog media
        // lock. Reject a concurrently rebound source, edit or pending removal.
        if source_identity::lookup(&tx, key)? != Some((MediaId(id), source))
            || !storage(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM media WHERE id=?1 AND md5=?2 AND metadata=?3
                  AND NOT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=?1))",
                params![id, media.post.md5, metadata],
                |r| r.get::<_, bool>(0),
            ))?
        {
            return Err(IngestError::Integrity);
        }
        for collection in associations {
            storage(tx.execute(
                "INSERT OR IGNORE INTO collection_media VALUES(?1,?2)",
                params![collection, id],
            ))?;
        }
        if media.artist_scope != old_scope {
            storage(tx.execute("UPDATE media SET metadata=json_set(metadata,'$.artist_scope',json(?2)) WHERE id=?1",params![id,storage(serde_json::to_string(&media.artist_scope))?]))?;
        }
        attach_post_collections(&tx, post, id, &media.artist_scope)?;
        storage(tx.commit())?;
        let tags_missing: bool = storage(self.connection.query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM text_artifacts WHERE media_id=?1 AND kind='tags' AND is_current=1)",
            [id], |row| row.get(0),
        ))?;
        if tags_missing || media.artist_scope != old_scope {
            self.finish_import_tags(&media)?;
        }
        Ok(Some(MediaId(id)))
    }
}

mod local_preflight;
pub use local_preflight::{LocalDisposition, LocalImportCheck, LocalImportPreview};

/// New desktop pairing requires ordinary files, including on Windows
/// where directory reparse checks alone cannot detect hard-linked input.
pub(crate) fn present_local_input(path: &Path) -> Result<bool, IngestError> {
    let exists = publication::present(path, false)?;
    #[cfg(windows)]
    if exists {
        let file = storage(fs::File::open(path))?;
        let info = storage(winapi_util::file::information(&file))?;
        if info.number_of_links() != 1 || info.file_attributes() & 0x400 != 0 {
            return Err(IngestError::Integrity);
        }
    }
    Ok(exists)
}

pub struct LocalImportSpec {
    pub path: PathBuf,
    pub collection_id: i64,
    pub minimum_short_side: u32,
    pub flatten_transparency: bool,
    pub keep: bool,
    pub artist: String,
    pub character: String,
    pub general_tags: String,
    pub rating: String,
}

pub struct LocalImportOutcome {
    pub media: StoredMedia,
    pub imported: bool,
}

pub(crate) fn read_capped_bytes(path: &Path) -> Result<Vec<u8>, IngestError> {
    read_capped_image_stream(storage(fs::File::open(path))?)
}

pub(crate) fn read_capped_image_stream(reader: impl Read) -> Result<Vec<u8>, IngestError> {
    let mut bytes = Vec::new();
    storage(
        BufReader::new(reader)
            .take(64 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes),
    )?;
    if bytes.is_empty() || bytes.len() > 64 * 1024 * 1024 {
        return Err(IngestError::InvalidMedia);
    }
    Ok(bytes)
}

fn import_dimensions(bytes: &[u8], format: image::ImageFormat) -> Result<(u32, u32), IngestError> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    let edge = if matches!(format, image::ImageFormat::Png | image::ImageFormat::Jpeg) {
        large_png::MAX_EDGE
    } else {
        16_384
    };
    limits.max_image_width = Some(edge);
    limits.max_image_height = Some(edge);
    limits.max_alloc = Some(large_png::FULL_DECODE_BUDGET);
    reader.limits(limits);
    reader
        .into_dimensions()
        .map_err(|_| IngestError::InvalidMedia)
}

fn canonical_tag_list(raw: &str) -> String {
    let mut seen = BTreeSet::new();
    raw.split_whitespace()
        .filter(|tag| !tag.is_empty() && seen.insert((*tag).to_owned()))
        .collect::<Vec<_>>()
        .join(" ")
}

impl SqliteCatalog {
    /// Import a local image file directly into `library_root/originals/<md5>/` and attach it
    /// to `spec.collection_id` after validating the managed original on reuse.
    pub fn import_local_file(
        &mut self,
        root: &Path,
        spec: &LocalImportSpec,
    ) -> Result<LocalImportOutcome, IngestError> {
        self.import_local_file_checked(root, spec, None)
    }

    /// If supplied, verify the caller's expected hash against exactly the bytes
    /// passed to the importer, not an earlier read of the same path.
    pub fn import_local_file_checked(
        &mut self,
        root: &Path,
        spec: &LocalImportSpec,
        expected_source_sha256: Option<&str>,
    ) -> Result<LocalImportOutcome, IngestError> {
        self.import_local_policy(root, spec, expected_source_sha256, false)
    }

    /// The source file is never renamed, moved, opened for writing, or deleted.
    pub fn import_local_training_master(
        &mut self,
        root: &Path,
        spec: &LocalImportSpec,
        expected_source_sha256: Option<&str>,
    ) -> Result<LocalImportOutcome, IngestError> {
        if !present_local_input(&spec.path)?
            || storage(fs::canonicalize(&spec.path))?.starts_with(storage(fs::canonicalize(root))?)
        {
            return Err(IngestError::InvalidMedia);
        }
        self.import_local_policy(root, spec, expected_source_sha256, true)
    }
    fn import_local_policy(
        &mut self,
        root: &Path,
        spec: &LocalImportSpec,
        expected_source_sha256: Option<&str>,
        training: bool,
    ) -> Result<LocalImportOutcome, IngestError> {
        if spec.collection_id <= 0
            || !valid_minimum_short_side(spec.minimum_short_side)
            || !matches!(spec.rating.as_str(), "g" | "s" | "q" | "e")
        {
            return Err(IngestError::InvalidMedia);
        }
        let extension = spec
            .path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if !matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "webp") || !spec.path.is_file() {
            return Err(IngestError::InvalidMedia);
        }
        let bytes = read_capped_bytes(&spec.path)?;
        if expected_source_sha256
            .is_some_and(|expected| expected != format!("{:x}", Sha256::digest(&bytes)))
        {
            return Err(IngestError::Integrity);
        }
        let format = image::guess_format(&bytes).map_err(|_| IngestError::InvalidMedia)?;
        let file_ext = match format {
            image::ImageFormat::Png => "png",
            image::ImageFormat::Jpeg => "jpg",
            image::ImageFormat::WebP => "webp",
            _ => return Err(IngestError::InvalidMedia),
        };
        let (image_width, image_height) = import_dimensions(&bytes, format)?;
        let artist = canonical_tag_list(&spec.artist);
        let character = canonical_tag_list(&spec.character);
        let general = canonical_tag_list(&spec.general_tags);
        let all_tags = canonical_tag_list(&format!("{artist} {character} {general}"));
        let post = SourcePost {
            created_at: None,
            provider: bdm_domain::sources::SourceProvider::Danbooru,
            id: 0,
            md5: format!("{:x}", Md5::digest(&bytes)),
            file_url: None,
            file_ext: file_ext.into(),
            file_size: bytes.len() as u64,
            image_width,
            image_height,
            tag_string: all_tags,
            tag_string_artist: artist,
            tag_string_character: character,
            tag_string_general: general,
            tag_string_copyright: String::new(),
            tag_string_meta: String::new(),
            rating: spec.rating.clone(),
            is_deleted: false,
        };
        let (media, imported) = self.stage_and_commit_bytes(
            None,
            bytes,
            &post,
            root,
            spec.collection_id,
            spec.minimum_short_side,
            !training && spec.flatten_transparency,
            spec.keep,
            true,
            training,
            None,
        )?;
        Ok(LocalImportOutcome { media, imported })
    }

    // Explicit source and transfer options are part of the established ingest adapter contract.
    #[allow(clippy::too_many_arguments)]
    fn import_post(
        &mut self,
        post: &SourcePost,
        root: &Path,
        collection: i64,
        minimum_short_side: u32,
        flatten_transparency: bool,
        cancel: &AtomicBool,
        provider: &dyn MediaProvider,
        training: bool,
    ) -> Result<bool, IngestError> {
        if post.skip_reason_with_minimum(minimum_short_side).is_some() {
            return Err(IngestError::InvalidMedia);
        }
        if !pixiv_without_source_md5(post)
            && (post.md5.len() != 32
                || !post
                    .md5
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
        {
            return Err(IngestError::Integrity);
        }
        self.ensure_download_allowed(post, None)?;
        if !training && self.has_source(post, collection)? {
            return Ok(false);
        }
        storage(fs::create_dir_all(root.join("originals")))?;
        // Budget the provider's temporary full-size download before requesting it.
        let _source_lease = training
            .then(|| storage(crate::volume_budget::reserve_existing(root, 64 << 20)))
            .transpose()?;
        let staging = storage(
            tempfile::Builder::new()
                .prefix(".import-")
                .tempdir_in(storage(std::path::absolute(root))?),
        )?;
        let filename = format!("original.{}", post.file_ext);
        let original = staging.path().join(&filename);
        provider.download(post, &original, cancel)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(IngestError::Cancelled);
        }
        if !publication::present(&original, false)? {
            return Err(IngestError::Integrity);
        }
        let bytes = read_capped_bytes(&original)?;
        if post.file_size != 0 && bytes.len() as u64 != post.file_size {
            return Err(IngestError::InvalidMedia);
        }
        let md5 = format!("{:x}", Md5::digest(&bytes));
        if !pixiv_without_source_md5(post) && md5 != post.md5 {
            return Err(IngestError::Integrity);
        }
        let mut verified_post = post.clone();
        verified_post.md5 = md5;
        // Some providers omit size. Persist the observed source length before normalization.
        verified_post.file_size = bytes.len() as u64;
        let (_, imported) = self.stage_and_commit_bytes(
            Some(staging),
            bytes,
            &verified_post,
            root,
            collection,
            minimum_short_side,
            flatten_transparency,
            false,
            false,
            training,
            Some(cancel),
        )?;
        Ok(imported)
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_and_commit_bytes(
        &mut self,
        existing_staging: Option<tempfile::TempDir>,
        bytes: Vec<u8>,
        post: &SourcePost,
        root: &Path,
        collection: i64,
        minimum_short_side: u32,
        flatten_transparency: bool,
        keep: bool,
        preserve_existing_post: bool,
        training: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<(StoredMedia, bool), IngestError> {
        let root = storage(std::path::absolute(root))?;
        storage(fs::create_dir_all(root.join("originals")))?;
        if training {
            if let Some(existing) = self.reuse_training_master(&root, post, &bytes, collection)? {
                return Ok((existing, false));
            }
        }
        let retention = if existing_staging.is_some() {
            bdm_domain::ingest::MasterRetention::RemoteSourceNotArchived
        } else {
            bdm_domain::ingest::MasterRetention::LocalSourceUntouched
        };
        let lease = training
            .then(|| {
                storage(crate::volume_budget::reserve_existing(
                    &root,
                    training_master::RESERVE.max(bytes.len() as u64 + (2 << 20)),
                ))
            })
            .transpose()?;
        let master = if training {
            training_master::prepare(&bytes, post, minimum_short_side, retention)?
        } else {
            None
        };
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(IngestError::Cancelled);
        }
        // A transient provider file is not the managed master. Use a fresh private
        // package and let the original temporary download be cleaned up by its owner.
        let existing_staging = if master.is_some() {
            None
        } else {
            existing_staging
        };
        let wrote_original = existing_staging.is_some();
        let staging = match existing_staging {
            Some(dir) => dir,
            None => storage(
                tempfile::Builder::new()
                    .prefix(".import-")
                    .tempdir_in(&root),
            )?,
        };
        let filename = if master.is_some() {
            "original.jpg".to_string()
        } else {
            format!("original.{}", post.file_ext)
        };
        let original = staging.path().join(&filename);
        // Only preview.png may come from this reduced image. The source
        // filename/bytes/hash are never inferred from display pixels.
        let dims = (post.image_width, post.image_height);
        let receipt = master.as_ref().map(|(_, _, r)| r.clone());
        let source_sha256 = format!("{:x}", Sha256::digest(&bytes));
        let (stored_image, stored_bytes) = if let Some((encoded, image, _)) = master {
            durable_write(&original, &encoded)?;
            (image, std::borrow::Cow::Owned(encoded))
        } else {
            let reduced = match post.file_ext.as_str() {
                "png" => large_png::import_preview(
                    &bytes,
                    dims,
                    minimum_short_side,
                    flatten_transparency,
                )?,
                "jpg" | "jpeg" => large_jpeg::import_preview(&bytes, dims, minimum_short_side)?,
                "webp" => large_webp::import_preview(&bytes, dims, minimum_short_side)?,
                _ => None,
            };
            let streamed = reduced.is_some();
            let decoded = match reduced {
                Some(thumbnail) => thumbnail,
                None => validate(&bytes, post, minimum_short_side)?,
            };
            if !streamed && flatten_transparency && has_transparency(&decoded) {
                let flattened = flatten_on_white(&decoded);
                let format = match post.file_ext.as_str() {
                    "png" => image::ImageFormat::Png,
                    "webp" => image::ImageFormat::WebP,
                    _ => image::ImageFormat::Jpeg,
                };
                let mut encoded = Cursor::new(Vec::new());
                flattened
                    .write_to(&mut encoded, format)
                    .map_err(|_| IngestError::InvalidMedia)?;
                let stored_bytes = encoded.into_inner();
                if wrote_original {
                    // Never truncate the provider's file in place. A different
                    // name could reference that inode even in a private stage.
                    use std::io::Write;
                    let mut temp = storage(tempfile::NamedTempFile::new_in(staging.path()))?;
                    storage(temp.write_all(&stored_bytes))?;
                    storage(temp.as_file().sync_all())?;
                    storage(temp.persist(&original))?;
                } else {
                    durable_write(&original, &stored_bytes)?;
                }
                (flattened, std::borrow::Cow::Owned(stored_bytes))
            } else {
                if !wrote_original {
                    durable_write(&original, &bytes)?;
                } else {
                    // A provider may have completed its write without flushing to disk.
                    storage(
                        fs::OpenOptions::new()
                            .write(true)
                            .open(&original)
                            .and_then(|f| f.sync_all()),
                    )?;
                }
                (decoded, std::borrow::Cow::Borrowed(bytes.as_slice()))
            }
        };
        // Prepare files privately before locking promotion/commit against dedup deletion.
        let mut preview = storage(fs::File::create_new(staging.path().join("preview.png")))?;
        storage(
            stored_image
                .thumbnail(384, 384)
                .write_to(&mut preview, image::ImageFormat::Png),
        )?;
        storage(preview.sync_all())?;
        drop(preview);
        // The working file already is the full download unless normalization changed it.
        if receipt.is_none() && bytes.as_slice() != stored_bytes.as_ref() {
            durable_write(
                &staging
                    .path()
                    .join(format!("downloaded-original.{}", post.file_ext)),
                &bytes,
            )?;
        }
        durable_write(
            &staging.path().join("original.raw_tags.txt"),
            post.tag_string.as_bytes(),
        )?;
        durable_write(&staging.path().join("original.tags.txt"), b"")?;
        durable_write(&staging.path().join("original.txt"), b"")?;
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        if post.id != 0 {
            // A different worker can finish a deletion while a transfer is in progress.
            self.ensure_download_allowed(post, Some(&source_sha256))?;
            if let Some(MediaId(id)) = self.has_source_locked(post, collection, Some(&bytes))? {
                let media = self.media_by_id(id)?.ok_or(IngestError::Storage)?;
                return Ok((media, false));
            }
        }
        let existing: Option<(i64, String)> = storage(
            self.connection
                .query_row(
                    "SELECT id, metadata FROM media WHERE md5=?1",
                    [&post.md5],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional(),
        )?;
        if let Some((existing_id, json)) = existing {
            let mut media: StoredMedia = storage(serde_json::from_str(&json))?;
            media.id = existing_id;
            let incoming = BlobId::from_sha256_hex(&source_sha256, bytes.len() as u64)
                .ok_or(IngestError::Integrity)?;
            let matches = if media.post.file_size == 0 {
                // Pre-v2 records sometimes lack length. Preserve their digest-only
                // lookup, but never substitute an edit for a missing original.
                media.source_digest() == Some(source_sha256.as_str())
            } else {
                media.source_blob_id() == Some(incoming)
            };
            if !matches {
                return Err(IngestError::Integrity);
            }
            local_preflight::verify_reuse(self, &root, &media, &bytes, &source_sha256, &post.md5)?;
            if preserve_existing_post {
                let tx = storage(
                    self.connection
                        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
                )?;
                storage(tx.execute(
                    "INSERT OR IGNORE INTO collection_media VALUES(?1,?2)",
                    params![collection, existing_id],
                ))?;
                storage(tx.commit())?;
                let refreshed = self.media_by_id(existing_id)?.ok_or(IngestError::Storage)?;
                return Ok((refreshed, false));
            }
            media.post = post.clone();
            media
                .artist_scope
                .extend(self.artist_scope_for_collection(collection)?);
            media.collections = self.associations(post, collection, &media.artist_scope)?;
            self.commit_media(&media, None, None)?;
            let current = self.media_by_id(media.id)?.ok_or(IngestError::Storage)?;
            self.finish_import_tags(&current)?;
            return Ok((current, false));
        }
        let directory = root.join("originals").join(&post.md5);
        let artist_scope = self.artist_scope_for_collection(collection)?;
        let media = StoredMedia {
            training_master: receipt,
            id: 0,
            post: post.clone(),
            path: directory.join(filename),
            thumbnail: directory.join("preview.png"),
            sha256: format!("{:x}", Sha256::digest(&stored_bytes)),
            source_sha256,
            collections: self.associations(post, collection, &artist_scope)?,
            artist_scope,
            character_override: Default::default(),
            keep,
            minimum_short_side,
            flatten_transparency,
            edit: None,
        };
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(IngestError::Cancelled);
        }
        if let Some(lease) = lease {
            storage(lease.check(&root))?;
            self.publish_import(&media, staging)?;
            drop(lease);
        } else {
            self.publish_import(&media, staging)?;
        }
        let json: String = storage(self.connection.query_row(
            "SELECT metadata FROM media WHERE md5=?1",
            [&post.md5],
            |r| r.get(0),
        ))?;
        let mut imported: StoredMedia = storage(serde_json::from_str(&json))?;
        imported.id = storage(self.connection.query_row(
            "SELECT id FROM media WHERE md5=?1",
            [&post.md5],
            |r| r.get(0),
        ))?;
        self.finish_import_tags(&imported)?;
        let final_media = self.media_by_id(imported.id)?.ok_or(IngestError::Storage)?;
        Ok((final_media, true))
    }
}

fn pixiv_without_source_md5(post: &SourcePost) -> bool {
    post.provider == bdm_domain::sources::SourceProvider::Pixiv && post.md5.is_empty()
}
