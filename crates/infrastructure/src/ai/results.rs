use super::*;
use bdm_domain::ingest::StoredMedia;

const CONFLICT: &str = "图片或标注已变更，已保留新版本。请检查后新建优化任务。";

// A joint result names the exact two immutable text versions. An empty set of
// regions is valid, but a missing result row must never count as a cache hit.
pub(super) fn initialize(repo: &SqliteCatalog) -> Result<(), IngestError> {
    storage(repo.connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS ai_joint_results(
            caption_id INTEGER PRIMARY KEY REFERENCES text_artifacts(id) ON DELETE CASCADE,
            tags_id INTEGER NOT NULL REFERENCES text_artifacts(id) ON DELETE CASCADE,
            details TEXT NOT NULL
        );",
    ))
}

fn revision(repo: &SqliteCatalog, media: &StoredMedia) -> Result<String, IngestError> {
    let annotations = crate::agent::jobs::annotation_revision(repo, media)?;
    let sql = "SELECT max(id) FROM text_artifacts WHERE media_id=?1 AND is_current=1";
    let latest: Option<i64> = storage(repo.connection.query_row(sql, [media.id], |r| r.get(0)))?;
    Ok(format!("{}:{annotations}:{latest:?}", media.sha256))
}

#[derive(Default)]
pub(super) struct Output {
    pub caption: Option<String>,
    pub tags: Option<String>,
    pub details: Option<AnnotationDetails>,
    pub from_cache: bool,
}

impl Output {
    pub(super) fn single(mode: &str, content: String) -> Self {
        if mode == "tags" {
            Self {
                tags: Some(content),
                ..Self::default()
            }
        } else {
            Self {
                caption: Some(content),
                ..Self::default()
            }
        }
    }
}

pub(super) fn cached(
    repo: &SqliteCatalog,
    media: &StoredMedia,
    mode: &str,
    signature: &str,
) -> Result<Option<Output>, IngestError> {
    let marker = format!("%:cache={signature}");
    if mode != "joint" {
        let sql = "SELECT content FROM text_artifacts
                   WHERE media_id=?1 AND kind=?2 AND provenance LIKE ?3
                   ORDER BY id DESC LIMIT 1";
        let text: Option<String> = storage(
            repo.connection
                .query_row(sql, params![media.id, mode, marker], |r| r.get(0))
                .optional(),
        )?;
        return Ok(text.map(|value| Output::single(mode, value)));
    }
    let sql = "SELECT c.content,t.content,j.details FROM ai_joint_results j
               JOIN text_artifacts c ON c.id=j.caption_id
               JOIN text_artifacts t ON t.id=j.tags_id
               WHERE c.media_id=?1 AND t.media_id=?1 AND c.kind='caption' AND t.kind='tags'
               AND c.provenance=t.provenance AND c.provenance LIKE ?2
               ORDER BY c.id DESC LIMIT 1";
    let row: Option<(String, String, String)> = storage(
        repo.connection
            .query_row(sql, params![media.id, marker], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional(),
    )?;
    let Some((caption, tags, raw)) = row else {
        return Ok(None);
    };
    let Ok(details) = serde_json::from_str::<AnnotationDetails>(&raw) else {
        return Ok(None);
    };
    if details.image_sha256.as_ref() != Some(&media.sha256) {
        return Ok(None);
    }
    Ok(Some(Output {
        caption: Some(caption),
        tags: Some(tags),
        details: Some(details),
        from_cache: true,
    }))
}

pub(super) fn completed(
    repo: &SqliteCatalog,
    media: &StoredMedia,
    prefix: &str,
) -> Result<bool, IngestError> {
    let sql = "SELECT j.details FROM ai_joint_results j
               JOIN text_artifacts c ON c.id=j.caption_id
               JOIN text_artifacts t ON t.id=j.tags_id
               JOIN media_quality q ON q.media_id=c.media_id
               WHERE c.media_id=?1 AND t.media_id=?1 AND c.is_current=1 AND t.is_current=1
               AND c.state='complete' AND t.state='complete' AND c.provenance=t.provenance
               AND instr(c.provenance,?2)=1 AND q.provenance=j.details";
    let raw: Option<String> = storage(
        repo.connection
            .query_row(sql, params![media.id, prefix], |r| r.get(0))
            .optional(),
    )?;
    Ok(raw
        .and_then(|json| serde_json::from_str::<AnnotationDetails>(&json).ok())
        .is_some_and(|details| details.image_sha256.as_ref() == Some(&media.sha256)))
}

#[derive(Default)]
pub(super) struct Guard {
    conflicts: BTreeSet<i64>,
}

impl Guard {
    pub(super) fn block(&mut self, id: i64) {
        self.conflicts.insert(id);
    }

    pub(super) fn blocked(&self, id: &i64) -> bool {
        self.conflicts.contains(id)
    }

    pub(super) fn prepare(
        &mut self,
        repo: &SqliteCatalog,
        job: &mut WorkflowJob,
        media: &StoredMedia,
    ) -> Result<bool, IngestError> {
        let id = media.id;
        if self.conflicts.contains(&id) {
            return Ok(false);
        }
        let current = revision(repo, media)?;
        // This optimizer cannot express per-instance exclusions. Block before
        // dispatch (including cached jobs), not just at training export.
        if media.edit.is_some()
            && storage(repo.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM media_quality WHERE media_id=?1
             AND json_valid(provenance) AND json_extract(provenance,'$.image_sha256')=?2
             AND json_type(provenance,'$.training.cropped_out')='object')",
                params![media.id, media.sha256],
                |r| r.get::<_, bool>(0),
            ))?
        {
            self.conflicts.insert(id);
            return Ok(false);
        }
        let expected = job.ai_inputs.entry(id).or_insert_with(|| current.clone());
        if *expected != current
            || !crate::editing::hash(&media.path).is_ok_and(|sha| sha == media.sha256)
        {
            self.conflicts.insert(id);
            return Ok(false);
        }
        Ok(true)
    }

    pub(super) fn finish(self, job: &mut WorkflowJob) {
        if self.conflicts.is_empty() {
            return;
        }
        for id in self.conflicts {
            record_failure(job, &[id], CONFLICT);
            if !job.deferred.contains(&id) {
                job.deferred.push(id);
            }
        }
        if job.state == "completed" {
            job.state = "deferred".into();
        }
    }

    pub(super) fn commit(
        &mut self,
        repo: &SqliteCatalog,
        job: &mut WorkflowJob,
        media: &StoredMedia,
        output: Output,
        provenance: &str,
    ) -> Result<(), IngestError> {
        let id = media.id;
        let _guard = repo.media_lock.lock().map_err(|_| IngestError::Storage)?;
        repo.recover_overwrites_locked()?;
        let tx = storage(rusqlite::Transaction::new_unchecked(
            &repo.connection,
            rusqlite::TransactionBehavior::Immediate,
        ))?;
        let Some(current) = repo.media_by_id(id)? else {
            self.conflicts.insert(id);
            return Ok(());
        };
        if current.sha256 != media.sha256
            || current.path != media.path
            || job.ai_inputs.get(&id) != Some(&revision(repo, &current)?)
            || !crate::editing::hash(&current.path).is_ok_and(|sha| sha == current.sha256)
        {
            self.conflicts.insert(id);
            return Ok(());
        }
        let rules = repo.tag_rules()?;
        let before = crate::agent::history::Snapshot::read(&tx, id)?;
        let mut staged = Vec::new();
        let mut versions = Vec::new();
        for (kind, value) in [("caption", output.caption), ("tags", output.tags)] {
            let Some(value) = value else { continue };
            if value.len() > 64 * 1024 {
                return Err(IngestError::InvalidMedia);
            }
            let text = if kind == "caption" {
                bdm_domain::tags::filter_media_caption(&value, &current, &rules)
            } else {
                bdm_domain::tags::filter_media_tags(&value, true, &current, &rules)
            };
            let file = SqliteCatalog::stage_text(
                &tx, &current, kind, &text, provenance, "complete", false,
            )?;
            staged.push(file);
            versions.push(tx.last_insert_rowid());
        }
        if let Some(mut details) = output.details {
            // A first joint pass can supply a training bundle. Keep the current
            // Agent result and all manual corrections on subsequent passes.
            let existing: Option<String> = storage(
                tx.query_row(
                    "SELECT provenance FROM media_quality WHERE media_id=?1",
                    [id],
                    |row| row.get(0),
                )
                .optional(),
            )?;
            let live = existing
                .and_then(|raw| serde_json::from_str::<AnnotationDetails>(&raw).ok())
                .filter(|saved| saved.image_sha256.as_ref() == Some(&current.sha256))
                .unwrap_or_default();
            let manual = live.manual_region_revision.is_some();
            if output.from_cache || live.training.is_some() || manual {
                details.training = live.training;
            }
            details.visual_regions = live.visual_regions;
            details.locked_instances = live.locked_instances;
            details.manual_region_revision = live.manual_region_revision;
            let [caption, tags] = versions.as_slice() else {
                return Err(IngestError::InvalidMedia);
            };
            let json = storage(serde_json::to_string(&details))?;
            storage(tx.execute(
                "INSERT INTO media_quality(media_id,provenance) VALUES(?1,?2)
                 ON CONFLICT(media_id) DO UPDATE SET provenance=excluded.provenance",
                params![id, json],
            ))?;
            storage(tx.execute(
                "INSERT INTO ai_joint_results(caption_id,tags_id,details) VALUES(?1,?2,?3)",
                params![caption, tags, json],
            ))?;
        }
        before.record(
            &tx,
            &crate::agent::history::Source::job(job.id, "BDM 标注", true),
        )?;
        storage(tx.commit())?;
        for (temp, path) in staged {
            storage(temp.persist(path))?;
        }
        job.accepted.insert(id);
        job.analysis_errors.remove(&id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_tests::{fixture, Fixture};
    use bdm_ports::IngestRepository;

    fn setup() -> (Fixture, StoredMedia, WorkflowJob) {
        let mut f = fixture();
        let root = f.directory.path().join("library");
        let cancel = AtomicBool::new(false);
        f.repo
            .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
            .unwrap();
        let m = f.repo.list_media().unwrap().remove(0);
        let mut job = f.repo.new_workflow("optimize", vec![m.id]).unwrap();
        job.mode = "joint".into();
        initialize(&f.repo).unwrap();
        (f, m, job)
    }

    fn joint(media: &StoredMedia, caption: &str, markers: &[&str]) -> Output {
        Output {
            from_cache: false,
            caption: Some(caption.into()),
            tags: Some("scenery".into()),
            details: Some(AnnotationDetails {
                image_sha256: Some(media.sha256.clone()),
                schema_version: "2.0".into(),
                special_elements: markers.iter().map(|s| s.to_string()).collect(),
                ..Default::default()
            }),
        }
    }

    #[test]
    fn text_only_optimizer_does_not_reintroduce_excluded_source_identities() {
        let (mut f, m, mut job) = setup();
        let preview = crate::editing::native_crop_preview(
            &m,
            bdm_domain::editing::CropRect {
                x: 16,
                y: 16,
                width: 768,
                height: 768,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        let current = f.repo.commit_repair(m.id, &preview).unwrap();
        let mut guard = Guard::default();
        f.repo
            .connection
            .execute(
                "INSERT INTO media_quality(media_id,provenance) VALUES(?1,?2)",
                params![
                    m.id,
                    json!({"image_sha256":current.sha256,"training":{"cropped_out":{}}})
                        .to_string()
                ],
            )
            .unwrap();
        assert!(!guard.prepare(&f.repo, &mut job, &current).unwrap());
        assert!(guard.blocked(&m.id));
        assert!(job.ai_inputs.is_empty());
    }

    #[test]
    fn delayed_ai_cannot_replace_a_new_review_image_or_external_txt() {
        for change in ["review", "image", "sidecar"] {
            let (mut f, m, mut job) = setup();
            let mut guard = Guard::default();
            assert!(guard.prepare(&f.repo, &mut job, &m).unwrap());
            f.repo.save_workflow(&job).unwrap();
            let path = f.directory.path().join("catalog.sqlite3");
            let mut other = SqliteCatalog::open(&path).unwrap();
            match change {
                "review" => other.review_artifact(m.id, "tags").unwrap(),
                "image" => {
                    let file = f.directory.path().join("new.png");
                    image::RgbImage::new(96, 64).save(&file).unwrap();
                    other
                        .overwrite_media_from_file(m.id, &m.sha256, &file, 1, false)
                        .unwrap();
                }
                _ => std::fs::write(m.path.with_extension("tags.txt"), b"manual").unwrap(),
            }
            let output = joint(&m, "Old response", &[]);
            guard
                .commit(&f.repo, &mut job, &m, output, "stale")
                .unwrap();
            guard.finish(&mut job);
            assert!(job.accepted.is_empty());
            assert_eq!(job.deferred, vec![m.id]);
            let sql = "SELECT COUNT(*) FROM text_artifacts WHERE provenance='stale'";
            let count: i64 = other.connection.query_row(sql, [], |r| r.get(0)).unwrap();
            assert_eq!(count, 0);
            let mut resumed = other.list_workflows().unwrap().remove(0);
            let current = other.media_by_id(m.id).unwrap().unwrap();
            let mut retry = Guard::default();
            assert!(!retry.prepare(&other, &mut resumed, &current).unwrap());
        }
    }

    #[test]
    fn joint_insert_failure_rolls_back_text_details_and_sidecars() {
        let (f, m, mut job) = setup();
        let mut guard = Guard::default();
        assert!(guard.prepare(&f.repo, &mut job, &m).unwrap());
        let before = revision(&f.repo, &m).unwrap();
        f.repo
            .connection
            .execute_batch(
                "CREATE TEMP TRIGGER abort_joint BEFORE INSERT ON ai_joint_results
                 BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
            )
            .unwrap();
        let output = joint(&m, "Interrupted", &["x_ray"]);
        let result = guard.commit(&f.repo, &mut job, &m, output, "job:cache=A");
        assert!(result.is_err());
        assert_eq!(revision(&f.repo, &m).unwrap(), before);
        assert!(!completed(&f.repo, &m, "job:").unwrap());
        assert!(cached(&f.repo, &m, "joint", "A").unwrap().is_none());
        assert!(job.accepted.is_empty());
    }

    #[test]
    fn training_bundle_survives_joint_writes_without_replaying_old_bindings() {
        let (mut f, m, mut job) = setup();
        let mut guard = Guard::default();
        for (i, short) in ["First description.", "Corrected description."]
            .iter()
            .enumerate()
        {
            let training = TrainingAnnotation {
                short_caption: Some(short.to_string()),
                ..Default::default()
            };
            let details = AnnotationDetails {
                image_sha256: Some(m.sha256.clone()),
                training: Some(training.clone()),
                schema_version: "agent-regions-v1".into(),
                ..Default::default()
            };
            f.repo.save_annotation_details(m.id, &details).unwrap();
            if i == 1 {
                job = f.repo.new_workflow("optimize", vec![m.id]).unwrap();
            }
            assert!(guard.prepare(&f.repo, &mut job, &m).unwrap());
            let output = if i == 0 {
                joint(&m, "Blue.", &[])
            } else {
                cached(&f.repo, &m, "joint", "A").unwrap().unwrap()
            };
            guard
                .commit(&f.repo, &mut job, &m, output, "one:cache=A")
                .unwrap();
            assert_eq!(
                f.repo.list_annotation_details().unwrap()[&m.id].training,
                Some(training)
            );
            assert!(completed(&f.repo, &m, "one:").unwrap());
        }
    }

    #[test]
    fn joint_cache_restores_matching_details_and_requires_a_complete_record() {
        let (mut f, m, mut job) = setup();
        let mut guard = Guard::default();
        assert!(guard.prepare(&f.repo, &mut job, &m).unwrap());
        let a = joint(&m, "First result", &["x_ray"]);
        guard
            .commit(&f.repo, &mut job, &m, a, "one:cache=A")
            .unwrap();
        assert!(completed(&f.repo, &m, "one:").unwrap());
        let mut next = f.repo.new_workflow("optimize", vec![m.id]).unwrap();
        assert!(guard.prepare(&f.repo, &mut next, &m).unwrap());
        let b = joint(&m, "Second result", &[]);
        guard
            .commit(&f.repo, &mut next, &m, b, "two:cache=B")
            .unwrap();
        assert!(completed(&f.repo, &m, "two:").unwrap());
        let hit = cached(&f.repo, &m, "joint", "A").unwrap().unwrap();
        let mut restore = f.repo.new_workflow("optimize", vec![m.id]).unwrap();
        assert!(guard.prepare(&f.repo, &mut restore, &m).unwrap());
        guard
            .commit(&f.repo, &mut restore, &m, hit, "three:cache=A")
            .unwrap();
        let details = f.repo.list_annotation_details().unwrap();
        assert_eq!(details[&m.id].special_elements, vec!["x_ray"]);
        assert!(completed(&f.repo, &m, "three:").unwrap());
        f.repo
            .connection
            .execute("DELETE FROM ai_joint_results", [])
            .unwrap();
        assert!(!completed(&f.repo, &m, "three:").unwrap());
        assert!(cached(&f.repo, &m, "joint", "A").unwrap().is_none());
    }
}
