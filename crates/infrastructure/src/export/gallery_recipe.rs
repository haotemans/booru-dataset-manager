//! Explicit local selection → weighted caption plan → flat export → verified pin.
//! Readiness requires the content-addressed recipe receipt for a single package
//! or the root manifest after all part receipts have passed verification.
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
use serde::{Deserialize, Serialize};

use crate::datasets::freeze::{MemberText, Scope as DatasetScope};

mod batches;
mod buckets;
pub use batches::{BatchProposal, BatchSummary};
use buckets::Projections;
pub use buckets::{SplitCounts, TierProjection};

/// Missing aesthetic evidence never implies an invented high or low score.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingScore {
    #[default]
    Exclude,
    AwaitReview,
    KeepHumanReviewed,
    Ignore,
}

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
/// Quality is the current final curation aesthetic score, or the image-bound annotation rating ×10.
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
    buckets: Projections,
}

// Give the desktop and other callers a stable phase for file failures. Keep
// typed errors (especially DiskFull and DatabaseBusy) available to callers.
fn in_export_phase<T>(phase: &'static str, result: Result<T>) -> Result<T> {
    result.map_err(|error| match error {
        IngestError::StorageDetails(details) => {
            IngestError::StorageDetails(format!("{phase}：{details}"))
        }
        other => other,
    })
}

impl Proposal {
    pub fn plan(&self) -> &Plan {
        &self.planned
    }
    pub fn training_buckets(&self) -> &[TierProjection] {
        &self.buckets.0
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
    layout(repo, input, false)
}

fn layout(
    repo: &SqliteCatalog,
    input: &Selection,
    allow_resume: bool,
) -> Result<(Identity, (u64, u64))> {
    let root = &input.output;
    guard::directory(root)?;
    let library = storage(fs::canonicalize(&input.library))?;
    if !input.library.is_absolute()
        || !library.is_dir()
        || !root.is_dir()
        || (!allow_resume && storage(fs::read_dir(root))?.next().is_some())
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
    // Advisory only; media_revision already pins these dimensions. Do not
    // change the v1 selection digest or invalidate previously paused exports.
    #[serde(skip)]
    dimensions: (u32, u32),
    image: String,
    bytes: u64,
    annotation: Option<String>,
    score: Option<u8>,
    score_source: Option<&'static str>,
    score_model: Option<String>,
    reviewed: bool,
    media_revision: ContentHash,
    review_revision: Option<ContentHash>,
    artifact_id: i64,
    tags: String,
    short: Option<String>,
    long: Option<String>,
    bbox: String,
    /// Scope-only text is used for recipe sampling, never the flat image/TXT
    /// provenance pair. Omitting this field preserves historical fingerprints.
    #[serde(skip_serializing_if = "Option::is_none")]
    dataset_text: Option<MemberText>,
}

impl Captions {
    fn sample_tags(&self) -> &str {
        self.dataset_text
            .as_ref()
            .and_then(|d| d.tags.content.as_deref())
            .unwrap_or(&self.tags)
    }
    fn sample_captions(&self) -> (Option<&str>, Option<&str>) {
        match self
            .dataset_text
            .as_ref()
            .and_then(|d| d.caption.content.as_deref())
        {
            Some(text) => (Some(text), None),
            None => (self.short.as_deref(), self.long.as_deref()),
        }
    }
    fn hashes(&self) -> CaptionHashes {
        let (short, long) = self.sample_captions();
        CaptionHashes {
            tags: optional_hash(Some(self.sample_tags())),
            short_caption: optional_hash(short),
            long_caption: optional_hash(long),
            bbox: optional_hash(Some(&self.bbox)),
        }
    }
    fn sample(&self, masks: CaptionHashes) -> String {
        let (short, long) = self.sample_captions();
        [
            masks.tags.map(|_| self.sample_tags()),
            masks.short_caption.and(short),
            masks.long_caption.and(long),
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
    fn prepare(&self, repo: &SqliteCatalog) -> Result<Prepared> {
        if self.images.is_empty() || self.images.len() > batches::MAX_PART {
            return Err(problem("请通过批量配方接口预检大选区。"));
        }
        let groups = batches::graph(repo, self, false)?;
        let selected = groups.selected;
        let now = self.prepare_part(repo, &selected, MissingScore::Exclude, None)?;
        if now.plan.assignments.is_empty() {
            return Err(problem(
                "没有符合美学门槛和文本权重的图片。请核对标注和配方。",
            ));
        }
        Ok(now)
    }

    fn prepare_part(
        &self,
        repo: &SqliteCatalog,
        selected: &[batches::Member],
        missing: MissingScore,
        dataset: Option<DatasetScope>,
    ) -> Result<Prepared> {
        let library = storage(fs::canonicalize(&self.library))?;
        let rules = repo.tag_rules()?;
        let mut assets = Vec::new();
        let mut exemptions = Vec::new();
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
            let raw_report:Option<String> = storage(repo.connection.query_row("SELECT (SELECT report FROM agent_reviews WHERE media_id=?1 AND decision='keep' AND image_sha256=?2)",rusqlite::params![id,expected],|row|row.get(0)))?;
            let report: Option<serde_json::Value> = raw_report
                .as_deref()
                .map(|r| storage(serde_json::from_str(r)))
                .transpose()?;
            let curated = report
                .as_ref()
                .filter(|v| {
                    v["media_id"] == id
                        && v["expected_sha256"].as_str() == Some(expected.as_str())
                        && v["stage"] == "final"
                        && v["curation_route"]["queue"] == "premium"
                        && v["curation_route"]["policy"] == "curation_v1"
                        && v["decision"] == "keep"
                })
                .and_then(|v| v["curation"]["scores"]["aesthetics"].as_u64())
                .filter(|&score| score <= 100)
                .map(|score| score as u8);
            let annotation_score = details
                .as_ref()
                .filter(|d| d.image_sha256.as_ref() == Some(expected))
                .and_then(|d| d.aesthetics.as_ref())
                .filter(|a| a.rating.valid())
                .map(|a| (a.rating.aesthetic_score * 10.).floor() as u8);
            let quality_score = curated.or(annotation_score);
            let score_model = if curated.is_some() {
                report
                    .as_ref()
                    .and_then(|r| r["model"].as_str())
                    .map(str::to_owned)
            } else if annotation_score.is_some() {
                details
                    .as_ref()
                    .and_then(|d| d.aesthetics.as_ref())
                    .map(|a| a.model.clone())
            } else {
                None
            };
            let annotation = annotations::digest(details.as_ref())?;
            let training = details.and_then(|d| d.training);
            if dataset.is_some() {
                // Read-only admission sample; it is not a substitute for the
                // edit lock. Each published part checks its copied image hash
                // and finalization re-prepares the dataset at the writer fence.
                repo.require_no_pending_edit(&media)?;
            }
            let dataset_text = dataset
                .map(|scope| scope.member(&repo.connection, &library, id, expected))
                .transpose()?;
            let captions = Captions {
                dimensions: media.dimensions(),
                image: format!("media_{id}.{}", media.current_extension()),
                bytes: storage(fs::metadata(&media.path))?.len(),
                annotation,
                score: quality_score,
                score_model,
                score_source: curated
                    .map(|_| "curation_v1")
                    .or_else(|| annotation_score.map(|_| "annotation_rating_x10_floor")),
                reviewed,
                media_revision: digest(&media)?,
                review_revision: raw_report.as_deref().map(hash),
                artifact_id,
                tags,
                short: training.as_ref().and_then(|t| t.short_caption.clone()),
                long: training.as_ref().and_then(|t| t.long_caption.clone()),
                bbox: training
                    .map(|t| t.inline_bbox_caption())
                    .unwrap_or_default(),
                dataset_text,
            };
            let image_sha256: ContentHash = storage(serde_json::from_value(
                serde_json::Value::String(expected.clone()),
            ))?;
            let asset = ManifestAsset {
                asset_id: id,
                image_sha256,
                approved: true,
                quality_score,
                annotation: Some(PinnedAnnotation {
                    valid: true,
                    for_image_sha256: image_sha256,
                    hashes: captions.hashes(),
                }),
            };
            if quality_score.is_none()
                && self.recipe.minimum_quality_score.is_some()
                && (missing == MissingScore::Ignore
                    || (reviewed && missing == MissingScore::KeepHumanReviewed))
            {
                exemptions.push(asset);
            } else {
                assets.push(asset);
            }
            sources.insert(id, captions);
        }
        // Caption draws are ID/seed based and independent of the cohort. Global
        // graph assignments always replace the local planner's split, even for
        // exceptions to the missing score gate.
        let build = |recipe: &Recipe, assets| {
            plan_recipe(recipe, assets, []).map_err(|e| problem(format!("配方无效：{e}")))
        };
        let mut plan = build(&self.recipe, assets)?;
        if !exemptions.is_empty() {
            let mut no_floor = self.recipe.clone();
            no_floor.minimum_quality_score = None;
            let extra = build(&no_floor, exemptions)?;
            plan.assignments.extend(extra.assignments);
            plan.excluded.extend(extra.excluded);
            plan.assignments.sort_unstable_by_key(|a| a.split.asset_id);
            plan.excluded.sort_unstable_by_key(|e| e.asset_id);
        }
        for assignment in &mut plan.assignments {
            let index = selected
                .binary_search_by_key(&assignment.split.asset_id, |m| m.split.asset_id)
                .map_err(|_| IngestError::Integrity)?;
            assignment.split = selected[index].split;
        }
        let fingerprint = digest((&self.recipe, missing, &sources, &self.images, &plan))?;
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
        let mut buckets = Projections::default();
        buckets.add(&prepared);
        Ok(Proposal {
            catalog,
            directory,
            request: self,
            fingerprint: prepared.fingerprint,
            export_fingerprint: preview.fingerprint,
            planned: prepared.plan,
            copied_bytes,
            buckets,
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
        self.export_inner(repo, |_| {})
    }

    fn export_inner(
        self,
        repo: &mut SqliteCatalog,
        before_receipt_publication: impl FnOnce(&Path),
    ) -> Result<Delivery> {
        #[cfg(feature = "freeze-diagnostics")]
        let precheck = crate::freeze_diagnostics::phase("recipe_revalidate_selection");
        if check_layout(repo, &self.request)? != (self.catalog, self.directory) {
            return Err(IngestError::Integrity);
        }
        let now = self.confirm_current(repo)?;
        #[cfg(feature = "freeze-diagnostics")]
        drop(precheck);
        #[cfg(feature = "freeze-diagnostics")]
        let prepare_paths = crate::freeze_diagnostics::phase("recipe_prepare_output_dirs");
        let root = &self.request.output;
        let mut job = now.job(root)?;
        let images = root.join("images");
        let store = root.join("snapshot");
        storage(fs::create_dir(&images))?;
        storage(fs::create_dir(&store))?;
        #[cfg(feature = "freeze-diagnostics")]
        drop(prepare_paths);
        #[cfg(feature = "freeze-diagnostics")]
        let register = crate::freeze_diagnostics::phase("recipe_catalog_register");
        job.id = repo.new_workflow("export", job.ids.clone())?.id;
        job.export_fingerprint = self.export_fingerprint.clone();
        #[cfg(feature = "freeze-diagnostics")]
        drop(register);
        #[cfg(feature = "freeze-diagnostics")]
        let export = crate::freeze_diagnostics::phase("recipe_export_files");
        in_export_phase(
            "写入训练文件",
            super::run(repo, &mut job, &images, &AtomicBool::new(false), |_| {}),
        )?;
        if job.state != "completed" || job.accepted.len() != job.ids.len() {
            return Err(IngestError::Integrity);
        }
        #[cfg(feature = "freeze-diagnostics")]
        drop(export);
        #[cfg(feature = "freeze-diagnostics")]
        let snapshot_phase = crate::freeze_diagnostics::phase("recipe_freeze_snapshot");
        let snapshot = in_export_phase("生成冻结快照", offline_snapshot::create(&images, &store))?;
        #[cfg(feature = "freeze-diagnostics")]
        drop(snapshot_phase);
        #[cfg(feature = "freeze-diagnostics")]
        let verify = crate::freeze_diagnostics::phase("recipe_verify_snapshot");
        if snapshot.asset_count != now.plan.assignments.len() {
            return Err(IngestError::Integrity);
        }
        in_export_phase("复验冻结快照", now.verify(&store, &snapshot))?;
        if storage(offline_snapshot::directory_identity(root))? != self.directory
            || identity(Path::new(
                repo.connection.path().ok_or(IngestError::Integrity)?,
            ))? != self.catalog
        {
            return Err(IngestError::Integrity);
        }
        self.confirm_current(repo)?;
        let bytes = now.receipt(&self.request, &snapshot, None)?;
        #[cfg(feature = "freeze-diagnostics")]
        drop(verify);
        #[cfg(feature = "freeze-diagnostics")]
        let _receipt = crate::freeze_diagnostics::phase("recipe_publish_receipt");
        let digest = ContentHash::from(<[u8; 32]>::from(Sha256::digest(&bytes)));
        let path = store.join(format!("recipe-{digest}.json"));
        guard::directory(&store)?;
        let lease = in_export_phase(
            "预留配方凭据空间",
            super::budget(volume_budget::reserve_files(
                &store,
                &store,
                &[bytes.len() as u64],
            )),
        )?;
        let mut tmp = in_export_phase(
            "暂存配方凭据",
            super::budget(tempfile::NamedTempFile::new_in(&store)),
        )?;
        in_export_phase("写入配方凭据", super::budget(tmp.write_all(&bytes)))?;
        #[cfg(feature = "freeze-diagnostics")]
        let sync = crate::freeze_diagnostics::phase("recipe_receipt_sync");
        in_export_phase("同步配方凭据", super::budget(tmp.as_file().sync_all()))?;
        #[cfg(feature = "freeze-diagnostics")]
        drop(sync);
        in_export_phase("复核配方凭据空间", super::budget(lease.check(&store)))?;
        before_receipt_publication(&path);
        in_export_phase(
            "发布配方凭据",
            storage(tmp.persist_noclobber(&path).map_err(|e| e.error)),
        )?;
        Ok(Delivery {
            snapshot,
            receipt: path,
            workflow_id: job.id,
        })
    }
}

impl Prepared {
    fn verify(&self, store: &Path, snapshot: &offline_snapshot::SnapshotInfo) -> Result<()> {
        let expected: BTreeMap<_, _> = self
            .plan
            .assignments
            .iter()
            .map(|a| (a.split.asset_id, a.image_sha256))
            .collect();
        let mut selected: BTreeSet<_> = expected.keys().copied().collect();
        offline_snapshot::verify_bound(
            store,
            snapshot.snapshot_sha256,
            |id, name, sha, text, annotation| {
                if !selected.remove(&id) {
                    return Err(IngestError::Integrity);
                }
                let c = &self.sources[&id];
                if name != c.image
                    || sha != expected[&id]
                    || text != hash(&c.tags)
                    || annotation.map(|v| v.to_string()) != c.annotation
                {
                    return Err(IngestError::Integrity);
                }
                Ok(())
            },
        )?;
        if !selected.is_empty() || snapshot.asset_count != expected.len() {
            return Err(IngestError::Integrity);
        }
        Ok(())
    }
    fn receipt(
        &self,
        request: &Selection,
        snapshot: &offline_snapshot::SnapshotInfo,
        dataset: Option<DatasetScope>,
    ) -> Result<Vec<u8>> {
        let samples: Vec<_> = self
            .plan
            .assignments
            .iter()
            .map(|a| {
                let c = &self.sources[&a.split.asset_id];
                let mut sample = serde_json::json!({"assignment":a, "image":c.image, "tags_revision":c.artifact_id,
                "annotation_sha256":c.annotation,"aesthetic":c.score,"aesthetic_source":c.score_source,"aesthetic_model_reported":c.score_model,"aesthetic_scale":100,"review_sha256":c.review_revision,"media_revision":c.media_revision,"text":c.sample(a.caption_hashes)});
                if let Some(member) = &c.dataset_text {
                    sample["member_text_revisions"] = serde_json::json!({
                        "tags":member.tags.revision, "caption":member.caption.revision,
                    });
                }
                sample
            })
            .collect();
        let mut receipt = serde_json::json!({"schema":"bdm-gallery-package-v1","recipe":request.recipe,
            "snapshot":snapshot,"sample_algorithm":RECIPE_ALGORITHM,"split_algorithm":SPLIT_ALGORITHM,
            "selection_sha256":self.fingerprint,"excluded":self.plan.excluded,"samples":samples});
        if let Some(scope) = dataset {
            receipt["dataset"] = serde_json::json!(scope);
        }
        storage(serde_json::to_vec_pretty(&receipt))
    }
}
#[cfg(test)]
mod tests;
