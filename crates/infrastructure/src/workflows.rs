mod deletion_receipt;
pub use deletion_receipt::{PhysicalDeletionReceipt, VolumeObservation};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionCheckPhase {
    /// No new journal row exists yet.
    BeforeIntent,
    /// The exact row created by this invocation exists; no media has been moved or deleted.
    BeforeCommit,
}

type DeletionVerifier<'a> =
    dyn Fn(&SqliteCatalog, &StoredMedia, DeletionCheckPhase) -> Result<(), IngestError> + 'a;

mod private_visual;
use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_domain::{
    dedup::DuplicateCandidate,
    ingest::{CharacterHierarchyOverride, StoredMedia},
    tags::{CharacterHierarchyCheck, NormalizedTags, TagRules},
};
use bdm_ports::IngestError;
pub use private_visual::PrivateVisualBatch;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, io::Write, path::Path};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CharacterDiscoveryReport {
    pub checked: usize,
    pub skipped_cached: usize,
    pub proposed: Vec<(String, String)>,
    pub verified: Vec<(String, String)>,
    pub pending_total: usize,
    pub verified_total: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowJob {
    pub dismissed: bool,
    pub id: i64,
    pub kind: String,
    pub ids: Vec<i64>,
    pub cursor: usize,
    pub state: String,
    pub error: Option<String>,
    pub profile_id: String,
    pub mode: String,
    pub accepted: BTreeSet<i64>,
    pub deferred: Vec<i64>,
    pub fallback: usize,
    pub recovery: Vec<i64>,
    pub destination: String,
    /// "flat" for training-ready image/TXT pairs; empty means legacy folder layout.
    pub export_layout: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub export_fingerprint: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub export_summary: String,
    /// Optional precision refinement hint sent to V4 joint annotation.
    #[serde(default)]
    pub user_hint: String,
    pub analysis_attempts: std::collections::BTreeMap<i64, u32>,
    pub analysis_errors: std::collections::BTreeMap<i64, Vec<String>>,
    pub analysis_scope: BTreeSet<i64>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub ai_inputs: std::collections::BTreeMap<i64, String>,
    pub review_similarity: Option<f32>,
    pub dedup_removed: usize,
    pub dedup_stats_recorded: bool,
    pub dedup_review_pairs: BTreeSet<(i64, i64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextArtifact {
    pub media_id: i64,
    pub kind: String,
    pub content: String,
    pub state: String,
    pub reviewed: bool,
    pub provenance: String,
}

impl TextArtifact {
    /// Human confirmation is independent of whether a usable output exists.
    pub fn is_generated_output(&self) -> bool {
        self.provenance != "local-normalization-v1"
            && !self.provenance.is_empty()
            && matches!(self.state.as_str(), "complete" | "needs_review")
            && !self.content.trim().is_empty()
    }
}

/// DCT-based 64-bit pHash; distance is a candidate signal, never byte identity.
pub fn phash(path: &Path) -> Result<u64, IngestError> {
    let image = storage(image::open(path))?
        .resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
        .to_luma8();
    // pHash evaluates 64 low-frequency DCT coefficients. Precompute the 256
    // cosine terms once per image instead of computing ~131k transcendental
    // functions in the innermost pixel loops. Accumulation order is unchanged.
    let cosine: [[f64; 32]; 8] = std::array::from_fn(|frequency| {
        std::array::from_fn(|position| {
            ((2 * position + 1) as f64 * frequency as f64 * std::f64::consts::PI / 64.0).cos()
        })
    });
    let mut values = Vec::with_capacity(64);
    for v in 0..8 {
        for u in 0..8 {
            let mut sum = 0.0;
            for y in 0..32 {
                for x in 0..32 {
                    sum += f64::from(image.get_pixel(x, y).0[0])
                        * cosine[u as usize][x as usize]
                        * cosine[v as usize][y as usize];
                }
            }
            values.push(sum);
        }
    }
    let mut sorted = values[1..].to_vec();
    sorted.sort_by(f64::total_cmp);
    let median = sorted[sorted.len() / 2];
    Ok(values
        .iter()
        .enumerate()
        .skip(1)
        .fold(0, |hash, (i, v)| hash | u64::from(*v > median) << i))
}

// A journal is recovery data, not authorization. Old releases serialized a bare
// StoredMedia for both implicit similarity removals and user-confirmed deletions.
// An envelope also makes those rows fail closed if an older binary is reopened.
#[derive(Serialize, Deserialize)]
enum InterruptedDeletion {
    ReviewRequiredV1(StoredMedia),
    StagedV2(StoredMedia, String),
}

// Only a recorded, same-volume staging directory may be restored. Never
// replace an entry that appeared at the original path after a crash.
fn deletion_stage(media: &StoredMedia, nonce: &str) -> Result<std::path::PathBuf, IngestError> {
    let dir = media.path.parent().ok_or(IngestError::Integrity)?;
    let root = dir.parent().ok_or(IngestError::Integrity)?;
    if nonce.len() != 32
        || !nonce.bytes().all(|v| v.is_ascii_hexdigit())
        || dir.file_name().and_then(|v| v.to_str()) != Some(&media.post.md5)
        || root.file_name().and_then(|v| v.to_str()) != Some("originals")
        || !storage(fs::symlink_metadata(root))?.is_dir()
    {
        return Err(IngestError::Integrity);
    }
    Ok(root.join(format!(".bdm-delete-{nonce}")))
}

fn restore_stage(media: &StoredMedia, nonce: &str) -> Result<(), IngestError> {
    let stage = deletion_stage(media, nonce)?;
    if !storage(stage.try_exists())? {
        return Ok(());
    }
    if !storage(fs::symlink_metadata(&stage))?.is_dir() {
        return Err(IngestError::Integrity);
    }
    let mut staged = media.clone();
    staged.path = stage.join(media.path.file_name().ok_or(IngestError::Integrity)?);
    if !matches_working_file(&staged) {
        return Err(IngestError::Integrity);
    }
    crate::ingest::publication::promote(&stage, media.path.parent().ok_or(IngestError::Integrity)?)
}

pub(crate) fn verify_delete_text(
    db: &rusqlite::Connection,
    media: &StoredMedia,
) -> Result<(), IngestError> {
    for (kind, ext) in [("tags", "tags.txt"), ("caption", "txt")] {
        let saved: Option<String> = storage(
            db.query_row(
                "SELECT content FROM text_artifacts WHERE media_id=?1 AND kind=?2 AND is_current=1",
                params![media.id, kind],
                |r| r.get(0),
            )
            .optional(),
        )?;
        if storage(fs::read(media.path.with_extension(ext)))?
            != saved.unwrap_or_default().as_bytes()
        {
            return Err(IngestError::Integrity);
        }
    }
    Ok(())
}

pub(crate) fn matches_working_file(media: &StoredMedia) -> bool {
    if !fs::symlink_metadata(&media.path).is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    let Ok(mut file) = fs::File::open(&media.path) else {
        return false;
    };
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).is_ok() && format!("{:x}", hash.finalize()) == media.sha256
}

// The import keeps the primary post immutable when binding more sources.
// Do not silently discard a manually replaced raw sidecar or source archive.
fn verify_deletion_assets(media: &StoredMedia) -> Result<(), IngestError> {
    crate::editing::verify_preserved_originals(media)?;
    let raw = media.path.with_extension("raw_tags.txt");
    if crate::ingest::publication::present(&raw, false)?
        && (storage(fs::metadata(&raw))?.len() != media.post.tag_string.len() as u64
            || storage(fs::read(&raw))? != media.post.tag_string.as_bytes())
    {
        return Err(IngestError::Integrity);
    }
    Ok(())
}

fn delete_targets(media: &StoredMedia) -> Result<Vec<std::path::PathBuf>, IngestError> {
    let directory = media.path.parent().ok_or(IngestError::Integrity)?;
    let originals = directory.parent().ok_or(IngestError::Integrity)?;
    if directory.file_name().and_then(|v| v.to_str()) != Some(&media.post.md5)
        || originals.file_name().and_then(|v| v.to_str()) != Some("originals")
        || media.path.file_stem().and_then(|v| v.to_str()) != Some("original")
        || media.post.md5.len() != 32
        || !media.post.md5.bytes().all(|b| b.is_ascii_hexdigit())
        || storage(directory.canonicalize())?.parent()
            != Some(storage(originals.canonicalize())?.as_path())
        || !storage(fs::symlink_metadata(directory))?.is_dir()
        || !storage(fs::symlink_metadata(originals))?.is_dir()
        || !matches_working_file(media)
    {
        return Err(IngestError::Integrity);
    }
    verify_deletion_assets(media)?;
    // Never recursively erase an originals folder: it may also contain files
    // added by the user, temporary repairs or another tool's recovery data.
    let mut files = Vec::new();
    let downloaded = directory.join(format!("downloaded-original.{}", media.post.file_ext));
    for entry in storage(fs::read_dir(directory))? {
        let entry = storage(entry)?;
        let path = entry.path();
        if !storage(entry.file_type())?.is_file() {
            return Err(IngestError::Integrity);
        }
        if path == media.path {
            continue;
        }
        if path != downloaded
            && media
                .edit
                .as_ref()
                .and_then(|e| e.source_archive.as_ref())
                .is_none_or(|archive| archive.path != path)
            && !matches!(
                entry.file_name().to_str(),
                Some(
                    "original.raw_tags.txt"
                        | "original.tags.txt"
                        | "original.txt"
                        | "preview.png"
                        | "inpainting-mask.png"
                        | ".png-output.json"
                        | ".edit-source"
                        | ".edit-parent.json"
                )
            )
        {
            return Err(IngestError::Integrity);
        }
        files.push(path);
    }
    files.sort();
    files.push(media.path.clone());
    Ok(files)
}

impl SqliteCatalog {
    /// Archive progress records only; preserve outputs, retry metadata and audit history.
    pub fn dismiss_task(&mut self, download: bool, id: i64) -> Result<(), IngestError> {
        let table = if download {
            "ingest_jobs"
        } else {
            "workflow_jobs"
        };
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        let metadata: String = storage(tx.query_row(
            &format!("SELECT metadata FROM {table} WHERE id=?1"),
            [id],
            |row| row.get(0),
        ))?;
        let mut metadata: serde_json::Value = storage(serde_json::from_str(&metadata))?;
        if matches!(metadata["state"].as_str(), Some("running" | "queued")) {
            return Err(IngestError::InvalidMedia);
        }
        metadata["dismissed"] = serde_json::Value::Bool(true);
        storage(tx.execute(
            &format!("UPDATE {table} SET metadata=?2 WHERE id=?1"),
            params![id, storage(serde_json::to_string(&metadata))?],
        ))?;
        storage(tx.execute(
            "INSERT INTO audit_log(action,metadata) VALUES('dismiss_task',?1)",
            [serde_json::json!({"download":download,"id":id}).to_string()],
        ))?;
        storage(tx.commit())
    }

    pub fn tag_rules(&self) -> Result<TagRules, IngestError> {
        let json: String = storage(self.connection.query_row(
            "SELECT metadata FROM tag_rules WHERE id=1",
            [],
            |row| row.get(0),
        ))?;
        let mut rules: TagRules = storage(serde_json::from_str(&json))?;
        private_visual::load(&self.connection, &mut rules)?;
        Ok(rules)
    }
    pub fn save_tag_rules(&mut self, rules: &TagRules) -> Result<(), IngestError> {
        rules
            .validate_characters()
            .map_err(|_| IngestError::InvalidMedia)?;
        let json = storage(serde_json::to_string(rules))?;
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        let changed = storage(tx.execute(
            "UPDATE tag_rules SET metadata=?1 WHERE id=1 AND metadata IS NOT ?1",
            [&json],
        ))?;
        if changed != 0 {
            storage(tx.execute(
                "INSERT INTO audit_log(action,metadata) VALUES('tag_rules',?1)",
                [&json],
            ))?;
        }
        storage(tx.commit())
    }
    pub fn recover_workflows(&mut self) -> Result<(), IngestError> {
        // The control plane owns managed jobs and reconciles expired workers.
        // Opening the GUI must not overwrite a live daemon's state snapshot.
        storage(self.connection.execute(
            "UPDATE workflow_jobs SET metadata=json_set(metadata,'$.state','interrupted')
             WHERE json_extract(metadata,'$.state') IN ('running','queued')
             AND NOT EXISTS(SELECT 1 FROM agent_jobs WHERE agent_jobs.id=workflow_jobs.id)",
            [],
        ))?;
        Ok(())
    }
    pub fn list_artifacts(&self) -> Result<Vec<TextArtifact>, IngestError> {
        let mut query = storage(self.connection.prepare(
            "SELECT media_id,kind,content,state,reviewed,provenance FROM text_artifacts WHERE is_current=1",
        ))?;
        storage(
            query
                .query_map([], |row| {
                    Ok(TextArtifact {
                        media_id: row.get(0)?,
                        kind: row.get(1)?,
                        content: row.get(2)?,
                        state: row.get(3)?,
                        reviewed: row.get(4)?,
                        provenance: row.get(5)?,
                    })
                })
                .and_then(|rows| rows.collect()),
        )
    }
    pub fn review_artifact(&mut self, id: i64, kind: &str) -> Result<(), IngestError> {
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        crate::agent::recycle::require_active(&tx, id)?;
        let changed = storage(tx.execute(
            "UPDATE text_artifacts SET reviewed=1,state='complete'
             WHERE media_id=?1 AND kind=?2 AND is_current=1
               AND (reviewed IS NOT 1 OR state IS NOT 'complete')",
            params![id, kind],
        ))?;
        if changed != 0 {
            storage(tx.execute(
                "INSERT INTO audit_log(action,metadata) VALUES('review_text',?1)",
                [format!("media={id} kind={kind}")],
            ))?;
        }
        storage(tx.commit())
    }
    pub fn write_artifact(
        &mut self,
        media: &StoredMedia,
        kind: &str,
        content: &str,
        provenance: &str,
        state: &str,
    ) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        self.write_artifact_locked(media, kind, content, provenance, state, false)
    }

    /// An explicit new AI optimization may replace a previously reviewed version.
    /// Source provenance is untouched; the old artifact remains in version history.
    pub fn write_ai_artifact(
        &mut self,
        media: &StoredMedia,
        kind: &str,
        content: &str,
        provenance: &str,
    ) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        self.write_artifact_locked(media, kind, content, provenance, "complete", true)
    }

    pub fn save_annotation_details(
        &self,
        media_id: i64,
        details: &crate::ai::AnnotationDetails,
    ) -> Result<(), IngestError> {
        let json = storage(serde_json::to_string(details))?;
        storage(self.connection.execute(
            "INSERT INTO media_quality(media_id,aesthetic,watermark_free,provenance) VALUES(?1,NULL,NULL,?2)
             ON CONFLICT(media_id) DO UPDATE SET provenance=excluded.provenance
             WHERE media_quality.provenance IS NOT excluded.provenance",
            params![media_id, json],
        ))?;
        Ok(())
    }

    pub fn list_annotation_details(
        &self,
    ) -> Result<std::collections::BTreeMap<i64, crate::ai::AnnotationDetails>, IngestError> {
        let mut query = storage(
            self.connection
                .prepare("SELECT media_id,provenance FROM media_quality"),
        )?;
        let rows: Vec<(i64, String)> = storage(
            query
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .and_then(|rows| rows.collect()),
        )?;
        let mut out = std::collections::BTreeMap::new();
        for (media_id, provenance) in rows {
            if let Some(details) = crate::catalog::projection::annotation_details(&provenance) {
                out.insert(media_id, details);
            }
        }
        Ok(out)
    }

    pub(crate) fn write_artifact_locked(
        &mut self,
        media: &StoredMedia,
        kind: &str,
        content: &str,
        provenance: &str,
        state: &str,
        replace_reviewed: bool,
    ) -> Result<(), IngestError> {
        self.write_artifact_record_locked(
            media,
            kind,
            content,
            provenance,
            state,
            (replace_reviewed, None),
        )
    }
    fn write_artifact_record_locked(
        &mut self,
        media: &StoredMedia,
        kind: &str,
        content: &str,
        provenance: &str,
        state: &str,
        review: (bool, Option<bool>),
    ) -> Result<(), IngestError> {
        let (replace_reviewed, preserved_reviewed) = review;
        if !matches!(kind, "tags" | "caption") || content.len() > 64 * 1024 {
            return Err(IngestError::InvalidMedia);
        }
        let rules = self.tag_rules()?;
        let filtered = if kind == "caption" {
            bdm_domain::tags::filter_media_caption(content, media, &rules)
        } else {
            bdm_domain::tags::filter_media_tags(content, true, media, &rules)
        };
        let content = filtered.as_str();
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        let reviewed:Option<bool>=storage(tx.query_row("SELECT reviewed FROM text_artifacts WHERE media_id=?1 AND kind=?2 AND is_current=1",params![media.id,kind],|row|row.get(0)).optional())?;
        if reviewed == Some(true) && !replace_reviewed {
            return Ok(());
        }
        let (temporary, target) = Self::stage_text(
            &tx,
            media,
            kind,
            content,
            provenance,
            state,
            preserved_reviewed.unwrap_or(false),
        )?;
        storage(tx.commit())?;
        // Database content is authoritative; startup materializes interrupted sidecar writes.
        storage(temporary.persist(&target))?;
        Ok(())
    }

    pub(crate) fn stage_text(
        tx: &rusqlite::Transaction<'_>,
        media: &StoredMedia,
        kind: &str,
        content: &str,
        provenance: &str,
        state: &str,
        reviewed: bool,
    ) -> Result<(tempfile::NamedTempFile, std::path::PathBuf), IngestError> {
        crate::agent::recycle::require_active(tx, media.id)?;
        let target = media
            .path
            .with_extension(if kind == "tags" { "tags.txt" } else { "txt" });
        let mut temporary = storage(tempfile::NamedTempFile::new_in(
            target.parent().ok_or(IngestError::Storage)?,
        ))?;
        storage(temporary.write_all(content.as_bytes()))?;
        storage(temporary.as_file().sync_all())?;
        storage(tx.execute(
            "UPDATE text_artifacts SET is_current=0 WHERE media_id=?1 AND kind=?2 AND is_current=1",
            params![media.id, kind],
        ))?;
        storage(tx.execute("INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state,reviewed) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![media.id,kind,content,format!("{:x}",Sha256::digest(content.as_bytes())),provenance,state,reviewed]))?;
        Ok((temporary, target))
    }

    /// Deterministic prefix repair under existing verified rules. Never infer a
    /// relationship, rewrite raw source data, or overwrite an externally edited TXT.
    pub fn repair_character_outputs(
        &mut self,
        ids: &[i64],
        apply: bool,
    ) -> Result<serde_json::Value, IngestError> {
        let selected: BTreeSet<_> = ids.iter().copied().collect();
        if selected.len() != ids.len()
            || selected.is_empty()
            || selected.len() > 64
            || selected.iter().any(|id| *id <= 0)
        {
            return Err(IngestError::InvalidMedia);
        }
        let lock = self.media_lock.clone();
        let _guard = if apply {
            Some(lock.lock().map_err(|_| IngestError::Storage)?)
        } else {
            None
        };
        let rules = self.tag_rules()?;
        rules
            .validate_characters()
            .map_err(|_| IngestError::InvalidMedia)?;
        let mut items = Vec::new();
        let mut written = 0;
        for id in selected {
            if apply {
                let leased:bool=storage(self.connection.query_row("SELECT EXISTS(SELECT 1 FROM agent_work WHERE media_id=?1 AND lease IS NOT NULL AND expires>unixepoch())",[id],|r|r.get(0)))?;
                if leased {
                    return Err(IngestError::Feedback {
                        code: "media_leased",
                        message: "Release active work before repairing its saved identities",
                        next: None,
                    });
                }
            }
            let media = self.media_by_id(id)?.ok_or(IngestError::InvalidMedia)?;
            let check = rules.evaluate_media_characters(&media);
            let mut q=storage(self.connection.prepare("SELECT kind,content,state,reviewed,provenance FROM text_artifacts WHERE media_id=?1 AND is_current=1 AND kind IN ('caption','tags') ORDER BY kind"))?;
            let artifacts: Vec<TextArtifact> = storage(
                q.query_map([id], |r| {
                    Ok(TextArtifact {
                        media_id: id,
                        kind: r.get(0)?,
                        content: r.get(1)?,
                        state: r.get(2)?,
                        reviewed: r.get(3)?,
                        provenance: r.get(4)?,
                    })
                })
                .and_then(|r| r.collect()),
            )?;
            drop(q);
            let mut media_changed = false;
            for artifact in artifacts {
                let corrected = if artifact.kind == "caption" {
                    bdm_domain::tags::filter_media_caption(&artifact.content, &media, &rules)
                } else {
                    bdm_domain::tags::filter_media_tags(&artifact.content, true, &media, &rules)
                };
                if corrected == artifact.content {
                    continue;
                }
                media_changed = true;
                let sidecar = media.path.with_extension(if artifact.kind == "caption" {
                    "txt"
                } else {
                    "tags.txt"
                });
                let protected =
                    !fs::read(&sidecar).is_ok_and(|bytes| bytes == artifact.content.as_bytes());
                if apply && !protected {
                    self.write_artifact_record_locked(
                        &media,
                        &artifact.kind,
                        &corrected,
                        &artifact.provenance,
                        &artifact.state,
                        (true, Some(artifact.reviewed)),
                    )?;
                    self.audit("character_prefix_repair",&serde_json::json!({"id":id,"kind":artifact.kind,"previous_sha256":format!("{:x}",Sha256::digest(artifact.content.as_bytes())),"sha256":format!("{:x}",Sha256::digest(corrected.as_bytes())),"preserved_reviewed":artifact.reviewed}).to_string())?;
                    written += 1;
                }
                items.push(serde_json::json!({"media_id":id,"kind":artifact.kind,"changed":true,"written":apply&&!protected,"manual_or_missing_sidecar_preserved":protected,"ambiguous_bases":check.ambiguous_bases,"needs_character_review":!check.ambiguous_bases.is_empty()}));
            }
            if !media_changed && !check.ambiguous_bases.is_empty() {
                items.push(serde_json::json!({"media_id":id,"kind":"character_check","changed":false,"written":false,"manual_or_missing_sidecar_preserved":false,"ambiguous_bases":check.ambiguous_bases,"needs_character_review":true}));
            }
        }
        Ok(
            serde_json::json!({"items":items,"files_written":written,"apply":apply,"raw_source_modified":false}),
        )
    }

    pub fn set_media_character_override(
        &mut self,
        media_id: i64,
        keep_bases: BTreeSet<String>,
        drop_bases: BTreeSet<String>,
    ) -> Result<CharacterHierarchyCheck, IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        crate::agent::recycle::require_active(&self.connection, media_id)?;
        let mut media = self
            .media_by_id(media_id)?
            .ok_or(IngestError::InvalidMedia)?;
        let rules = self.tag_rules()?;
        let valid_chars = rules.evaluate_media_characters(&media).raw_characters;
        let normalize_set = |input: BTreeSet<String>| -> Result<BTreeSet<String>, IngestError> {
            let mut out = BTreeSet::new();
            for raw in input {
                let canonical = rules.canonical(raw.trim());
                if canonical.is_empty() || !valid_chars.contains(&canonical) {
                    return Err(IngestError::InvalidMedia);
                }
                out.insert(canonical);
            }
            Ok(out)
        };
        let keep_bases = normalize_set(keep_bases)?;
        let drop_bases = normalize_set(drop_bases)?;
        if !keep_bases.is_disjoint(&drop_bases) {
            return Err(IngestError::InvalidMedia);
        }
        let next = CharacterHierarchyOverride {
            keep_bases,
            drop_bases,
        };
        storage(self.connection.execute(
            "UPDATE media SET metadata=json_set(metadata,'$.character_override',json(?2)) WHERE id=?1",
            params![media_id, storage(serde_json::to_string(&next))?],
        ))?;
        self.audit(
            "character_override",
            &serde_json::json!({"media_id": media_id, "character_override": next}).to_string(),
        )?;
        media.character_override = next;
        Ok(rules.evaluate_media_characters(&media))
    }

    pub fn discover_character_implications(
        &mut self,
        provider: &dyn bdm_ports::TagProvider,
        scope_tags: Option<&BTreeSet<String>>,
        refresh: bool,
        auto_verify: bool,
        throttle: bool,
    ) -> Result<CharacterDiscoveryReport, IngestError> {
        let mut rules = self.tag_rules()?;
        let mut report = CharacterDiscoveryReport::default();
        let candidates: Vec<String> = rules
            .categories
            .iter()
            .filter(|(name, cat)| {
                **cat == 4 && scope_tags.is_none_or(|scope| scope.contains(*name))
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in candidates {
            if !refresh && rules.discovered_characters.contains(&name) {
                report.skipped_cached += 1;
                continue;
            }
            report.checked += 1;
            let bases = provider.character_implications(&name)?;
            for base in bases {
                let canonical_base = rules.canonical(&base);
                let canonical_variant = rules.canonical(&name);
                if rules.rejected_characters.iter().any(|(b, v)| {
                    rules.canonical(b) == canonical_base && rules.canonical(v) == canonical_variant
                }) || rules.characters.iter().any(|r| {
                    rules.canonical(&r.base) == canonical_base
                        && rules.canonical(&r.variant) == canonical_variant
                }) {
                    continue;
                }
                let known_char = rules.categories.get(&base) == Some(&4)
                    || rules.categories.get(&canonical_base) == Some(&4)
                    || provider.lookup(&base)?.is_some_and(|tag| tag.category == 4);
                if !known_char {
                    continue;
                }
                rules.categories.insert(base.clone(), 4);
                if auto_verify {
                    if rules.accept_character_implication(&base, &name) {
                        report.verified.push((base, name.clone()));
                    }
                } else if rules.propose_character_implication(&base, &name) {
                    report.proposed.push((base, name.clone()));
                }
            }
            rules.discovered_characters.insert(name);
            self.save_tag_rules(&rules)?;
            if throttle {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
        report.pending_total = rules.characters.iter().filter(|r| !r.verified).count();
        report.verified_total = rules.characters.iter().filter(|r| r.verified).count();
        Ok(report)
    }
    pub fn materialize_artifacts(&self) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        self.materialize_artifacts_locked(None)
    }

    /// V2 writers already emit durable changes in the database transaction
    /// before they publish a staged sidecar. Replay affected IDs only after
    /// the initial sweep; any event gap falls back to the streaming sweep.
    pub fn materialize_desktop_artifacts(&self) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        storage(self.connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS desktop_artifact_cursor (
               id INTEGER PRIMARY KEY CHECK(id=1), event_id INTEGER NOT NULL CHECK(event_id>=0));",
        ))?;
        let current = storage(
            self.connection
                .query_row(
                    "SELECT event_id FROM desktop_artifact_cursor WHERE id=1",
                    [],
                    |r| r.get(0),
                )
                .optional(),
        )?;
        let initial = self.changes_since(current.unwrap_or(0), 256)?;
        let target = initial.head;
        if current.is_none() || initial.snapshot_required {
            self.materialize_artifacts_locked(None)?;
        } else {
            let mut page = initial;
            loop {
                if page.snapshot_required {
                    self.materialize_artifacts_locked(None)?;
                    break;
                }
                let mut affected = BTreeSet::new();
                for event in page
                    .events
                    .into_iter()
                    .take_while(|event| event.id <= target)
                {
                    if matches!(event.topic.as_str(), "annotation" | "media" | "review") {
                        affected.insert(event.entity_id);
                    }
                }
                for id in affected {
                    self.materialize_artifacts_locked(Some(id))?;
                }
                if page.next_cursor >= target {
                    break;
                }
                page = self.changes_since(page.next_cursor, 256)?;
            }
        }
        // On partial failure the cursor is not advanced; writes are byte-checked
        // before replay. Do not include events arriving beyond the pinned bound.
        storage(self.connection.execute(
            "INSERT INTO desktop_artifact_cursor VALUES(1,?1)
             ON CONFLICT(id) DO UPDATE SET event_id=excluded.event_id
             WHERE event_id IS NOT excluded.event_id",
            [target],
        ))?;
        Ok(())
    }

    fn materialize_artifacts_locked(&self, id: Option<i64>) -> Result<(), IngestError> {
        // Stream only current, writable materializations. The former loop held
        // all media and all artifacts and searched the media list for each artifact.
        let base = "SELECT json_extract(m.metadata,'$.path'), a.kind, a.content
                    FROM text_artifacts a JOIN media m ON m.id=a.media_id
                    WHERE a.is_current=1
                      AND NOT EXISTS(SELECT 1 FROM deletion_journal d WHERE d.media_id=m.id)
                      AND NOT EXISTS(SELECT 1 FROM agent_reviews r WHERE r.media_id=m.id AND r.decision='recycled')";
        // Do not use an optional OR constraint: changed IDs need a point lookup.
        let sql = if id.is_some() {
            format!("{base} AND a.media_id=?1")
        } else {
            base.to_owned()
        };
        let mut query = storage(self.connection.prepare_cached(&sql))?;
        let rows = storage(query.query_map(rusqlite::params_from_iter(id), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        }))?;
        for row in rows {
            let (file, kind, content) = storage(row)?;
            let path = std::path::PathBuf::from(file).with_extension(if kind == "tags" {
                "tags.txt"
            } else {
                "txt"
            });
            if fs::read_to_string(&path).ok().as_deref() != Some(&content) {
                let mut temp = storage(tempfile::NamedTempFile::new_in(
                    path.parent().ok_or(IngestError::Storage)?,
                ))?;
                storage(temp.write_all(content.as_bytes()))?;
                storage(temp.as_file().sync_all())?;
                storage(temp.persist(path))?;
            }
        }
        Ok(())
    }
    pub fn normalize_media(&mut self, media: &StoredMedia) -> Result<NormalizedTags, IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        self.normalize_media_locked(media)
    }

    pub(crate) fn normalize_media_locked(
        &mut self,
        media: &StoredMedia,
    ) -> Result<NormalizedTags, IngestError> {
        let rules = self.tag_rules()?;
        let result = bdm_domain::tags::normalize_media_tags(media, &rules);
        let current: Option<String> = storage(self.connection.query_row(
            "SELECT provenance FROM text_artifacts WHERE media_id=?1 AND kind='tags' AND is_current=1",
            [media.id], |r| r.get(0),
        ).optional())?;
        // Metadata refresh cannot replace an AI or manually edited artifact.
        if current.is_some_and(|p| p != "local-normalization-v1") {
            if !result.warnings.is_empty() {
                storage(self.connection.execute("UPDATE text_artifacts SET state='needs_review' WHERE media_id=?1 AND kind='tags' AND is_current=1 AND reviewed=0",[media.id]))?;
            }
            return Ok(result);
        }
        self.write_artifact_locked(
            media,
            "tags",
            &result.tags.join(", "),
            "local-normalization-v1",
            if result.warnings.is_empty() {
                "complete"
            } else {
                "needs_review"
            },
            false,
        )?;
        Ok(result)
    }
    pub fn new_workflow(&mut self, kind: &str, ids: Vec<i64>) -> Result<WorkflowJob, IngestError> {
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        storage(tx.execute(
            "INSERT INTO workflow_jobs(kind,metadata) VALUES(?1,'{}')",
            [kind],
        ))?;
        let job = WorkflowJob {
            id: tx.last_insert_rowid(),
            kind: kind.into(),
            ids,
            state: "queued".into(),
            fallback: 8,
            ..Default::default()
        };
        storage(tx.execute(
            "UPDATE workflow_jobs SET metadata=?2 WHERE id=?1",
            params![job.id, storage(serde_json::to_string(&job))?],
        ))?;
        storage(tx.commit())?;
        Ok(job)
    }
    pub fn save_workflow(&mut self, job: &WorkflowJob) -> Result<(), IngestError> {
        storage(self.connection.execute(
            "UPDATE workflow_jobs SET metadata=?2 WHERE id=?1",
            params![job.id, storage(serde_json::to_string(job))?],
        ))?;
        Ok(())
    }
    pub fn list_workflows(&self) -> Result<Vec<WorkflowJob>, IngestError> {
        let mut query = storage(
            self.connection
                .prepare("SELECT metadata FROM workflow_jobs ORDER BY id DESC"),
        )?;
        storage(
            query
                .query_map([], |row| row.get::<_, String>(0))
                .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>()),
        )?
        .into_iter()
        .map(|s| storage(serde_json::from_str(&s)))
        .collect()
    }
    pub fn list_candidates(&self) -> Result<Vec<DuplicateCandidate>, IngestError> {
        let mut query = storage(
            self.connection
                .prepare("SELECT metadata FROM duplicate_candidates ORDER BY first_id,second_id"),
        )?;
        storage(
            query
                .query_map([], |row| row.get::<_, String>(0))
                .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>()),
        )?
        .into_iter()
        .map(|s| storage(serde_json::from_str(&s)))
        .collect()
    }
    pub fn save_candidate(&mut self, pair: &DuplicateCandidate) -> Result<(), IngestError> {
        if self.candidate_rejected(pair.first, pair.second)? {
            return Ok(());
        }
        storage(self.connection.execute(
            "INSERT OR REPLACE INTO duplicate_candidates VALUES(?1,?2,?3)",
            params![
                pair.first,
                pair.second,
                storage(serde_json::to_string(pair))?
            ],
        ))?;
        Ok(())
    }
    pub fn candidate_rejected(&self, first: i64, second: i64) -> Result<bool, IngestError> {
        let json: Option<String> = storage(
            self.connection
                .query_row(
                    "SELECT metadata FROM duplicate_candidates WHERE first_id=?1 AND second_id=?2",
                    params![first, second],
                    |r| r.get(0),
                )
                .optional(),
        )?;
        json.map(|json| {
            storage(serde_json::from_str::<DuplicateCandidate>(&json))
                .map(|p| p.state == "rejected")
        })
        .transpose()
        .map(|v| v.unwrap_or(false))
    }
    pub fn audit(&self, action: &str, metadata: &str) -> Result<(), IngestError> {
        storage(self.connection.execute(
            "INSERT INTO audit_log(action,metadata) VALUES(?1,?2)",
            params![action, metadata],
        ))?;
        Ok(())
    }
    pub fn delete_media(
        &mut self,
        ids: &BTreeSet<i64>,
        survivor: Option<i64>,
        reason: &str,
    ) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        self.delete_media_locked(ids, survivor, reason)
    }

    /// Persist the exact pair reviewed by the user; stale/replaced images require a new review.
    pub fn resolve_candidate(
        &mut self,
        pair: &DuplicateCandidate,
        hashes: &[String; 2],
        survivor: Option<i64>,
    ) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        if pair.state != "pending"
            || pair.first >= pair.second
            || survivor.is_some_and(|id| id != pair.first && id != pair.second)
        {
            return Err(IngestError::Integrity);
        }
        let saved: Option<String> = storage(
            self.connection
                .query_row(
                    "SELECT metadata FROM duplicate_candidates WHERE first_id=?1 AND second_id=?2",
                    params![pair.first, pair.second],
                    |row| row.get(0),
                )
                .optional(),
        )?;
        let saved = saved
            .map(|json| storage(serde_json::from_str::<DuplicateCandidate>(&json)))
            .transpose()?;
        if saved.as_ref() != Some(pair) {
            return Err(IngestError::Integrity);
        }
        for (id, hash) in [pair.first, pair.second].into_iter().zip(hashes) {
            if self
                .media_by_id(id)?
                .is_none_or(|media| media.sha256 != *hash || !matches_working_file(&media))
            {
                return Err(IngestError::Integrity);
            }
        }
        if let Some(keep) = survivor {
            let remove = if keep == pair.first {
                pair.second
            } else {
                pair.first
            };
            self.delete_media_locked(
                &BTreeSet::from([remove]),
                Some(keep),
                "human-confirmed visual comparison; preserve associations",
            )
        } else {
            let mut rejected = pair.clone();
            rejected.state = "rejected".into();
            let tx = storage(
                self.connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
            )?;
            storage(tx.execute(
                "UPDATE duplicate_candidates SET metadata=?3 WHERE first_id=?1 AND second_id=?2",
                params![
                    pair.first,
                    pair.second,
                    storage(serde_json::to_string(&rejected))?
                ],
            ))?;
            storage(tx.execute(
                "INSERT INTO audit_log(action,metadata) VALUES('review_similarity_keep_both',?1)",
                [format!("first={} second={}", pair.first, pair.second)],
            ))?;
            storage(tx.commit())
        }
    }

    /// Explicitly undo an ignored pair without re-analysis or modifying either original.
    pub fn restore_candidate(
        &mut self,
        pair: &DuplicateCandidate,
        hashes: &[String; 2],
    ) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        if pair.state != "rejected" || pair.first >= pair.second {
            return Err(IngestError::Integrity);
        }
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        let saved: Option<String> = storage(
            tx.query_row(
                "SELECT metadata FROM duplicate_candidates WHERE first_id=?1 AND second_id=?2",
                params![pair.first, pair.second],
                |row| row.get(0),
            )
            .optional(),
        )?;
        if saved
            .map(|json| storage(serde_json::from_str::<DuplicateCandidate>(&json)))
            .transpose()?
            .as_ref()
            != Some(pair)
        {
            return Err(IngestError::Integrity);
        }
        for (id, hash) in [pair.first, pair.second].into_iter().zip(hashes) {
            let current: Option<String> = storage(
                tx.query_row("SELECT metadata FROM media WHERE id=?1", [id], |row| {
                    row.get(0)
                })
                .optional(),
            )?;
            let metadata = current.ok_or(IngestError::Integrity)?;
            let media: StoredMedia = storage(serde_json::from_str(&metadata))?;
            if media.sha256 != *hash || !matches_working_file(&media) {
                return Err(IngestError::Integrity);
            }
        }
        let mut pending = pair.clone();
        pending.state = "pending".into();
        storage(tx.execute(
            "UPDATE duplicate_candidates SET metadata=?3 WHERE first_id=?1 AND second_id=?2",
            params![
                pair.first,
                pair.second,
                storage(serde_json::to_string(&pending))?
            ],
        ))?;
        storage(tx.execute(
            "INSERT INTO audit_log(action,metadata) VALUES('review_similarity_restore',?1)",
            [format!("first={} second={}", pair.first, pair.second)],
        ))?;
        storage(tx.commit())
    }

    pub(crate) fn delete_media_locked(
        &mut self,
        ids: &BTreeSet<i64>,
        survivor: Option<i64>,
        reason: &str,
    ) -> Result<(), IngestError> {
        self.delete_media_locked_measured(ids, survivor, reason)
            .map(drop)
    }

    /// Native callers must already hold the existing media lock and trusted approval.
    /// Only a completely successful call returns a receipt. An error must never
    /// be interpreted as zero removals, authorization to retry, or permission to
    /// sweep unknown recovery directories.
    pub(crate) fn delete_media_locked_measured(
        &mut self,
        ids: &BTreeSet<i64>,
        survivor: Option<i64>,
        reason: &str,
    ) -> Result<PhysicalDeletionReceipt, IngestError> {
        self.delete_media_locked_measured_impl(ids, survivor, reason, None)
    }

    /// Reserved for trusted native delegation: one frozen item, no survivor
    /// rewrite. The verifier reads on this connection inside an IMMEDIATE
    /// transaction, twice. It must not issue a nested transaction or write or
    /// perform external actions. The caller must hold the cross-process media lock.
    pub(crate) fn delete_media_locked_measured_checked(
        &mut self,
        ids: &BTreeSet<i64>,
        survivor: Option<i64>,
        reason: &str,
        verify: impl Fn(&SqliteCatalog, &StoredMedia, DeletionCheckPhase) -> Result<(), IngestError>,
    ) -> Result<PhysicalDeletionReceipt, IngestError> {
        crate::agent::AgentService::require_rejected_cleanup()?;
        if ids.len() != 1 || survivor.is_some() {
            return Err(IngestError::Integrity);
        }
        self.delete_media_locked_measured_impl(ids, survivor, reason, Some(&verify))
    }

    fn delete_media_locked_measured_impl(
        &mut self,
        ids: &BTreeSet<i64>,
        survivor: Option<i64>,
        reason: &str,
        verify: Option<&DeletionVerifier<'_>>,
    ) -> Result<PhysicalDeletionReceipt, IngestError> {
        use rusqlite::{Transaction, TransactionBehavior::Immediate};
        fn no_unrelated_intents(
            db: &rusqlite::Connection,
            own: Option<i64>,
        ) -> Result<(), IngestError> {
            // Overwrite journal is intentionally lazy; abstain from creating it
            // as part of checking a fresh catalog or running a fixed scope.
            let has_overwrites: bool = storage(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='overwrite_journal')",
                [],
                |row| row.get(0),
            ))?;
            let overwrite_pending = has_overwrites
                && storage(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM overwrite_journal)",
                    [],
                    |row| row.get::<_, bool>(0),
                ))?;
            let delete_pending: bool = storage(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM deletion_journal WHERE ?1 IS NULL OR media_id<>?1)",
                [own],
                |row| row.get(0),
            ))?;
            if overwrite_pending || delete_pending {
                return Err(IngestError::Integrity);
            }
            Ok(())
        }
        for id in ids.iter().copied().chain(survivor) {
            crate::agent::recycle::require_active(&self.connection, id)?;
        }
        if verify.is_some() {
            // Do not let a scoped delegated operation replay other edits.
            no_unrelated_intents(&self.connection, None)?;
        } else {
            self.recover_overwrites_locked()?;
        }
        let all = ids
            .iter()
            .map(|id| self.media_by_id(*id)?.ok_or(IngestError::Storage))
            .collect::<Result<Vec<_>, _>>()?;
        let retained = survivor
            .map(|id| self.media_by_id(id)?.ok_or(IngestError::Storage))
            .transpose()?;
        if ids.is_empty() || survivor.is_some_and(|id| ids.contains(&id)) {
            return Err(IngestError::Storage);
        }
        let mut accounting = deletion_receipt::Recorder::new();
        for item in &all {
            delete_targets(item)?;
            verify_delete_text(&self.connection, item)?;
            if let Some(originals) = item.path.parent().and_then(Path::parent) {
                accounting.watch(originals);
            }
        }
        if retained
            .as_ref()
            .is_some_and(|keep| !matches_working_file(keep))
        {
            return Err(IngestError::Integrity);
        }
        let tx = storage(Transaction::new_unchecked(&self.connection, Immediate))?;
        let mut stages = Vec::new();
        for item in &all {
            if let Some(check) = verify {
                no_unrelated_intents(&tx, None)?;
                crate::agent::recycle::require_active(&tx, item.id)?;
                check(self, item, DeletionCheckPhase::BeforeIntent)?;
            }
            let nonce: String =
                storage(tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0)))?;
            let stage = deletion_stage(item, &nonce)?;
            let record = storage(serde_json::to_string(&InterruptedDeletion::StagedV2(
                item.clone(),
                nonce,
            )))?;
            storage(tx.execute(
                "INSERT INTO deletion_journal VALUES(?1,?2)",
                params![item.id, record],
            ))?;
            stages.push((stage, record));
        }
        storage(tx.commit())?;
        // Only process this invocation's explicit scope. Never drain other rows.
        for (item, (stage, expected_record)) in all.into_iter().zip(stages) {
            let directory = item.path.parent().ok_or(IngestError::Integrity)?;
            let tx = storage(Transaction::new_unchecked(&self.connection, Immediate))?;
            if let Some(check) = verify {
                no_unrelated_intents(&tx, Some(item.id))?;
                let row: Option<String> = storage(
                    tx.query_row(
                        "SELECT metadata FROM deletion_journal WHERE media_id=?1",
                        [item.id],
                        |row| row.get(0),
                    )
                    .optional(),
                )?;
                if row.as_deref() != Some(expected_record.as_str()) {
                    return Err(IngestError::Integrity);
                }
                // This is the last safe point before flags, rows or files are changed.
                // Keep the matching intent held if a guard now refuses; don't replay.
                check(self, &item, DeletionCheckPhase::BeforeCommit)?;
            }
            let files = delete_targets(&item)?;
            verify_delete_text(&tx, &item)?;
            if let Some(keep) = survivor {
                storage(tx.execute("INSERT OR IGNORE INTO collection_media SELECT collection_id,?2 FROM collection_media WHERE media_id=?1",params![item.id,keep]))?;
                storage(tx.execute(
                    "UPDATE media_sources SET media_id=?2 WHERE media_id=?1",
                    params![item.id, keep],
                ))?;
                storage(tx.execute(
                    "UPDATE text_artifacts SET is_current=0 WHERE media_id=?1",
                    [item.id],
                ))?;
                storage(tx.execute(
                    "UPDATE text_artifacts SET media_id=?2 WHERE media_id=?1",
                    params![item.id, keep],
                ))?;
            }
            if verify.is_some() {
                // This event becomes visible only with the catalog transaction.
                // It cannot attest to the separate physical cleanup below.
                storage(tx.execute(
                    "INSERT INTO audit_log(action,metadata) VALUES('cleanup_catalog_commit',?1)",
                    [serde_json::json!({
                        "media_id":item.id,
                        "image_sha256":item.sha256,
                        "physical_cleanup":"pending_unlink",
                    }).to_string()],
                ))?;
            } else {
                storage(tx.execute(
                    "INSERT INTO audit_log(action,metadata) VALUES('delete',?1)",
                    [format!(
                            "removed={} retained={} reason={reason}",
                            item.path.display(),
                            retained.as_ref()
                                .map(|m| m.path.display().to_string())
                                .unwrap_or_else(|| "none".into())
                        )],
                ))?;
            }
            let has_agent_work: bool = storage(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='agent_work')",
                [],
                |r| r.get(0),
            ))?;
            if has_agent_work {
                crate::agent::jobs::remove_media_work(&tx, item.id)?;
            }
            storage(tx.execute("DELETE FROM media WHERE id=?1", [item.id]))?;
            storage(tx.execute("DELETE FROM deletion_journal WHERE media_id=?1", [item.id]))?;
            // A deferred constraint can still abort COMMIT. Keep the whole
            // directory intact until success and restore it on rollback.
            crate::ingest::publication::promote(directory, &stage)?;
            if let Err(error) = tx.commit() {
                crate::ingest::publication::promote(&stage, directory)?;
                return storage(Err(error));
            }
            for file in files {
                let staged = stage.join(file.file_name().ok_or(IngestError::Integrity)?);
                let observed_len = staged
                    .symlink_metadata()
                    .ok()
                    .filter(|m| m.is_file())
                    .map(|m| m.len());
                storage(fs::remove_file(staged))?;
                accounting.unlinked(observed_len);
            }
            storage(fs::remove_dir(stage))?;
            accounting.completed_media();
        }
        Ok(accounting.finish())
    }
    /// Opening a library must not delete files. Freeze pre-V2 intents for review;
    /// retain the original metadata and leave backup/relocation interlocks in force.
    pub fn recover_deletions(&mut self) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        let ids = self.held_deletion_ids()?;
        if ids.is_empty() {
            return Ok(());
        }
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        for id in ids {
            let json: String = storage(tx.query_row(
                "SELECT metadata FROM deletion_journal WHERE media_id=?1",
                [id],
                |r| r.get(0),
            ))?;
            if let Ok(InterruptedDeletion::StagedV2(held, nonce)) = serde_json::from_str(&json) {
                let raw: String =
                    storage(
                        tx.query_row("SELECT metadata FROM media WHERE id=?1", [id], |r| r.get(0)),
                    )?;
                let current: StoredMedia = storage(serde_json::from_str(&raw))?;
                if held.id != id || held.path != current.path || held.sha256 != current.sha256 {
                    return Err(IngestError::Integrity);
                }
                restore_stage(&held, &nonce)?;
                storage(tx.execute(
                    "UPDATE deletion_journal SET metadata=?2 WHERE media_id=?1",
                    params![
                        id,
                        storage(serde_json::to_string(
                            &InterruptedDeletion::ReviewRequiredV1(held)
                        ))?
                    ],
                ))?;
                continue;
            }
            if let Ok(InterruptedDeletion::ReviewRequiredV1(held)) = serde_json::from_str(&json) {
                if held.id != id {
                    return Err(IngestError::Integrity);
                }
                continue;
            }
            let media: StoredMedia = storage(serde_json::from_str(&json))?;
            if media.id != id {
                return Err(IngestError::Integrity);
            }
            let held = InterruptedDeletion::ReviewRequiredV1(media);
            storage(tx.execute(
                "UPDATE deletion_journal SET metadata=?2 WHERE media_id=?1",
                params![id, storage(serde_json::to_string(&held))?],
            ))?;
            storage(tx.execute(
                "INSERT INTO audit_log(action,metadata) VALUES('legacy_deletion_held',?1)",
                [format!("media={id}")],
            ))?;
        }
        storage(tx.commit())
    }

    /// Recovery only offers to retain an original; it cannot replay a delete.
    /// Missing or replaced files must be reconciled with a verified backup.
    pub fn held_deletion_ids(&self) -> Result<Vec<i64>, IngestError> {
        let mut q = storage(
            self.connection
                .prepare("SELECT media_id FROM deletion_journal ORDER BY media_id"),
        )?;
        storage(
            q.query_map([], |r| r.get(0))
                .and_then(|rows| rows.collect()),
        )
    }

    /// Clear an interrupted delete after a human reconciles the current original.
    /// This does NOT undo any historical source or text reassignment: legacy rows
    /// have no trustworthy inverse. Keep the hold on missing or conflicting text.
    pub fn keep_interrupted_deletion(
        &mut self,
        id: i64,
        expected_sha256: &str,
    ) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        let current = self.media_by_id(id)?.ok_or(IngestError::Integrity)?;
        // A matching working image cannot authorize an older pending write,
        // which could discard the archive on the very next open.
        self.require_no_pending_edit(&current)?;
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        let json: Option<String> = storage(
            tx.query_row(
                "SELECT metadata FROM deletion_journal WHERE media_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional(),
        )?;
        let InterruptedDeletion::ReviewRequiredV1(media) =
            storage(serde_json::from_str(&json.ok_or(IngestError::Integrity)?))?
        else {
            return Err(IngestError::Integrity);
        };
        if media.id != id
            || media.path != current.path
            || media.sha256 != current.sha256
            || media.sha256 != expected_sha256
            || !matches_working_file(&current)
        {
            return Err(IngestError::Integrity);
        }
        verify_deletion_assets(&current)?;
        // A legacy deletion can move the source relation before removing files.
        // Current sidecars alone cannot prove that the original still owns it.
        let primary_owner: Option<i64> = storage(
            tx.query_row(
                "SELECT media_id FROM media_sources WHERE provider=?1 AND post_id=?2",
                params![media.post.provider.key(), media.post.id],
                |row| row.get(0),
            )
            .optional(),
        )?;
        if primary_owner != Some(id) {
            return Err(IngestError::Integrity);
        }
        for (kind, ext) in [("tags", "tags.txt"), ("caption", "txt")] {
            let query = "SELECT content FROM text_artifacts
                         WHERE media_id=?1 AND kind=?2 AND is_current=1";
            let saved: Option<String> = storage(
                tx.query_row(query, params![id, kind], |r| r.get(0))
                    .optional(),
            )?;
            if (kind == "tags" && saved.is_none())
                || storage(fs::read_to_string(current.path.with_extension(ext)))?
                    != saved.unwrap_or_default()
            {
                return Err(IngestError::Integrity);
            }
        }
        storage(tx.execute("DELETE FROM deletion_journal WHERE media_id=?1", [id]))?;
        storage(tx.execute(
            "INSERT INTO audit_log(action,metadata) VALUES('interrupted_deletion_kept',?1)",
            [format!(
                "media={id}; original retained; prior remaps not reverted"
            )],
        ))?;
        storage(tx.commit())
    }
}

#[cfg(test)]
mod phash_performance_regression {
    use super::*;

    #[test]
    fn cached_cosines_preserve_original_phash_bits() {
        let dir = tempfile::tempdir().unwrap();
        for seed in 0..3u32 {
            let path = dir.path().join(format!("test-{seed}.png"));
            let image = image::RgbImage::from_fn(96, 72, |x, y| {
                image::Rgb([
                    ((x * 7 + y * 3 + seed * 13) % 255) as u8,
                    ((x * y + seed * 17) % 255) as u8,
                    ((x * 9 + y + seed * 41) % 255) as u8,
                ])
            });
            image.save(&path).unwrap();
            let resized = image::open(&path)
                .unwrap()
                .resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
                .to_luma8();
            let mut values = Vec::with_capacity(64);
            for v in 0..8 {
                for u in 0..8 {
                    let mut sum = 0.0;
                    for y in 0..32 {
                        for x in 0..32 {
                            sum += f64::from(resized.get_pixel(x, y).0[0])
                                * ((f64::from(2 * x + 1) * u as f64 * std::f64::consts::PI) / 64.0)
                                    .cos()
                                * ((f64::from(2 * y + 1) * v as f64 * std::f64::consts::PI) / 64.0)
                                    .cos();
                        }
                    }
                    values.push(sum);
                }
            }
            let mut sorted = values[1..].to_vec();
            sorted.sort_by(f64::total_cmp);
            let median = sorted[sorted.len() / 2];
            let expected = values
                .iter()
                .enumerate()
                .skip(1)
                .fold(0u64, |h, (i, v)| h | u64::from(*v > median) << i);
            assert_eq!(phash(&path).unwrap(), expected);
        }
    }
}
