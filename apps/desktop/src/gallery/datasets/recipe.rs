//! The editor never constructs a manifest from stale GUI text. The worker
//! resolves live artifacts and pins an immutable proposal for confirmation.
use super::{BdmApp, Scope, SqliteCatalog};
use crate::theme::{ACCENT, DANGER, MUTED};
use bdm_domain::{
    dataset_recipe::{CaptionWeights, Recipe, RecipeSchema},
    dataset_split::Partition,
};
use bdm_infrastructure::{
    agent::CatalogObserver,
    export::gallery_recipe::{Delivery, Proposal, Selection},
};
use bdm_ports::IngestError;
use eframe::egui;
use std::{
    collections::BTreeMap,
    sync::mpsc::{self, Receiver, TryRecvError},
};

enum Task {
    Inspect(Selection),
    Export(Box<Proposal>),
}
enum Reply {
    Preview(Box<Proposal>),
    Done(Delivery),
}

pub(super) struct Editor {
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
    pub(super) approved: Option<Box<Proposal>>,
    pub(super) notice: Option<String>,
    pub(super) error: Option<String>,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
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
            approved: None,
            notice: None,
            error: None,
        }
    }
}

fn selection(app: &BdmApp) -> Result<BTreeMap<i64, String>, String> {
    if !app.gallery
        || !(1..=256).contains(&app.selected_media.len())
        || app.dialog.is_some()
        || !app.pending_deletion.is_disjoint(&app.selected_media)
    {
        return Err("请在图库选择 1–256 张非待删图片，关闭其他编辑对话框。".into());
    }
    app.selected_media
        .iter()
        .map(|id| {
            let m = app
                .ingest
                .stored
                .get(id)
                .ok_or_else(|| format!("图库已变化，找不到 #{id}。"))?;
            if m.id != *id as i64 || !m.keep {
                return Err(format!("图片 #{id} 未保留或已变化。"));
            }
            Ok((m.id, m.sha256.clone()))
        })
        .collect()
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
        IngestError::StorageDetails(reason) if reason.len() < 420 => reason,
        IngestError::Integrity => "校验未通过。请检查原图、文本、配方选区或目录是否已变化。".into(),
        _ => "请核对当前图库、已有空目录、文本及可用空间。".into(),
    }
}

impl Editor {
    pub fn busy(&self) -> bool {
        self.worker.is_some()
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
        self.present(result);
    }

    fn present(&mut self, result: Result<Reply, String>) {
        match result {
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
            Task::Inspect(request) => request
                .inspect(repo)
                .map(|p| Reply::Preview(Box::new(p)))
                .map_err(report),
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
            7 => Task::Inspect(self.request(app, scope)?),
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
        std::thread::Builder::new()
            .name("dataset-recipe".into())
            .spawn(move || {
                let result = (|| {
                    let read_only = matches!(task, Task::Inspect(_));
                    let mut repo = SqliteCatalog::connect_existing(&path, read_only)
                        .map_err(|_| "无法打开本地图库。")?;
                    if CatalogObserver::file_identity(&path) != Some(expected) {
                        return Err("图库已更换，请重新打开。".into());
                    }
                    Self::execute(&mut repo, task)
                })();
                let _ = tx.send(result);
                repaint.request_repaint();
            })
            .map_err(|_| "无法启动配方工作线程。")?;
        self.worker = Some(rx);
        self.error = None;
        self.notice = None;
        ctx.request_repaint();
        Ok(())
    }

    fn request(&self, app: &BdmApp, scope: &Scope) -> Result<Selection, String> {
        let [tags_only, short_caption, long_caption, tags_and_caption, bbox_caption, tags_caption_bbox] =
            self.weights.map(|n| n * 100);
        Ok(Selection {
            library: scope.library.clone(),
            output: self.output.trim().into(),
            images: selection(app)?,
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
        })
    }

    fn edit(&mut self, ui: &mut egui::Ui, count: usize) -> bool {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("图库所选 {count} 张 · 配方"));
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
                .on_hover_text("0 不限；仅使用绑定当前图像的美学评分 ×10，未评分不通过非零门槛");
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
                    "自动关联当前选区的相同来源、图像和近重复候选。请补全差分及编辑关系。",
                );
            });
        }
        let ready = self.weights.iter().copied().sum::<u16>() == 100
            && (1..=256).contains(&count)
            && !self.name.trim().is_empty()
            && !self.output.trim().is_empty();
        ui.horizontal_wrapped(|ui| {
            ui.label("独立空目录");
            ui.add(
                egui::TextEdit::singleline(&mut self.output)
                    .desired_width(340.)
                    .hint_text("输入已创建空目录的绝对路径"),
            );
            ui.add_enabled(ready, egui::Button::new("预检配方"))
                .on_disabled_hover_text("选 1–256 张、填写名称与路径，采样占比合计 100%")
                .clicked()
        })
        .inner
    }

    pub fn show(&mut self, app: &mut BdmApp, scope: &Scope, ui: &mut egui::Ui) {
        self.poll();
        ui.separator();
        if self.busy() {
            ui.colored_label(
                MUTED,
                "正在后台核对配方或生成已确认的训练包… 请勿关闭程序。",
            );
            return;
        }
        if self
            .approved
            .as_ref()
            .is_some_and(|p| selection(app).as_ref() != Ok(&p.request().images))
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
        if let Some(p) = self.approved.as_ref() {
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
                    Ok(selection) => task = Some(Task::Inspect(selection)),
                    Err(e) => self.error = Some(e),
                }
            }
            ui.colored_label(
                MUTED,
                "仅限已保留且 Tag 已审核或绑定当前图像的本地图片。预检不写入。",
            );
        }
        if let Some(task) = task {
            if let Err(e) = self.start(app, scope, ui.ctx(), task) {
                self.error = Some(e);
            }
        }
    }
}
