//! Image decoding and SQLite writes never run on the egui thread.
use super::{friendly, BdmApp, Scope, SqliteCatalog};
use crate::theme::{ACCENT, DANGER, MUTED};
use bdm_infrastructure::{agent::CatalogObserver, datasets::intake::Review};
use bdm_ports::IngestError;
use eframe::egui;
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::SystemTime,
};

#[cfg(target_os = "linux")]
use bdm_infrastructure::datasets::intake::{MoveReceipt, MoveReview, MoveState};

type CatalogIdentity = (u64, u64, SystemTime);
const CHANGED: &str = "当前图库已更换或身份不可验证。请关闭后重新预检。";

fn connect_bound(
    path: &Path,
    identity: CatalogIdentity,
    read_only: bool,
) -> Result<SqliteCatalog, &'static str> {
    if CatalogObserver::file_identity(path) != Some(identity) {
        return Err(CHANGED);
    }
    // No implicit migration, creation or image replay before confirmation.
    let db = SqliteCatalog::connect_existing_metadata(path, read_only)
        .map_err(|_| "图库正忙或存在待恢复操作。请重新打开图库后再预检。")?;
    if CatalogObserver::file_identity(path) != Some(identity) {
        return Err(CHANGED);
    }
    Ok(db)
}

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

#[cfg(test)]
#[derive(Clone, Copy)]
struct IntakeTrace {
    label: &'static str,
    started: std::time::Instant,
}

#[cfg(test)]
fn trace_stage(trace: Option<IntakeTrace>, stage: &'static str) {
    if let Some(trace) = trace {
        eprintln!(
            "dataset_intake attempt={} stage={} elapsed_ms={}",
            trace.label,
            stage,
            trace.started.elapsed().as_millis()
        );
    }
}

pub(super) struct Editor {
    target: (i64, i64),
    identity: Option<CatalogIdentity>,
    path: String,
    dropped: Option<PathBuf>,
    with_txt: bool,
    #[cfg(target_os = "linux")]
    moving: bool,
    worker: Option<Receiver<Result<Reply, &'static str>>>,
    #[cfg(test)]
    trace: Option<IntakeTrace>,
    preview: Option<Plan>,
    #[cfg(target_os = "linux")]
    moved: Option<MoveReceipt>,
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
    pub(super) fn new(id: i64, revision: i64, catalog: &Path) -> Self {
        Self {
            target: (id, revision),
            identity: CatalogObserver::file_identity(catalog),
            path: String::new(),
            dropped: None,
            with_txt: false,
            #[cfg(target_os = "linux")]
            moving: false,
            #[cfg(target_os = "linux")]
            moved: None,
            worker: None,
            #[cfg(test)]
            trace: None,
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

    #[cfg(test)]
    pub(super) fn trace_confirmation(&mut self, label: &'static str) {
        self.trace = Some(IntakeTrace {
            label,
            started: std::time::Instant::now(),
        });
        trace_stage(self.trace, "armed");
    }

    fn start(&mut self, app: &mut BdmApp, scope: &Scope, ctx: &egui::Context) {
        let Some(identity) = self.identity else {
            self.error = Some(CHANGED);
            self.preview = None;
            return;
        };
        if self.identity != CatalogObserver::file_identity(&scope.catalog)
            || app.check_catalog_identity().is_err()
        {
            self.error = Some(CHANGED);
            self.preview = None;
            return;
        }
        let scope = scope.clone();
        let target = self.target;
        let with_txt = self.with_txt;
        #[cfg(target_os = "linux")]
        let moving = self.moving;
        let path = self
            .dropped
            .clone()
            .unwrap_or_else(|| PathBuf::from(&self.path));
        let minimum = app.prefs.minimum_short_side;
        let flatten = app.prefs.flatten_transparency;
        let plan = self.preview.take();
        let repaint = ctx.clone();
        self.error = None;
        let (tx, rx) = mpsc::channel();
        #[cfg(test)]
        let trace = self.trace;
        #[cfg(test)]
        trace_stage(trace, "spawn_requested");
        if std::thread::Builder::new()
            .name("dataset-intake".into())
            .spawn(move || {
                #[cfg(test)]
                trace_stage(trace, "catalog_connect");
                let connected = connect_bound(&scope.catalog, identity, plan.is_none());
                #[cfg(test)]
                trace_stage(
                    trace,
                    if connected.is_ok() {
                        "catalog_ready"
                    } else {
                        "catalog_refused"
                    },
                );
                let result = connected.and_then(|mut db| match plan {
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
                    Some(Plan::Copy(plan)) => {
                        #[cfg(test)]
                        trace_stage(trace, "import_copy");
                        let result = db.import_dataset_image(plan);
                        #[cfg(test)]
                        trace_stage(
                            trace,
                            match &result {
                                Ok(_) => "import_committed",
                                Err(IngestError::DatabaseBusy) => "import_database_busy",
                                Err(_) => "import_refused",
                            },
                        );
                        result.map(Reply::Added).map_err(message)
                    }
                });
                let _sent = tx.send(result);
                #[cfg(test)]
                trace_stage(
                    trace,
                    if _sent.is_ok() {
                        "result_sent"
                    } else {
                        "receiver_dropped"
                    },
                );
                repaint.request_repaint();
            })
            .is_ok()
        {
            self.worker = Some(rx);
            ctx.request_repaint();
        } else {
            #[cfg(test)]
            trace_stage(self.trace.take(), "spawn_failed");
            self.error = Some("后台任务未能启动。");
        }
    }
    fn handle_drop(&mut self, ctx: &egui::Context) {
        let selection = ctx.input(|input| match input.raw.dropped_files.as_slice() {
            [] => None,
            [file] => Some(
                file.path
                    .as_ref()
                    .filter(|path| {
                        path.is_absolute()
                            && path
                                .extension()
                                .and_then(|ext| ext.to_str())
                                .is_some_and(|ext| {
                                    ["png", "jpg", "jpeg", "webp"]
                                        .iter()
                                        .any(|allowed| ext.eq_ignore_ascii_case(allowed))
                                })
                    })
                    .cloned(),
            ),
            _ => Some(None),
        });
        match selection {
            Some(Some(path)) => {
                #[cfg(target_os = "linux")]
                {
                    self.moving = false;
                }
                // Preserve the native PathBuf even if display text is lossy.
                self.path = path.to_string_lossy().into_owned();
                self.dropped = Some(path);
                self.error = None;
            }
            Some(None) => {
                self.path.clear();
                self.dropped = None;
                self.error =
                    Some("一次只可拖入一张本地 PNG、JPEG 或 WebP 图片。TXT 请勾选同名读取。");
            }
            None => {}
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
                    #[cfg(test)]
                    trace_stage(self.trace.take(), "ui_disconnected");
                    self.error =
                        Some("任务中断，请核对训练集、原路径和 .bdm-intake-* 恢复目录后再试。")
                }
                Ok(Err(e)) => self.error = Some(e),
                Ok(Ok(Reply::Preview(plan))) => self.preview = Some(plan),
                Ok(Ok(Reply::Added(id))) => self.added = Some(id),
                #[cfg(target_os = "linux")]
                Ok(Ok(Reply::Moved(receipt))) => self.moved = Some(receipt),
            }
            #[cfg(test)]
            trace_stage(self.trace.take(), "ui_received");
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
                } else if ui.button("取消").clicked() {
                    close = true;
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
            self.handle_drop(ui.ctx());
            ui.label("拖入一张本地图片，也可粘贴绝对路径。拖入不会开始导入。");
            if ui
                .add(
                    egui::TextEdit::singleline(&mut self.path)
                        .desired_width(ui.available_width())
                        .hint_text("粘贴图片绝对路径"),
                )
                .changed()
            {
                self.dropped = None;
                self.error = None;
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn dropped_intake_never_replays_edits_after_same_path_catalog_replacement() {
        use crate::gallery::datasets::capture::Fixture;
        let f = Fixture::new().unwrap();
        let second = Fixture::new().unwrap();
        let catalog = f.scope.catalog.clone();
        let incoming = second.scope.catalog.clone();
        let id = second.ids[0];
        drop(f.app);
        drop(second.app);
        let original_id = CatalogObserver::file_identity(&catalog).unwrap();
        let mut db = SqliteCatalog::connect_existing(&incoming, false).unwrap();
        let media = db.media_by_id(id).unwrap().unwrap();
        let edit = incoming.with_file_name("actually edited.png");
        image::RgbImage::from_pixel(96, 80, image::Rgb([17, 5, 25]))
            .save(&edit)
            .unwrap();
        fs::remove_file(&media.thumbnail).unwrap();
        fs::create_dir(&media.thumbnail).unwrap();
        assert!(db
            .overwrite_media_from_file(media.id, &media.sha256, &edit, 1, false)
            .is_err());
        fs::remove_dir(&media.thumbnail).unwrap();
        drop(db);
        // Work with detached files, not live application connections. Both
        // fixtures continue to hold their temporary directories for the test.
        fs::rename(&catalog, catalog.with_file_name("previous.sqlite3")).unwrap();
        fs::rename(&incoming, &catalog).unwrap();
        let before = fs::read(&media.path).unwrap();
        assert!(matches!(
            connect_bound(&catalog, original_id, false),
            Err(CHANGED)
        ));
        assert_eq!(fs::read(&media.path).unwrap(), before);
        assert!(!media.thumbnail.exists());
        let actual = CatalogObserver::file_identity(&catalog).unwrap();
        assert_ne!(actual, original_id);
        assert!(connect_bound(&catalog, actual, false).is_err());
        assert!(!media.thumbnail.exists());
        // Assert the case really had a pending filesystem effect, rather
        // than passing just because an invalid edit failed before journaling.
        drop(SqliteCatalog::connect_existing(&catalog, false).unwrap());
        assert!(media.thumbnail.is_file());
    }
}
