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

enum Reply {
    Preview(Review),
    Added(i64),
}

pub(super) struct Editor {
    target: (i64, i64),
    path: String,
    with_txt: bool,
    worker: Option<Receiver<Result<Reply, &'static str>>>,
    preview: Option<Review>,
    added: Option<i64>,
    error: Option<&'static str>,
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
            worker: None,
            preview: None,
            added: None,
            error: None,
        }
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
                        None => db
                            .preview_dataset_image(
                                &scope.library,
                                target,
                                &path,
                                with_txt,
                                minimum,
                                flatten,
                            )
                            .map(Reply::Preview)
                            .map_err(message),
                        Some(plan) => db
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
                    self.error = Some("任务中断，请刷新核对后再试。")
                }
                Ok(Err(e)) => self.error = Some(e),
                Ok(Ok(Reply::Preview(plan))) => self.preview = Some(plan),
                Ok(Ok(Reply::Added(id))) => self.added = Some(id),
            }
            self.worker = None;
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
        if let Some(plan) = &self.preview {
            ui.add(egui::Label::new(plan.path().display().to_string()).truncate())
                .on_hover_text(plan.path().display().to_string());
            let action = plan
                .duplicate()
                .map_or_else(|| "复制到图库".into(), |id| format!("复用图库图片 #{id}"));
            ui.label(format!(
                "{action} · 源文件 {} 字节 · 图库卷拟预留 {} 字节 · 关联 local_import 和本集 · 保留源文件",
                plan.source_bytes(), plan.reservation_bytes()
            ));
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
                if ui.button("确认导入并保留源文件").clicked() {
                    self.start(app, scope, ui.ctx());
                } else if ui.button("重新选择").clicked() {
                    self.preview = None;
                } else if ui.button("取消").clicked() {
                    close = true;
                }
            });
        } else {
            ui.colored_label(MUTED, format!("单张 PNG / JPEG / WebP，最多 64 MiB，最短边 ≥ {} px。只复制或复用，不移动源文件。", app.prefs.minimum_short_side));
            ui.add(
                egui::TextEdit::singleline(&mut self.path)
                    .desired_width(ui.available_width())
                    .hint_text("粘贴图片绝对路径"),
            );
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.with_txt, "读取同名 .txt 作为本集 Caption");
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
