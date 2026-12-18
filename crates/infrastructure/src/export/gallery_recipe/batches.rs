//! One globally partitioned plan. Only compact IDs, digests and splits survive
//! preflight; text, metadata and I/O are bounded to a single part. Completed
//! parts are immutable published directories, *not* cursors trusted on restart.
use super::*;
use crate::ingest::publication;
use bdm_domain::{
    dataset_recipe::Exclusion,
    dataset_split::{partition_assets, Assignment, Partition},
};
use serde_json::json;
use std::{io::Read, sync::atomic::Ordering};

pub(super) const MAX_PART: usize = 256;
const FINAL_REVISION_CHANGED: &str = "recipe_final_revision_changed";

#[derive(Debug, Serialize)]
pub struct BatchSummary {
    pub selection_sha256: ContentHash,
    pub planned: usize,
    pub validation: usize,
    pub copied_bytes: u64,
    pub excluded: BTreeMap<String, usize>,
    pub batch_size: usize,
    pub parts: usize,
    pub all_kept: bool,
    pub missing: MissingScore,
}

pub struct BatchProposal {
    request: Selection,
    summary: BatchSummary,
    pub(super) selected: Vec<Member>,
    fingerprints: Vec<ContentHash>,
    catalog: Identity,
    directory: (u64, u64),
    resume: bool,
    available_bytes: Option<u64>,
    buckets: Option<Projections>,
    dataset: Option<DatasetScope>,
    scope_revision: Option<(i64, u64)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Member {
    pub(super) split: Assignment,
    sha: ContentHash,
}

pub(super) struct Graph {
    pub(super) selected: Vec<Member>,
    excluded: BTreeMap<String, usize>,
}

fn parse_hash(v: &str) -> Result<ContentHash> {
    storage(serde_json::from_value(serde_json::Value::String(
        v.to_owned(),
    )))
}

fn exclude(counts: &mut BTreeMap<String, usize>, reason: &str) {
    *counts.entry(reason.to_string()).or_default() += 1;
}

/// Group **all** indexed media before selection. Filtered entries can be
/// bridges; working bytes can also match another entry's original or parent.
/// This uses the same union/find and split version as the offline planner.
pub(super) fn graph(repo: &SqliteCatalog, request: &Selection, all_kept: bool) -> Result<Graph> {
    if request.related.len() > 4_000_000 || all_kept != request.images.is_empty() {
        return Err(problem(
            "请选择明确图片或全部已保留图片，不能同时指定两种范围。",
        ));
    }
    let tx = storage(repo.connection.unchecked_transaction())?;
    let mut ids = Vec::new();
    let mut selected = Vec::new();
    let mut by_digest = BTreeMap::<ContentHash, i64>::new();
    let mut edges = Vec::new();
    let mut excluded = BTreeMap::new();
    let mut known = 0;
    {
        let mut query=storage(tx.prepare(
            "SELECT m.id,m.keep,json_extract(m.metadata,'$.sha256'),
            json_extract(m.metadata,'$.source_sha256'),json_extract(m.metadata,'$.edit.source_sha256'),
            json_extract(m.metadata,'$.edit.parent_sha256'),json_extract(m.metadata,'$.edit.source_archive.sha256'),
            CASE WHEN ?1 AND m.keep THEN CASE
                WHEN EXISTS (SELECT 1 FROM deletion_journal d WHERE d.media_id=m.id)
                  OR EXISTS (SELECT 1 FROM agent_reviews r WHERE r.media_id=m.id
                     AND (r.decision!='keep' OR r.image_sha256!=json_extract(m.metadata,'$.sha256')))
                    THEN 'pending_review'
                WHEN NOT EXISTS (SELECT 1 FROM text_artifacts t WHERE t.media_id=m.id AND t.kind='tags'
                         AND t.is_current=1 AND t.state='complete' AND length(trim(t.content))>0)
                    THEN 'missing_tags'
                WHEN EXISTS (SELECT 1 FROM text_artifacts t WHERE t.media_id=m.id AND t.kind='tags'
                         AND t.is_current=1 AND t.reviewed=0
                         AND NOT EXISTS (SELECT 1 FROM media_quality q WHERE q.media_id=m.id
                             AND json_valid(q.provenance)
                             AND json_extract(q.provenance,'$.tags_image_sha256')=json_extract(m.metadata,'$.sha256')
                             AND json_extract(q.provenance,'$.tags_content_sha256') IS NOT NULL))
                    THEN 'unreviewed_tags'
            END END
            FROM media m ORDER BY m.id"))?;
        let mut rows = storage(query.query([all_kept]))?;
        while let Some(row) = storage(rows.next())? {
            let id: i64 = storage(row.get(0))?;
            ids.push(id);
            let sha: String = storage(row.get(2))?;
            let current = parse_hash(&sha)?;
            let mut previous = None;
            for col in 2..=6 {
                let value = if col == 2 {
                    current
                } else {
                    let Some(value) = storage(row.get::<_, Option<String>>(col))?
                        .filter(|s| !s.is_empty() && s != &sha)
                    else {
                        continue;
                    };
                    parse_hash(&value)?
                };
                if previous == Some(value) {
                    continue;
                }
                previous = Some(value);
                let peer = *by_digest.entry(value).or_insert(id);
                if peer != id {
                    edges.push([id, peer]);
                }
            }
            if all_kept {
                if !storage(row.get::<_, bool>(1))? {
                    continue;
                }
                if let Some(reason) = storage(row.get::<_, Option<String>>(7))? {
                    exclude(&mut excluded, &reason);
                    continue;
                }
            } else if let Some(expected) = request.images.get(&id) {
                if &sha != expected {
                    return Err(problem(format!("图片 #{id} 的版本已变化，请重新选择。")));
                }
                known += 1;
            } else {
                continue;
            }
            selected.push((id, current));
        }
    }
    if known != request.images.len() {
        return Err(problem("所选图片不存在，请重新选择。"));
    }
    drop(by_digest);
    // Edit-pair publication is audited even when the pair was chosen manually
    // and is absent from duplicate_candidates. Retain deleted bridge IDs in
    // this graph only: they can never become export candidates.
    let mut tombstones = BTreeSet::new();
    {
        let mut query=storage(tx.prepare(
           "SELECT json_extract(metadata,'$.media_ids[0]'), json_extract(metadata,'$.media_ids[1]')
            FROM audit_log WHERE action IN ('edit_pair_export','edit_pair_reuse')"
        ))?;
        for pair in storage(query.query_map([], |row| Ok([row.get::<_, i64>(0)?, row.get(1)?])))? {
            let pair = storage(pair)?;
            for id in pair {
                if ids.binary_search(&id).is_err() {
                    tombstones.insert(id);
                }
            }
            edges.push(pair);
        }
    }
    ids.extend(tombstones);
    let mut failed = false;
    let splits = {
        let mut stmt = storage(tx.prepare("SELECT first_id,second_id FROM duplicate_candidates"))?;
        let relations = storage(stmt.query_map([], |r| Ok([r.get::<_, i64>(0)?, r.get(1)?])))?;
        let links = relations.map_while(|edge| match edge {
            Ok(edge) => Some(edge),
            Err(_) => {
                failed = true;
                None
            }
        });
        partition_assets(
            ids,
            request.related.iter().copied().chain(edges).chain(links),
            request.recipe.seed,
            request.recipe.validation_basis_points,
        )
        .map_err(|e| problem(format!("关系图无效：{e}")))?
    };
    if failed {
        return Err(IngestError::Storage);
    }
    storage(tx.commit())?;
    let mut splits = splits.into_iter();
    let selected = selected
        .into_iter()
        .map(|(id, sha)| {
            let split = splits
                .find(|s| s.asset_id == id)
                .ok_or(IngestError::Integrity)?;
            Ok(Member { split, sha })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Graph { selected, excluded })
}

pub(super) fn subset(request: &Selection, members: &[Member]) -> Selection {
    Selection {
        images: members
            .iter()
            .map(|m| (m.split.asset_id, m.sha.to_string()))
            .collect(),
        library: request.library.clone(),
        output: request.output.clone(),
        recipe: request.recipe.clone(),
        related: Vec::new(),
    }
}

fn conflict() -> IngestError {
    problem(
        "目录、图片、标注、审核或关联与冻结计划冲突。保留原有文件，请检查后重新预检或改用空目录。",
    )
}

fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or(IngestError::Integrity)?;
    guard::directory(dir)?;
    let lease = super::super::budget(volume_budget::reserve_files(
        dir,
        dir,
        &[bytes.len() as u64],
    ))?;
    let mut file = super::super::budget(tempfile::NamedTempFile::new_in(dir))?;
    super::super::budget(file.write_all(bytes))?;
    #[cfg(feature = "freeze-diagnostics")]
    let sync = crate::freeze_diagnostics::phase("batch_publish_sync");
    super::super::budget(file.as_file().sync_all())?;
    #[cfg(feature = "freeze-diagnostics")]
    drop(sync);
    super::super::budget(lease.check(dir))?;
    storage(file.persist_noclobber(path).map_err(|e| e.error))?;
    Ok(())
}

fn check_bytes(path: &Path, expected: &[u8]) -> Result<()> {
    let file = offline_snapshot::read_file(path)?;
    let mut bytes = Vec::new();
    storage(file.take(expected.len() as u64 + 1).read_to_end(&mut bytes))?;
    if bytes != expected {
        return Err(conflict());
    }
    Ok(())
}

impl Selection {
    /// Explicit all-kept scope uses an empty ID map. Graph membership is
    /// computed once globally, including unselected and unapproved rows.
    pub fn inspect_batches(
        self,
        repo: &SqliteCatalog,
        all_kept: bool,
        batch_size: usize,
        missing: MissingScore,
    ) -> Result<BatchProposal> {
        self.inspect_verified(repo, all_kept, batch_size, missing, None, None, None)
    }

    /// Same frozen plan, with an extra read-only projection for the preview.
    pub fn inspect_batches_with_training_buckets(
        self,
        repo: &SqliteCatalog,
        all_kept: bool,
        batch_size: usize,
        missing: MissingScore,
    ) -> Result<BatchProposal> {
        self.inspect_verified(
            repo,
            all_kept,
            batch_size,
            missing,
            None,
            Some(Projections::default()),
            None,
        )
    }

    pub(crate) fn inspect_dataset(
        mut self,
        repo: &SqliteCatalog,
        dataset: DatasetScope,
        batch_size: usize,
        missing: MissingScore,
        include_training_buckets: bool,
    ) -> Result<BatchProposal> {
        if !self.images.is_empty() {
            return Err(IngestError::Integrity);
        }
        let revision = catalog_revision(repo)?;
        self.images = dataset.selection(&repo.connection)?;
        let mut planned = self.inspect_verified(
            repo,
            false,
            batch_size,
            missing,
            None,
            include_training_buckets.then(Projections::default),
            Some(dataset),
        )?;
        if catalog_revision(repo)? != revision {
            return Err(conflict());
        }
        planned.scope_revision = Some(revision);
        Ok(planned)
    }

    #[allow(clippy::too_many_arguments)]
    fn inspect_verified(
        self,
        repo: &SqliteCatalog,
        all_kept: bool,
        batch_size: usize,
        missing: MissingScore,
        receipts: Option<&[Part]>,
        mut buckets: Option<Projections>,
        dataset: Option<DatasetScope>,
    ) -> Result<BatchProposal> {
        if !(1..=MAX_PART).contains(&batch_size) {
            return Err(problem("批次大小须为 1 至 256。"));
        }
        plan_recipe(&self.recipe, Vec::new(), []).map_err(|e| problem(format!("配方无效：{e}")))?;
        let (catalog, directory) = layout(repo, &self, true)?;
        report::check_managed_roots(repo, &self.output)?;
        let resume = storage(fs::read_dir(&self.output))?.next().is_some();
        if resume
            && (guard::open(&self.output.join("plan.json"))?.is_none()
                || guard::open(&self.output.join("manifest.json"))?.is_some())
        {
            return Err(problem("请使用独立空目录或需要续传的未完成配方目录。"));
        }
        if let Some(scope) = dataset {
            if scope.selection(&repo.connection)? != self.images {
                return Err(conflict());
            }
        }
        let Graph {
            selected,
            mut excluded,
        } = graph(repo, &self, all_kept)?;
        let mut planned = 0;
        let mut validation = 0;
        let mut copied_bytes = 0u64;
        let mut fingerprints = Vec::new();
        let mut parts = 0;
        for (i, members) in selected.chunks(batch_size).enumerate() {
            let request = subset(&self, members);
            let data = request.prepare_part(repo, members, missing, dataset)?;
            if let Some(receipts) = receipts.filter(|_| !data.plan.assignments.is_empty()) {
                let actual = verify_part(
                    i,
                    &self.output.join(format!("part-{i:06}")),
                    &request,
                    &data,
                    dataset,
                )?;
                if receipts.get(parts) != Some(&actual) {
                    return Err(conflict());
                }
            }
            if let Some(buckets) = &mut buckets {
                buckets.add(&data);
            }
            fingerprints.push(data.fingerprint);
            parts += usize::from(!data.plan.assignments.is_empty());
            copied_bytes = copied_bytes.saturating_add(data.bytes());
            planned += data.plan.assignments.len();
            validation += data
                .plan
                .assignments
                .iter()
                .filter(|a| a.split.partition == Partition::Validation)
                .count();
            for item in data.plan.excluded {
                exclude(
                    &mut excluded,
                    match item.reason {
                        Exclusion::QualityUnknown if missing == MissingScore::AwaitReview => {
                            "awaiting_aesthetic"
                        }
                        Exclusion::QualityUnknown => "missing_aesthetic",
                        Exclusion::BelowMinimumQuality => "below_floor",
                        Exclusion::NoWeightedCaption => "no_weighted_caption",
                        _ => "not_approved",
                    },
                );
            }
        }
        let selection_sha256 = digest((
            "bdm-global-recipe-v1",
            &self.library,
            &self.output,
            &self.recipe,
            &self.related,
            all_kept,
            batch_size,
            missing,
            catalog,
            directory,
            &fingerprints,
            &excluded,
        ))?;
        let selection_sha256 = match dataset {
            Some(scope) => digest(("bdm-dataset-scoped-recipe-v1", scope, selection_sha256))?,
            None => selection_sha256,
        };
        let plan = BatchProposal {
            buckets,
            dataset,
            scope_revision: None,
            available_bytes: fs2::available_space(&self.output).ok(),
            request: self,
            catalog,
            directory,
            selected,
            fingerprints,
            resume,
            summary: BatchSummary {
                selection_sha256,
                planned,
                validation,
                copied_bytes,
                excluded,
                batch_size,
                parts,
                all_kept,
                missing,
            },
        };
        if resume {
            check_bytes(&plan.request.output.join("plan.json"), &plan.header()?)?;
        }
        Ok(plan)
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Part {
    ordinal: usize,
    asset_count: usize,
    snapshot_sha256: ContentHash,
    receipt_sha256: ContentHash,
    index_sha256: String,
    index_receipt_sha256: String,
}

impl BatchProposal {
    /// Advisory only, independent of the resumable v1 package header.
    pub fn training_buckets(&self) -> Option<&[TierProjection]> {
        self.buckets.as_ref().map(|buckets| buckets.0.as_slice())
    }
    pub fn summary(&self) -> &BatchSummary {
        &self.summary
    }
    pub fn request(&self) -> &Selection {
        &self.request
    }
    /// Advisory only, sampled on the worker. Never pin changing free-space
    /// values in the frozen request; each actual write uses volume_budget.
    pub fn available_bytes(&self) -> Option<u64> {
        self.available_bytes
    }

    pub fn is_resume(&self) -> bool {
        self.resume
    }
    fn header(&self) -> Result<Vec<u8>> {
        let mut header = json!({
            "schema":"bdm-batch-plan-v1","recipe":self.request.recipe,
            "summary":self.summary,"part_fingerprints":self.fingerprints,
            "split_algorithm":SPLIT_ALGORITHM,"sample_algorithm":RECIPE_ALGORITHM
        });
        if let Some(scope) = self.dataset {
            header["dataset"] = json!(scope);
        }
        storage(serde_json::to_vec_pretty(&header))
    }
    fn current(&self, repo: &SqliteCatalog) -> Result<()> {
        if let Some(scope) = self.dataset {
            scope.check(&repo.connection)?;
        }
        if layout(repo, &self.request, true)? != (self.catalog, self.directory) {
            return Err(conflict());
        }
        Ok(())
    }

    /// A pause stops at a durable part boundary. Reopen with exactly the same
    /// inputs and re-confirm the matching plan; reverify rather than trust an
    /// existing directory or progress count. No resume into a completed root.
    pub fn export(
        self,
        repo: &mut SqliteCatalog,
        pause: &AtomicBool,
        progress: impl FnMut(usize, usize),
    ) -> Result<PathBuf> {
        self.export_with_final_probe(repo, pause, progress, || {})
    }

    pub(super) fn export_with_final_probe(
        self,
        repo: &mut SqliteCatalog,
        pause: &AtomicBool,
        mut progress: impl FnMut(usize, usize),
        mut before_final_publish: impl FnMut(),
    ) -> Result<PathBuf> {
        #[cfg(feature = "freeze-diagnostics")]
        let setup = crate::freeze_diagnostics::phase("batch_preflight_and_plan_start");
        if self.summary.planned == 0 {
            return Err(problem("没有符合配方的已审核图片。"));
        }
        // Fence the complete writer-side inspection before publishing even the
        // first plan/lock file. Scoped plans retain a snapshot sampled on this
        // exact connection; no long catalog lock is held during file copying.
        let initial = if let Some(revision) = self.scope_revision {
            #[cfg(feature = "freeze-diagnostics")]
            let begin = crate::freeze_diagnostics::phase("batch_catalog_begin");
            let tx = storage(rusqlite::Transaction::new_unchecked(
                &repo.connection,
                rusqlite::TransactionBehavior::Immediate,
            ))?;
            #[cfg(feature = "freeze-diagnostics")]
            drop(begin);
            if catalog_revision(repo)? != revision {
                return Err(conflict());
            }
            Some(tx)
        } else {
            None
        };
        self.current(repo)?;
        let root = &self.request.output;
        let plan_path = root.join("plan.json");
        let header = self.header()?;
        if !self.resume {
            if storage(fs::read_dir(root))?.next().is_some() {
                return Err(conflict());
            }
            publish(&plan_path, &header)?;
        }
        let lock_path = root.join(".bdm-export-lock");
        let lock = match guard::open(&lock_path)? {
            Some(existing) => existing,
            None => storage(fs::File::create_new(&lock_path))?,
        };
        fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| conflict())?;
        check_bytes(&plan_path, &header)?;
        let manifest = root.join("manifest.json");
        if guard::open(&manifest)?.is_some() {
            return Err(conflict());
        }
        drop(initial);
        #[cfg(feature = "freeze-diagnostics")]
        drop(setup);
        #[cfg(feature = "freeze-diagnostics")]
        let _tail = crate::freeze_diagnostics::phase("batch_export_and_freeze");
        let mut index = annotations::BatchIndex::new(repo, |id| {
            self.selected
                .binary_search_by_key(&id, |m| m.split.asset_id)
                .is_ok()
        })?;
        let mut parts = Vec::new();
        let mut done = 0;
        for (i, members) in self.selected.chunks(self.summary.batch_size).enumerate() {
            #[cfg(feature = "freeze-diagnostics")]
            let _part = crate::freeze_diagnostics::phase("batch_one_part");
            if pause.load(Ordering::Relaxed) {
                return Err(problem(format!(
                    "已暂停：{done} / {}。相同配方与目录可重新预检并续传。",
                    self.summary.planned
                )));
            }
            self.current(repo)?;
            let req = subset(&self.request, members);
            let prepared = req.prepare_part(repo, members, self.summary.missing, self.dataset)?;
            if prepared.fingerprint != self.fingerprints[i] {
                return Err(conflict());
            }
            if prepared.plan.assignments.is_empty() {
                continue;
            }
            let target = root.join(format!("part-{i:06}"));
            guard::directory(&target)?;
            let part = if target.is_dir() {
                if !self.resume {
                    return Err(conflict());
                }
                verify_part(i, &target, &req, &prepared, self.dataset)?
            } else {
                let temp = super::super::budget(
                    tempfile::Builder::new()
                        .prefix(".bdm-part-")
                        .tempdir_in(root),
                )?;
                let part = write_part(
                    i,
                    temp.path(),
                    repo,
                    &req,
                    &prepared,
                    self.dataset,
                    &mut index,
                )?;
                self.current(repo)?;
                publication::promote(temp.path(), &target)?;
                let _ = temp.keep();
                part
            };
            done += part.asset_count;
            parts.push(part);
            progress(done, self.summary.planned);
        }
        self.current(repo)?;
        if done != self.summary.planned || parts.len() != self.summary.parts {
            return Err(conflict());
        }
        // Do not accept new links that could split cohorts during publication.
        // Re-run selection and source checks before writing the only success receipt.
        drop(index);
        drop(self.selected);
        drop(self.fingerprints);
        let mut request = self.request;
        let mut may_reinspect = true;
        loop {
            let revision = catalog_revision(repo)?;
            let current = request.inspect_verified(
                repo,
                self.summary.all_kept,
                self.summary.batch_size,
                self.summary.missing,
                Some(&parts),
                None,
                self.dataset,
            )?;
            if current.summary.selection_sha256 != self.summary.selection_sha256 {
                return Err(conflict());
            }
            let mut receipt = json!({"schema":"bdm-global-package-v1","summary":self.summary,"recipe":current.request.recipe,
                "parts":parts,"plan_sha256":format!("{:x}",Sha256::digest(&header)),
                "part_layout":"part-{ordinal:06}/images + snapshot/recipe-{receipt_sha256}.json"});
            if let Some(scope) = self.dataset {
                receipt["dataset"] = json!(scope);
            }
            let receipt = storage(serde_json::to_vec_pretty(&receipt))?;
            before_final_publish();
            match publish_verified(repo, &current, revision, &manifest, &receipt) {
                Ok(()) => return Ok(manifest),
                Err(IngestError::Feedback {
                    code: FINAL_REVISION_CHANGED,
                    ..
                }) if may_reinspect => {
                    // The first writer fence ended before any receipt write.
                    // A heartbeat can advance data_version. Re-run *all* checks
                    // once outside the writer lock; any real change still fences.
                    may_reinspect = false;
                    request = current.request;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

pub(super) fn catalog_revision(repo: &SqliteCatalog) -> Result<(i64, u64)> {
    let external = storage(
        repo.connection
            .pragma_query_value(None, "data_version", |r| r.get(0)),
    )?;
    Ok((external, repo.connection.total_changes()))
}

pub(super) fn publish_verified(
    repo: &SqliteCatalog,
    proposal: &BatchProposal,
    revision: (i64, u64),
    manifest: &Path,
    receipt: &[u8],
) -> Result<()> {
    // Hold a writer reservation only for the small final receipt. Preflight
    // and full-file checks never hold the SQLite write lock. This also guards
    // edges appended to the edit audit while part verification was in flight.
    let tx = storage(rusqlite::Transaction::new_unchecked(
        &repo.connection,
        rusqlite::TransactionBehavior::Immediate,
    ))?;
    if catalog_revision(repo)? != revision {
        return Err(IngestError::Feedback {
            code: FINAL_REVISION_CHANGED,
            message: "最终校验期间图库有新提交。已校验分片保留，请重新预检后续传。",
            next: None,
        });
    }
    proposal.current(repo)?;
    publish(manifest, receipt)?;
    drop(tx);
    Ok(())
}

fn write_part(
    ordinal: usize,
    dir: &Path,
    repo: &SqliteCatalog,
    request: &Selection,
    prepared: &Prepared,
    dataset: Option<DatasetScope>,
    index: &mut annotations::BatchIndex,
) -> Result<Part> {
    let images = dir.join("images");
    let store = dir.join("snapshot");
    storage(fs::create_dir(&images))?;
    storage(fs::create_dir(&store))?;
    let mut job = prepared.job(dir)?;
    for item in &prepared.plan.assignments {
        let id = item.split.asset_id;
        let c = &prepared.sources[&id];
        let media = repo.media_by_id(id)?.ok_or_else(conflict)?;
        if !media.keep || digest(&media)? != c.media_revision {
            return Err(conflict());
        }
        let text_sha = hash(&c.tags);
        let receipt = json!({"schema":"bdm-export-v1","media_id":id,"image":c.image,"sha256":media.sha256,
            "source":media.post,"current_dimensions":media.dimensions(),"edit":media.edit,"collections":media.collections,
            "review":"keep","text_kind":"tags","text_sha256":text_sha,"requested_text_sha256":text_sha,
            "requested_annotation_sha256":c.annotation,"layout":"flat"});
        super::super::write_flat_pair(
            &images,
            &format!("media_{id}"),
            &c.image,
            storage(fs::File::open(&media.path))?,
            &c.tags,
            &receipt,
        )?;
        job.accepted.insert(id);
    }
    index.write(repo, &job, &images)?;
    let snapshot = offline_snapshot::create(&images, &store)?;
    prepared.verify(&store, &snapshot)?;
    let bytes = prepared.receipt(request, &snapshot, dataset)?;
    let receipt_sha256 = ContentHash::from(<[u8; 32]>::from(Sha256::digest(&bytes)));
    publish(&store.join(format!("recipe-{receipt_sha256}.json")), &bytes)?;
    let part = Part {
        ordinal,
        asset_count: snapshot.asset_count,
        snapshot_sha256: snapshot.snapshot_sha256,
        receipt_sha256,
        index_sha256: super::super::file_sha(&images.join("annotations.jsonl"))?,
        index_receipt_sha256: super::super::file_sha(
            &images.join(".bdm-manifests/annotations-index.json"),
        )?,
    };
    publish(&dir.join("part.json"), &storage(serde_json::to_vec(&part))?)?;
    Ok(part)
}

fn verify_part(
    ordinal: usize,
    dir: &Path,
    request: &Selection,
    prepared: &Prepared,
    dataset: Option<DatasetScope>,
) -> Result<Part> {
    let mut bytes = Vec::new();
    storage(
        offline_snapshot::read_file(&dir.join("part.json"))?
            .take(2049)
            .read_to_end(&mut bytes),
    )?;
    if bytes.len() > 2048 {
        return Err(conflict());
    }
    let part: Part = storage(serde_json::from_slice(&bytes))?;
    if part.ordinal != ordinal || part.asset_count != prepared.plan.assignments.len() {
        return Err(conflict());
    }
    let store = dir.join("snapshot");
    let snapshot = offline_snapshot::SnapshotInfo {
        snapshot_sha256: part.snapshot_sha256,
        asset_count: part.asset_count,
    };
    prepared.verify(&store, &snapshot)?;
    let bytes = prepared.receipt(request, &snapshot, dataset)?;
    if ContentHash::from(<[u8; 32]>::from(Sha256::digest(&bytes))) != part.receipt_sha256 {
        return Err(conflict());
    }
    check_bytes(
        &store.join(format!("recipe-{}.json", part.receipt_sha256)),
        &bytes,
    )?;
    let images = dir.join("images");
    // Every expected top-level name is checked below. Refuse any unexpected
    // companion image/sidecar even when the frozen snapshot alone is intact.
    let expected = part.asset_count * 2 + 2; // each pair, index, .bdm-manifests
    if storage(fs::read_dir(&images))?.take(expected + 1).count() != expected {
        return Err(conflict());
    }
    if super::super::file_sha(&images.join("annotations.jsonl"))? != part.index_sha256
        || super::super::file_sha(&images.join(".bdm-manifests/annotations-index.json"))?
            != part.index_receipt_sha256
    {
        return Err(conflict());
    }
    for item in &prepared.plan.assignments {
        let id = item.split.asset_id;
        let c = &prepared.sources[&id];
        if super::super::file_sha(&images.join(&c.image))? != item.image_sha256.to_string()
            || super::super::file_sha(&images.join(format!("media_{id}.txt")))?
                != hash(&c.tags).to_string()
        {
            return Err(conflict());
        }
    }
    Ok(part)
}

impl Selection {
    /// Resolve an explicit cross-page selection from SQLite, never from visible
    /// thumbnail cache entries. A stale or partially missing set fails closed.
    pub fn resolve_ids(
        &mut self,
        repo: &SqliteCatalog,
        ids: impl IntoIterator<Item = i64>,
    ) -> Result<()> {
        if !self.images.is_empty() {
            return Err(IngestError::Integrity);
        }
        let mut images = BTreeMap::new();
        let tx = storage(repo.connection.unchecked_transaction())?;
        {
            let mut stmt = storage(tx.prepare(
                "SELECT json_extract(metadata,'$.sha256') FROM media WHERE id=?1 AND keep=1",
            ))?;
            for id in ids {
                let sha = stmt
                    .query_row([id], |r| r.get::<_, String>(0))
                    .map_err(|_| problem(format!("图片 #{id} 缺失或未保留。")))?;
                if id <= 0 || images.insert(id, sha).is_some() {
                    return Err(problem("图片 ID 无效或重复。"));
                }
            }
        }
        if images.is_empty() {
            return Err(problem("请先选择图片。"));
        }
        storage(tx.commit())?;
        self.images = images;
        Ok(())
    }
}
