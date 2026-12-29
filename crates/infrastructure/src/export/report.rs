use super::*;
use bdm_domain::{ingest::StoredMedia, tags::TagRules};
use rusqlite::OptionalExtension;
use serde::Serialize;
use serde_json::Value;
use std::path::PathBuf;

pub struct Preview {
    pub summary: String,
    pub fingerprint: String,
    pub full: Option<full::Selection>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    annotation_sha256: Option<String>,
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
        let source = if self.resolution.is_some() {
            prior["source_sha256"].as_str()
        } else {
            prior["sha256"].as_str()
        };
        if matches
            && prior["text_kind"]
                .as_str()
                .and_then(full::Text::from_key)
                .is_some()
            && source != self.source_sha256.as_deref()
            && self.requested_sha256.as_ref() != Some(&hash)
        {
            // The old machine-generated text is known to describe different
            // pixels. Do not silently pair it with a replacement crop.
            return Err(IngestError::StorageDetails(format!(
                "图片 {} 已修改，原导出文本未随之更新。请复核文本或另选导出目录。",
                self.media_id
            )));
        }
        if done {
            let name = prior["image"].as_str().ok_or(IngestError::Integrity)?;
            if !matches
                || prior["schema"] != "bdm-export-v1"
                || !valid_image_name(&base, name)
                || source != self.source_sha256.as_deref()
                || prior
                    .get("requested_text_sha256")
                    .is_some_and(|expected| expected.as_str() != self.requested_sha256.as_deref())
                || prior
                    .get("requested_annotation_sha256")
                    .is_some_and(|expected| expected.as_str() != self.annotation_sha256.as_deref())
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

/// The plan holds hashes and decisions for the requested outputs, never a
/// gallery-wide copy of the original metadata, captions or decoded images.
pub(super) struct Plan {
    rows: Vec<Entry>,
    tiers: usize,
    rules: TagRules,
}

pub(super) struct Input {
    pub(super) media: StoredMedia,
    pub(super) text: String,
    pub(super) annotation_sha256: Option<String>,
}

pub(super) fn check_managed_roots(repo: &SqliteCatalog, root: &Path) -> Result<(), IngestError> {
    // Every registered original directory matters, even for a single selected
    // item. Only stream paths: loading full metadata and associations here
    // defeats bounded-memory selection from a large library.
    let mut query = storage(
        repo.connection
            .prepare("SELECT json_extract(metadata,'$.path') FROM media"),
    )?;
    for row in storage(query.query_map([], |row| row.get::<_, String>(0)))? {
        let path = PathBuf::from(storage(row)?);
        if let Some(directory) = path.parent() {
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
    Ok(())
}

/// The quality center scores the same variants that export can write. Check
/// the current image and its region bundle once for the entire row.
pub fn available_texts(
    repo: &SqliteCatalog,
    media: &StoredMedia,
    rules: &TagRules,
) -> [bool; full::Text::ALL.len()] {
    use full::Text;
    let Ok(details) = annotations::checked_details(repo, media, rules) else {
        return [false; Text::ALL.len()];
    };
    let training = details.and_then(|d| d.training);
    Text::ALL.map(|mode| {
        if !mode.structured() {
            return requested_text(repo, media, mode.key(), rules)
                .is_ok_and(|(txt, pending)| !pending && !txt.trim().is_empty());
        }
        training
            .as_ref()
            .and_then(|data| training_text(mode, media, rules, data))
            .is_some()
            || (mode == Text::Style && repo.style_notes().current(repo, media.id).is_some())
    })
}

pub(super) fn requested_text(
    repo: &SqliteCatalog,
    m: &StoredMedia,
    mode: &str,
    rules: &TagRules,
) -> Result<(String, bool), IngestError> {
    let kind = full::Text::from_key(mode).ok_or(IngestError::Storage)?;
    if kind.structured() {
        let mut data = annotations::checked_details(repo, m, rules)?.and_then(|d| d.training);
        if kind == full::Text::Style
            && data
                .as_ref()
                .is_none_or(|d| d.style_tags.is_empty() && d.style_caption.is_none())
        {
            if let Some(mut note) = repo.style_notes().current(repo, m.id) {
                note.cropped_out = data.and_then(|d| d.cropped_out);
                data = Some(note);
            }
        }
        let text = data
            .as_ref()
            .and_then(|d| training_text(kind, m, rules, d))
            .unwrap_or_default();
        return Ok((text, false));
    }
    let mut query = storage(repo.connection.prepare_cached(
        "SELECT content,state FROM text_artifacts WHERE media_id=?1 AND kind=?2 AND is_current=1",
    ))?;
    let row = storage(
        query
            .query_row(rusqlite::params![m.id, mode], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .optional(),
    )?;
    let Some((content, state)) = row else {
        return Ok((String::new(), false));
    };
    if state != "complete" || content.trim().is_empty() {
        return Ok((String::new(), state != "complete"));
    }
    let text = if mode == "tags" {
        bdm_domain::tags::filter_media_tags(&content, true, m, rules)
    } else {
        bdm_domain::tags::filter_media_caption(&content, m, rules)
    };
    Ok((text, false))
}

pub(super) fn text_hash(text: &str) -> Option<String> {
    (!text.trim().is_empty()).then(|| format!("{:x}", Sha256::digest(text.as_bytes())))
}

impl Plan {
    pub(super) fn build(
        job: &WorkflowJob,
        root: &Path,
        repo: &SqliteCatalog,
    ) -> Result<Self, IngestError> {
        check_managed_roots(repo, root)?;
        let rules = repo.tag_rules()?;
        let mut rows = Vec::new();
        let kind = full::Text::from_key(&job.mode).ok_or(IngestError::Storage)?;
        let sizes = if job.export_layout == "multi-resolution" {
            bdm_domain::training::RESOLUTIONS.map(Some).to_vec()
        } else {
            vec![None]
        };
        for &id in &job.ids {
            let item = repo.media_by_id(id)?;
            let (text, pending) = match &item {
                Some(m) if m.keep => requested_text(repo, m, &job.mode, &rules)?,
                _ => (String::new(), false),
            };
            let digest = text_hash(&text);
            let first = rows.len();
            for &size in &sizes {
                let mut row = Entry {
                    media_id: id,
                    resolution: size,
                    action: "skipped",
                    reason: "",
                    text_kind: String::new(),
                    text_sha256: None,
                    requested_sha256: digest.clone(),
                    annotation_sha256: None,
                    source_sha256: item.as_ref().map(|m| m.sha256.clone()),
                    needs_review: false,
                    type_conflict: false,
                };
                if let Some(m) = &item {
                    let (w, h) = m.dimensions();
                    if !m.keep {
                        row.reason = "未通过审核";
                    } else if kind.structured() && digest.is_none() {
                        row.reason = "缺少对应训练标注";
                    } else if size.is_some_and(|r| bdm_domain::training::plan(w, h, r).is_err()) {
                        row.reason = "尺寸不符合档位";
                    } else {
                        row.inspect(root, job, false)?;
                        if pending && row.action == "preserved" && !row.type_conflict {
                            return Err(IngestError::StorageDetails(format!(
                                "图片 {id} 的文本尚待复核，不能通过旧 TXT 恢复导出。"
                            )));
                        }
                        if row.action == "skipped" && pending {
                            row.reason = "文本待复核";
                            row.needs_review = true;
                        }
                    }
                } else {
                    row.reason = "图片记录不存在";
                }
                rows.push(row);
            }
            let unavailable = digest.is_none() || rows[first].action == "skipped";
            if !job.full_artists.is_empty() && unavailable {
                return Err(IngestError::StorageDetails(
                    "Full 训练图片或文本已失效，请重新检查。".into(),
                ));
            }
            if rows[first..].iter().any(|row| row.action != "skipped") {
                let details = annotations::checked_details(
                    repo,
                    item.as_ref().ok_or(IngestError::Integrity)?,
                    &rules,
                )?;
                let digest = annotations::digest(details.as_ref())?;
                for row in &mut rows[first..] {
                    row.annotation_sha256.clone_from(&digest);
                }
            }
        }
        if kind.structured() && rows.iter().all(|row| row.action == "skipped") {
            return Err(IngestError::StorageDetails(format!(
                "所选范围没有可导出的「{}」。请选择已保留且有对应标注的图片。未写入文件。",
                kind.label()
            )));
        }
        Ok(Self {
            rows,
            tiers: sizes.len(),
            rules,
        })
    }

    /// Fetch only the selected item, pinning it to the previewed inputs.
    /// Refresh ownership and human approval before any writes for this slot.
    pub(super) fn input(
        &self,
        repo: &SqliteCatalog,
        job: &WorkflowJob,
        slot: usize,
    ) -> Result<Option<Input>, IngestError> {
        let first = slot.checked_mul(self.tiers).ok_or(IngestError::Integrity)?;
        let rows = self
            .rows
            .get(first..first + self.tiers)
            .ok_or(IngestError::Integrity)?;
        if rows.iter().all(|row| row.action == "skipped") {
            return Ok(None);
        }
        let row = &rows[0];
        let media = repo
            .media_by_id(row.media_id)?
            .ok_or(IngestError::Integrity)?;
        let (content, pending) = requested_text(repo, &media, &job.mode, &self.rules)?;
        if (pending
            && rows
                .iter()
                .any(|row| row.action != "skipped" && !row.type_conflict))
            || !media.keep
            || row.source_sha256.as_ref() != Some(&media.sha256)
            || row.requested_sha256 != text_hash(&content)
        {
            return Err(IngestError::Integrity);
        }
        let details = annotations::checked_details(repo, &media, &self.rules)?;
        let annotation_sha256 = annotations::digest(details.as_ref())?;
        if row.annotation_sha256 != annotation_sha256 {
            return Err(IngestError::Integrity);
        }
        Ok(Some(Input {
            media,
            text: content,
            annotation_sha256,
        }))
    }

    /// Validate previously accepted rows before continuing a paused job, and
    /// again before writing any completion metadata. Do not rewrite a stale pair.
    pub(super) fn verify_checkpoint(
        &mut self,
        root: &Path,
        job: &WorkflowJob,
    ) -> Result<(), IngestError> {
        let completed = job.ids.get(..job.cursor).ok_or(IngestError::Integrity)?;
        let expected = self
            .rows
            .chunks_exact(self.tiers)
            .take(completed.len())
            .filter(|rows| rows.iter().any(|row| row.action != "skipped"))
            .map(|rows| rows[0].media_id)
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
        let missing = self
            .rows
            .iter()
            .filter(|r| r.reason == "缺少对应训练标注")
            .count();
        let detail = if missing > 0 {
            format!(" · 缺少对应标注 {missing}")
        } else {
            String::new()
        };
        format!(
            "按输出项统计 · 新增 TXT {} · 沿用 {} · 跳过 {}{detail}\n待复核 {review} 项，其中类型冲突 {conflicts}、类型未知 {unknown}",
            count("created"),
            count("preserved"),
            count("skipped")
        )
    }

    pub(super) fn fingerprint(&self) -> Result<String, IngestError> {
        let mut hash = Sha256::new();
        storage(serde_json::to_writer(&mut hash, &self.rows))?;
        Ok(format!("{:x}", hash.finalize()))
    }

    pub(super) fn finish(self, root: &Path, job: &mut WorkflowJob) -> Result<(), IngestError> {
        let summary = self.summary();
        #[derive(Serialize)]
        struct Report<'a> {
            schema: &'static str,
            job_id: i64,
            requested_kind: &'a str,
            layout: &'a str,
            summary: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            full_artists: Option<&'a [String]>,
            items: &'a [Entry],
        }
        let data = Report {
            schema: "bdm-export-report-v1",
            job_id: job.id,
            requested_kind: &job.mode,
            layout: &job.export_layout,
            summary: &summary,
            full_artists: (!job.full_artists.is_empty()).then_some(&job.full_artists),
            items: &self.rows,
        };
        let mut temp = storage(tempfile::NamedTempFile::new_in(root))?;
        {
            let mut writer = std::io::BufWriter::new(&mut temp);
            storage(serde_json::to_writer_pretty(&mut writer, &data))?;
            storage(writer.flush())?;
        }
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
    let plan = Plan::build(job, root, repo)?;
    Ok(Preview {
        summary: plan.summary(),
        fingerprint: plan.fingerprint()?,
        full: None,
    })
}
