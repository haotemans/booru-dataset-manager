use crate::{app::BdmApp, theme::*, widgets::*};
use bdm_domain::{
    dedup::DuplicateCandidate,
    tags::{CharacterRelation, TagRules},
};
use bdm_infrastructure::workflows::{TextArtifact, WorkflowJob};
use eframe::egui::{self, RichText};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
};

mod download_history;
mod queue;

// Process full-library metadata jobs by keyset, not from incidental cached
// pages or one enormous Vec<StoredMedia>. Freeze an upper bound so concurrent
// ingestion cannot turn these jobs into an unbounded walk.
fn walk_active(
    repo: &mut bdm_infrastructure::catalog::SqliteCatalog,
    last: usize,
    mut visit: impl FnMut(
        &mut bdm_infrastructure::catalog::SqliteCatalog,
        &bdm_domain::ingest::StoredMedia,
    ) -> Result<(), String>,
) -> Result<(), String> {
    let mut cursor = 0;
    while cursor < last as i64 {
        let rows = repo
            .media_page(None, cursor, 256)
            .map_err(|e| e.to_string())?;
        if rows.is_empty() {
            break;
        }
        for media in rows {
            cursor = media.id;
            if cursor > last as i64 {
                break;
            }
            visit(repo, &media)?;
        }
    }
    Ok(())
}

fn normalize_active(
    repo: &mut bdm_infrastructure::catalog::SqliteCatalog,
    last: usize,
) -> Result<(), String> {
    walk_active(repo, last, |db, media| {
        db.normalize_media(media)
            .map(|_| ())
            .map_err(|e| e.to_string())
    })
}

enum Event {
    Job(Box<WorkflowJob>),
    Rules(TagRules),
    Finished(Result<(), String>),
}

pub struct ImageUploadConfirmation {
    pub profile: crate::model::ApiProfile,
    pub ids: BTreeSet<i64>,
    pub resume: Option<i64>,
    pub mode: String,
    pub user_hint: String,
    overwrite: bool,
    target: Option<crate::media_review::hints::RefineTarget>,
}

#[derive(Clone, Copy)]
struct OptimizeInput<'a> {
    mode: &'a str,
    hint: &'a str,
    overwrite: bool,
    target: Option<&'a crate::media_review::hints::RefineTarget>,
}

struct ExportCheck {
    full: bool,
    job: WorkflowJob,
    pending: Receiver<Result<bdm_infrastructure::export::Preview, String>>,
    preview: Option<bdm_infrastructure::export::Preview>,
}

impl ExportCheck {
    fn matches(&self, job: &WorkflowJob, full: bool) -> bool {
        self.full == full
            && self.job.destination == job.destination
            && self.job.mode == job.mode
            && self.job.export_layout == job.export_layout
            && self.job.ids == job.ids
    }
}

#[derive(Default)]
pub struct WorkflowSettings {
    download_history: download_history::DownloadHistory,
    processing: queue::Processing,
    export_check: Option<ExportCheck>,
    pub overwrite_optimized: bool,
    pub optimize_hint: String,
    pub jobs: Vec<WorkflowJob>,
    pub artifacts: BTreeMap<(usize, String), TextArtifact>,
    pub annotation_details: BTreeMap<usize, bdm_infrastructure::ai::AnnotationDetails>,
    pub rules: TagRules,
    pub(crate) style_notes: Option<bdm_infrastructure::export::StyleNotes>,
    pub candidates: Vec<DuplicateCandidate>,
    pub(crate) deferred_pairs: bool,
    pub(crate) older_records: bool,
    pub profile: usize,
    pub error: Option<String>,
    pub relationship_summary: Option<String>,
    pub base: String,
    pub variant: String,
    pub export_root: String,
    /// Explicit opt-in to old per-image folder structure.
    pub export_folders: bool,
    pub export_multires: bool,
    pub export_full: bool,
    pub candidate_page: usize,
    pub(crate) candidate_filter: Option<bdm_domain::dedup::ReviewKind>,
    auto_analysis_waiting: bool,
    pub(crate) auto_analysis_enabled: bool,
    pub metadata_active: bool,
    active_kind: Option<String>,
    pending: Option<Receiver<Event>>,
    cancel: Option<Arc<AtomicBool>>,
}

impl BdmApp {
    fn configure_export(&self, job: &mut WorkflowJob) -> Result<(), String> {
        let text = bdm_infrastructure::export::full::Text::ALL
            .get(self.action_mode)
            .ok_or("请选择有效的导出文本。")?;
        if !self.workflows.export_full
            && self.workflows.export_multires
            && *text == bdm_infrastructure::export::full::Text::Bbox
        {
            return Err("BBox 坐标对应当前画面，请使用原尺寸或 Full 导出。".into());
        }
        job.mode = text.key().into();
        let destination = std::path::Path::new(self.workflows.export_root.trim());
        if !destination.is_absolute() {
            return Err("请输入导出目录的绝对路径。".into());
        }
        job.destination = destination.display().to_string();
        job.export_layout = if self.workflows.export_full {
            "flat"
        } else if self.workflows.export_multires {
            "multi-resolution"
        } else if self.workflows.export_folders {
            "folders"
        } else {
            "flat"
        }
        .into();
        Ok(())
    }

    pub(crate) fn reset_export_check(&mut self) {
        self.workflows.export_check = None;
    }

    pub(crate) fn has_export_feedback(&self) -> bool {
        self.workflows.export_check.is_some() || self.workflows.error.is_some()
    }

    pub(crate) fn check_export(
        &mut self,
        ctx: &egui::Context,
        ids: Vec<i64>,
    ) -> Result<(), String> {
        let mut job = WorkflowJob {
            ids,
            ..Default::default()
        };
        self.configure_export(&mut job)?;
        let path = self.catalog.path.clone().ok_or("本地数据库未打开。")?;
        let (tx, pending) = mpsc::channel();
        let repaint = ctx.clone();
        let request = job.clone();
        let full = self.workflows.export_full;
        std::thread::Builder::new()
            .name("export-preview".into())
            .spawn(move || {
                use bdm_infrastructure::catalog::SqliteCatalog;
                let result = SqliteCatalog::connect_existing(&path, true)
                    .map_err(|e| e.to_string())
                    .and_then(|repo| {
                        use bdm_infrastructure::export;
                        if full {
                            export::full::preview(&repo, &request)
                        } else {
                            export::preview(&repo, &request)
                        }
                        .map_err(|e| e.to_string())
                    });
                let _ = tx.send(result);
                repaint.request_repaint();
            })
            .map_err(|e| e.to_string())?;
        self.workflows.error = None;
        self.workflows.export_check = Some(ExportCheck {
            full,
            job,
            pending,
            preview: None,
        });
        Ok(())
    }

    pub(crate) fn export_controls(&mut self, ui: &mut egui::Ui) -> &'static str {
        if self.workflows.export_check.is_none() {
            return "检查导出";
        }
        let mut job = WorkflowJob {
            ids: self.action_ids(),
            ..Default::default()
        };
        let valid = self.configure_export(&mut job).is_ok();
        let Some(check) = self.workflows.export_check.as_mut() else {
            return "检查导出";
        };
        if !valid || !check.matches(&job, self.workflows.export_full) {
            self.reset_export_check();
            return "检查导出";
        }
        if check.preview.is_none() {
            match check.pending.try_recv() {
                Ok(Ok(preview)) => check.preview = Some(preview),
                Err(TryRecvError::Empty) => return "检查中…",
                other => {
                    self.workflows.error = Some(match other {
                        Ok(Err(error)) => error,
                        _ => "检查已中断，请重试。".into(),
                    });
                    self.reset_export_check();
                    return "检查导出";
                }
            }
        }
        if let Some(preview) = &check.preview {
            ui.label(&preview.summary);
            if !check.full {
                ui.label("已有 TXT 将原样保留。若需全部使用新文本，请换用空目录。");
            }
            if ui.link("改用其他目录").clicked() {
                self.workflows.export_root.clear();
                self.reset_export_check();
                return "检查导出";
            }
        }
        "确认导出"
    }

    pub fn workflow_active(&self) -> bool {
        self.workflows.pending.is_some()
            || self.workflows.processing.busy()
            || self.similarity_review.is_saving()
    }
    pub fn workflow_blocks_ingest(&self) -> bool {
        self.similarity_review.is_saving()
    }
    pub(crate) fn workflow_repo(
        &self,
    ) -> Result<bdm_infrastructure::catalog::SqliteCatalog, String> {
        let path = self.catalog.path.as_deref().ok_or("本地数据库未打开。")?;
        if path.is_file() {
            bdm_infrastructure::catalog::SqliteCatalog::connect_existing(path, false)
        } else {
            bdm_infrastructure::catalog::SqliteCatalog::open(path)
        }
        .map_err(|e| e.to_string())
    }
    pub fn model_directory(&self) -> PathBuf {
        if !self.prefs.model_path.is_empty() {
            return PathBuf::from(&self.prefs.model_path);
        }
        crate::paths::project_root().join("models/dinov3")
    }
    pub(crate) fn load_duplicate_review(&mut self) -> Result<(), String> {
        if self.workflows.deferred_pairs && !self.demo && !self.is_capture() {
            let pairs = self
                .pager_repo()?
                .list_candidates()
                .map_err(|e| e.to_string())?;
            self.check_catalog_identity()?;
            self.workflows.candidates = pairs;
            self.workflows.deferred_pairs = false;
        }
        Ok(())
    }

    pub(crate) fn load_task_history(&mut self) -> Result<(), String> {
        let repo = self.pager_repo()?;
        let jobs = repo.list_jobs().map_err(|e| e.to_string())?;
        let workflows = repo.list_workflows().map_err(|e| e.to_string())?;
        self.check_catalog_identity()?;
        self.ingest.jobs = jobs;
        self.workflows.jobs = workflows;
        self.workflows.older_records = false;
        Ok(())
    }

    pub fn reload_workflow_data(&mut self) -> Result<(), String> {
        self.workflows.style_notes = None;
        let repo = self.workflow_repo()?;
        self.workflows.jobs = repo.list_workflows().map_err(|e| e.to_string())?;
        let rules = repo.tag_rules().map_err(|e| e.to_string())?;
        if self.workflows.rules != rules {
            self.tags.invalidate();
            self.workflows.rules = rules;
        }
        if !self.workflows.deferred_pairs {
            self.workflows.candidates = repo.list_candidates().map_err(|e| e.to_string())?;
        }
        if self.ingest.pages.is_some() {
            let keys: Vec<_> = self.ingest.stored.keys().copied().collect();
            for chunk in keys.chunks(256) {
                let rows = repo
                    .desktop_rows(&chunk.iter().copied().collect())
                    .map_err(|e| e.to_string())?;
                // Apply the regular SHA/texture/manual-review invalidation rules even
                // when a workflow finishes before another writer's delta is polled.
                self.apply_rows(rows, Default::default());
            }
            return Ok(());
        }
        self.workflows.artifacts = repo
            .list_artifacts()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|a| ((a.media_id as usize, a.kind.clone()), a))
            .collect();
        self.workflows.annotation_details = repo
            .list_annotation_details()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|(id, details)| (id as usize, details))
            .collect();
        for media in &mut self.library.media {
            media.optimized = self
                .workflows
                .artifacts
                .get(&(media.id, "tags".into()))
                .is_some_and(TextArtifact::is_generated_output);
            media.caption = self
                .workflows
                .artifacts
                .get(&(media.id, "caption".into()))
                .is_some_and(TextArtifact::is_generated_output);
        }
        Ok(())
    }
    pub fn start_background_analysis(&mut self, ctx: &egui::Context) {
        if !self.workflows.auto_analysis_enabled {
            return;
        }
        self.workflows.auto_analysis_waiting = true;
        if self.demo
            || self.is_capture()
            || self.workflows.pending.is_some()
            || self.workflows.processing.dedup_pending()
            || self.ingest.stored.is_empty()
        {
            return;
        }
        let ids = match self.workflow_repo().and_then(|repo| {
            repo.pending_analysis_batch(
                64,
                self.model_directory().join("model.safetensors").is_file(),
            )
            .map_err(|e| e.to_string())
        }) {
            Ok(ids) => ids,
            Err(error) => {
                self.workflows.auto_analysis_enabled = false;
                self.workflows.error = Some(error);
                return;
            }
        };
        if ids.is_empty() {
            self.workflows.auto_analysis_waiting = false;
            return;
        }
        self.workflows.auto_analysis_waiting = false;
        if let Err(e) = self.start_workflow(ctx, "dedup-auto", ids, None) {
            self.workflows.auto_analysis_enabled = false;
            self.workflows.error = Some(e);
        }
    }
    pub fn action_ids(&self) -> Vec<i64> {
        self.action_snapshot
            .iter()
            .filter(|id| !self.action_selected || self.selected_media.contains(id))
            .map(|id| *id as i64)
            .collect()
    }

    pub fn start_workflow(
        &mut self,
        ctx: &egui::Context,
        kind: &str,
        ids: Vec<i64>,
        resume: Option<i64>,
    ) -> Result<(), String> {
        self.start_workflow_with_approval(ctx, kind, ids, resume, None, None)
    }

    pub(crate) fn start_review_refinement(
        &mut self,
        ctx: &egui::Context,
        target: &crate::media_review::hints::RefineTarget,
        hint: &str,
    ) -> Result<(), String> {
        self.start_workflow_with_approval(
            ctx,
            "optimize",
            vec![target.id as i64],
            None,
            None,
            Some(OptimizeInput {
                mode: "joint",
                hint,
                overwrite: true,
                target: Some(target),
            }),
        )
    }

    fn start_workflow_with_approval(
        &mut self,
        ctx: &egui::Context,
        kind: &str,
        ids: Vec<i64>,
        resume: Option<i64>,
        approval: Option<bdm_infrastructure::ai::UploadApproval>,
        input: Option<OptimizeInput<'_>>,
    ) -> Result<(), String> {
        if self.demo || self.is_capture() {
            return Err("示例模式不执行后台任务。".into());
        }
        if resume.is_some_and(|id| self.workflows.processing.owns(id)) {
            return Err("此任务已在队列中。".into());
        }
        self.check_catalog_identity()?;
        if self.image_editor.active() {
            return Err("正在生成修复预览，请等待或取消后再启动处理。".into());
        }
        let mut repo = self.workflow_repo()?;
        if let Some(target) = input.and_then(|s| s.target) {
            if self.catalog.path.as_ref() != Some(&target.gallery)
                || ids.as_slice() != [target.id as i64]
                || !repo
                    .media_by_id(target.id as i64)
                    .map_err(|e| e.to_string())?
                    .is_some_and(|m| m.sha256 == target.sha)
            {
                return Err("工作图或图库已变化，未启动。请重新核对图片和补充提示。".into());
            }
        }
        let mut job = if let Some(id) = resume {
            repo.list_workflows()
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|j| j.id == id && j.state != "completed")
                .ok_or("任务不存在。")?
        } else {
            if ids.is_empty() || !matches!(kind, "dedup" | "dedup-auto" | "optimize" | "export") {
                return Err("请选择图片和有效的处理任务。".into());
            }
            WorkflowJob {
                kind: kind.into(),
                ids,
                state: "queued".into(),
                fallback: 8,
                ..Default::default()
            }
        };
        if !matches!(
            job.kind.as_str(),
            "dedup" | "dedup-auto" | "export" | "optimize"
        ) || job.dismissed
        {
            return Err("此任务需由原处理程序恢复。".into());
        }
        if job.kind.starts_with("dedup") && job.state == "needs_model" {
            job.cursor = 0;
        }
        if job.kind.starts_with("dedup") && job.state == "deferred" {
            if job.analysis_scope.is_empty() {
                job.analysis_scope = job.ids.iter().copied().collect();
            }
            job.ids = std::mem::take(&mut job.deferred);
            job.cursor = 0;
            job.analysis_attempts.clear();
        }
        if job.kind == "export" && resume.is_none() {
            self.configure_export(&mut job)?;
            let Some(check) = self.workflows.export_check.take() else {
                return Err("请先检查导出范围和已有 TXT。".into());
            };
            if !check.matches(&job, self.workflows.export_full) {
                return Err("导出设置已变化，请重新检查。".into());
            }
            let preview = check.preview.ok_or("导出检查尚未完成。")?;
            if check.full != preview.full.is_some() {
                return Err("请重新检查 Full 导出范围。".into());
            }
            if let Some(selection) = preview.full {
                job.ids = selection.ids;
                job.full_artists = selection.artists;
            }
            job.export_fingerprint = preview.fingerprint;
        }
        if job.kind.starts_with("dedup") && resume.is_none() && self.prefs.similar_image_review {
            job.review_similarity = Some(self.prefs.review_similarity);
        }
        let profile = if job.kind == "optimize" {
            let profile = if resume.is_some() {
                self.prefs.profiles.iter().find(|p| p.id == job.profile_id)
            } else {
                self.prefs.profiles.get(self.workflows.profile)
            }
            .ok_or("请先在 API 配置页添加服务。")?;
            profile.validate().map_err(str::to_owned)?;
            job.profile_id = profile.id.clone();
            if resume.is_none() {
                let mode = match self.action_mode {
                    0 => "caption",
                    1 => "tags",
                    _ => "joint",
                };
                let source = input.unwrap_or(OptimizeInput {
                    mode,
                    hint: &self.workflows.optimize_hint,
                    overwrite: self.workflows.overwrite_optimized,
                    target: None,
                });
                job.mode = source.mode.to_owned();
                job.user_hint = source.hint.trim().to_owned();
                if !source.overwrite && job.user_hint.is_empty() {
                    let existing = repo.list_artifacts().map_err(|e| e.to_string())?;
                    if job.mode == "joint" {
                        let tags_done: BTreeSet<_> = existing
                            .iter()
                            .filter(|a| a.kind == "tags" && a.is_generated_output())
                            .map(|a| a.media_id)
                            .collect();
                        let captions_done: BTreeSet<_> = existing
                            .iter()
                            .filter(|a| a.kind == "caption" && a.is_generated_output())
                            .map(|a| a.media_id)
                            .collect();
                        job.ids
                            .retain(|id| !(tags_done.contains(id) && captions_done.contains(id)));
                    } else {
                        let generated: BTreeSet<_> = existing
                            .into_iter()
                            .filter(|a| a.kind == job.mode && a.is_generated_output())
                            .map(|a| a.media_id)
                            .collect();
                        job.ids.retain(|id| !generated.contains(id));
                    }
                    if job.ids.is_empty() {
                        return Err(
                            "所选图片均已有优化结果；如需重做，请勾选“覆盖已有结果”或输入补充提示词。".into()
                        );
                    }
                }
            }
            if profile.request.send_images && approval.is_none() {
                let ids = job
                    .ids
                    .iter()
                    .copied()
                    .filter(|id| !job.accepted.contains(id))
                    .collect();
                self.dialog = Some(crate::app::Dialog::ImageUpload(Box::new(
                    ImageUploadConfirmation {
                        profile: profile.clone(),
                        ids,
                        resume,
                        mode: job.mode.clone(),
                        user_hint: job.user_hint.clone(),
                        overwrite: input
                            .map_or(self.workflows.overwrite_optimized, |s| s.overwrite),
                        target: input.and_then(|s| s.target).cloned(),
                    },
                )));
                return Ok(());
            }
            if let Some(approval) = &approval {
                let _ = approval.ids.len(); // Consent is scoped to this dispatch and is not persisted as a global setting.
                                            // Explicitly removed entries are excluded from this dispatch scope.
                job.ids
                    .retain(|id| job.accepted.contains(id) || approval.ids.contains(id));
                job.deferred.retain(|id| approval.ids.contains(id));
                job.recovery.retain(|id| approval.ids.contains(id));
                job.cursor = if resume.is_some() { job.ids.len() } else { 0 };
                if resume.is_some() {
                    job.recovery = job
                        .ids
                        .iter()
                        .copied()
                        .filter(|id| !job.accepted.contains(id))
                        .collect();
                }
            }
            let credentials = self
                .api_profiles
                .store
                .load(&profile.id)
                .map_err(|e| e.to_string())?;
            Some(bdm_infrastructure::ai::AiProfile {
                source_tag_categories: Some(Box::new(
                    bdm_infrastructure::providers::SourceTagCategories::new(
                        self.prefs.download_source,
                        self.saved_danbooru_credentials(),
                        self.saved_gelbooru_credentials(),
                    ),
                )),
                id: profile.id.clone(),
                endpoint: profile.endpoint.clone(),
                model: profile.model.clone(),
                group: profile.group.clone(),
                credentials,
                settings: profile.request.clone(),
                max_concurrency: profile.concurrency,
                upload_approval: approval,
                artist_tag_format: self.prefs.artist_tag_format.key().into(),
                character_tag_format: self.prefs.character_tag_format.key().into(),
            })
        } else {
            None
        };
        if resume.is_none() {
            if self.workflows.processing.duplicate(&job) {
                return Err("相同的处理任务已提交。".into());
            }
            job.id = repo
                .new_workflow(&job.kind, job.ids.clone())
                .map_err(|e| e.to_string())?
                .id;
        }
        job.state = "queued".into();
        job.error = None;
        self.queue_processing(ctx, &mut repo, job, profile)
    }

    pub fn image_upload_dialog(
        &mut self,
        ui: &mut egui::Ui,
        scope: &ImageUploadConfirmation,
    ) -> bool {
        ui.label(format!(
            "配置：{} · 模型：{}",
            scope.profile.name, scope.profile.model
        ));
        ui.label(
            RichText::new(&scope.profile.endpoint)
                .size(12.0)
                .color(MUTED),
        );
        ui.label(format!(
            "用途：{}。图片及筛选后的 Danbooru 通用标签先验将发送到上述服务。",
            match scope.mode.as_str() {
                "tags" => "优化标签",
                "caption" => "优化自然语言",
                _ => "联合标注（标签、长短描述、互补描述、画风、BBox 和美学评分）",
            }
        ));
        if !scope.user_hint.is_empty() {
            ui.label(
                RichText::new(format!("补充提示：{}", scope.user_hint))
                    .size(12.0)
                    .color(ACCENT),
            );
        }
        ui.label(format!(
            "共 {} 张图片；每次 JSON 请求最多 {} 组图文配对，最多 {} 个请求并发；最长边 {} px，JPEG 质量 {}。",
            scope.ids.len(),
            scope.profile.request.batch_size,
            scope.profile.concurrency,
            scope.profile.request.image_max_edge,
            scope.profile.request.jpeg_quality
        ));
        ui.label(
            RichText::new("费用及服务方保留策略未提供。可取消，或取消勾选以移除图片。")
                .size(12.0)
                .color(MUTED),
        );
        let mut selected = scope.ids.clone();
        egui::ScrollArea::vertical()
            .max_height(220.0)
            .show(ui, |ui| {
                for &id in &scope.ids {
                    ui.horizontal(|ui| {
                        let mut checked = true;
                        if ui.checkbox(&mut checked, "").changed() && !checked {
                            selected.remove(&id);
                        }
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(64.0, 64.0), egui::Sense::hover());
                        self.paint_media(ui, rect, id as usize);
                        ui.label(self.media_name(id as usize));
                    });
                }
            });
        if selected != scope.ids {
            self.dialog = Some(crate::app::Dialog::ImageUpload(Box::new(
                ImageUploadConfirmation {
                    profile: scope.profile.clone(),
                    ids: selected.clone(),
                    resume: scope.resume,
                    mode: scope.mode.clone(),
                    user_hint: scope.user_hint.clone(),
                    overwrite: scope.overwrite,
                    target: scope.target.clone(),
                },
            )));
        }
        let mut close = false;
        ui.horizontal(|ui| {
            if ui
                .add_enabled_ui(!selected.is_empty(), |ui| primary(ui, "允许发送并开始"))
                .inner
                .clicked()
            {
                let unchanged = self.prefs.profiles.iter().any(|p| p == &scope.profile);
                if !unchanged {
                    self.workflows.error = Some("API 配置已变化，请重新准备发送范围。".into());
                    close = true;
                    return;
                }
                let approval = bdm_infrastructure::ai::UploadApproval {
                    profile_id: scope.profile.id.clone(),
                    endpoint: scope.profile.endpoint.clone(),
                    model: scope.profile.model.clone(),
                    settings: scope.profile.request.clone(),
                    ids: selected.clone(),
                };
                self.workflows.profile = self
                    .prefs
                    .profiles
                    .iter()
                    .position(|p| p.id == scope.profile.id)
                    .unwrap();
                match self.start_workflow_with_approval(
                    ui.ctx(),
                    "optimize",
                    selected.iter().copied().collect(),
                    scope.resume,
                    Some(approval),
                    Some(OptimizeInput {
                        mode: &scope.mode,
                        hint: &scope.user_hint,
                        overwrite: scope.overwrite,
                        target: scope.target.as_ref(),
                    }),
                ) {
                    Ok(()) => close = true,
                    Err(error) => self.workflows.error = Some(error),
                }
            }
            if tool_button(ui, "close", "取消", false).clicked() {
                close = true;
            }
        });
        if let Some(error) = &self.workflows.error {
            ui.label(RichText::new(error).color(AMBER));
        }
        close
    }

    pub fn start_model_download(&mut self, ctx: &egui::Context) -> Result<(), String> {
        if self.workflow_active() || self.demo || self.is_capture() {
            return Err("当前不能下载模型。".into());
        }
        let root = self.model_directory();
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("dinov3-download".into())
            .spawn(move || {
                let result =
                    bdm_infrastructure::visual::download_model(&root).map_err(|e| e.to_string());
                let _ = sender.send(Event::Finished(result));
                repaint.request_repaint();
            })
            .map_err(|_| "无法启动模型下载。")?;
        self.workflows.pending = Some(receiver);
        self.workflows.active_kind = Some("model".into());
        self.workflows.error = None;
        Ok(())
    }

    pub fn poll_workflows(&mut self, ctx: &egui::Context) {
        self.poll_processing(ctx);
        let Some(receiver) = &self.workflows.pending else {
            return;
        };
        let mut done = false;
        let mut changed = false;
        let mut finished = false;
        let mut stopped = false;
        let mut completed_export = None;
        loop {
            match receiver.try_recv() {
                Ok(Event::Job(job)) => {
                    let job = *job;
                    if job.state == "completed" && !job.export_summary.is_empty() {
                        completed_export = Some(job.export_summary.clone());
                    }
                    stopped |= matches!(job.state.as_str(), "paused" | "failed" | "interrupted");
                    if let Some(old) = self.workflows.jobs.iter_mut().find(|j| j.id == job.id) {
                        *old = job;
                    } else {
                        self.workflows.jobs.push(job);
                    }
                    changed = true;
                }
                Ok(Event::Rules(rules)) => {
                    self.tags.invalidate();
                    self.workflows.rules = rules;
                    changed = true;
                }
                Ok(Event::Finished(result)) => {
                    finished = true;
                    if let Err(e) = result {
                        stopped = true;
                        self.workflows.error = Some(e);
                        if self.workflows.metadata_active {
                            self.workflows.relationship_summary =
                                Some("处理未完成，请查看错误并重试。".into());
                        }
                    } else if self.workflows.metadata_active {
                        self.workflows.relationship_summary = Some("关系与本地标签已更新。".into());
                    }
                    done = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            }
        }
        if let Some(summary) = completed_export {
            self.notify(ctx, &summary);
        }
        if done {
            if (stopped || !finished)
                && self
                    .workflows
                    .active_kind
                    .as_deref()
                    .is_some_and(|kind| kind.starts_with("dedup"))
            {
                self.workflows.auto_analysis_enabled = false;
                self.workflows.auto_analysis_waiting = false;
            }
            let analysis_ready = self
                .workflows
                .active_kind
                .as_deref()
                .is_some_and(|kind| kind.starts_with("dedup") || kind == "model");
            self.workflows.auto_analysis_waiting |=
                analysis_ready && self.workflows.auto_analysis_enabled;
            self.workflows.pending = None;
            self.workflows.active_kind = None;
            self.workflows.cancel = None;
            self.workflows.metadata_active = false;
        }
        if changed || done {
            if let Err(e) = self.sync_catalog(ctx) {
                self.workflows.error = Some(e);
            }
        }
        if done && self.workflows.auto_analysis_waiting {
            self.start_background_analysis(ctx);
        }
        if done && matches!(self.dialog,Some(crate::app::Dialog::Action(ref kind)) if kind=="去重")
        {
            if let Some(pair) = self.similarity_candidates().first().cloned() {
                self.open_scoped_pair_review(&pair);
            } else if self.workflows.error.is_none() && !self.workflow_active() {
                self.dialog = None;
            }
        }
        if self.workflow_active() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
    }

    pub(crate) fn dismiss_dashboard_task(&mut self, download: bool, id: i64) {
        self.dismiss_dashboard_tasks(&[(download, id)]);
    }

    fn dismiss_dashboard_tasks(&mut self, tasks: &[(bool, i64)]) {
        // A worker may still hold the previous record until its receiver disconnects.
        if self.ingest_active() || self.workflow_active() {
            return;
        }
        let result = (|| {
            let mut repo = self.workflow_repo()?;
            for &(download, id) in tasks {
                repo.dismiss_task(download, id).map_err(|e| e.to_string())?;
            }
            self.ingest.jobs = repo.list_jobs().map_err(|e| e.to_string())?;
            self.workflows.jobs = repo.list_workflows().map_err(|e| e.to_string())?;
            Ok::<_, String>(())
        })();
        if let Err(error) = result {
            self.workflows.error = Some(error);
        }
    }

    pub(crate) fn task_cleanup_controls(&mut self, ui: &mut egui::Ui) {
        if self.demo || self.is_capture() || self.ingest_active() || self.workflow_active() {
            return;
        }
        let tasks: Vec<_> = self
            .ingest
            .jobs
            .iter()
            .filter(|job| !job.dismissed && !matches!(job.state.as_str(), "running" | "queued"))
            .map(|job| (true, job.id))
            .chain(
                self.workflows
                    .jobs
                    .iter()
                    .filter(|job| {
                        !job.dismissed && !matches!(job.state.as_str(), "running" | "queued")
                    })
                    .map(|job| (false, job.id)),
            )
            .collect();
        if !tasks.is_empty() {
            ui.horizontal(|ui| {
                icon_label(
                    ui,
                    "clock",
                    "任务记录",
                    "完成任务自动移出进度区；已停止任务可清理。",
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if tool_button(ui, "trash", "清理", false)
                        .on_hover_text(format!(
                            "清理 {} 条已停止任务记录；保留图片和已生成结果。",
                            tasks.len()
                        ))
                        .clicked()
                    {
                        self.dismiss_dashboard_tasks(&tasks);
                    }
                });
            });
            ui.add_space(12.0);
        }
    }

    pub fn workflow_status(&mut self, ui: &mut egui::Ui) {
        if self.workflows.deferred_pairs
            && !self.demo
            && !self.is_capture()
            && ui.button("载入去重审核记录").clicked()
        {
            if let Err(error) = self.load_duplicate_review() {
                self.workflows.error = Some(error);
            }
        }
        if let Some(error) = &self.workflows.error {
            ui.add(egui::Label::new(RichText::new(error).color(AMBER)).wrap());
        }
        let mut jobs = self.actionable_workflows();
        jobs.retain(|j| self.workflow_matches(j));
        let has_active_row = jobs.iter().any(|j| {
            self.workflows.processing.owns(j.id)
                || (j.state == "running" && self.workflows.active_kind.as_deref() == Some(&j.kind))
        });
        let pairs = if self.task_matches("dedup", "", "awaiting_approval") {
            self.pending_similarity_pairs()
        } else {
            Vec::new()
        };
        if jobs.is_empty()
            && pairs.is_empty()
            && !self.workflows.metadata_active
            && !self.workflow_active()
        {
            return;
        }
        egui::Frame::none().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("数据处理").size(12.0).color(MUTED));
            ui.add_space(10.0);
            for (index, job) in jobs.into_iter().enumerate() {
                if index > 0 {
                    ui.separator();
                    ui.add_space(6.0);
                }
                let (kind, title) = if job.kind.starts_with("dedup") {
                    ("layers", "去重")
                } else if job.kind == "export" {
                    ("export", "导出")
                } else if job.kind == "agent-curation" {
                    ("spark", "Agent 数据处理")
                } else {
                    ("wand", "文本优化")
                };
                let subtitle = if job.kind == "optimize" {
                    match job.mode.as_str() {
                        "caption" => "自然语言",
                        "tags" => "标签",
                        _ => "联合标注",
                    }
                } else {
                    ""
                };
                let error = job.error.as_ref().map(|error| {
                    if job.kind == "optimize" {
                        format!("最近失败：{error}")
                    } else {
                        error.clone()
                    }
                });
                let owned = self.workflows.processing.owns(job.id);
                let active = owned
                    || (self.workflows.pending.is_some()
                        && self.workflows.active_kind.as_deref() == Some(&job.kind)
                        && job.state == "running");
                let action = if job.kind == "agent-curation" {
                    if job.state == "running" {
                        Some("暂停")
                    } else {
                        Some("继续")
                    }
                } else if active {
                    Some("暂停")
                } else if matches!(job.state.as_str(), "failed" | "deferred") {
                    Some("重试")
                } else {
                    Some("继续")
                };
                let mut clear = false;
                let clicked = task_row(
                    ui,
                    TaskRow {
                        kind,
                        title,
                        subtitle,
                        state: &job.state,
                        action,
                        enabled: !self.demo && !self.is_capture(),
                        error: error.as_deref(),
                    },
                    |ui| {
                        if job.kind == "optimize" {
                            let accepted = job
                                .ids
                                .iter()
                                .filter(|id| job.accepted.contains(id))
                                .count();
                            task_metric(
                                ui,
                                "成功",
                                format!("{accepted} / {}", job.ids.len()),
                                ACCENT,
                            );
                            if !job.deferred.is_empty() {
                                task_metric(ui, "待重试", job.deferred.len(), AMBER);
                            }
                        } else {
                            task_metric(
                                ui,
                                "进度",
                                format!("{} / {}", job.cursor, job.ids.len()),
                                MUTED,
                            );
                            if !job.deferred.is_empty() {
                                task_metric(ui, "待重试", job.deferred.len(), AMBER);
                            }
                        }
                        if !active && !self.demo && !self.is_capture() {
                            clear = ui
                                .small_button("清除")
                                .on_hover_text("移出任务列表，保留已生成结果")
                                .clicked();
                        }
                    },
                );
                if clear {
                    self.dismiss_dashboard_task(false, job.id);
                }
                if clicked {
                    if job.kind == "agent-curation" {
                        let result = (|| {
                            let mut repo = self.workflow_repo()?;
                            bdm_infrastructure::agent::jobs::control_id(
                                &mut repo,
                                if job.state == "running" {
                                    "pause"
                                } else if job.state == "failed" {
                                    "retry"
                                } else {
                                    "resume"
                                },
                                job.id,
                            )
                            .map_err(|e| e.to_string())?;
                            self.workflows.jobs =
                                repo.list_workflows().map_err(|e| e.to_string())?;
                            Ok::<_, String>(())
                        })();
                        if let Err(error) = result {
                            self.workflows.error = Some(error);
                        }
                    } else if owned {
                        if let Err(error) = self.pause_one(job.id) {
                            self.workflows.error = Some(error);
                        }
                    } else if active {
                        self.pause_processing();
                    } else if let Err(error) =
                        self.start_workflow(ui.ctx(), &job.kind, Vec::new(), Some(job.id))
                    {
                        self.workflows.error = Some(error);
                    }
                }
            }
            if self.workflows.pending.is_some()
                && !has_active_row
                && self.task_matches("", "", "running")
            {
                let clicked = task_row(
                    ui,
                    TaskRow {
                        kind: "layers",
                        title: if self.workflows.metadata_active {
                            "更新标签"
                        } else {
                            "后台处理"
                        },
                        subtitle: "",
                        state: "running",
                        action: Some("暂停"),
                        enabled: !self.demo && !self.is_capture(),
                        error: None,
                    },
                    |ui| {
                        ui.spinner();
                    },
                );
                if clicked {
                    self.pause_processing();
                }
            }
            if !pairs.is_empty() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("去重候选").strong());
                    badge(ui, &pairs.len().to_string(), ACCENT);
                    if primary(ui, "看图审核").clicked() {
                        self.open_pair_review(&pairs[0]);
                    }
                });
                let ids = pairs
                    .iter()
                    .take(3)
                    .flat_map(|pair| [pair.first as usize, pair.second as usize])
                    .collect::<Vec<_>>();
                if let Err(error) = self.cache_rows(&ids) {
                    ui.colored_label(DANGER, error);
                    return;
                }
                let width = ((ui.available_width() - 36.0) / 6.0).min(120.0);
                ui.horizontal(|ui| {
                    for pair in pairs.iter().take(3) {
                        ui.push_id((pair.first, pair.second), |ui| {
                            ui.horizontal(|ui| {
                                for id in [pair.first, pair.second] {
                                    let (rect, response) = ui.allocate_exact_size(
                                        egui::vec2(width, 84.0),
                                        egui::Sense::click(),
                                    );
                                    self.paint_media(ui, rect, id as usize);
                                    if response.on_hover_text("对比这两张图").clicked() {
                                        self.open_pair_review(pair);
                                    }
                                }
                            });
                        });
                    }
                });
            }
        });
        ui.add_space(12.0);
    }

    pub(crate) fn actionable_workflows(&self) -> Vec<WorkflowJob> {
        if self
            .workflows
            .jobs
            .iter()
            .all(|j| j.dismissed || j.state == "completed")
        {
            return Vec::new();
        }
        let valid: BTreeSet<_> = self
            .library
            .media
            .iter()
            .map(|media| media.id as i64)
            .collect();
        let mut jobs = self.workflows.jobs.iter().collect::<Vec<_>>();
        jobs.sort_by_key(|job| std::cmp::Reverse(job.id));
        let mut covered: BTreeMap<String, BTreeSet<i64>> = BTreeMap::new();
        let mut kinds = BTreeSet::new();
        let mut visible = Vec::new();
        for job in jobs {
            if job.state == "completed" {
                covered
                    .entry(job.kind.clone())
                    .or_default()
                    .extend(job.ids.iter().copied());
                continue;
            }
            if job.dismissed {
                continue;
            }
            let remaining = if job.state == "needs_model" {
                &job.ids[..]
            } else if job.state == "deferred" {
                &job.deferred[..]
            } else {
                &job.ids[job.cursor.min(job.ids.len())..]
            };
            let relevant = remaining
                .iter()
                .chain(&job.deferred)
                .chain(&job.recovery)
                .any(|id| {
                    self.ingest
                        .pages
                        .as_ref()
                        .map_or_else(|| valid.contains(id), |p| p.has(*id as usize))
                        && !job.accepted.contains(id)
                        && !covered.get(&job.kind).is_some_and(|ids| ids.contains(id))
                });
            if self.workflows.processing.owns(job.id)
                || (self.surface.show_tasks
                    && !matches!(job.state.as_str(), "completed" | "cancelled"))
                || ((relevant
                    || (self.workflow_active()
                        && self.workflows.active_kind.as_deref() == Some(&job.kind)
                        && job.state == "running"))
                    && kinds.insert(job.kind.clone()))
            {
                visible.push(job.clone());
            }
        }
        visible
    }

    pub fn workflow_history(&mut self, ui: &mut egui::Ui) {
        if !self.demo && !self.is_capture() && self.workflows.older_records {
            ui.horizontal_wrapped(|ui| {
                if ui.button("载入全部历史记录").clicked() {
                    if let Err(error) = self.load_task_history() {
                        self.workflows.error = Some(error.clone());
                        ui.colored_label(DANGER, error);
                    }
                }
            });
        }
        // Entering the demo keeps the live catalog in memory; never expose
        // its download queries as demo content.
        if !self.demo || self.is_capture() {
            self.workflows.download_history.show(ui, &self.ingest.jobs);
        }
        let jobs: Vec<_> = self
            .workflows
            .jobs
            .iter()
            .filter(|job| !job.dismissed)
            .cloned()
            .collect();
        if jobs.is_empty() {
            return;
        }
        egui::CollapsingHeader::new(format!("历史任务 · {}", jobs.len()))
            .id_salt("workflow-history-logs")
            .show(ui, |ui| {
                let mut jobs = jobs.clone();
                jobs.sort_by_key(|job| std::cmp::Reverse(job.id));
                egui::ScrollArea::vertical()
                    .max_height(230.0)
                    .show(ui, |ui| {
                        for job in jobs {
                            ui.horizontal_wrapped(|ui| {
                                let kind = if job.kind.starts_with("dedup") {
                                    "去重"
                                } else if job.kind == "export" {
                                    "导出"
                                } else if job.kind == "agent-curation" {
                                    "Agent 数据处理"
                                } else {
                                    "文本优化"
                                };
                                ui.label(format!("#{} {kind}", job.id));
                                task_badge(ui, &job.state);
                                if job.kind == "optimize" {
                                    ui.label(format!(
                                        "{} · 成功 {} / {} · 待重试 {}",
                                        match job.mode.as_str() {
                                            "caption" => "自然语言",
                                            "tags" => "标签",
                                            _ => "联合标注",
                                        },
                                        job.ids
                                            .iter()
                                            .filter(|id| job.accepted.contains(id))
                                            .count(),
                                        job.ids.len(),
                                        job.deferred.len()
                                    ));
                                } else {
                                    ui.label(format!("{} / {}", job.cursor, job.ids.len()));
                                    if !job.export_summary.is_empty() {
                                        ui.label(&job.export_summary);
                                    }
                                }
                                if job.dedup_stats_recorded {
                                    icon_stat(
                                        ui,
                                        "trash",
                                        job.dedup_removed as u64,
                                        "自动移除",
                                        MUTED,
                                    );
                                }
                                if job.state != "completed"
                                    && !self.workflow_active()
                                    && !self.demo
                                    && !self.is_capture()
                                    && icon_button(ui, "forward", "继续此任务", false).clicked()
                                {
                                    if let Err(error) = self.start_workflow(
                                        ui.ctx(),
                                        &job.kind,
                                        Vec::new(),
                                        Some(job.id),
                                    ) {
                                        self.workflows.error = Some(error);
                                    }
                                }
                            });
                            if let Some(error) = job.error {
                                ui.add(
                                    egui::Label::new(RichText::new(error).color(AMBER).size(12.0))
                                        .wrap(),
                                );
                            }
                        }
                    });
            });
        ui.add_space(12.0);
    }

    pub(crate) fn pause_processing(&mut self) {
        self.workflows.processing.stop_all();
        self.workflows.auto_analysis_enabled = false;
        self.workflows.auto_analysis_waiting = false;
        if let Some(signal) = &self.workflows.cancel {
            signal.store(true, Ordering::Relaxed);
        }
    }

    pub fn character_relationships(&mut self, ui: &mut egui::Ui) {
        if self.demo && !self.is_capture() {
            return;
        }
        let editable =
            !self.demo && !self.is_capture() && !self.workflow_active() && !self.ingest_active();
        if editable && self.workflows.relationship_summary.is_none() {
            self.process_discovered_relationships(ui.ctx());
        }
        // The collection toolbar links to the existing review dialog. Keep the
        // automatic local lookup here without rendering a second list of rows.
        if let Some(error) = &self.workflows.error {
            ui.colored_label(AMBER, error);
        }
    }

    pub(crate) fn character_relations_dialog(&mut self, ui: &mut egui::Ui) -> bool {
        ui.set_width(600.0_f32.min(ui.ctx().screen_rect().width() - 96.0));
        let editable =
            !self.demo && !self.is_capture() && !self.workflow_active() && !self.ingest_active();
        if let Some(error) = &self.workflows.error {
            ui.colored_label(AMBER, error);
        }
        let confirmed = self
            .workflows
            .rules
            .characters
            .iter()
            .filter(|r| r.verified)
            .count();
        let pending: Vec<_> = self
            .workflows
            .rules
            .characters
            .iter()
            .filter(|r| !r.verified)
            .cloned()
            .collect();
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(format!("已生效 {confirmed} · 待确认 {}", pending.len()))
                    .color(MUTED),
            )
            .on_hover_text(
                "增量查询 Danbooru 来源关系并提交审核；多人图会在疑似同框时自动保留母 Tag 供复核。",
            );
            if ui
                .add_enabled_ui(editable, |ui| {
                    crate::widgets::tool_button(ui, "refresh", "刷新来源关系", false)
                })
                .inner
                .on_hover_text("增量查询未检查过的角色在 Danbooru 的母子关系，并加入待确认列表。")
                .clicked()
            {
                if let Err(e) = self.discover_relationships(ui.ctx()) {
                    self.workflows.error = Some(e);
                }
            }
            let mut eligible = self.workflows.rules.clone();
            let count = eligible.process_discovered_characters();
            if count > 0
                && ui
                    .add_enabled_ui(editable, |ui| {
                        crate::widgets::tool_button(
                            ui,
                            "character",
                            &format!("处理已发现关系 {count}"),
                            false,
                        )
                    })
                    .inner
                    .on_hover_text("使用本地缓存，无需联网。")
                    .clicked()
            {
                self.process_discovered_relationships(ui.ctx());
            }
            if let Some(summary) = &self.workflows.relationship_summary {
                ui.label(egui::RichText::new("处理状态").color(MUTED))
                    .on_hover_text(summary);
            }
        });
        if !pending.is_empty() {
            ui.add_space(6.0);
            crate::review_ui::section().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("待确认角色关系")
                            .size(12.0)
                            .color(AMBER),
                    );
                    if ui
                        .add_enabled_ui(editable, |ui| {
                            crate::widgets::tool_button(ui, "check", "全部确认", false)
                        })
                        .inner
                        .clicked()
                    {
                        let mut changed = false;
                        for relation in &pending {
                            if self
                                .workflows
                                .rules
                                .confirm_character_relation(&relation.base, &relation.variant)
                                .unwrap_or(false)
                            {
                                changed = true;
                            }
                        }
                        if changed {
                            self.save_relationships(ui.ctx());
                        }
                    }
                });
                egui::ScrollArea::vertical()
                    .id_salt("character-settings-pending-relations")
                    .max_height(100.0)
                    .show(ui, |ui| {
                        for relation in &pending {
                            self.character_relation_row(ui, relation, editable);
                        }
                    });
            });
        }
        ui.add_space(10.0);
        ui.label("已生效关系");
        let relations: Vec<_> = self
            .workflows
            .rules
            .characters
            .iter()
            .filter(|r| r.verified)
            .cloned()
            .collect();
        if relations.is_empty() {
            ui.label(egui::RichText::new("暂无已生效关系。").color(MUTED));
        } else {
            egui::ScrollArea::vertical()
                .id_salt("character-settings-confirmed-relations")
                .max_height(180.0)
                .show(ui, |ui| {
                    for relation in &relations {
                        self.character_relation_row(ui, relation, editable);
                    }
                });
        }
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new("拒绝关系后，刷新也不会自动恢复；重新手动添加可恢复。")
                .color(MUTED),
        );
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.workflows.base).hint_text("本体 Tag").desired_width(150.0));
            ui.add(egui::TextEdit::singleline(&mut self.workflows.variant).hint_text("变体 Tag").desired_width(150.0));
            if ui
                .add_enabled_ui(editable, |ui| tool_button(ui, "plus", "添加关系", false))
                .inner
                .clicked()
            {
                let base = self.workflows.base.trim();
                let variant = self.workflows.variant.trim();
                if base != variant && self.workflows.rules.categories.get(base) == Some(&4)
                    && self.workflows.rules.categories.get(variant) == Some(&4) {
                    self.workflows.rules.rejected_characters.remove(&(base.into(), variant.into()));
                    self.workflows.rules.characters.push(CharacterRelation {
                        base: base.into(), variant: variant.into(), verified: true,
                        exclusive_group: String::new(), evidence: "human-confirmed".into(),
                    });
                    self.save_relationships(ui.ctx());
                } else {
                    self.workflows.error = Some("本体和变体须为两个已知 Danbooru 角色 Tag。请先添加收藏或下载包含这些角色的图片。".into());
                }
            }
        });
        false
    }

    fn character_relation_row(
        &mut self,
        ui: &mut egui::Ui,
        relation: &CharacterRelation,
        editable: bool,
    ) {
        let Some(index) = self
            .workflows
            .rules
            .characters
            .iter()
            .position(|r| r.base == relation.base && r.variant == relation.variant)
        else {
            return;
        };
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(format!(
                    "{} → {}",
                    relation.base, relation.variant
                )))
                .wrap(),
            );
            ui.label(
                egui::RichText::new(if relation.source_verified() {
                    "自动处理"
                } else if relation.verified {
                    "已确认"
                } else {
                    "待确认"
                })
                .color(MUTED),
            )
            .on_hover_text(&relation.evidence);
            if !relation.verified
                && ui
                    .add_enabled_ui(editable, |ui| {
                        crate::widgets::tool_button(ui, "check", "确认关系", true)
                    })
                    .inner
                    .clicked()
            {
                self.workflows.rules.characters[index].verified = true;
                self.workflows.rules.characters[index].evidence = "human-confirmed".into();
                self.save_relationships(ui.ctx());
            }
            if ui
                .add_enabled_ui(editable, |ui| {
                    crate::widgets::tool_button(ui, "close", "拒绝关系", false)
                })
                .inner
                .on_hover_text("停止使用这条关系，并记住拒绝决定；不删除图片。")
                .clicked()
            {
                self.workflows
                    .rules
                    .rejected_characters
                    .insert((relation.base.clone(), relation.variant.clone()));
                self.workflows.rules.characters.remove(index);
                self.save_relationships(ui.ctx());
            }
        });
    }

    fn process_discovered_relationships(&mut self, ctx: &egui::Context) {
        if self.demo || self.is_capture() || self.workflow_active() || self.ingest_active() {
            return;
        }
        let original = self.workflows.rules.clone();
        let count = self.workflows.rules.process_discovered_characters();
        if count == 0 {
            return;
        }
        self.workflows.error = None;
        self.save_relationships(ctx);
        if self.workflows.error.is_some() {
            self.workflows.rules = self
                .workflow_repo()
                .and_then(|repo| repo.tag_rules().map_err(|e| e.to_string()))
                .unwrap_or(original);
            self.workflows.relationship_summary = Some("自动处理未完成，请重试。".into());
        } else {
            self.workflows.relationship_summary =
                Some(format!("已自动处理 {count} 条来源关系，正在更新本地标签。"));
        }
    }

    fn upper_media_id(&self) -> usize {
        self.ingest.pages.as_ref().map_or_else(
            || self.library.media.last().map_or(0, |m| m.id),
            |pages| pages.active.last().copied().unwrap_or_default(),
        )
    }
    pub(crate) fn save_relationships(&mut self, ctx: &egui::Context) {
        self.tags.invalidate();
        if self.demo || self.is_capture() || self.workflow_active() || self.ingest_active() {
            return;
        }
        if let Err(e) = self.workflows.rules.validate_characters() {
            self.workflows.error = Some(e.into());
            if let Ok(repo) = self.workflow_repo() {
                self.workflows.rules = repo.tag_rules().unwrap_or_default();
            }
            return;
        }
        let result = (|| {
            let mut repo = self.workflow_repo()?;
            repo.save_tag_rules(&self.workflows.rules)
                .map_err(|e| e.to_string())?;
            let (sender, receiver) = mpsc::channel();
            let repaint = ctx.clone();
            let upper = self.upper_media_id();
            std::thread::Builder::new()
                .name("local-tag-normalization".into())
                .spawn(move || {
                    let result = normalize_active(&mut repo, upper);
                    let _ = sender.send(Event::Finished(result));
                    repaint.request_repaint();
                })
                .map_err(|_| "无法启动本地标签更新。")?;
            self.workflows.pending = Some(receiver);
            self.workflows.metadata_active = true;
            Ok::<_, String>(())
        })();
        if let Err(e) = result {
            self.workflows.error = Some(e);
        } else {
            let _ = self.reload_workflow_data();
        }
    }
    fn discover_relationships(&mut self, ctx: &egui::Context) -> Result<(), String> {
        if self.demo || self.is_capture() || self.workflow_active() || self.ingest_active() {
            return Err("请等待当前任务完成后再发现关系。".into());
        }
        let credentials = self
            .saved_danbooru_credentials()
            .map_err(|e| e.to_string())?;
        let mut repo = self.workflow_repo()?;
        let mut rules = self.workflows.rules.clone();
        rules.process_discovered_characters();
        for c in &self.library.characters {
            rules.categories.insert(c.tag.clone(), 4);
        }
        repo.save_tag_rules(&rules).map_err(|e| e.to_string())?;
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        let source_mode = self.prefs.download_source;
        let upper = self.upper_media_id();
        std::thread::Builder::new()
            .name("character-relations".into())
            .spawn(move || {
                let result = (|| {
                    let provider = bdm_infrastructure::danbooru::DanbooruProvider::for_source(
                        credentials,
                        source_mode,
                    )
                    .map_err(|e| e.to_string())?;
                    repo.discover_character_implications(&provider, None, false, false, true)
                        .map_err(|e| e.to_string())?;
                    let rules = repo.tag_rules().map_err(|e| e.to_string())?;
                    normalize_active(&mut repo, upper)?;
                    let _ = sender.send(Event::Rules(rules));
                    Ok(())
                })();
                let _ = sender.send(Event::Finished(result));
                repaint.request_repaint();
            })
            .map_err(|_| "无法启动关系发现。")?;
        self.workflows.pending = Some(receiver);
        self.workflows.metadata_active = true;
        Ok(())
    }

    pub fn resolve_tags(&mut self, ctx: &egui::Context) -> Result<(), String> {
        self.resolve_tags_cached(ctx, true)
    }
    fn resolve_tags_cached(&mut self, ctx: &egui::Context, refresh: bool) -> Result<(), String> {
        if self.workflow_active() || self.ingest_active() || self.demo || self.is_capture() {
            return Err("当前不能查询标签。".into());
        }
        let credentials = self
            .saved_danbooru_credentials()
            .map_err(|e| e.to_string())?;
        let mut repo = self.workflow_repo()?;
        let mut rules = self.workflows.rules.clone();
        rules.process_discovered_characters();
        if refresh {
            rules.resolved_aliases.clear();
            rules.discovered_characters.clear();
        }
        let upper = self.upper_media_id();
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        let source_mode = self.prefs.download_source;
        std::thread::Builder::new()
            .name("tag-normalization".into())
            .spawn(move || {
                use bdm_ports::TagProvider;
                let result = (|| {
                    let provider = bdm_infrastructure::danbooru::DanbooruProvider::for_source(
                        credentials,
                        source_mode,
                    )
                    .map_err(|e| e.to_string())?;
                    let mut names = BTreeSet::new();
                    walk_active(&mut repo, upper, |_, media| {
                        names.extend(media.post.tag_string.split_whitespace().map(str::to_owned));
                        Ok(())
                    })?;
                    let private_keys = rules.private_visual_keys();
                    for name in names {
                        if rules.resolved_aliases.contains(&name)
                            || private_keys.contains(&rules.canonical(&name))
                        {
                            continue;
                        }
                        if let Some(canonical) =
                            provider.canonical_alias(&name).map_err(|e| e.to_string())?
                        {
                            if let Some(tag) =
                                provider.lookup(&canonical).map_err(|e| e.to_string())?
                            {
                                rules.categories.insert(tag.name.clone(), tag.category);
                                rules.aliases.insert(name.clone(), tag.name);
                            }
                        } else if !rules.categories.contains_key(&name) {
                            if let Some(tag) = provider.lookup(&name).map_err(|e| e.to_string())? {
                                rules.categories.insert(tag.name, tag.category);
                            }
                        }
                        rules.resolved_aliases.insert(name);
                        repo.save_tag_rules(&rules).map_err(|e| e.to_string())?;
                        std::thread::sleep(std::time::Duration::from_millis(250));
                    }
                    let characters: Vec<_> = rules
                        .categories
                        .iter()
                        .filter(|(_, cat)| **cat == 4)
                        .map(|(name, _)| name.clone())
                        .collect();
                    for name in characters {
                        if rules.discovered_characters.contains(&name) {
                            continue;
                        }
                        for base in provider
                            .character_implications(&name)
                            .map_err(|e| e.to_string())?
                        {
                            if rules
                                .rejected_characters
                                .contains(&(base.clone(), name.clone()))
                                || rules
                                    .characters
                                    .iter()
                                    .any(|r| r.base == base && r.variant == name)
                            {
                                continue;
                            }
                            if provider
                                .lookup(&base)
                                .map_err(|e| e.to_string())?
                                .is_some_and(|tag| tag.category == 4)
                            {
                                rules.categories.insert(base.clone(), 4);
                                rules.accept_character_implication(&base, &name);
                            }
                        }
                        rules.discovered_characters.insert(name);
                        repo.save_tag_rules(&rules).map_err(|e| e.to_string())?;
                        std::thread::sleep(std::time::Duration::from_millis(250));
                    }
                    normalize_active(&mut repo, upper)?;
                    let _ = sender.send(Event::Rules(rules));
                    Ok(())
                })();
                let _ = sender.send(Event::Finished(result));
                repaint.request_repaint();
            })
            .map_err(|_| "无法启动标签解析。")?;
        self.workflows.pending = Some(receiver);
        self.workflows.metadata_active = true;
        Ok(())
    }

    fn similarity_candidates(&self) -> Vec<DuplicateCandidate> {
        let scope: BTreeSet<_> = self.action_ids().into_iter().collect();
        let mut candidates: Vec<_> = self
            .workflows
            .candidates
            .iter()
            .filter(|p| {
                p.state == "pending" && scope.contains(&p.first) && scope.contains(&p.second)
            })
            .cloned()
            .collect();
        candidates.sort_by(|a, b| {
            b.cosine
                .unwrap_or(-1.0)
                .total_cmp(&a.cosine.unwrap_or(-1.0))
                .then_with(|| a.first.cmp(&b.first))
                .then_with(|| a.second.cmp(&b.second))
        });
        candidates
    }

    pub fn candidate_review(&mut self, ui: &mut egui::Ui) {
        let mut candidates = self.similarity_candidates();
        let mut filter = self.workflows.candidate_filter;
        ui.horizontal(|ui| {
            crate::similarity_review::category_tabs(ui, &candidates, &mut filter);
        });
        if filter != self.workflows.candidate_filter {
            self.workflows.candidate_filter = filter;
            self.workflows.candidate_page = 0;
        }
        if let Some(kind) = filter {
            candidates.retain(|pair| pair.review_kind() == kind);
        }
        let pages = candidates.len().div_ceil(5).max(1);
        self.workflows.candidate_page = self.workflows.candidate_page.min(pages - 1);
        if candidates.is_empty() {
            return;
        }
        ui.horizontal(|ui| {
            badge(ui, &candidates.len().to_string(), ACCENT);
            if primary(ui, "看图审核").clicked() {
                self.open_scoped_pair_review(&candidates[0]);
            }
            if ui
                .add_enabled_ui(self.workflows.candidate_page > 0, |ui| {
                    icon_button(ui, "back", "上一页", false)
                })
                .inner
                .clicked()
            {
                self.workflows.candidate_page -= 1;
            }
            if ui
                .add_enabled_ui(self.workflows.candidate_page + 1 < pages, |ui| {
                    icon_button(ui, "forward", "下一页", false)
                })
                .inner
                .clicked()
            {
                self.workflows.candidate_page += 1;
            }
        });
        let ids = candidates
            .iter()
            .skip(self.workflows.candidate_page * 5)
            .take(5)
            .flat_map(|pair| [pair.first as usize, pair.second as usize])
            .collect::<Vec<_>>();
        if let Err(error) = self.cache_rows(&ids) {
            ui.colored_label(DANGER, error);
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt(("similarity-candidate-pages", self.workflows.candidate_page))
            .max_height(250.0)
            .show(ui, |ui| {
                for pair in candidates
                    .into_iter()
                    .skip(self.workflows.candidate_page * 5)
                    .take(5)
                {
                    ui.horizontal(|ui| {
                        let width = (ui.available_width() - 8.0) * 0.5;
                        for id in [pair.first, pair.second] {
                            let (rect, response) = ui.allocate_exact_size(
                                egui::vec2(width, 145.0),
                                egui::Sense::click(),
                            );
                            self.paint_media(ui, rect, id as usize);
                            if response.on_hover_text("看图审核").clicked() {
                                self.open_scoped_pair_review(&pair);
                            }
                        }
                    });
                    ui.add_space(8.0);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdm_ports::{CollectionRepository, IngestRepository, MediaProvider};
    use md5::{Digest, Md5};

    #[test]
    fn regular_export_accepts_every_inspector_mode_without_resetting_it() {
        use bdm_infrastructure::export::full::Text;
        let mut app = BdmApp::from_preferences(crate::model::Preferences::default(), true, None);
        app.workflows.export_root = std::env::temp_dir().display().to_string();
        for text in Text::ALL {
            app.action_mode = text as usize;
            for full in [true, false] {
                app.workflows.export_full = full;
                let mut job = WorkflowJob::default();
                app.configure_export(&mut job).unwrap();
                assert_eq!(job.mode, text.key());
                assert_eq!(job.export_layout, "flat");
            }
            app.workflows.export_multires = true;
            let mut job = WorkflowJob::default();
            assert_eq!(app.configure_export(&mut job).is_err(), text == Text::Bbox);
            app.workflows.export_multires = false;
        }
    }

    #[test]
    fn compact_export_keeps_the_action_visible_during_preview_and_errors() {
        use bdm_infrastructure::export::{full::Text, Preview};
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        ctx.style_mut(|style| style.animation_time = 0.0);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1050.0, 720.0));
        let mut app = BdmApp::from_preferences(crate::model::Preferences::default(), true, None);
        app.open_action("导出");
        app.action_snapshot = vec![1];
        app.workflows.export_root = std::env::temp_dir().display().to_string();
        let render = |app: &mut BdmApp| {
            let mut visible = BTreeSet::new();
            for _ in 0..4 {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| app.show_dialog(ctx),
                );
                visible.clear();
                for shape in output.shapes {
                    if let egui::Shape::Text(text) = shape.shape {
                        let center = text.pos + text.galley.size() * 0.5;
                        if screen.shrink(5.0).contains(center) && shape.clip_rect.contains(center) {
                            visible.insert(text.galley.text().to_owned());
                        }
                    }
                }
            }
            visible
        };
        let visible = render(&mut app);
        for kind in Text::ALL {
            assert!(visible.contains(kind.label()), "{visible:?}");
        }
        for label in ["原尺寸", "多分辨率", "Full 训练", "保存位置", "检查导出"] {
            assert!(visible.contains(label), "{visible:?}");
        }
        let mut job = WorkflowJob {
            ids: app.action_ids(),
            ..Default::default()
        };
        app.configure_export(&mut job).unwrap();
        app.workflows.export_check = Some(ExportCheck {
            full: false,
            job,
            pending: mpsc::channel().1,
            preview: Some(Preview {
                summary: "新增 TXT · 跳过缺少对应标注的图片\n".repeat(16),
                fingerprint: String::new(),
                full: None,
            }),
        });
        let preview = render(&mut app);
        assert!(preview.contains("确认导出"), "{preview:?}");
        app.reset_export_check();
        app.workflows.error = Some("请更换目录后重试。\n".repeat(32));
        let failed = render(&mut app);
        assert!(failed.contains("检查导出"), "{failed:?}");
        assert!(!failed.contains("确认导出"));
    }

    struct PipelineFixture {
        path: PathBuf,
        app: BdmApp,
    }
    impl PipelineFixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "bdm-pipeline-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let mut app =
                BdmApp::from_preferences(crate::model::Preferences::default(), false, None);
            app.catalog.path = Some(path.join("catalog.sqlite3"));
            app.prefs.model_path = path.join("missing-model").display().to_string();
            let mut repo = app.workflow_repo().unwrap();
            let collection = repo
                .add(
                    bdm_domain::catalog::CollectionKind::Character,
                    &bdm_domain::catalog::SourceTag {
                        provider: bdm_domain::sources::SourceProvider::Danbooru,
                        id: 1,
                        name: "character".into(),
                        category: 4,
                        post_count: 2,
                    },
                )
                .unwrap()
                .record
                .id;
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
                800,
                800,
                image::Rgb([30, 60, 90]),
            ))
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
            let bytes = bytes.into_inner();
            let post = bdm_domain::ingest::SourcePost {
                created_at: None,
                provider: bdm_domain::sources::SourceProvider::Danbooru,
                id: 10,
                md5: format!("{:x}", Md5::digest(&bytes)),
                file_url: Some("https://cdn.donmai.us/image.png".into()),
                file_ext: "png".into(),
                file_size: bytes.len() as u64,
                image_width: 800,
                image_height: 800,
                tag_string: "character scenery".into(),
                tag_string_artist: String::new(),
                tag_string_character: "character".into(),
                tag_string_general: "scenery".into(),
                tag_string_copyright: String::new(),
                tag_string_meta: String::new(),
                rating: "g".into(),
                is_deleted: false,
            };
            struct Provider(Vec<u8>);
            impl MediaProvider for Provider {
                fn posts(
                    &self,
                    _: &str,
                    _: Option<i64>,
                ) -> Result<Vec<bdm_domain::ingest::SourcePost>, bdm_ports::IngestError>
                {
                    Ok(Vec::new())
                }
                fn download(
                    &self,
                    _: &bdm_domain::ingest::SourcePost,
                    path: &std::path::Path,
                    _: &AtomicBool,
                ) -> Result<(), bdm_ports::IngestError> {
                    std::fs::write(path, &self.0).map_err(|_| bdm_ports::IngestError::Storage)
                }
            }
            repo.import(
                &post,
                &path.join("library"),
                collection,
                800,
                &AtomicBool::new(false),
                &Provider(bytes),
            )
            .unwrap();
            app.reload_media().unwrap();
            Self { path, app }
        }
        fn finish(&mut self, ctx: &egui::Context) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while self.app.workflow_active() && std::time::Instant::now() < deadline {
                self.app.poll_workflows(ctx);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(!self.app.workflow_active());
        }
    }
    impl Drop for PipelineFixture {
        fn drop(&mut self) {
            // Drop runs before the fields. Release the exclusive queue database
            // handle before Windows tries to remove the fixture directory.
            self.app.schedule = None;
            std::fs::remove_dir_all(&self.path).unwrap();
        }
    }

    #[test]
    fn boot_defers_pair_details_and_old_receipts_but_keeps_offscreen_work() {
        let mut f = PipelineFixture::new();
        let mut repo = f.app.workflow_repo().unwrap();
        let db = rusqlite::Connection::open(f.app.catalog.path.as_ref().unwrap()).unwrap();
        db.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i+1 FROM n WHERE i<300)
             INSERT INTO media(id,md5,metadata) SELECT i,printf('%032x',i),m.metadata FROM n CROSS JOIN media m WHERE m.id=1;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<100)
             INSERT INTO workflow_jobs(id,kind,metadata)
             SELECT i,'optimize',json_object('id',i,'kind','optimize','state',CASE WHEN i=12 THEN 'paused' ELSE 'completed' END,'ids',json_array(i)) FROM n;"
        ).unwrap();
        repo.save_candidate(&DuplicateCandidate {
            first: 1,
            second: 2,
            phash_distance: Some(3),
            cosine: None,
            category: None,
            model_version: None,
            state: "pending".into(),
        })
        .unwrap();
        f.app.reload_media().unwrap();
        assert!(f.app.workflows.candidates.is_empty());
        assert!(f.app.workflows.deferred_pairs && f.app.workflows.older_records);
        assert!(!f.app.ingest.stored.contains_key(&12));
        assert_eq!(f.app.actionable_workflows()[0].id, 12);
        assert_eq!(f.app.workflows.jobs.len(), 89);
        f.app.load_duplicate_review().unwrap();
        assert_eq!(f.app.pending_similarity_pairs().len(), 1);
        assert!(!f.app.workflows.deferred_pairs);
        f.app.load_task_history().unwrap();
        assert_eq!(f.app.workflows.jobs.len(), 100);
        assert!(!f.app.workflows.older_records);
        db.execute("UPDATE workflow_jobs SET metadata=json_set(metadata,'$.state','completed') WHERE id=12", []).unwrap();
        f.app.reload_media().unwrap();
        assert_eq!(f.app.workflows.jobs.len(), 64);
        assert!(f.app.actionable_workflows().is_empty());
        assert_eq!(repo.list_workflows().unwrap().len(), 100);
    }

    #[test]
    fn metadata_walk_spans_pages_but_not_recycled_or_later_media() {
        let f = PipelineFixture::new();
        let mut repo = f.app.workflow_repo().unwrap();
        let db = rusqlite::Connection::open(f.app.catalog.path.as_ref().unwrap()).unwrap();
        db.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i+1 FROM n WHERE i<600)
             INSERT INTO media(id,md5,metadata) SELECT i,printf('%032x',i),m.metadata
             FROM n CROSS JOIN media m WHERE m.id=1;
             INSERT INTO agent_reviews(media_id,image_sha256,decision,report) VALUES (302,'fixture','recycled','{}');"
        ).unwrap();
        let mut seen = Vec::new();
        walk_active(&mut repo, 513, |_, media| {
            seen.push(media.id);
            Ok(())
        })
        .unwrap();
        assert_eq!(seen, (1..=513).filter(|&id| id != 302).collect::<Vec<_>>());
    }

    #[test]
    fn missing_original_notice_tracks_current_files_without_erasing_other_errors() {
        let mut f = PipelineFixture::new();
        let media = f.app.ingest.stored.values().next().unwrap().clone();
        let temporary = media.path.with_extension("missing-test");
        std::fs::rename(&media.path, &temporary).unwrap();
        f.app.ingest.error = Some("unrelated download error".into());
        f.app.reload_media().unwrap();
        assert_eq!(f.app.ingest.missing_originals, 1);
        std::fs::rename(&temporary, &media.path).unwrap();
        f.app.reload_media().unwrap();
        assert_eq!(f.app.ingest.missing_originals, 0);
        assert_eq!(
            f.app.ingest.error.as_deref(),
            Some("unrelated download error")
        );
        assert_eq!(f.app.library.media.len(), 1);
    }

    #[test]
    fn optimization_skips_existing_output_by_default_and_overwrite_is_explicit() {
        let mut f = PipelineFixture::new();
        let ctx = egui::Context::default();
        f.app.prefs.profiles.push(crate::model::ApiProfile {
            id: "test-profile".into(),
            name: "test".into(),
            endpoint: "http://127.0.0.1:1/v1".into(),
            model: "test".into(),
            concurrency: 2,
            ..Default::default()
        });
        let media = f.app.ingest.stored.values().next().unwrap().clone();
        f.app
            .workflow_repo()
            .unwrap()
            .write_ai_artifact(&media, "caption", "A landscape.", "test-ai")
            .unwrap();
        f.app.action_mode = 0;
        let error = f
            .app
            .start_workflow(&ctx, "optimize", vec![media.id], None)
            .unwrap_err();
        assert!(error.contains("均已有"));
        assert!(!f.app.workflow_active());
        assert!(f
            .app
            .workflow_repo()
            .unwrap()
            .list_workflows()
            .unwrap()
            .is_empty());
        f.app.action_mode = 2;
        f.app
            .start_workflow(&ctx, "optimize", vec![media.id], None)
            .unwrap();
        assert!(
            matches!(&f.app.dialog, Some(crate::app::Dialog::ImageUpload(scope)) if scope.mode == "joint" && scope.ids.contains(&media.id))
        );
        f.app.dialog = None;
        f.app
            .workflow_repo()
            .unwrap()
            .write_ai_artifact(&media, "tags", "character, scenery", "test-ai")
            .unwrap();
        assert!(f
            .app
            .start_workflow(&ctx, "optimize", vec![media.id], None)
            .is_err());
        f.app.workflows.optimize_hint = "异色瞳左蓝右红".into();
        f.app
            .start_workflow(&ctx, "optimize", vec![media.id], None)
            .unwrap();
        assert!(
            matches!(&f.app.dialog, Some(crate::app::Dialog::ImageUpload(scope)) if scope.mode == "joint" && scope.user_hint == "异色瞳左蓝右红" && scope.ids.contains(&media.id))
        );
        f.app.workflows.optimize_hint.clear();
        f.app.action_mode = 1;
        f.app.workflows.overwrite_optimized = true;
        f.app
            .start_workflow(&ctx, "optimize", vec![media.id], None)
            .unwrap();
        assert!(
            matches!(&f.app.dialog, Some(crate::app::Dialog::ImageUpload(scope)) if scope.mode == "tags" && scope.ids.contains(&media.id))
        );
        f.app.action_mode = 0;
        f.app.workflows.overwrite_optimized = true;
        f.app
            .start_workflow(&ctx, "optimize", vec![media.id], None)
            .unwrap();
        assert!(
            matches!(&f.app.dialog, Some(crate::app::Dialog::ImageUpload(scope)) if scope.mode == "caption" && scope.ids.contains(&media.id))
        );
    }

    #[test]
    fn imported_local_tags_are_not_review_optimization_results_and_reading_starts_no_jobs() {
        let mut f = PipelineFixture::new();
        f.app.reload_workflow_data().unwrap();
        let media = f.app.library.media[0].clone();
        let raw = f.app.ingest.stored[&media.id].post.tag_string.clone();
        let before = f.app.workflow_repo().unwrap().list_artifacts().unwrap();
        assert!(before
            .iter()
            .any(|a| a.provenance == "local-normalization-v1"));
        assert!(!media.optimized);
        assert!(!media.caption);
        for tab in 0..3 {
            assert_eq!(
                f.app.review_text(&media, tab),
                if tab == 0 { raw.clone() } else { String::new() }
            );
            assert!(f.app.review_output(media.id, tab).is_none());
        }
        assert!(f
            .app
            .workflow_repo()
            .unwrap()
            .list_workflows()
            .unwrap()
            .is_empty());
        let after = f.app.workflow_repo().unwrap().list_artifacts().unwrap();
        let snapshot = |artifacts: &[TextArtifact]| {
            artifacts
                .iter()
                .map(|a| {
                    (
                        a.media_id,
                        a.kind.clone(),
                        a.content.clone(),
                        a.state.clone(),
                        a.reviewed,
                        a.provenance.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(snapshot(&before), snapshot(&after));
        assert!(!f.app.workflow_active());
    }

    #[test]
    fn review_generated_targets_are_independent_and_pending_review_outputs_stay_visible() {
        for kind in ["tags", "caption"] {
            let mut f = PipelineFixture::new();
            let stored = f.app.ingest.stored.values().next().unwrap().clone();
            let raw = stored.post.tag_string.clone();
            let content = if kind == "tags" {
                "character, scenery"
            } else {
                "A landscape with mountains.\nClear sky."
            };
            f.app
                .workflow_repo()
                .unwrap()
                .write_artifact(
                    &stored,
                    kind,
                    content,
                    "synthetic-test:model:job-1:bdm-text-v1",
                    "needs_review",
                )
                .unwrap();
            f.app.reload_workflow_data().unwrap();
            let media = f.app.library.media[0].clone();
            let tab = if kind == "tags" { 1 } else { 2 };
            assert_eq!(media.optimized, kind == "tags");
            assert_eq!(media.caption, kind == "caption");
            let coverage = f.app.library.coverage();
            assert_eq!(coverage[1], usize::from(kind == "tags"));
            assert_eq!(coverage[2], usize::from(kind == "caption"));
            assert_eq!(coverage[3], 0);
            assert_eq!(f.app.review_text(&media, 0), raw);
            assert_eq!(f.app.review_text(&media, tab), content);
            assert_eq!(f.app.review_text(&media, 3 - tab), "");
            assert!(!f.app.review_output(media.id, tab).unwrap().reviewed);
            f.app
                .workflow_repo()
                .unwrap()
                .review_artifact(stored.id, kind)
                .unwrap();
            f.app.reload_workflow_data().unwrap();
            assert!(f.app.review_output(media.id, tab).unwrap().reviewed);
            assert_eq!(f.app.review_text(&media, tab), content);
            assert_eq!(f.app.ingest.stored[&media.id].post.tag_string, raw);
            assert!(f
                .app
                .workflow_repo()
                .unwrap()
                .list_workflows()
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn pipeline_analyzes_during_download_without_text_jobs_or_missing_model_loop() {
        let mut f = PipelineFixture::new();
        let ctx = egui::Context::default();
        assert!(!f.app.workflows.auto_analysis_enabled); // Restart requires explicit action.
        let (sender, receiver) = mpsc::channel();
        f.app.pending_for_test(receiver);
        assert!(f.app.ingest_active());
        f.app.workflows.auto_analysis_enabled = true;
        f.app.start_background_analysis(&ctx);
        assert!(f.app.workflow_active());
        assert!(!f.app.workflow_blocks_ingest());
        f.finish(&ctx);
        assert_eq!(f.app.workflows.jobs.len(), 1);
        assert_eq!(f.app.workflows.jobs[0].kind, "dedup-auto");
        assert_eq!(f.app.workflows.jobs[0].state, "needs_model");
        f.app.start_background_analysis(&ctx);
        assert!(!f.app.workflow_active());
        assert_eq!(f.app.workflows.jobs.len(), 1);
        assert!(f
            .app
            .workflows
            .artifacts
            .keys()
            .all(|(_, kind)| kind == "tags"));
        assert!(f
            .app
            .workflows
            .artifacts
            .values()
            .all(|a| a.provenance == "local-normalization-v1"));
        drop(sender);
        f.app.poll_ingest(&ctx);
        assert!(!f.app.workflow_active());
        assert!(!f.app.workflows.metadata_active);
    }

    #[test]
    fn applied_relationships_stay_off_collection_page_and_settings_open_only_on_request() {
        for size in [egui::vec2(1050.0, 720.0), egui::vec2(1440.0, 960.0)] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            let mut app = BdmApp::from_preferences(
                crate::model::Preferences::default(),
                false,
                Some(PathBuf::from("synthetic-capture")),
            );
            app.workflows.rules.characters = (0..80)
                .map(|index| CharacterRelation {
                    base: format!("base_{index}"),
                    variant: format!("variant_{index}"),
                    verified: true,
                    exclusive_group: String::new(),
                    evidence: if index % 2 == 0 {
                        bdm_domain::tags::DANBOORU_CHARACTER_IMPLICATION.into()
                    } else {
                        "human-confirmed".into()
                    },
                })
                .collect();
            let snapshot = app.workflows.rules.clone();
            app.workflows.relationship_summary = Some("关系与本地标签已更新。".into());
            let height = std::cell::Cell::new(0.0);
            let scroll_offset = std::cell::Cell::new(0.0);
            ctx.style_mut(|style| style.animation_time = 0.0);
            let frame = |app: &mut BdmApp, surface: usize, events: Vec<egui::Event>| {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            if surface == 1 {
                                let settings = egui::ScrollArea::vertical()
                                    .vertical_scroll_offset(scroll_offset.get())
                                    .show(ui, |ui| app.settings_page(ui));
                                height.set(settings.content_size.y);
                            } else if surface == 3 {
                                app.collections_page(ui);
                            } else {
                                let start = ui.cursor().top();
                                app.character_relationships(ui);
                                height.set(ui.cursor().top() - start);
                            }
                        });
                        if surface == 2 {
                            app.show_dialog(ctx);
                        }
                    },
                );
                output
                    .shapes
                    .into_iter()
                    .filter_map(|shape| match shape.shape {
                        egui::epaint::Shape::Text(text) => {
                            Some((text.galley.text().to_owned(), text.pos))
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            for _ in 0..3 {
                frame(&mut app, 0, Vec::new());
            }
            let text = frame(&mut app, 0, Vec::new());
            assert!(
                height.get() < 1.0,
                "completed automatic work must use no collection space"
            );
            assert!(
                text.is_empty(),
                "completed work must show no status, counts or relation controls: {text:?}"
            );
            for _ in 0..3 {
                frame(&mut app, 1, Vec::new());
            }
            let nav_pos = frame(&mut app, 1, Vec::new())
                .into_iter()
                .find(|(text, _)| text == "编辑与文本")
                .map(|(_, pos)| pos + egui::vec2(24.0, 8.0))
                .expect("editing category should be visible in settings navigation");
            for pressed in [true, false] {
                frame(
                    &mut app,
                    1,
                    vec![
                        egui::Event::PointerMoved(nav_pos),
                        egui::Event::PointerButton {
                            pos: nav_pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        },
                    ],
                );
            }
            let scroll_step = size.y * 0.5;
            let scroll_steps = (height.get() / scroll_step).ceil() as usize;
            let pos = (0..=scroll_steps)
                .find_map(|step| {
                    scroll_offset.set(step as f32 * scroll_step);
                    frame(&mut app, 1, Vec::new())
                        .into_iter()
                        .find(|(text, pos)| {
                            text == "角色关系设置" && pos.y > 16.0 && pos.y + 24.0 < size.y
                        })
                        .map(|(_, pos)| pos + egui::vec2(30.0, 8.0))
                })
                .expect("character relationship settings should be reachable in editing section");
            for pressed in [true, false] {
                frame(
                    &mut app,
                    1,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        },
                    ],
                );
            }
            assert!(matches!(
                app.dialog,
                Some(crate::app::Dialog::CharacterRelations)
            ));
            for _ in 0..3 {
                frame(&mut app, 2, Vec::new());
            }
            let text = frame(&mut app, 2, Vec::new());
            assert!(text.iter().any(|(s, _)| s.contains("base_0")));
            assert!(text.iter().any(|(s, _)| s == "添加关系"));
            assert!(
                !text.iter().any(|(s, _)| s == "确认关系"),
                "applied relations must not ask for a second review"
            );
            assert_eq!(app.workflows.rules, snapshot);
            assert!(!app.workflow_active());
            frame(
                &mut app,
                2,
                vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }],
            );
            assert!(app.dialog.is_none());
            let text = frame(&mut app, 0, Vec::new());
            assert!(text.is_empty());
            assert!(height.get() < 1.0);
            app.workflows.rules.characters.push(CharacterRelation {
                base: "pending_base".into(),
                variant: "pending_variant".into(),
                verified: false,
                exclusive_group: String::new(),
                evidence: "ambiguous".into(),
            });
            assert!(frame(&mut app, 0, Vec::new()).is_empty());
            assert!(height.get() < 1.0);
            app.navigate(crate::model::Page::Character);
            app.library = crate::model::Library::demo();
            let pending = app.workflows.rules.clone();
            for label in ["管理 · 1 待确认 ▼", "角色关系"] {
                for _ in 0..3 {
                    frame(&mut app, 3, Vec::new());
                }
                let labels = frame(&mut app, 3, Vec::new());
                assert!(!labels.iter().any(|(s, _)| s.contains("pending_base")));
                assert!(!labels.iter().any(|(s, _)| s.contains("base_0")));
                assert!(!labels.iter().any(|(s, _)| s == "确认关系"));
                let pos = labels
                    .iter()
                    .find(|(text, _)| text == label)
                    .map(|(_, pos)| *pos + egui::vec2(14.0, 8.0))
                    .unwrap_or_else(|| panic!("missing {label} in {labels:?}"));
                frame(&mut app, 3, vec![egui::Event::PointerMoved(pos)]);
                for pressed in [true, false] {
                    frame(
                        &mut app,
                        3,
                        vec![egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        }],
                    );
                }
            }
            assert!(matches!(
                app.dialog,
                Some(crate::app::Dialog::CharacterRelations)
            ));
            for _ in 0..3 {
                frame(&mut app, 2, Vec::new());
            }
            let text = frame(&mut app, 2, Vec::new());
            assert!(text.iter().any(|(s, _)| s.contains("pending_base")));
            assert!(text.iter().any(|(s, _)| s == "确认关系"));
            assert!(text.iter().any(|(s, _)| s == "拒绝关系"));
            assert_eq!(app.workflows.rules, pending);
            assert!(!app.workflow_active());
        }
    }
    #[test]
    fn cached_source_relationships_process_on_character_page_without_network_and_survive_reopen() {
        let mut f = PipelineFixture::new();
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut rules = f.app.workflows.rules.clone();
        rules
            .categories
            .extend([("base".into(), 4), ("character".into(), 4)]);
        rules.characters.push(CharacterRelation {
            base: "base".into(),
            variant: "character".into(),
            verified: false,
            exclusive_group: String::new(),
            evidence: "Danbooru active implication; semantic hierarchy awaits confirmation".into(),
        });
        f.app
            .workflow_repo()
            .unwrap()
            .save_tag_rules(&rules)
            .unwrap();
        f.app.workflows.rules = rules;
        let before = f.app.workflows.artifacts.clone();
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1050.0, 720.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| f.app.character_relationships(ui));
            },
        );
        assert!(f.app.workflow_active());
        f.finish(&ctx);
        assert!(f.app.workflows.rules.characters[0].source_verified());
        assert_eq!(f.app.workflows.rules.characters[0].exclusive_group, "");
        assert!(f
            .app
            .workflows
            .relationship_summary
            .as_ref()
            .unwrap()
            .contains("已更新"));
        assert!(f
            .app
            .workflow_repo()
            .unwrap()
            .tag_rules()
            .unwrap()
            .characters[0]
            .source_verified());
        assert_eq!(
            f.app.workflows.artifacts.keys().collect::<Vec<_>>(),
            before.keys().collect::<Vec<_>>()
        );
        f.app.process_discovered_relationships(&ctx);
        assert!(
            !f.app.workflow_active(),
            "idempotent processing must not launch another worker"
        );
    }

    #[test]
    fn explicit_pause_prevents_new_imports_from_restarting_analysis() {
        let mut f = PipelineFixture::new();
        let ctx = egui::Context::default();
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        f.app.workflows.pending = Some(receiver);
        f.app.workflows.cancel = Some(cancel.clone());
        f.app.workflows.active_kind = Some("dedup-auto".into());
        f.app.workflows.auto_analysis_enabled = true;
        f.app.pause_processing();
        assert!(cancel.load(Ordering::Relaxed));
        sender.send(Event::Finished(Ok(()))).unwrap();
        f.app.poll_workflows(&ctx);
        f.app.start_background_analysis(&ctx);
        assert!(!f.app.workflow_active());
        assert!(f
            .app
            .workflow_repo()
            .unwrap()
            .list_workflows()
            .unwrap()
            .is_empty());
    }
    #[test]
    fn other_processing_allows_download_validation_but_no_catalog_creates_no_jobs() {
        let mut app = BdmApp::from_preferences(crate::model::Preferences::default(), false, None);
        let (_sender, receiver) = mpsc::channel();
        app.workflows.pending = Some(receiver);
        let error = app
            .start_ingest(&egui::Context::default(), None)
            .unwrap_err();
        assert_eq!(error, "未打开图库。");
        assert!(app.workflows.pending.is_some());
        assert!(app.ingest.jobs.is_empty());
    }
    #[test]
    fn similarity_candidates_are_sorted_scoped_and_paginated_without_dispatch() {
        let mut app = BdmApp::from_preferences(crate::model::Preferences::default(), true, None);
        app.action_snapshot = (0..24).collect();
        app.workflows.candidates = (1..23)
            .map(|id| DuplicateCandidate {
                first: 0,
                second: id,
                phash_distance: Some(12),
                cosine: Some(0.90 + id as f32 * 0.003),
                category: None,
                model_version: Some("fixture".into()),
                state: "pending".into(),
            })
            .collect();
        assert_eq!(app.similarity_candidates().len(), 22);
        assert_eq!(app.similarity_candidates()[0].second, 22);
        app.workflows.candidate_page = 4;
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        app.dialog = Some(crate::app::Dialog::Action("去重".into()));
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1050.0, 720.0),
                )),
                ..Default::default()
            },
            |ctx| app.shell(ctx),
        );
        assert_eq!(app.workflows.candidate_page, 4);
        app.selected_media.extend([0, 22]);
        app.action_selected = true;
        assert_eq!(app.similarity_candidates().len(), 1);
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1050.0, 720.0),
                )),
                ..Default::default()
            },
            |ctx| app.shell(ctx),
        );
        assert_eq!(app.workflows.candidate_page, 0);
        assert!(app.workflows.jobs.is_empty());
    }

    #[test]
    fn invalid_configuration_never_creates_a_resumable_job() {
        let path = std::env::temp_dir().join(format!(
            "bdm-workflow-config-{}-{}.sqlite3",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut app = BdmApp::from_preferences(crate::model::Preferences::default(), false, None);
        app.catalog.path = Some(path.clone());
        let ctx = egui::Context::default();
        assert!(app.start_workflow(&ctx, "optimize", vec![1], None).is_err());
        assert!(app.start_workflow(&ctx, "export", vec![1], None).is_err());
        assert!(app.start_workflow(&ctx, "dedup", vec![], None).is_err());
        assert!(app
            .workflow_repo()
            .unwrap()
            .list_workflows()
            .unwrap()
            .is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn completed_and_superseded_tasks_leave_dashboard_clean_and_history_stays_available() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(crate::model::Preferences::default(), true, None);
        app.workflows.jobs = vec![
            WorkflowJob {
                id: 1,
                kind: "dedup-auto".into(),
                ids: vec![1, 2],
                cursor: 1,
                state: "interrupted".into(),
                ..Default::default()
            },
            WorkflowJob {
                id: 2,
                kind: "dedup-auto".into(),
                ids: vec![2],
                cursor: 1,
                state: "completed".into(),
                ..Default::default()
            },
        ];
        assert!(app.actionable_workflows().is_empty());
        let height = std::cell::Cell::new(0.0);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let before = ui.cursor().top();
                app.workflow_status(ui);
                height.set(ui.cursor().top() - before);
            });
        });
        assert!(
            height.get() < 1.0,
            "finished work must not leave an empty task card"
        );
        assert_eq!(app.workflows.jobs.len(), 2);
        app.workflows.jobs[0].ids.push(3);
        assert_eq!(app.actionable_workflows().len(), 1);
        app.workflows.candidates = vec![DuplicateCandidate {
            first: 1,
            second: 2,
            phash_distance: Some(12),
            cosine: Some(0.96),
            category: None,
            model_version: Some("fixture".into()),
            state: "pending".into(),
        }];
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.workflow_status(ui));
        });
        fn texts(shape: &egui::Shape, result: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => result.push(text.galley.text().into()),
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        texts(shape, result)
                    }
                }
                _ => {}
            }
        }
        let mut text = Vec::new();
        for shape in output.shapes {
            texts(&shape.shape, &mut text);
        }
        assert!(text.iter().any(|text| text == "看图审核"));
        assert!(!text.iter().any(|text| text.contains("旧任务")
            || text.contains("历史任务")
            || text.contains("待审核候选")
            || text.contains("重新筛查")));
    }

    #[test]
    fn scan_completion_opens_visual_pairs_but_never_interrupts_an_existing_review() {
        let mut f = PipelineFixture::new();
        let ctx = egui::Context::default();
        let (sender, receiver) = mpsc::channel();
        f.app.workflows.pending = Some(receiver);
        f.app.dialog = Some(crate::app::Dialog::Action("去重".into()));
        sender.send(Event::Finished(Ok(()))).unwrap();
        f.app.poll_workflows(&ctx);
        assert!(f.app.dialog.is_none());
        // Inject synthetic media/candidates in demo mode to test the completion handoff only.
        let mut app = BdmApp::from_preferences(crate::model::Preferences::default(), true, None);
        app.action_snapshot = vec![1, 2];
        app.workflows.candidates = vec![DuplicateCandidate {
            first: 1,
            second: 2,
            phash_distance: Some(12),
            cosine: Some(0.96),
            category: None,
            model_version: Some("fixture".into()),
            state: "pending".into(),
        }];
        for existing in [
            crate::app::Dialog::Action("去重".into()),
            crate::app::Dialog::Media(1),
        ] {
            let (sender, receiver) = mpsc::channel();
            app.workflows.pending = Some(receiver);
            app.dialog = Some(existing);
            sender.send(Event::Finished(Ok(()))).unwrap();
            app.poll_workflows(&ctx);
            assert!(matches!(
                app.dialog,
                Some(crate::app::Dialog::Similarity | crate::app::Dialog::Media(1))
            ));
        }
    }
}
