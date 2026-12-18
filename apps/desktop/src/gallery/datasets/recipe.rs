//! The editor never constructs a manifest from stale GUI text. The worker
//! resolves live artifacts and pins an immutable proposal for confirmation.
use super::{BdmApp, Scope, SqliteCatalog};
use crate::theme::{ACCENT, DANGER, MUTED};
use bdm_domain::{
    dataset_recipe::{CaptionWeights, Recipe, RecipeSchema},
    dataset_split::Partition,
};
#[cfg(all(test, feature = "freeze-diagnostics"))]
use bdm_infrastructure::freeze_diagnostics::phase as freeze_phase;
use bdm_infrastructure::{
    agent::CatalogObserver,
    export::gallery_recipe::{BatchProposal, Delivery, MissingScore, Proposal, Selection},
};
use bdm_ports::IngestError;
use eframe::egui;
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
};

enum Task {
    Inspect {
        request: Box<Selection>,
        ids: Vec<i64>,
        all_kept: bool,
        batch_size: usize,
        missing: MissingScore,
    },
    Bulk(Box<BatchProposal>, Arc<Progress>),
    Export(Box<Proposal>),
}
enum Reply {
    Preview(Box<Proposal>),
    Batch(Box<BatchProposal>),
    Frozen(String),
    Done(Delivery),
}

#[derive(Default)]
struct Progress {
    paused: AtomicBool,
    done: AtomicUsize,
    total: usize,
}

#[cfg(test)]
struct WorkerProbe {
    task: &'static str,
    stage: AtomicUsize,
    #[cfg(feature = "freeze-diagnostics")]
    trace: bdm_infrastructure::freeze_diagnostics::Probe,
}

#[cfg(test)]
impl WorkerProbe {
    fn stage(&self) -> &'static str {
        match self.stage.load(Ordering::Acquire) {
            0 => "waiting_for_thread",
            1 => "opening_catalog",
            2 => "checking_catalog_identity",
            3 => "executing",
            4 => "sending_result",
            5 => "result_sent",
            _ => "unknown",
        }
    }
}

pub(super) struct Editor {
    all_kept: bool,
    batched: bool,
    batch_size: usize,
    missing: MissingScore,
    progress: Option<Arc<Progress>>,
    batch: Option<Box<BatchProposal>>,
    pub open: bool,
    name: String,
    version: u32,
    seed: u32,
    quality: u8,
    validation: u16,
    weights: [u16; 6],
    related: String,
    pub(super) output: String,
    worker: Option<Receiver<Result<Reply, String>>>,
    #[cfg(test)]
    worker_probe: Option<Arc<WorkerProbe>>,
    pub(super) approved: Option<Box<Proposal>>,
    pub(super) notice: Option<String>,
    pub(super) error: Option<String>,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            all_kept: false,
            batched: false,
            batch_size: 128,
            missing: MissingScore::Exclude,
            progress: None,
            batch: None,
            open: false,
            name: "Foundation".into(),
            version: 1,
            seed: 42,
            quality: 0,
            validation: 0,
            weights: [100, 0, 0, 0, 0, 0],
            related: String::new(),
            output: String::new(),
            worker: None,
            #[cfg(test)]
            worker_probe: None,
            approved: None,
            notice: None,
            error: None,
        }
    }
}

fn valid_selection(app: &BdmApp, all_kept: bool) -> bool {
    app.gallery
        && app.dialog.is_none()
        && if all_kept {
            app.pending_deletion.is_empty()
        } else {
            !app.selected_media.is_empty()
                && !app
                    .pending_deletion
                    .iter()
                    .any(|id| app.selected_media.contains(id))
        }
}
fn still_selected(app: &BdmApp, selection: &Selection) -> bool {
    valid_selection(app, false)
        && selection.images.len() == app.selected_media.len()
        && selection.images.iter().all(|(&id, sha)| {
            app.selected_media.contains(&(id as usize))
                && app
                    .ingest
                    .stored
                    .get(&(id as usize))
                    .is_none_or(|m| m.keep && &m.sha256 == sha)
        })
}

fn links(value: &str) -> Result<Vec<[i64; 2]>, String> {
    if value.trim().is_empty() {
        return Ok(vec![]);
    }
    let mut all = Vec::new();
    for group in value.split([';', '；']) {
        let mut ids = group
            .split([',', '，'])
            .map(|id| id.trim().parse::<i64>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "请以 1,2;3,4 的格式输入关联 ID。")?;
        ids.sort_unstable();
        ids.dedup();
        if ids.len() < 2 {
            return Err("每组需至少两个不同的图片 ID。".into());
        }
        all.extend(ids.windows(2).map(|w| [w[0], w[1]]));
    }
    Ok(all)
}

fn report(e: IngestError) -> String {
    match e {
        IngestError::DatabaseBusy => super::BUSY_NOTICE.into(),
        IngestError::StorageDetails(reason) if reason.len() < 420 => reason,
        IngestError::Integrity => "校验未通过。请检查原图、文本、配方选区或目录是否已变化。".into(),
        _ => "请核对当前图库、已有空目录、文本及可用空间。".into(),
    }
}

impl Editor {
    pub fn busy(&self) -> bool {
        self.worker.is_some()
    }
    #[cfg(test)]
    pub(super) fn worker_diagnostic(&self) -> Option<(&'static str, &'static str)> {
        self.worker_probe
            .as_ref()
            .map(|probe| (probe.task, probe.stage()))
    }
    #[cfg(all(test, feature = "freeze-diagnostics"))]
    pub(super) fn freeze_phase_diagnostic(&self) -> Option<String> {
        self.worker_probe.as_ref().map(|p| p.trace.snapshot())
    }
    fn poll(&mut self) {
        let Some(receiver) = &self.worker else {
            return;
        };
        let result = match receiver.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                Err("操作中断，未确认交付。请先核对输出目录。".into())
            }
            Ok(result) => result,
        };
        self.worker = None;
        #[cfg(all(test, feature = "freeze-diagnostics"))]
        if let Some(probe) = self
            .worker_probe
            .as_ref()
            .filter(|p| p.task.starts_with("export_"))
        {
            eprintln!(
                "BDM_FREEZE_TRACE task={} worker_stage={} result_received {}",
                probe.task,
                probe.stage(),
                probe.trace.snapshot()
            );
        }
        #[cfg(test)]
        {
            self.worker_probe = None;
        }
        self.progress = None;
        self.present(result);
    }

    fn present(&mut self, result: Result<Reply, String>) {
        match result {
            Ok(Reply::Batch(plan)) => self.batch = Some(plan),
            Ok(Reply::Frozen(message)) => self.notice = Some(message),
            Ok(Reply::Preview(plan)) => self.approved = Some(plan),
            Ok(Reply::Done(d)) => {
                self.notice = Some(format!(
                    "导出 #{} · 已冻结并校验 {} 张。配方回执：{}",
                    d.workflow_id,
                    d.snapshot.asset_count,
                    d.receipt.display()
                ))
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn execute(repo: &mut SqliteCatalog, task: Task) -> Result<Reply, String> {
        match task {
            Task::Inspect {
                mut request,
                ids,
                all_kept,
                batch_size,
                missing,
            } => {
                if !all_kept {
                    request.resolve_ids(repo, ids).map_err(report)?;
                }
                if batch_size > 0 {
                    request
                        .inspect_batches(repo, all_kept, batch_size, missing)
                        .map(|p| Reply::Batch(Box::new(p)))
                        .map_err(report)
                } else {
                    request
                        .inspect(repo)
                        .map(|p| Reply::Preview(Box::new(p)))
                        .map_err(report)
                }
            }
            Task::Bulk(plan, progress) => {
                let result = plan.export(repo, &progress.paused, |n, _| {
                    progress.done.store(n, Ordering::Relaxed)
                });
                result
                    .map(|path| {
                        Reply::Frozen(format!(
                            "已冻结并校验 {} 张。清单：{}",
                            progress.total,
                            path.display()
                        ))
                    })
                    .map_err(report)
            }
            Task::Export(proposal) => proposal.export(repo).map(Reply::Done).map_err(|e| {
                let reason = report(e);
                format!("未确认交付：{reason} 请检查可能已生成的文件，不要用作已冻结数据。")
            }),
        }
    }

    #[cfg(debug_assertions)]
    pub(super) fn advance(
        &mut self,
        app: &BdmApp,
        scope: &Scope,
        step: usize,
    ) -> Result<(), String> {
        let mut repo = SqliteCatalog::connect_existing(&scope.catalog, step == 7)
            .map_err(|_| "unable to open fixture")?;
        let task = match step {
            7 => self.request(app, scope)?,
            8 => Task::Export(self.approved.take().ok_or("missing proposal")?),
            _ => return Err("unrecognized recipe fixture step".into()),
        };
        let reply = Self::execute(&mut repo, task)?;
        self.present(Ok(reply));
        Ok(())
    }

    fn start(
        &mut self,
        app: &mut BdmApp,
        scope: &Scope,
        ctx: &egui::Context,
        task: Task,
    ) -> Result<(), String> {
        app.check_catalog_identity()?;
        let path = scope.catalog.clone();
        let expected = CatalogObserver::file_identity(&path).ok_or("无法确认图库文件身份。")?;
        let (tx, rx) = mpsc::sync_channel(1);
        let repaint = ctx.clone();
        #[cfg(test)]
        let probe = Arc::new(WorkerProbe {
            task: match &task {
                Task::Inspect { all_kept: true, .. } => "inspect_all_kept",
                Task::Inspect { .. } => "inspect_selection",
                Task::Bulk(..) => "export_batch",
                Task::Export(..) => "export_selected",
            },
            stage: AtomicUsize::new(0),
            #[cfg(feature = "freeze-diagnostics")]
            trace: Default::default(),
        });
        #[cfg(test)]
        let thread_probe = probe.clone();
        std::thread::Builder::new()
            .name("dataset-recipe".into())
            .spawn(move || {
                #[cfg(all(test, feature = "freeze-diagnostics"))]
                thread_probe.trace.worker_started();
                #[cfg(all(test, feature = "freeze-diagnostics"))]
                let _trace = thread_probe.trace.attach();
                let result = (|| {
                    #[cfg(test)]
                    thread_probe.stage.store(1, Ordering::Release);
                    let read_only = matches!(task, Task::Inspect { .. });
                    #[cfg(all(test, feature = "freeze-diagnostics"))]
                    let open = freeze_phase("worker_catalog_open");
                    let mut repo = SqliteCatalog::connect_existing(&path, read_only)
                        .map_err(|_| "无法打开本地图库。")?;
                    #[cfg(all(test, feature = "freeze-diagnostics"))]
                    drop(open);
                    #[cfg(all(test, feature = "freeze-diagnostics"))]
                    let identity = freeze_phase("worker_catalog_identity");
                    #[cfg(test)]
                    thread_probe.stage.store(2, Ordering::Release);
                    if CatalogObserver::file_identity(&path) != Some(expected) {
                        return Err("图库已更换，请重新打开。".into());
                    }
                    #[cfg(all(test, feature = "freeze-diagnostics"))]
                    drop(identity);
                    #[cfg(all(test, feature = "freeze-diagnostics"))]
                    let _execute = freeze_phase("worker_execute");
                    #[cfg(test)]
                    thread_probe.stage.store(3, Ordering::Release);
                    Self::execute(&mut repo, task)
                })();
                #[cfg(test)]
                thread_probe.stage.store(4, Ordering::Release);
                #[cfg(all(test, feature = "freeze-diagnostics"))]
                let send = freeze_phase("worker_result_send");
                let _ = tx.send(result);
                #[cfg(all(test, feature = "freeze-diagnostics"))]
                drop(send);
                #[cfg(test)]
                thread_probe.stage.store(5, Ordering::Release);
                repaint.request_repaint();
            })
            .map_err(|_| "无法启动配方工作线程。")?;
        self.worker = Some(rx);
        #[cfg(test)]
        {
            self.worker_probe = Some(probe);
        }
        self.error = None;
        self.notice = None;
        ctx.request_repaint();
        Ok(())
    }

    fn request(&self, app: &BdmApp, scope: &Scope) -> Result<Task, String> {
        if !valid_selection(app, self.all_kept) {
            return Err("请先选择非待删图片或全部已保留，关闭编辑窗口并处理待删项。".into());
        }
        let ids = if self.all_kept {
            Vec::new()
        } else {
            app.selected_media.iter().map(|&id| id as i64).collect()
        };
        let bulk = self.all_kept || self.batched || ids.len() > 256 || self.quality != 0;
        let [tags_only, short_caption, long_caption, tags_and_caption, bbox_caption, tags_caption_bbox] =
            self.weights.map(|n| n * 100);
        Ok(Task::Inspect {
            ids,
            all_kept: self.all_kept,
            batch_size: if bulk { self.batch_size } else { 0 },
            missing: self.missing,
            request: Box::new(Selection {
                library: scope.library.clone(),
                output: self.output.trim().into(),
                images: BTreeMap::new(),
                related: links(&self.related)?,
                recipe: Recipe {
                    schema: RecipeSchema::V1,
                    name: self.name.trim().into(),
                    version: self.version,
                    seed: self.seed.into(),
                    minimum_quality_score: (self.quality > 0).then_some(self.quality),
                    validation_basis_points: self.validation * 100,
                    caption_basis_points: CaptionWeights {
                        tags_only,
                        short_caption,
                        long_caption,
                        tags_and_caption,
                        bbox_caption,
                        tags_caption_bbox,
                    },
                },
            }),
        })
    }

    fn edit(&mut self, ui: &mut egui::Ui, count: usize) -> bool {
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.all_kept, "全部已保留")
                .on_hover_text("忽略分页和选区；全库按当前保留状态预检");
            if !self.all_kept {
                ui.label(format!("所选 {count} 张"));
            }
            ui.checkbox(&mut self.batched, "分批续传");
            if self.batched || self.all_kept || count > 256 || self.quality > 0 {
                ui.label("每批");
                ui.add(egui::DragValue::new(&mut self.batch_size).range(1..=256));
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("配方");
            ui.add(
                egui::TextEdit::singleline(&mut self.name)
                    .desired_width(125.)
                    .char_limit(128),
            );
            ui.label("版本");
            ui.add(egui::DragValue::new(&mut self.version).range(1..=u32::MAX));
            ui.label("种子");
            ui.add(egui::DragValue::new(&mut self.seed));
            ui.label("美学下限");
            ui.add(egui::DragValue::new(&mut self.quality).range(0..=100))
                .on_hover_text(
                    "0 不限；优先当前最终精品评分，缺失时使用当前图像标注美学评分 ×10 向下取整",
                );
            if self.quality > 0 {
                egui::ComboBox::from_id_salt("missing_score")
                    .selected_text(match self.missing {
                        MissingScore::Exclude => "缺分排除",
                        MissingScore::AwaitReview => "缺分待分析",
                        MissingScore::Ignore => "缺分不限",
                        MissingScore::KeepHumanReviewed => "缺分保留人工审签",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.missing, MissingScore::Exclude, "缺分排除");
                        ui.selectable_value(
                            &mut self.missing,
                            MissingScore::AwaitReview,
                            "缺分待分析",
                        );
                        ui.selectable_value(
                            &mut self.missing,
                            MissingScore::KeepHumanReviewed,
                            "缺分保留人工审签 Tag",
                        );
                        ui.selectable_value(
                            &mut self.missing,
                            MissingScore::Ignore,
                            "缺分忽略该指标",
                        );
                    });
            }
            ui.label("验证集");
            ui.add(
                egui::DragValue::new(&mut self.validation)
                    .range(0..=100)
                    .suffix("%"),
            )
            .on_hover_text("按关联组划分，不保证精确数量。默认只生成训练集。");
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("采样占比");
            for (name, weights) in [
                ("Tag 优先", [100, 0, 0, 0, 0, 0]),
                ("混合", [20, 15, 20, 20, 10, 15]),
                ("仅区域", [0, 0, 0, 0, 100, 0]),
            ] {
                if ui.button(name).clicked() {
                    self.weights = weights;
                }
            }
            for (title, v) in ["Tag", "短描述", "长描述", "Tag+描述", "区域", "全部混合"]
                .into_iter()
                .zip(&mut self.weights)
            {
                ui.label(title);
                ui.add(egui::DragValue::new(v).range(0..=100).suffix("%"));
            }
        });
        if self.validation != 0 || !self.related.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label("补充同组 ID");
                ui.add(
                    egui::TextEdit::singleline(&mut self.related)
                        .desired_width(185.)
                        .hint_text("如 1,2,3;8,9")
                        .char_limit(8192),
                );
                ui.colored_label(
                    MUTED,
                    "全库关联相同原图、裁剪来源和近重复候选。请补全差分及编辑关系。",
                );
            });
        }
        let ready = self.weights.iter().copied().sum::<u16>() == 100
            && (self.all_kept || count > 0)
            && !self.name.trim().is_empty()
            && !self.output.trim().is_empty();
        ui.horizontal_wrapped(|ui| {
            ui.label("输出目录");
            ui.add(
                egui::TextEdit::singleline(&mut self.output)
                    .desired_width(340.)
                    .hint_text("独立空目录或原未完成批次的绝对路径"),
            );
            ui.add_enabled(ready, egui::Button::new("预检配方"))
                .on_disabled_hover_text("选图片或全部已保留、填写名称与路径，采样占比合计 100%")
                .clicked()
        })
        .inner
    }

    pub fn show(&mut self, app: &mut BdmApp, scope: &Scope, ui: &mut egui::Ui) {
        self.poll();
        ui.separator();
        if self.busy() {
            if let Some(progress) = self.progress.as_ref() {
                let n = progress.done.load(Ordering::Relaxed);
                ui.horizontal(|ui| {
                    ui.label(format!("已校验 {n} / {} 张", progress.total));
                    if ui
                        .add_enabled(
                            !progress.paused.load(Ordering::Relaxed),
                            egui::Button::new("本批结束后暂停"),
                        )
                        .clicked()
                    {
                        progress.paused.store(true, Ordering::Relaxed);
                    }
                });
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs(1));
            }

            ui.colored_label(
                MUTED,
                "正在后台核对配方或生成已确认的训练包… 请勿关闭程序。",
            );
            return;
        }
        if self
            .approved
            .as_ref()
            .is_some_and(|p| !still_selected(app, p.request()))
        {
            self.approved = None;
            self.error = Some("所选图片发生变化，预检已失效。".into());
        }
        if let Some(text) = &self.error {
            ui.colored_label(DANGER, text);
        }
        if let Some(text) = &self.notice {
            ui.colored_label(ACCENT, text);
        }
        let mut task = None;
        if let Some(p) = self.batch.as_ref() {
            let summary = p.summary();
            ui.label(format!(
                "{} v{} · 训练 {} / 验证 {} 张 · {} 批 · 图片双份约 {:.1} MiB，另需文本和索引空间",
                p.request().recipe.name,
                p.request().recipe.version,
                summary.planned - summary.validation,
                summary.validation,
                summary.parts,
                summary.copied_bytes as f64 / 524288.
            ));
            let scope_label = if summary.all_kept {
                "全部已保留"
            } else {
                "选区"
            };
            ui.label(format!("{scope_label} → {}", p.request().output.display()));
            if let Some(free) = p.available_bytes() {
                ui.label(format!("预检时可用 {:.1} MiB", free as f64 / 1048576.));
                if !p.is_resume() && free < summary.copied_bytes.saturating_mul(2) {
                    ui.colored_label(DANGER, "空间不足以复制图片并固定快照，请改选输出目录。");
                }
            }
            for (reason, n) in &summary.excluded {
                let label = match reason.as_str() {
                    "awaiting_aesthetic" => "缺分待分析",
                    "below_floor" => "低于美学下限",
                    "missing_aesthetic" => "缺少评分",
                    "no_weighted_caption" => "文本类型与权重不匹配",
                    "pending_review" => "审核或删除待处理",
                    "missing_tags" => "无完整 Tag",
                    "unreviewed_tags" => "Tag 未审核或未绑定当前画面",
                    _ => "未通过",
                };
                ui.label(format!("{label}：{n} 张"));
            }
            let label = if p.is_resume() {
                "确认续传并冻结"
            } else {
                "确认分批导出并冻结"
            };
            let ready = summary.planned > 0
                && (p.is_resume()
                    || p.available_bytes()
                        .is_none_or(|free| free >= summary.copied_bytes.saturating_mul(2)));
            ui.horizontal(|ui| {
                if ui.button("返回修改").clicked() {
                    self.batch = None;
                }
                if ui.add_enabled(ready, egui::Button::new(label)).clicked() {
                    if let Some(p) = self.batch.take() {
                        if !valid_selection(app, p.summary().all_kept)
                            || (!p.summary().all_kept && !still_selected(app, p.request()))
                        {
                            self.error = Some("图库选区已变化，请重新预检。".into());
                        } else {
                            let progress = Arc::new(Progress {
                                total: p.summary().planned,
                                ..Default::default()
                            });
                            self.progress = Some(progress.clone());
                            task = Some(Task::Bulk(p, progress));
                        }
                    }
                }
            });
        } else if let Some(p) = self.approved.as_ref() {
            let plan = p.plan();
            let valid = plan
                .assignments
                .iter()
                .filter(|a| a.split.partition == Partition::Validation)
                .count();
            let count = plan.assignments.len();
            ui.label(format!("{} v{} · 训练 {} 张 / 验证 {valid} 张 / 不符合配方 {} 张 · 图片双份约 {:.1} MiB，另需文本和索引空间",
                p.request().recipe.name,p.request().recipe.version,count-valid,plan.excluded.len(),
                p.copied_bytes() as f64/524288.));
            ui.label(format!(
                "{} · images/ 原图尺寸与 Tag，snapshot/ 独立快照和采样文本",
                p.request().output.display()
            ));
            ui.collapsing("核对图片 ID、采样模式和分区", |ui| {
                egui::ScrollArea::vertical()
                    .max_height(110.)
                    .show(ui, |ui| {
                        for a in &plan.assignments {
                            ui.label(format!(
                                "#{} · {:?} · {:?} · 关联组 #{}",
                                a.split.asset_id,
                                a.caption_mode,
                                a.split.partition,
                                a.split.cohort_id
                            ));
                        }
                        for a in &plan.excluded {
                            ui.label(format!("#{} 已排除 · {:?}", a.asset_id, a.reason));
                        }
                    });
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button("返回修改").clicked() {
                    self.approved = None;
                }
                if ui
                    .button("确认导出并冻结")
                    .on_hover_text(
                        "确认已检查图片和标注，所有已知关联均已提供。只导出预检通过的图片。",
                    )
                    .clicked()
                {
                    task = self.approved.take().map(Task::Export);
                }
            });
        } else {
            if self.edit(ui, app.selected_media.len()) {
                match self.request(app, scope) {
                    Ok(request) => task = Some(request),
                    Err(e) => self.error = Some(e),
                }
            }
            ui.colored_label(
                MUTED,
                "仅限已保留且 Tag 已审核或绑定当前图像的本地图片。预检不写入。大选区、全库和评分筛选自动分批；续传须使用原配方与目录。",
            );
        }
        if let Some(task) = task {
            if let Err(e) = self.start(app, scope, ui.ctx(), task) {
                self.error = Some(e);
            }
        }
    }
}
