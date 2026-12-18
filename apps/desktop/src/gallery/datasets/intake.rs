//! Image decoding and SQLite writes never run on the egui thread.
use super::{friendly, BdmApp, Scope, SqliteCatalog};
use crate::theme::{ACCENT, DANGER, MUTED};
use bdm_infrastructure::datasets::intake::Review;
use bdm_ports::IngestError;
use eframe::egui;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
};

#[cfg(target_os = "linux")]
use bdm_infrastructure::datasets::intake::{MoveReceipt, MoveReview, MoveState};

enum Plan {
    Copy(Review),
    #[cfg(target_os = "linux")]
    Move(MoveReview),
}
impl Plan {
    fn review(&self) -> &Review {
        match self {
            Self::Copy(p) => p,
            #[cfg(target_os = "linux")]
            Self::Move(p) => p.copy(),
        }
    }
    fn moving(&self) -> bool {
        !matches!(self, Self::Copy(_))
    }
}

enum Reply {
    Preview(Plan),
    Added(i64),
    #[cfg(target_os = "linux")]
    Moved(MoveReceipt),
}

pub(super) struct Editor {
    target: (i64, i64),
    path: String,
    with_txt: bool,
    #[cfg(target_os = "linux")]
    moving: bool,
    worker: Option<Receiver<Result<Reply, &'static str>>>,
    preview: Option<Plan>,
    #[cfg(target_os = "linux")]
    moved: Option<MoveReceipt>,
    added: Option<i64>,
    error: Option<&'static str>,
    #[cfg(debug_assertions)]
    capture_cancel: Option<Option<egui::Id>>,
}

fn message(error: IngestError) -> &'static str {
    match error {
        IngestError::Feedback {
            code: "missing_local_caption",
            ..
        } => "未找到同名 .txt。可取消读取文本后重新预检。",
        IngestError::Feedback {
            code: "invalid_local_caption",
            ..
        } => "TXT 需为 UTF-8，最多 64 KiB，不接受纯空白或 NUL。原文件未改动。",
        IngestError::Feedback {
            code: "local_caption_conflict",
            ..
        } => "本集已有该图，原 Caption 未改动。请手动核对两份文本。",
        IngestError::Feedback {
            code: "stale_import_plan",
            ..
        } => "文件或目标已变化，请重新预检。",
        IngestError::Feedback {
            code: "media_leased",
            ..
        } => "图片正在处理，请稍后重新预检。",
        IngestError::Feedback {
            code: "move_caption_not_selected",
            ..
        } => "请先选中并核对同名 TXT，或切回复制导入。",
        IngestError::Feedback {
            code: "move_caption_shared" | "move_directory_too_large",
            ..
        } => "无法确认 TXT 独占归属。请使用复制导入。",
        IngestError::InvalidMedia => "请检查图片格式、路径和最短边限制；不要选择图库内部文件。",
        IngestError::Integrity => "无法核实原件或图库身份。请检查文件链接、重复图编辑状态和磁盘。",
        IngestError::DiskFull => "空间不足，源文件未删除。请腾出空间后重新核对图库。",
        other => friendly(other),
    }
}

impl Editor {
    pub(super) fn new(id: i64, revision: i64) -> Self {
        Self {
            target: (id, revision),
            path: String::new(),
            with_txt: false,
            #[cfg(target_os = "linux")]
            moving: false,
            #[cfg(target_os = "linux")]
            moved: None,
            worker: None,
            preview: None,
            added: None,
            error: None,
            #[cfg(debug_assertions)]
            capture_cancel: None,
        }
    }
    // The opt-in diagnostic opens a synthetic image through the same read-only worker.
    #[cfg(debug_assertions)]
    pub(super) fn start_capture(
        &mut self,
        path: &std::path::Path,
        app: &mut BdmApp,
        scope: &Scope,
        ctx: &egui::Context,
    ) {
        assert!(self.preview.is_none() && self.worker.is_none());
        self.path = path.display().to_string();
        self.capture_cancel = Some(None);
        self.start(app, scope, ctx);
    }
    #[cfg(debug_assertions)]
    pub(super) fn capture_cancel_button(&self) -> Option<egui::Id> {
        self.capture_cancel.flatten()
    }
    pub(super) fn dataset_id(&self) -> i64 {
        self.target.0
    }
    pub(super) fn busy(&self) -> bool {
        self.worker.is_some()
    }

    fn start(&mut self, app: &mut BdmApp, scope: &Scope, ctx: &egui::Context) {
        if app.check_catalog_identity().is_err() {
            self.error = Some("图库已变更，请重新打开。");
            self.preview = None;
            return;
        }
        let scope = scope.clone();
        let target = self.target;
        let with_txt = self.with_txt;
        #[cfg(target_os = "linux")]
        let moving = self.moving;
        let path = PathBuf::from(&self.path);
        let minimum = app.prefs.minimum_short_side;
        let flatten = app.prefs.flatten_transparency;
        let plan = self.preview.take();
        let repaint = ctx.clone();
        self.error = None;
        let (tx, rx) = mpsc::channel();
        if std::thread::Builder::new()
            .name("dataset-intake".into())
            .spawn(move || {
                let result = SqliteCatalog::connect_existing(&scope.catalog, plan.is_none())
                    .map_err(|_| "无法打开图库。")
                    .and_then(|mut db| match plan {
                        #[cfg(target_os = "linux")]
                        None if moving => db
                            .preview_dataset_move(&scope.library, target, &path, with_txt, minimum)
                            .map(|p| Reply::Preview(Plan::Move(p)))
                            .map_err(message),
                        None => db
                            .preview_dataset_image(
                                &scope.library,
                                target,
                                &path,
                                with_txt,
                                minimum,
                                flatten,
                            )
                            .map(|p| Reply::Preview(Plan::Copy(p)))
                            .map_err(message),
                        #[cfg(target_os = "linux")]
                        Some(Plan::Move(plan)) => db
                            .move_dataset_image(plan)
                            .map(Reply::Moved)
                            .map_err(message),
                        Some(Plan::Copy(plan)) => db
                            .import_dataset_image(plan)
                            .map(Reply::Added)
                            .map_err(message),
                    });
                let _ = tx.send(result);
                repaint.request_repaint();
            })
            .is_ok()
        {
            self.worker = Some(rx);
            ctx.request_repaint();
        } else {
            self.error = Some("后台任务未能启动。");
        }
    }
    pub(super) fn show(&mut self, app: &mut BdmApp, scope: &Scope, ui: &mut egui::Ui) -> bool {
        ui.strong(format!("本地导入 · 训练集 #{}", self.target.0));
        if let Some(rx) = &self.worker {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    ui.spinner();
                    return false;
                }
                Err(TryRecvError::Disconnected) => {
                    self.error =
                        Some("任务中断，请核对训练集、原路径和 .bdm-intake-* 恢复目录后再试。")
                }
                Ok(Err(e)) => self.error = Some(e),
                Ok(Ok(Reply::Preview(plan))) => self.preview = Some(plan),
                Ok(Ok(Reply::Added(id))) => self.added = Some(id),
                #[cfg(target_os = "linux")]
                Ok(Ok(Reply::Moved(receipt))) => self.moved = Some(receipt),
            }
            self.worker = None;
        }
        #[cfg(target_os = "linux")]
        if let Some(receipt) = &self.moved {
            let (color, label) = match receipt.state {
                MoveState::Quarantined => (ACCENT, "原路径已移交；备份仍在源盘，未释放空间。"),
                MoveState::RecoveryRequired => (DANGER, "移交未完整完成；请核对原目录与恢复目录。"),
            };
            ui.colored_label(color, format!("图片 #{} 已入集。{label}", receipt.media_id));
            ui.label(format!("恢复目录：{}", receipt.recovery_dir.display()));
            return ui.button("返回训练集").clicked();
        }
        if let Some(id) = self.added {
            ui.colored_label(ACCENT, format!("图片 #{id} 已在本训练集，源文件保留。"));
            return ui.button("返回训练集").clicked();
        }
        if let Some(error) = self.error {
            ui.colored_label(DANGER, error);
            ui.label("若图片已入库而加入训练集失败，重新预检可复用原件。");
        }
        let mut close = false;
        if let Some(prepared) = &self.preview {
            let plan = prepared.review();
            let moving = prepared.moving();
            ui.add(egui::Label::new(plan.path().display().to_string()).truncate())
                .on_hover_text(plan.path().display().to_string());
            let action = plan
                .duplicate()
                .map_or_else(|| "复制到图库".into(), |id| format!("复用图库图片 #{id}"));
            ui.label(format!(
                "{action} · 源文件 {} 字节 · 图库卷拟预留 {} 字节 · 关联 local_import 和本集",
                plan.source_bytes(),
                plan.reservation_bytes()
            ));
            let [width, height] = plan.source_dimensions();
            ui.label(format!("源文件像素 {width} × {height} px"));
            if let Some([width, height]) =
                bdm_domain::training::master_downscale_projection([width, height])
            {
                ui.colored_label(
                    MUTED,
                    format!(
                        "超出 2048² 像素预算 · 等比尺寸参考 {width} × {height} px（只算尺寸；本次不缩小原件）"
                    ),
                );
            }
            if moving {
                ui.colored_label(DANGER,"完成入集后，所选图文将从原路径移到同一源盘的恢复目录；不自动删除或释放源盘空间。");
            } else {
                ui.label("保留源文件。");
            }
            if let Some(caption) = plan.caption() {
                if caption.is_empty() {
                    ui.colored_label(DANGER, "同名 TXT 为空：本集 Caption 将设为显式空白。");
                } else {
                    ui.label("仅写入本集 Caption，不修改全局标签或已存在的成员文本：");
                    egui::ScrollArea::vertical().max_height(66.).show(ui, |ui| {
                        ui.label(caption);
                    });
                }
            } else {
                ui.label("不读取同名 TXT；新成员继承全局文本。");
            }
            ui.horizontal_wrapped(|ui| {
                let text = if moving {
                    "确认移交到恢复目录"
                } else {
                    "确认导入并保留源文件"
                };
                if ui.button(text).clicked() {
                    self.start(app, scope, ui.ctx());
                } else if ui.button("重新选择").clicked() {
                    self.preview = None;
                } else {
                    let cancel = ui.button("取消");
                    #[cfg(debug_assertions)]
                    if let Some(id) = &mut self.capture_cancel {
                        *id = Some(cancel.id);
                        cancel.request_focus();
                    }
                    close = cancel.clicked();
                }
            });
        } else {
            ui.colored_label(
                MUTED,
                format!(
                    "单张 PNG / JPEG / WebP，最多 64 MiB，最短边 ≥ {} px。默认复制或复用。",
                    app.prefs.minimum_short_side
                ),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.path)
                    .desired_width(ui.available_width())
                    .hint_text("粘贴图片绝对路径"),
            );
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.with_txt, "读取同名 .txt 作为本集 Caption");
                #[cfg(target_os = "linux")]
                ui.checkbox(&mut self.moving, "入库后把所选图文移至源盘恢复目录");
                if ui
                    .add_enabled(!self.path.is_empty(), egui::Button::new("预检"))
                    .clicked()
                {
                    self.start(app, scope, ui.ctx());
                } else if ui.button("返回训练集").clicked() {
                    close = true;
                }
            });
        }
        close
    }
}
