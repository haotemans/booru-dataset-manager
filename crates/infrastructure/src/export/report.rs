use super::*;
use crate::workflows::TextArtifact;
use bdm_domain::{ingest::StoredMedia, tags::TagRules};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};

pub struct Preview {
    pub summary: String,
    pub fingerprint: String,
}

#[derive(Serialize)]
struct Entry {
    media_id: i64,
    resolution: Option<u32>,
    action: &'static str,
    reason: &'static str,
    text_kind: String,
    text_sha256: Option<String>,
    requested_sha256: Option<String>,
    source_sha256: Option<String>,
    needs_review: bool,
    type_conflict: bool,
}

impl Entry {
    fn paths(&self, root: &Path, layout: &str) -> (PathBuf, PathBuf) {
        let base = format!("media_{}", self.media_id);
        let directory = match (layout, self.resolution) {
            ("multi-resolution", Some(size)) => root.join(size.to_string()),
            ("flat", _) => root.to_owned(),
            _ => root.join(&base),
        };
        let manifest = if self.resolution.is_some() || layout == "flat" {
            directory.join(format!(".bdm-manifests/{base}.json"))
        } else {
            directory.join("manifest.json")
        };
        (directory.join(format!("{base}.txt")), manifest)
    }

    fn inspect(&mut self, root: &Path, job: &WorkflowJob, done: bool) -> Result<(), IngestError> {
        let (txt, receipt) = self.paths(root, &job.export_layout);
        let base = format!("media_{}", self.media_id);
        let directory = txt.parent().ok_or(IngestError::Integrity)?;
        guard::pair(directory, &base, &receipt)?;
        if !txt.is_file() {
            if done || txt.exists() {
                return Err(IngestError::Integrity);
            }
            if let Some(hash) = &self.requested_sha256 {
                self.action = "created";
                self.text_kind.clone_from(&job.mode);
                self.text_sha256 = Some(hash.clone());
            } else {
                self.reason = "缺少可用文本";
            }
            return Ok(());
        }
        let hash = file_sha(&txt)?;
        let prior: Value = if receipt.is_file() {
            storage(serde_json::from_slice(&storage(fs::read(receipt))?))?
        } else {
            Value::Null
        };
        let matches = prior["media_id"] == self.media_id
            && prior["text_sha256"].as_str() == Some(hash.as_str());
        if done {
            let name = prior["image"].as_str().ok_or(IngestError::Integrity)?;
            let source = if self.resolution.is_some() {
                prior["source_sha256"].as_str()
            } else {
                prior["sha256"].as_str()
            };
            if !matches
                || prior["schema"] != "bdm-export-v1"
                || !valid_image_name(&base, name)
                || source != self.source_sha256.as_deref()
                || prior
                    .get("requested_text_sha256")
                    .is_some_and(|expected| expected.as_str() != self.requested_sha256.as_deref())
                || file_sha(&directory.join(name))?
                    != prior["sha256"].as_str().ok_or(IngestError::Integrity)?
            {
                return Err(IngestError::Integrity);
            }
        }
        self.action = if done && prior["text_preserved"] != true {
            "created"
        } else {
            "preserved"
        };
        self.text_kind = if matches {
            prior["text_kind"].as_str().unwrap_or("unknown").to_owned()
        } else {
            "unknown".into()
        };
        self.type_conflict = self.text_kind != "unknown" && self.text_kind != job.mode;
        self.needs_review = self.text_kind == "unknown"
            || self.type_conflict
            || self.requested_sha256.as_ref() != Some(&hash);
        self.text_sha256 = Some(hash);
        Ok(())
    }
}

pub(super) struct Plan {
    rows: Vec<Entry>,
    pub(super) content: BTreeMap<i64, String>,
}

impl Plan {
    pub(super) fn build(
        job: &WorkflowJob,
        root: &Path,
        all: &[StoredMedia],
        artifacts: &[TextArtifact],
        rules: &TagRules,
    ) -> Result<Self, IngestError> {
        // Training configs include every image in their folder, not just
        // the new pairs. Do not let a managed directory become a training root.
        for item in all {
            if let Some(directory) = item.path.parent() {
                let managed = directory
                    .parent()
                    .filter(|p| p.file_name().is_some_and(|name| name == "originals"))
                    .unwrap_or(directory);
                if root.starts_with(managed) {
                    return Err(IngestError::StorageDetails(
                        "导出目录位于原图库内。请为训练副本选择独立目录。".into(),
                    ));
                }
            }
        }
        let media: BTreeMap<_, _> = all.iter().map(|m| (m.id, m)).collect();
        let texts: BTreeMap<_, _> = artifacts
            .iter()
            .filter(|a| a.kind == job.mode)
            .map(|a| (a.media_id, a))
            .collect();
        let mut rows = Vec::new();
        let mut content = BTreeMap::new();
        let sizes = if job.export_layout == "multi-resolution" {
            bdm_domain::training::RESOLUTIONS.map(Some).to_vec()
        } else {
            vec![None]
        };
        for &id in &job.ids {
            let item = media.get(&id).copied();
            let artifact = texts.get(&id).copied();
            let text = match (item, artifact) {
                (Some(m), Some(a)) if a.state == "complete" && !a.content.trim().is_empty() => {
                    if job.mode == "tags" {
                        bdm_domain::tags::filter_media_tags(&a.content, true, m, rules)
                    } else {
                        bdm_domain::tags::filter_media_caption(&a.content, m, rules)
                    }
                }
                _ => String::new(),
            };
            let digest =
                (!text.trim().is_empty()).then(|| format!("{:x}", Sha256::digest(text.as_bytes())));
            let mut eligible = false;
            for &size in &sizes {
                let mut row = Entry {
                    media_id: id,
                    resolution: size,
                    action: "skipped",
                    reason: "",
                    text_kind: String::new(),
                    text_sha256: None,
                    requested_sha256: digest.clone(),
                    source_sha256: item.map(|m| m.sha256.clone()),
                    needs_review: false,
                    type_conflict: false,
                };
                if let Some(m) = item {
                    let (w, h) = m.dimensions();
                    if !m.keep {
                        row.reason = "未通过审核";
                    } else if size.is_some_and(|r| bdm_domain::training::plan(w, h, r).is_err()) {
                        row.reason = "尺寸不符合档位";
                    } else {
                        row.inspect(root, job, false)?;
                        if row.action == "skipped"
                            && artifact.is_some_and(|a| a.state != "complete")
                        {
                            row.reason = "文本待复核";
                            row.needs_review = true;
                        }
                    }
                } else {
                    row.reason = "图片记录不存在";
                }
                eligible |= row.action != "skipped";
                rows.push(row);
            }
            if eligible {
                content.insert(id, text);
            }
        }
        Ok(Self { rows, content })
    }

    /// Validate previously accepted rows before continuing a paused job, and
    /// again before writing any completion metadata. Do not rewrite a stale pair.
    pub(super) fn verify_checkpoint(
        &mut self,
        root: &Path,
        job: &WorkflowJob,
    ) -> Result<(), IngestError> {
        let completed = job.ids.get(..job.cursor).ok_or(IngestError::Integrity)?;
        let expected = completed
            .iter()
            .copied()
            .filter(|id| self.content.contains_key(id))
            .collect::<std::collections::BTreeSet<_>>();
        if expected != job.accepted {
            return Err(IngestError::Integrity);
        }
        for row in &mut self.rows {
            if !job.accepted.contains(&row.media_id) {
                continue;
            }
            if row.action != "skipped" {
                row.inspect(root, job, true)?;
            } else {
                // A partial multi-resolution export may have intentionally
                // skipped this tier. Its existing receipt is evidence otherwise.
                let (_, receipt) = row.paths(root, &job.export_layout);
                if guard::open(&receipt)?.is_some() {
                    return Err(IngestError::Integrity);
                }
            }
        }
        Ok(())
    }

    fn summary(&self) -> String {
        let count = |action: &str| self.rows.iter().filter(|r| r.action == action).count();
        let conflicts = self.rows.iter().filter(|r| r.type_conflict).count();
        let unknown = self
            .rows
            .iter()
            .filter(|r| r.text_kind == "unknown")
            .count();
        let review = self.rows.iter().filter(|r| r.needs_review).count();
        format!(
            "按输出项统计 · 新增 TXT {} · 沿用 {} · 跳过 {}\n待复核 {review} 项，其中类型冲突 {conflicts}、类型未知 {unknown}",
            count("created"),
            count("preserved"),
            count("skipped")
        )
    }

    pub(super) fn fingerprint(&self) -> Result<String, IngestError> {
        let bytes = storage(serde_json::to_vec(&self.rows))?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    pub(super) fn finish(self, root: &Path, job: &mut WorkflowJob) -> Result<(), IngestError> {
        let summary = self.summary();
        let data = serde_json::json!({
            "schema":"bdm-export-report-v1", "job_id":job.id, "requested_kind":job.mode,
            "layout":job.export_layout, "summary":summary, "items":self.rows
        });
        let mut temp = storage(tempfile::NamedTempFile::new_in(root))?;
        storage(serde_json::to_writer_pretty(&mut temp, &data))?;
        storage(temp.as_file().sync_all())?;
        let mut path = root.join(format!("bdm-export-{}.json", job.id));
        let mut suffix = 1;
        while path.exists() {
            path = root.join(format!("bdm-export-{}-{suffix}.json", job.id));
            suffix += 1;
        }
        storage(temp.persist_noclobber(&path).map_err(|e| e.error))?;
        job.export_summary = format!("{summary}\n报告文件 {}", path.display());
        Ok(())
    }
}

pub fn preview(repo: &SqliteCatalog, job: &WorkflowJob) -> Result<Preview, IngestError> {
    let root = Path::new(&job.destination);
    if !root.is_absolute() || (root.exists() && !root.is_dir()) {
        return Err(IngestError::StorageDetails("请填写有效的导出目录。".into()));
    }
    validate_layout(job, root)?;
    let plan = Plan::build(
        job,
        root,
        &repo.list_media()?,
        &repo.list_artifacts()?,
        &repo.tag_rules()?,
    )?;
    Ok(Preview {
        summary: plan.summary(),
        fingerprint: plan.fingerprint()?,
    })
}
