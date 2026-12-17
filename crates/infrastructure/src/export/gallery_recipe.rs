//! Explicit local selection → weighted caption plan → flat export → verified pin.
//! A package is ready ONLY when its content-addressed recipe receipt is present.
//! Failed stages retain their own output for investigation, never roll back the gallery.
use super::{
    annotations, guard, offline_snapshot, report, storage, IngestError, SqliteCatalog, WorkflowJob,
};
use crate::{agent::CatalogObserver, volume_budget};
use bdm_domain::{
    dataset_recipe::{
        plan_recipe, CaptionHashes, ContentHash, ManifestAsset, PinnedAnnotation, Plan, Recipe,
        RECIPE_ALGORITHM,
    },
    dataset_split::SPLIT_ALGORITHM,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::SystemTime,
};

type Result<T> = std::result::Result<T, IngestError>;
type Identity = (u64, u64, SystemTime);

/// One entry per selected media ID with the image SHA visible at selection.
/// Quality, when requested, is the current image's verified aesthetic score ×10.
pub struct Selection {
    pub images: BTreeMap<i64, String>,
    pub library: PathBuf,
    pub output: PathBuf,
    pub recipe: Recipe,
    /// Additional human-declared variation, editing or derivation edges.
    pub related: Vec<[i64; 2]>,
}

pub struct Proposal {
    request: Selection,
    catalog: Identity,
    directory: (u64, u64),
    fingerprint: ContentHash,
    export_fingerprint: String,
    planned: Plan,
    copied_bytes: u64,
}

impl Proposal {
    pub fn plan(&self) -> &Plan {
        &self.planned
    }
    pub fn copied_bytes(&self) -> u64 {
        self.copied_bytes
    }
    pub fn request(&self) -> &Selection {
        &self.request
    }
}

#[derive(Debug)]
pub struct Delivery {
    pub snapshot: offline_snapshot::SnapshotInfo,
    pub receipt: PathBuf,
    pub workflow_id: i64,
}

fn problem(message: impl Into<String>) -> IngestError {
    IngestError::StorageDetails(message.into())
}

fn identity(path: &Path) -> Result<Identity> {
    CatalogObserver::file_identity(path)
        .ok_or_else(|| problem("无法确认文件身份，请使用支持文件标识的本地磁盘。"))
}

fn check_layout(repo: &SqliteCatalog, input: &Selection) -> Result<(Identity, (u64, u64))> {
    let root = &input.output;
    guard::directory(root)?;
    let library = storage(fs::canonicalize(&input.library))?;
    if !input.library.is_absolute()
        || !library.is_dir()
        || !root.is_dir()
        || storage(fs::read_dir(root))?.next().is_some()
        || offline_snapshot::nested(root, &library)?
        || offline_snapshot::nested(&library, root)?
    {
        return Err(problem("请选择已建立且为空的独立目录，不能位于原图库内。"));
    }
    let catalog = Path::new(repo.connection.path().ok_or(IngestError::Integrity)?);
    Ok((
        identity(catalog)?,
        storage(offline_snapshot::directory_identity(root))?,
    ))
}

fn digest(value: impl Serialize) -> Result<ContentHash> {
    let mut hash = Sha256::new();
    storage(serde_json::to_writer(&mut hash, &value))?;
    Ok(ContentHash::from(<[u8; 32]>::from(hash.finalize())))
}

fn hash(s: &str) -> ContentHash {
    ContentHash::from(<[u8; 32]>::from(Sha256::digest(s.as_bytes())))
}

fn optional_hash(s: Option<&str>) -> Option<ContentHash> {
    s.filter(|s| !s.trim().is_empty()).map(hash)
}

#[derive(Serialize)]
struct Captions {
    image: String,
    bytes: u64,
    annotation: Option<String>,
    artifact_id: i64,
    tags: String,
    short: Option<String>,
    long: Option<String>,
    bbox: String,
}

impl Captions {
    fn hashes(&self) -> CaptionHashes {
        CaptionHashes {
            tags: Some(hash(&self.tags)),
            short_caption: optional_hash(self.short.as_deref()),
            long_caption: optional_hash(self.long.as_deref()),
            bbox: optional_hash(Some(&self.bbox)),
        }
    }
    fn sample(&self, masks: CaptionHashes) -> String {
        [
            masks.tags.map(|_| self.tags.as_str()),
            masks.short_caption.and(self.short.as_deref()),
            masks.long_caption.and(self.long.as_deref()),
            masks.bbox.map(|_| self.bbox.as_str()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n")
    }
}

struct Prepared {
    plan: Plan,
    fingerprint: ContentHash,
    sources: BTreeMap<i64, Captions>,
}

impl Prepared {
    fn bytes(&self) -> u64 {
        self.plan.assignments.iter().fold(0u64, |total, a| {
            total.saturating_add(self.sources[&a.split.asset_id].bytes)
        })
    }
    fn job(&self, output: &Path) -> Result<WorkflowJob> {
        Ok(WorkflowJob {
            kind: "export".into(),
            mode: "tags".into(),
            export_layout: "flat".into(),
            ids: self
                .plan
                .assignments
                .iter()
                .map(|a| a.split.asset_id)
                .collect(),
            destination: output
                .join("images")
                .to_str()
                .ok_or(IngestError::Storage)?
                .into(),
            ..Default::default()
        })
    }
}

impl Selection {
    fn edges(&self, repo: &SqliteCatalog) -> Result<BTreeSet<[i64; 2]>> {
        if self.related.len() > 2048 {
            return Err(problem("关联关系过多。"));
        }
        let mut edges: BTreeSet<_> = self.related.iter().copied().collect();
        // Includes links through rejected/filtered selections, so they cannot
        // become a bridge leaking work into a different partition.
        let ids = storage(serde_json::to_string(
            &self.images.keys().collect::<Vec<_>>(),
        ))?;
        let mut stmt = storage(repo.connection.prepare(
            "SELECT first_id,second_id FROM duplicate_candidates
             WHERE first_id IN (SELECT value FROM json_each(?1))
                OR second_id IN (SELECT value FROM json_each(?1))",
        ))?;
        for row in storage(stmt.query_map([ids], |r| Ok([r.get(0)?, r.get(1)?])))? {
            let edge: [i64; 2] = storage(row)?;
            if edge.iter().all(|id| self.images.contains_key(id)) {
                edges.insert(edge);
            } else if self.recipe.validation_basis_points != 0 {
                return Err(problem(
                    "选区不含完整的近重复组。请补选关联图片，或使用全训练集。",
                ));
            }
        }
        Ok(edges)
    }

    fn prepare(&self, repo: &SqliteCatalog) -> Result<Prepared> {
        if !(1..=256).contains(&self.images.len()) || self.images.keys().any(|&i| i <= 0) {
            return Err(problem("请在图库选择 1–256 张已审核图片。"));
        }
        let library = storage(fs::canonicalize(&self.library))?;
        let rules = repo.tag_rules()?;
        let mut assets = Vec::new();
        let mut edges = self.edges(repo)?;
        let mut originals = BTreeMap::new();
        let mut sources = BTreeMap::new();
        for (&id, expected) in &self.images {
            let fail = || {
                problem(format!(
                    "图片 #{id} 缺失、已变更或尚待审核。请核对保留状态、当前画面与 Tag。"
                ))
            };
            let media = repo.media_by_id(id)?.ok_or_else(fail)?;
            if !media.keep
                || media.id != id
                || &media.sha256 != expected
                || !storage(fs::canonicalize(&media.path))?.starts_with(&library)
                || !crate::workflows::matches_working_file(&media)
            {
                return Err(fail());
            }
            let blocked: bool = storage(repo.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=?1)
                  OR EXISTS(SELECT 1 FROM agent_reviews WHERE media_id=?1
                     AND (decision!='keep' OR image_sha256!=?2))",
                rusqlite::params![id, expected],
                |r| r.get(0),
            ))?;
            if blocked {
                return Err(fail());
            }
            let (tags, pending) = report::requested_text(repo, &media, "tags", &rules)?;
            if pending || tags.trim().is_empty() {
                return Err(fail());
            }
            let (artifact_id, reviewed, raw, sha): (i64, bool, String, String) =
                storage(repo.connection.query_row(
                    "SELECT id,reviewed,content,sha256 FROM text_artifacts WHERE media_id=?1
                 AND kind='tags' AND state='complete' AND is_current=1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                ))?;
            let details = annotations::checked_details(repo, &media, &rules)?;
            let binding = details.as_ref().is_some_and(|d| {
                d.tags_image_sha256.as_ref() == Some(expected)
                    && d.tags_content_sha256 == report::text_hash(&tags)
            });
            if (!reviewed && !binding)
                || hash(&raw).to_string() != sha
                || super::file_sha(&media.path.with_extension("tags.txt"))? != sha
            {
                return Err(fail());
            }
            let quality_score = details
                .as_ref()
                .filter(|d| d.image_sha256.as_ref() == Some(expected))
                .and_then(|d| d.aesthetics.as_ref())
                .filter(|a| a.rating.valid())
                .map(|a| (a.rating.aesthetic_score * 10.).floor() as u8);
            let annotation = annotations::digest(details.as_ref())?;
            let training = details.and_then(|d| d.training);
            let captions = Captions {
                image: format!("media_{id}.{}", media.current_extension()),
                bytes: storage(fs::metadata(&media.path))?.len(),
                annotation,
                artifact_id,
                tags,
                short: training.as_ref().and_then(|t| t.short_caption.clone()),
                long: training.as_ref().and_then(|t| t.long_caption.clone()),
                bbox: training
                    .map(|t| t.inline_bbox_caption())
                    .unwrap_or_default(),
            };
            let image_sha256: ContentHash = storage(serde_json::from_value(
                serde_json::Value::String(expected.clone()),
            ))?;
            if let Some(digest) = media.source_digest() {
                if let Some(peer) = originals.insert(digest.to_owned(), id) {
                    edges.insert([peer, id]);
                }
            }
            assets.push(ManifestAsset {
                asset_id: id,
                image_sha256,
                approved: true,
                quality_score,
                annotation: Some(PinnedAnnotation {
                    valid: true,
                    for_image_sha256: image_sha256,
                    hashes: captions.hashes(),
                }),
            });
            sources.insert(id, captions);
        }
        let plan = plan_recipe(&self.recipe, assets, edges.iter().copied())
            .map_err(|e| problem(format!("配方无效：{e}")))?;
        if plan.assignments.is_empty() {
            return Err(problem(
                "没有符合美学门槛和文本权重的图片。请核对标注和配方。",
            ));
        }
        let fingerprint = digest((&self.recipe, &edges, &sources, &self.images, &plan))?;
        Ok(Prepared {
            plan,
            fingerprint,
            sources,
        })
    }

    /// No database or filesystem writes. The proposal owns the exact input;
    /// callers cannot change its selection or destination after preview.
    pub fn inspect(self, repo: &SqliteCatalog) -> Result<Proposal> {
        let (catalog, directory) = check_layout(repo, &self)?;
        let prepared = self.prepare(repo)?;
        let preview = super::preview(repo, &prepared.job(&self.output)?)?;
        let copied_bytes = prepared.bytes();
        Ok(Proposal {
            catalog,
            directory,
            request: self,
            fingerprint: prepared.fingerprint,
            export_fingerprint: preview.fingerprint,
            planned: prepared.plan,
            copied_bytes,
        })
    }
}

impl Proposal {
    fn confirm_current(&self, repo: &SqliteCatalog) -> Result<Prepared> {
        let now = self.request.prepare(repo)?;
        if now.fingerprint != self.fingerprint {
            return Err(problem("图库、标注或关联已变更，请重新预检。"));
        }
        Ok(now)
    }

    /// Explicitly confirms only this proposal. No path reuse, no implicit
    /// processing of interrupted jobs, and no unverified success receipt.
    pub fn export(self, repo: &mut SqliteCatalog) -> Result<Delivery> {
        if check_layout(repo, &self.request)? != (self.catalog, self.directory) {
            return Err(IngestError::Integrity);
        }
        let now = self.confirm_current(repo)?;
        let root = &self.request.output;
        let mut job = now.job(root)?;
        let images = root.join("images");
        let store = root.join("snapshot");
        storage(fs::create_dir(&images))?;
        storage(fs::create_dir(&store))?;
        job.id = repo.new_workflow("export", job.ids.clone())?.id;
        job.export_fingerprint = self.export_fingerprint.clone();
        super::run(repo, &mut job, &images, &AtomicBool::new(false), |_| {})?;
        if job.state != "completed" || job.accepted.len() != job.ids.len() {
            return Err(IngestError::Integrity);
        }
        let snapshot = offline_snapshot::create(&images, &store)?;
        if snapshot.asset_count != now.plan.assignments.len() {
            return Err(IngestError::Integrity);
        }
        let mut selected: BTreeSet<_> = job.ids.iter().copied().collect();
        offline_snapshot::verify_bound(
            &store,
            snapshot.snapshot_sha256,
            |id, name, sha, text, annotation| {
                if !selected.remove(&id) {
                    return Err(IngestError::Integrity);
                }
                let c = &now.sources[&id];
                if name != c.image
                    || sha.to_string() != self.request.images[&id]
                    || text != hash(&c.tags)
                    || annotation.map(|v| v.to_string()) != c.annotation
                {
                    return Err(IngestError::Integrity);
                }
                Ok(())
            },
        )?;
        if !selected.is_empty()
            || storage(offline_snapshot::directory_identity(root))? != self.directory
            || identity(Path::new(
                repo.connection.path().ok_or(IngestError::Integrity)?,
            ))? != self.catalog
        {
            return Err(IngestError::Integrity);
        }
        self.confirm_current(repo)?;
        let samples: Vec<_> = now
            .plan
            .assignments
            .iter()
            .map(|a| {
                let c = &now.sources[&a.split.asset_id];
                serde_json::json!({"assignment":a, "image":c.image, "tags_revision":c.artifact_id,
                "annotation_sha256":c.annotation,"text":c.sample(a.caption_hashes)})
            })
            .collect();
        let receipt = serde_json::json!({"schema":"bdm-gallery-package-v1","recipe":self.request.recipe,
            "snapshot":snapshot,"sample_algorithm":RECIPE_ALGORITHM,"split_algorithm":SPLIT_ALGORITHM,
            "selection_sha256":self.fingerprint,"excluded":now.plan.excluded,"samples":samples});
        let bytes = storage(serde_json::to_vec_pretty(&receipt))?;
        let digest = ContentHash::from(<[u8; 32]>::from(Sha256::digest(&bytes)));
        let path = store.join(format!("recipe-{digest}.json"));
        guard::directory(&store)?;
        let lease = super::budget(volume_budget::reserve_files(
            &store,
            &store,
            &[bytes.len() as u64],
        ))?;
        let mut tmp = super::budget(tempfile::NamedTempFile::new_in(&store))?;
        super::budget(tmp.write_all(&bytes))?;
        super::budget(tmp.as_file().sync_all())?;
        super::budget(lease.check(&store))?;
        storage(tmp.persist_noclobber(&path).map_err(|e| e.error))?;
        Ok(Delivery {
            snapshot,
            receipt: path,
            workflow_id: job.id,
        })
    }
}

#[cfg(test)]
mod tests;
