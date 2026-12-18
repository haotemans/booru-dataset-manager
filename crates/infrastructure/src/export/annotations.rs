//! One dataset-level annotation index. No extra per-image TXT or image copies.
use super::{atomic_write, file_sha, guard, report};
use crate::{
    ai::AnnotationDetails, catalog::SqliteCatalog, ingest::storage, workflows::WorkflowJob,
};
use bdm_domain::{ingest::StoredMedia, tags::TagRules};
use bdm_ports::IngestError;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, BufWriter, Write},
    path::Path,
};

pub(super) fn checked_details(
    repo: &SqliteCatalog,
    media: &StoredMedia,
    rules: &TagRules,
) -> Result<Option<AnnotationDetails>, IngestError> {
    let mut query = storage(
        repo.connection
            .prepare_cached("SELECT provenance FROM media_quality WHERE media_id=?1"),
    )?;
    let Some(raw) = storage(
        query
            .query_row([media.id], |r| r.get::<_, String>(0))
            .optional(),
    )?
    else {
        return Ok(None);
    };
    let details: AnnotationDetails = storage(serde_json::from_str(&raw))?;
    // Old records without an image hash remain explicitly unverified. A known
    // mismatch is different: never train on coordinates for a replaced crop.
    if details
        .image_sha256
        .as_ref()
        .is_some_and(|sha| sha != &media.sha256)
        || !details.review_reasons.is_empty()
        || !details.text_regions.iter().all(|region| region.is_valid())
        || !details
            .visual_regions
            .iter()
            .all(|region| region.is_valid())
    {
        return Err(IngestError::StorageDetails(format!(
            "图片 {} 的标注已过期、区域无效或尚待复核。请先检查当前画面后再导出。",
            media.id
        )));
    }
    if let Some(training) = &details.training {
        if details.image_sha256.as_ref() != Some(&media.sha256) {
            return Err(IngestError::Integrity);
        }
        training.validate(media, rules).map_err(|reason| {
            IngestError::StorageDetails(format!(
                "图片 {} 的训练标注未通过校验：{reason}。请重新复核后再导出。",
                media.id
            ))
        })?;
        if training.cropped_out.is_some() {
            // Legacy optimizers know only the original source names. Do not
            // silently pair their rewritten prefixes with a final crop.
            for (kind, expected) in [
                ("caption", details.projected_caption_sha256.as_ref()),
                ("tags", details.tags_content_sha256.as_ref()),
            ] {
                let (text, pending) = report::requested_text(repo, media, kind, rules)?;
                if pending
                    || expected.is_none()
                    || report::text_hash(&text).as_ref() != expected
                    || details.tags_image_sha256.as_ref() != Some(&media.sha256)
                {
                    return Err(IngestError::StorageDetails(format!(
                        "图片 {} 的裁剪角色与当前文本版本不匹配，请复核后重新保存整组训练标注。",
                        media.id
                    )));
                }
            }
        }
    }
    if details.text_regions.is_empty()
        && details.visual_regions.is_empty()
        && details.special_elements.is_empty()
        && details.user_hint.is_none()
        && details.schema_version.is_empty()
        && details.aesthetics.is_none()
        && details.training.is_none()
        // A tag-only final submit is nonempty evidence, even without vision
        // regions, training captions or an overall annotation image hash.
        && details.tags_image_sha256.is_none()
        && details.tags_content_sha256.is_none()
        && details.projected_caption_sha256.is_none()
    {
        return Ok(None);
    }
    Ok(Some(details))
}

pub(super) fn digest(details: Option<&AnnotationDetails>) -> Result<Option<String>, IngestError> {
    details
        .map(|data| {
            let mut hash = Sha256::new();
            storage(serde_json::to_writer(&mut hash, data))?;
            Ok(format!("{:x}", hash.finalize()))
        })
        .transpose()
}

/// Temporary SQLite spill tables, never attached to the user's catalog.
/// The key is an image path *without* its final extension: JPEG -> PNG replaces
/// the old row but a second resolution or layout has an independent key.
fn stage_row(db: &Connection, image: &str, line: &str, required: bool) -> Result<(), IngestError> {
    let (stem, _) = image.rsplit_once('.').ok_or(IngestError::Integrity)?;
    let mut put = storage(db.prepare_cached(
        "INSERT INTO entries(stem,image,line,required) VALUES(?1,?2,?3,?4)
         ON CONFLICT(stem) DO UPDATE SET image=excluded.image,line=excluded.line,required=excluded.required",
    ))?;
    storage(put.execute(params![stem, image, line, required]))?;
    Ok(())
}

struct PriorIndex {
    sha256: String,
    marker: Value,
}

fn read_marker(receipt: &Path) -> Result<Value, IngestError> {
    let file = guard::open(receipt)?.ok_or(IngestError::Integrity)?;
    storage(serde_json::from_reader(BufReader::new(file)))
}

fn stage_previous(
    db: &Connection,
    path: &Path,
    receipt: &Path,
) -> Result<Option<PriorIndex>, IngestError> {
    let marker = guard::open(receipt)?;
    let Some(file) = guard::open(path)? else {
        return Ok(None);
    };
    let previous: Value = storage(serde_json::from_reader(BufReader::new(
        marker.ok_or(IngestError::Integrity)?,
    )))?;
    let mut source = BufReader::new(file);
    let mut hash = Sha256::new();
    let mut line = String::new();
    loop {
        line.clear();
        if storage(source.read_line(&mut line))? == 0 {
            break;
        }
        hash.update(line.as_bytes());
        let line = line.trim_end_matches(['\n', '\r']);
        if line.trim().is_empty() {
            continue;
        }
        let record: Value = storage(serde_json::from_str(line))?;
        let image = record["image"].as_str().ok_or(IngestError::Integrity)?;
        let id = record["media_id"].as_i64().ok_or(IngestError::Integrity)?;
        let base = format!("media_{id}");
        let (parent, name) = image.rsplit_once('/').unwrap_or(("", image));
        let allowed_root = parent.is_empty()
            || parent == base
            || bdm_domain::training::RESOLUTIONS
                .iter()
                .any(|r| r.to_string() == parent);
        if !allowed_root || !super::valid_image_name(&base, name) {
            return Err(IngestError::Integrity);
        }
        stage_row(db, image, line, false)?;
    }
    let actual = format!("{:x}", hash.finalize());
    if previous["schema"] != "bdm-annotation-index-receipt-v1"
        || !["sha256", "pending_sha256"]
            .iter()
            .any(|key| previous[key].as_str() == Some(actual.as_str()))
    {
        return Err(IngestError::Integrity);
    }
    Ok(Some(PriorIndex {
        sha256: actual,
        marker: previous,
    }))
}

fn stage_history(
    db: &Connection,
    repo: &SqliteCatalog,
    selected: impl Fn(i64) -> bool,
) -> Result<(), IngestError> {
    let mut append = storage(db.prepare("INSERT INTO history VALUES(?1,?2,?3)"))?;
    let mut query=storage(repo.connection.prepare("SELECT id,action,metadata,created_at FROM audit_log WHERE action IN ('agent_annotation','agent_assessment','agent_crop','agent_restore','review_text') ORDER BY id"))?;
    let rows = storage(query.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    }))?;
    for row in rows {
        let (event_id, action, metadata, time) = storage(row)?;
        let (media_id, actor, data) = if action != "review_text" {
            let data: Value = storage(serde_json::from_str(&metadata))?;
            (
                data["id"].as_i64().or_else(|| data["media_id"].as_i64()),
                "agent",
                data,
            )
        } else {
            let id = metadata
                .split_whitespace()
                .next()
                .and_then(|v| v.strip_prefix("media="))
                .and_then(|v| v.parse::<i64>().ok());
            (id, "human", Value::String(metadata))
        };
        if let Some(id) = media_id.filter(|id| selected(*id)) {
            let event = json!({"event_id":event_id,"action":action,"recorded_at":time,"actor":actor,"data":data});
            storage(append.execute(params![
                id,
                event_id,
                storage(serde_json::to_string(&event))?
            ]))?;
        }
    }
    Ok(())
}

fn stage_current(
    db: &Connection,
    repo: &SqliteCatalog,
    job: &WorkflowJob,
    root: &Path,
) -> Result<(), IngestError> {
    let rules = repo.tag_rules()?;
    let mut history_query =
        storage(db.prepare("SELECT line FROM history WHERE media_id=?1 ORDER BY event_id"))?;
    let mut artifacts = storage(repo.connection.prepare(
        "SELECT kind,content,reviewed,provenance FROM text_artifacts
         WHERE media_id=?1 AND is_current=1 ORDER BY kind",
    ))?;
    for id in &job.accepted {
        let media = repo.media_by_id(*id)?.ok_or(IngestError::Integrity)?;
        if !media.keep {
            return Err(IngestError::Integrity);
        }
        let details = checked_details(repo, &media, &rules)?;
        let inline = details
            .as_ref()
            .and_then(|d| d.training.as_ref())
            .filter(|training| !training.instances.is_empty())
            .map(|training| training.inline_bbox_caption());
        let annotation_sha = digest(details.as_ref())?;
        let (text, pending) = report::requested_text(repo, &media, &job.mode, &rules)?;
        let text_sha = report::text_hash(&text);
        let roots = if job.export_layout == "multi-resolution" {
            bdm_domain::training::RESOLUTIONS
                .into_iter()
                .map(|r| root.join(r.to_string()))
                .collect::<Vec<_>>()
        } else if job.export_layout == "flat" {
            vec![root.to_owned()]
        } else {
            vec![root.join(format!("media_{id}"))]
        };
        let history = storage(history_query.query_map([id], |r| r.get::<_, String>(0)))?
            .map(|row| storage(serde_json::from_str::<Value>(&storage(row)?)))
            .collect::<Result<Vec<_>, _>>()?;
        let texts = storage(artifacts.query_map([id], |row| {
            let content: String = row.get(1)?;
            Ok(json!({"kind":row.get::<_, String>(0)?, "sha256":format!("{:x}",Sha256::digest(content.as_bytes())),
                "reviewed":row.get::<_, bool>(2)?, "provenance":row.get::<_, String>(3)?}))
        }))?.map(storage).collect::<Result<Vec<_>, _>>()?;
        let mut indexed = false;
        for directory in roots {
            let manifest = if matches!(job.export_layout.as_str(), "flat" | "multi-resolution") {
                directory.join(format!(".bdm-manifests/media_{id}.json"))
            } else {
                directory.join("manifest.json")
            };
            let Some(file) = guard::open(&manifest)? else {
                if job.export_layout == "multi-resolution" {
                    continue;
                }
                return Err(IngestError::Integrity);
            };
            let manifest: Value = storage(serde_json::from_reader(BufReader::new(file)))?;
            let source = if job.export_layout == "multi-resolution" {
                &manifest["source_sha256"]
            } else {
                &manifest["sha256"]
            };
            let preserved_other_kind = manifest["text_kind"]
                .as_str()
                .is_some_and(|kind| matches!(kind, "tags" | "caption") && kind != job.mode);
            if (pending && !preserved_other_kind)
                || source.as_str() != Some(&media.sha256)
                || manifest
                    .get("requested_text_sha256")
                    .is_some_and(|sha| sha.as_str() != text_sha.as_deref())
                || manifest
                    .get("requested_annotation_sha256")
                    .is_some_and(|sha| sha.as_str() != annotation_sha.as_deref())
            {
                return Err(IngestError::Integrity);
            }
            let name = manifest["image"].as_str().ok_or(IngestError::Integrity)?;
            if manifest["media_id"] != *id || !super::valid_image_name(&format!("media_{id}"), name)
            {
                return Err(IngestError::Integrity);
            }
            let image = directory.join(name);
            guard::open(&image)?.ok_or(IngestError::Integrity)?;
            let relative = storage(image.strip_prefix(root))?
                .to_string_lossy()
                .replace('\\', "/");
            let detail = details.as_ref();
            let mut record = json!({"schema":"bdm-annotations-v1","media_id":id,"image":relative,"image_sha256":manifest["sha256"],
                "coordinate_space":"source_current_image","coordinate_sha256":detail.and_then(|d|d.image_sha256.as_deref()),
                "annotation_matches_source_current":detail.and_then(|d|d.image_sha256.as_deref()).map(|sha|sha==media.sha256),
                "source_current_sha256":media.sha256,"source_current_dimensions":media.dimensions(),"export_transform":manifest.get("training"),
                "source":media.post,"annotation_details":detail,"annotation_sha256":annotation_sha,"text_artifacts":texts,"exported_text_kind":manifest["text_kind"],
                "exported_text_sha256":manifest["text_sha256"],"history":history});
            if let Some(training) = detail.and_then(|d| d.training.as_ref()) {
                if let Some(layout) = training.expression_layout() {
                    record["expression_layout"] = layout;
                }
                record["training_validation"] = json!({"local_validation":"passed","semantic_approval":null,"requires_visual_review":true});
            }
            if let Some(caption) = &inline {
                record["inline_bbox_caption"] = json!(caption);
            }
            stage_row(
                db,
                &relative,
                &storage(serde_json::to_string(&record))?,
                true,
            )?;
            indexed = true;
        }
        if !indexed {
            return Err(IngestError::Integrity);
        }
    }
    Ok(())
}

// Canonical bytes for both verification and publication. Only one row is in
// memory at a time; missing required images are errors even when reusing.
fn stream_index(
    db: &Connection,
    root: &Path,
    mut output: impl Write,
) -> Result<String, IngestError> {
    let mut hash = Sha256::new();
    let mut query = storage(db.prepare("SELECT image,line,required FROM entries ORDER BY stem"))?;
    let mut rows = storage(query.query([]))?;
    while let Some(row) = storage(rows.next())? {
        let image: String = storage(row.get(0))?;
        if guard::open(&root.join(image))?.is_none() {
            if storage(row.get::<_, bool>(2))? {
                return Err(IngestError::Integrity);
            }
            continue;
        }
        let line: String = storage(row.get(1))?;
        storage(output.write_all(line.as_bytes()))?;
        storage(output.write_all(b"\n"))?;
        hash.update(line.as_bytes());
        hash.update(b"\n");
    }
    storage(output.flush())?;
    Ok(format!("{:x}", hash.finalize()))
}

fn publish(
    db: &Connection,
    root: &Path,
    path: &Path,
    receipt: &Path,
    previous: Option<PriorIndex>,
) -> Result<(), IngestError> {
    let folder = receipt.parent().ok_or(IngestError::Integrity)?;
    guard::directory(folder)?;
    storage(fs::create_dir_all(folder))?;
    // A receipt alone is not a reuse token. Verify the live catalog-derived
    // rows (including history/BBox), existing bytes and final receipt. A pending
    // receipt from an interrupted publish follows the normal recovery path.
    if let Some(prior) = &previous {
        let committed = json!({"schema":"bdm-annotation-index-receipt-v1","sha256":prior.sha256});
        if prior.marker == committed && stream_index(db, root, std::io::sink())? == prior.sha256 {
            if file_sha(path)? != prior.sha256 || read_marker(receipt)? != prior.marker {
                return Err(IngestError::Integrity);
            }
            return Ok(());
        }
    }
    let bytes: u64 = storage(db.query_row(
        "SELECT coalesce(sum(length(CAST(line AS BLOB))+1),0) FROM entries",
        [],
        |row| row.get(0),
    ))?;
    let lease = super::budget(crate::volume_budget::reserve_files(
        root,
        folder,
        &[bytes, 512, 512],
    ))?;
    let mut temp = storage(tempfile::NamedTempFile::new_in(root))?;
    let digest = stream_index(db, root, BufWriter::new(&mut temp))?;
    storage(temp.as_file().sync_all())?;
    super::budget(lease.check(root))?;
    // Never adopt changes made while rebuilding the index. Keep a pending
    // digest until promotion completes for the existing recovery protocol.
    if let Some(expected) = &previous {
        if file_sha(path)? != expected.sha256 || read_marker(receipt)? != expected.marker {
            return Err(IngestError::Integrity);
        }
    } else if guard::open(path)?.is_some() {
        return Err(IngestError::Integrity);
    }
    let pending = json!({"schema":"bdm-annotation-index-receipt-v1","sha256":previous.as_ref().map(|prior| &prior.sha256),"pending_sha256":digest});
    atomic_write(receipt, &storage(serde_json::to_vec(&pending))?)?;
    if previous.is_some() {
        storage(temp.persist(path))?;
    } else {
        storage(temp.persist_noclobber(path))?;
    }
    let marker = json!({"schema":"bdm-annotation-index-receipt-v1","sha256":digest});
    atomic_write(receipt, &storage(serde_json::to_vec(&marker))?)
}

pub(super) fn write_index(
    repo: &SqliteCatalog,
    job: &WorkflowJob,
    root: &Path,
    plan: &mut report::Plan,
) -> Result<(), IngestError> {
    if job.accepted.is_empty() {
        return plan.verify_checkpoint(root, job);
    }
    let path = root.join("annotations.jsonl");
    let receipt = root.join(".bdm-manifests/annotations-index.json");
    // SQLite's empty filename creates a private, disposable database. Spill
    // the sorted index and per-media history rather than retaining their JSON
    // trees and a second serialized copy in RAM. No persistent schema change.
    let mut scratch = workspace()?;
    let tx = storage(scratch.transaction())?;
    let previous = stage_previous(&tx, &path, &receipt)?;
    let _guard = repo.media_lock.lock().map_err(|_| IngestError::Storage)?;
    stage_history(&tx, repo, |id| job.accepted.contains(&id))?;
    stage_current(&tx, repo, job, root)?;
    storage(tx.commit())?;
    plan.verify_checkpoint(root, job)?;
    publish(&scratch, root, &path, &receipt, previous)
}

fn workspace() -> Result<Connection, IngestError> {
    let scratch = storage(Connection::open(""))?;
    storage(scratch.execute_batch(
        "PRAGMA cache_size=-4096;
         CREATE TABLE entries(stem TEXT PRIMARY KEY, image TEXT NOT NULL, line TEXT NOT NULL, required INTEGER NOT NULL) WITHOUT ROWID;
         CREATE TABLE history(media_id INTEGER,event_id INTEGER,line TEXT NOT NULL,
             PRIMARY KEY(media_id,event_id)) WITHOUT ROWID;",
    ))?;
    Ok(scratch)
}

/// One disk-backed audit pass for an entire export. Rebuilding the full
/// history for every 128-row shard would be quadratic in catalog size.
pub(super) struct BatchIndex(Connection);
impl BatchIndex {
    pub(super) fn new(
        repo: &SqliteCatalog,
        selected: impl Fn(i64) -> bool,
    ) -> Result<Self, IngestError> {
        let mut scratch = workspace()?;
        let tx = storage(scratch.transaction())?;
        stage_history(&tx, repo, selected)?;
        storage(tx.commit())?;
        Ok(Self(scratch))
    }

    pub(super) fn write(
        &mut self,
        repo: &SqliteCatalog,
        job: &WorkflowJob,
        root: &Path,
    ) -> Result<(), IngestError> {
        let tx = storage(self.0.transaction())?;
        storage(tx.execute("DELETE FROM entries", []))?;
        stage_current(&tx, repo, job, root)?;
        storage(tx.commit())?;
        publish(
            &self.0,
            root,
            &root.join("annotations.jsonl"),
            &root.join(".bdm-manifests/annotations-index.json"),
            None,
        )
    }
}
