//! Image decoding and SQLite writes never run on the egui thread.
use super::{friendly, BdmApp, Scope, SqliteCatalog};
use crate::theme::{ACCENT, DANGER, MUTED};
use bdm_infrastructure::{
    agent::CatalogObserver,
    datasets::intake::{FolderReceipt, FolderReview, Review, SavedFolderPlan, FOLDER_PAGE_SIZE},
};
use bdm_ports::IngestError;
use eframe::egui;
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::SystemTime,
};

#[cfg(any(target_os = "linux", windows))]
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
    Folder(FolderReview),
    Copy(Review),
    #[cfg(any(target_os = "linux", windows))]
    Move(MoveReview),
}
impl Plan {
    fn review(&self) -> Option<&Review> {
        match self {
            Self::Folder(_) => None,
            Self::Copy(p) => Some(p),
            #[cfg(any(target_os = "linux", windows))]
            Self::Move(p) => Some(p.copy()),
        }
    }
    fn moving(&self) -> bool {
        !matches!(self, Self::Copy(_))
    }
}

enum SavedAction {
    Discover,
    Inspect(String),
    Confirm(String),
}

enum Reply {
    SavedNames(Vec<String>),
    SavedPreview(SavedFolderPlan),
    Folder(FolderReceipt),
    Preview(Box<Plan>),
    Added(i64),
    #[cfg(any(target_os = "linux", windows))]
    Moved(MoveReceipt),
}

pub(super) struct Editor {
    target: (i64, i64),
    identity: Option<CatalogIdentity>,
    path: String,
    dropped: Option<PathBuf>,
    with_txt: bool,
    folder: bool,
    folder_result: Option<FolderReceipt>,
    saved_tokens: Vec<String>,
    saved_input: String,
    saved_preview: Option<SavedFolderPlan>,
    folder_page: Option<(usize, Vec<Review>)>,
    #[cfg(any(target_os = "linux", windows))]
    moving: bool,
    worker: Option<Receiver<Result<Reply, &'static str>>>,
    preview: Option<Plan>,
    #[cfg(any(target_os = "linux", windows))]
    moved: Option<MoveReceipt>,
    added: Option<i64>,
    error: Option<&'static str>,
}

fn message(error: IngestError) -> &'static str {
    match error {
        IngestError::Feedback {
            code: "move_requires_ntfs",
            ..
        } => "Windows 移交仅支持已核实的本地固定 NTFS 卷。可切回复制。",
        IngestError::Feedback {
            code: "move_caption_changed",
            ..
        } => "同名 TXT 的大小已变化或超过 64 KiB。请重新预检；原 TXT 未改动。",
        IngestError::Feedback {
            code: "move_existing_transformed",
            ..
        } => "仅找到压缩或处理后的图库图片，不能移交源文件。可切回复制。",
        IngestError::Feedback {
            code: "move_source_retained",
            ..
        } => "已入集，但图库文件与源图并非字节相同：不移交源文件。",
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
        IngestError::Feedback {
            code: "folder_plan_changed",
            ..
        } => "恢复计划不存在或校验不符。不会处理源文件。",
        IngestError::Feedback {
            code: "folder_catalog_changed",
            ..
        } => "恢复计划绑定另一图库，不能继续。",
        IngestError::Feedback {
            code: "folder_source_changed",
            ..
        } => "源图、TXT 或文件夹已更换。请保留源文件并重新预检。",
        IngestError::Feedback {
            code: "folder_dataset_changed",
            ..
        } => "训练集或已登记图片已修改，需重新预检。",
        IngestError::Feedback {
            code: "folder_resume_busy",
            ..
        } => "此计划正在另一窗口处理。",
        IngestError::Feedback {
            code: "folder_receipt_schema",
            ..
        } => "图库内的恢复记录版本不兼容，未继续。",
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
            folder: false,
            folder_result: None,
            saved_tokens: Vec::new(),
            saved_input: String::new(),
            saved_preview: None,
            folder_page: None,
            #[cfg(any(target_os = "linux", windows))]
            moving: false,
            #[cfg(any(target_os = "linux", windows))]
            moved: None,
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
        let folder = self.folder;
        #[cfg(any(target_os = "linux", windows))]
        let moving = self.moving;
        let path = self
            .dropped
            .clone()
            .unwrap_or_else(|| PathBuf::from(&self.path));
        let minimum = app.prefs.minimum_short_side;
        let flatten = app.prefs.flatten_transparency;
        let plan = self.preview.take();
        self.folder_page = None;
        let repaint = ctx.clone();
        self.error = None;
        let (tx, rx) = mpsc::channel();
        if std::thread::Builder::new()
            .name("dataset-intake".into())
            .spawn(move || {
                let result =
                    connect_bound(&scope.catalog, identity, plan.is_none()).and_then(|mut db| {
                        match plan {
                            None if folder => db
                                .preview_dataset_folder(
                                    &scope.library,
                                    target,
                                    &path,
                                    with_txt,
                                    minimum,
                                    flatten,
                                )
                                .map(|p| Reply::Preview(Box::new(Plan::Folder(p))))
                                .map_err(message),
                            Some(Plan::Folder(p)) => Ok(Reply::Folder(db.import_dataset_folder(p))),
                            #[cfg(any(target_os = "linux", windows))]
                            None if moving => db
                                .preview_dataset_move(
                                    &scope.library,
                                    target,
                                    &path,
                                    with_txt,
                                    minimum,
                                )
                                .map(|p| Reply::Preview(Box::new(Plan::Move(p))))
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
                                .map(|p| Reply::Preview(Box::new(Plan::Copy(p))))
                                .map_err(message),
                            #[cfg(any(target_os = "linux", windows))]
                            Some(Plan::Move(plan)) => db
                                .move_dataset_image(plan)
                                .map(Reply::Moved)
                                .map_err(message),
                            Some(Plan::Copy(plan)) => db
                                .import_dataset_image(plan)
                                .map(Reply::Added)
                                .map_err(message),
                        }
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
    fn start_saved(
        &mut self,
        app: &mut BdmApp,
        scope: &Scope,
        ctx: &egui::Context,
        action: SavedAction,
    ) {
        let Some(identity) = self.identity else {
            self.error = Some(CHANGED);
            return;
        };
        if self.identity != CatalogObserver::file_identity(&scope.catalog)
            || app.check_catalog_identity().is_err()
        {
            self.error = Some(CHANGED);
            self.saved_preview = None;
            return;
        }
        let scope = scope.clone();
        let dataset = self.target.0;
        let repaint = ctx.clone();
        self.error = None;
        let (tx, rx) = mpsc::channel();
        if std::thread::Builder::new()
            .name("dataset-folder-recovery".into())
            .spawn(move || {
                let read_only = !matches!(action, SavedAction::Confirm(_));
                let response =
                    connect_bound(&scope.catalog, identity, read_only).and_then(|mut db| {
                        match action {
                            SavedAction::Discover => db
                                .saved_folder_plans(&scope.library, dataset)
                                .map(Reply::SavedNames)
                                .map_err(message),
                            SavedAction::Inspect(token) => db
                                .inspect_saved_folder(&scope.library, dataset, &token)
                                .map(Reply::SavedPreview)
                                .map_err(message),
                            SavedAction::Confirm(token) => db
                                .resume_saved_folder(&scope.library, dataset, &token)
                                .map(Reply::Folder)
                                .map_err(message),
                        }
                    });
                let _ = tx.send(response);
                repaint.request_repaint();
            })
            .is_ok()
        {
            self.worker = Some(rx);
            ctx.request_repaint();
        } else {
            self.error = Some("恢复后台任务未能启动。");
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
                            && (self.folder
                                || path.extension().and_then(|ext| ext.to_str()).is_some_and(
                                    |ext| {
                                        ["png", "jpg", "jpeg", "webp"]
                                            .iter()
                                            .any(|allowed| ext.eq_ignore_ascii_case(allowed))
                                    },
                                ))
                    })
                    .cloned(),
            ),
            _ => Some(None),
        });
        match selection {
            Some(Some(path)) => {
                #[cfg(any(target_os = "linux", windows))]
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
                    self.error =
                        Some("任务中断，请核对训练集、原路径和 .bdm-intake-* 恢复目录后再试。")
                }
                Ok(Err(e)) => self.error = Some(e),
                Ok(Ok(Reply::Folder(receipt))) => {
                    self.saved_preview = None;
                    self.folder_result = Some(receipt);
                }
                Ok(Ok(Reply::SavedNames(tokens))) => {
                    self.saved_tokens = tokens;
                    if self.saved_tokens.is_empty() {
                        self.error = Some("这个训练集没有已确认的本地计划。");
                    }
                }
                Ok(Ok(Reply::SavedPreview(plan))) => self.saved_preview = Some(plan),
                Ok(Ok(Reply::Preview(plan))) => self.preview = Some(*plan),
                Ok(Ok(Reply::Added(id))) => self.added = Some(id),
                #[cfg(any(target_os = "linux", windows))]
                Ok(Ok(Reply::Moved(receipt))) => self.moved = Some(receipt),
            }
            self.worker = None;
        }
        #[cfg(any(target_os = "linux", windows))]
        if let Some(receipt) = &self.moved {
            let (color, label) = match receipt.state {
                MoveState::Quarantined => (ACCENT, "原路径已移交；备份仍在源盘，未释放空间。"),
                #[cfg(windows)]
                MoveState::ImageQuarantinedCaptionRetained => (ACCENT, "仅原图已移至恢复目录；源 TXT 保留在原处，本集 Caption 已保存。未释放源盘空间。"),
                MoveState::RecoveryRequired => (DANGER, "移交未完整完成；请核对原目录与恢复目录。"),
            };
            ui.colored_label(color, format!("图片 #{} 已入集。{label}", receipt.media_id));
            ui.label(format!("恢复目录：{}", receipt.recovery_dir.display()));
            return ui.button("返回训练集").clicked();
        }
        if let Some(receipt) = &mut self.folder_result {
            ui.label(format!(
                "已确认 {}/{} 项 · 新关联 {} · 原已匹配 {} · 找回记录 {}；源图和 TXT 保留。",
                receipt.completed,
                receipt.total,
                receipt.inserted,
                receipt.matching,
                receipt.replayed
            ));
            if let Some(token) = &receipt.recovery {
                ui.label(format!("本地计划 {token}"));
                if receipt.completed < receipt.total {
                    ui.label("可返回训练集，再从本地导入打开此计划。不会自动续跑。");
                }
            }
            if let Some((path, reason)) = receipt.stopped.take() {
                self.error = Some(message(reason));
                self.path = path.display().to_string();
            }
            if let Some(error) = self.error {
                ui.colored_label(DANGER, format!("已停止：{} · {error}", self.path));
            }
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
        if let Some(saved) = self.saved_preview.as_ref() {
            ui.label(format!("已确认的文件夹：{}", saved.folder.display()));
            ui.label(format!(
                "图库已记录 {}/{} 项；不会重新扫描。",
                saved.recorded, saved.total
            ));
            ui.label("续跑只复制或复用；不会移动或删除原图，也不会清空 TXT。");
            let token = saved.token.clone();
            let terminal = saved.terminal;
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!terminal, egui::Button::new("确认续跑并保留源文件"))
                    .clicked()
                {
                    self.start_saved(app, scope, ui.ctx(), SavedAction::Confirm(token));
                }
                if ui.button("返回").clicked() {
                    self.saved_preview = None;
                }
            });
            if terminal {
                ui.label("这是已完成的计划记录，不再续跑。");
            }
            return false;
        }
        if let Some(Plan::Folder(plan)) = &self.preview {
            ui.label(format!(
                "含子文件夹：{} 张图片 · 缺 TXT {} · 空 TXT {} · 跳过 {} 项",
                plan.len(),
                plan.missing_txt(),
                plan.empty_txt(),
                plan.skipped()
            ));
            ui.label("仅复制或复用预检项目。源图和 TXT 保留；空 TXT 不清除 Caption。");
            let page_count = plan.len().div_ceil(FOLDER_PAGE_SIZE);
            let current = self.folder_page.as_ref().map_or(0, |(page, _)| *page);
            let mut requested = current;
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(current > 0, egui::Button::new("上一页"))
                    .clicked()
                {
                    requested -= 1;
                }
                ui.label(format!("{}/{}", current + 1, page_count));
                if ui
                    .add_enabled(current + 1 < page_count, egui::Button::new("下一页"))
                    .clicked()
                {
                    requested += 1;
                }
            });
            if requested != current || self.folder_page.is_none() {
                match plan.page(requested) {
                    Ok(rows) => {
                        self.folder_page = Some((requested, rows));
                        self.error = None;
                    }
                    Err(error) => {
                        self.folder_page = None;
                        self.error = Some(message(error));
                    }
                }
            }
            if let Some((page, items)) = &self.folder_page {
                egui::ScrollArea::vertical()
                    .id_salt(("folder-intake", page))
                    .max_height(180.)
                    .show(ui, |ui| {
                        for item in items {
                            let action = if item.duplicate().is_some() {
                                "复用"
                            } else {
                                "导入或同批复用"
                            };
                            let relative = item
                                .path()
                                .strip_prefix(plan.folder())
                                .unwrap_or(item.path());
                            ui.add(
                                egui::Label::new(format!(
                                    "{} · {} 字节 · {action}",
                                    relative.display(),
                                    item.source_bytes()
                                ))
                                .truncate(),
                            )
                            .on_hover_text(relative.display().to_string());
                            if let Some(caption) =
                                item.caption().filter(|caption| !caption.is_empty())
                            {
                                ui.add(
                                    egui::Label::new(format!("本集 Caption：{caption}")).truncate(),
                                )
                                .on_hover_text(caption);
                            }
                        }
                    });
            }
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        self.folder_page.is_some(),
                        egui::Button::new("确认导入全部预检项目"),
                    )
                    .clicked()
                {
                    self.start(app, scope, ui.ctx());
                } else if ui.button("重新选择").clicked() {
                    self.preview = None;
                    self.folder_page = None;
                } else if ui.button("取消").clicked() {
                    close = true;
                }
            });
        } else if let Some((prepared, plan)) = self
            .preview
            .as_ref()
            .and_then(|p| p.review().map(|r| (p, r)))
        {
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
                #[cfg(windows)]
                ui.colored_label(
                    DANGER,
                    "完成入集后，仅原图移到同一源盘的恢复目录；源 TXT 保留在原处，不释放源盘空间。",
                );
                #[cfg(target_os = "linux")]
                ui.colored_label(DANGER, "完成入集后，所选图文将从原路径移到同一源盘的恢复目录；不自动删除或释放源盘空间。");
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
                    self.folder_page = None;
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
            if ui
                .checkbox(&mut self.folder, "导入文件夹（含子文件夹，保留源文件）")
                .changed()
            {
                self.dropped = None;
                self.path.clear();
                self.error = None;
                #[cfg(any(target_os = "linux", windows))]
                {
                    self.moving = false;
                }
            }
            if self.folder {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("查找可恢复计划").clicked() {
                        self.start_saved(app, scope, ui.ctx(), SavedAction::Discover);
                    }
                    if !self.saved_tokens.is_empty() {
                        egui::ComboBox::from_id_salt("saved-folder-copy")
                            .selected_text("选择本地计划")
                            .show_ui(ui, |ui| {
                                for token in &self.saved_tokens {
                                    if ui
                                        .selectable_label(self.saved_input == *token, token)
                                        .clicked()
                                    {
                                        self.saved_input = token.clone();
                                    }
                                }
                            });
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.saved_input)
                            .desired_width(170.)
                            .hint_text("本地计划号"),
                    );
                    if ui
                        .add_enabled(
                            !self.saved_input.trim().is_empty(),
                            egui::Button::new("核对计划"),
                        )
                        .clicked()
                    {
                        self.start_saved(
                            app,
                            scope,
                            ui.ctx(),
                            SavedAction::Inspect(self.saved_input.trim().to_owned()),
                        );
                    }
                });
            }
            self.handle_drop(ui.ctx());
            ui.label(if self.folder {
                "拖入一个文件夹或粘贴其绝对路径；不会自动开始导入。"
            } else {
                "拖入一张本地图片，也可粘贴绝对路径。拖入不会开始导入。"
            });
            if ui
                .add(
                    egui::TextEdit::singleline(&mut self.path)
                        .desired_width(ui.available_width())
                        .hint_text(if self.folder {
                            "粘贴文件夹绝对路径"
                        } else {
                            "粘贴图片绝对路径"
                        }),
                )
                .changed()
            {
                self.dropped = None;
                self.error = None;
            }
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.with_txt, "读取同名 .txt 作为本集 Caption");
                #[cfg(any(target_os = "linux", windows))]
                if !self.folder {
                    #[cfg(windows)]
                    let move_label = "入库后只移交原图至源盘恢复目录（保留源 TXT）";
                    #[cfg(target_os = "linux")]
                    let move_label = "入库后把所选图文移至源盘恢复目录";
                    ui.checkbox(&mut self.moving, move_label);
                }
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
    fn desktop_folder_worker_previews_without_writes_then_confirms_reviewed_pair() {
        use crate::gallery::datasets::capture::Fixture;
        use bdm_infrastructure::datasets::{Command, TextKind};
        let mut fixture = Fixture::new().unwrap();
        let dataset = fixture.create().unwrap();
        fixture.app.prefs.minimum_short_side = 1;
        let picked = tempfile::tempdir().unwrap();
        let child = picked.path().join("深层").join("图文");
        fs::create_dir_all(&child).unwrap();
        let picture = child.join("selected.png");
        let txt = picture.with_extension("txt");
        image::RgbImage::from_pixel(48, 40, image::Rgb([27, 43, 61]))
            .save(&picture)
            .unwrap();
        fs::write(&txt, "caption exactly\r\n").unwrap();
        let ctx = egui::Context::default();
        let mut editor = Editor::new(dataset, 1, &fixture.scope.catalog);
        editor.folder = true;
        editor.with_txt = true;
        editor.dropped = Some(picked.path().into());
        let recv = |editor: &mut Editor| {
            editor
                .worker
                .take()
                .expect("real worker")
                .recv_timeout(std::time::Duration::from_secs(30))
                .unwrap()
                .unwrap()
        };
        editor.start(&mut fixture.app, &fixture.scope, &ctx);
        let Reply::Preview(plan) = recv(&mut editor) else {
            panic!("folder preview expected")
        };
        let Plan::Folder(ref p) = *plan else {
            panic!("wrong intake route")
        };
        assert_eq!(p.len(), 1);
        assert_eq!(p.page(0).unwrap()[0].caption(), Some("caption exactly\r\n"));
        let mut repo =
            SqliteCatalog::connect_existing_metadata(&fixture.scope.catalog, true).unwrap();
        assert_eq!(repo.list_media().unwrap().len(), 3);
        editor.preview = Some(*plan);
        editor.start(&mut fixture.app, &fixture.scope, &ctx);
        let Reply::Folder(result) = recv(&mut editor) else {
            panic!("receipt expected")
        };
        assert_eq!(result.completed, 1, "{:?}", result.stopped);
        let media = repo
            .list_media()
            .unwrap()
            .into_iter()
            .find(|m| !fixture.ids.contains(&m.id))
            .unwrap();
        assert_eq!(fs::read(&media.path).unwrap(), fs::read(&picture).unwrap());
        assert_eq!(fs::read_to_string(txt).unwrap(), "caption exactly\r\n");
        assert_eq!(
            repo.dataset(
                &fixture.scope.library,
                Command::MemberText {
                    dataset_id: dataset,
                    media_id: media.id,
                    kind: TextKind::Caption
                }
            )
            .unwrap()["effective_text"],
            "caption exactly\r\n"
        );
    }

    #[test]
    fn desktop_folder_resume_worker_discovers_reviews_and_resumes_existing_plan() {
        use crate::gallery::datasets::capture::Fixture;
        let mut fixture = Fixture::new().unwrap();
        let dataset = fixture.create().unwrap();
        fixture.app.prefs.minimum_short_side = 1;
        let picked = tempfile::tempdir().unwrap();
        let child = picked.path().join("子档");
        fs::create_dir_all(&child).unwrap();
        for i in 0..2 {
            let picture = child.join(format!("picture{i}.png"));
            image::RgbImage::from_pixel(48, 40, image::Rgb([27, i, 61]))
                .save(&picture)
                .unwrap();
            fs::write(picture.with_extension("txt"), format!("caption {i}\r\n")).unwrap();
        }
        let ctx = egui::Context::default();
        let mut editor = Editor::new(dataset, 1, &fixture.scope.catalog);
        editor.folder = true;
        editor.with_txt = true;
        editor.dropped = Some(picked.path().into());
        let recv = |editor: &mut Editor| {
            editor
                .worker
                .take()
                .expect("real desktop worker")
                .recv_timeout(std::time::Duration::from_secs(30))
                .unwrap()
                .unwrap()
        };
        editor.start(&mut fixture.app, &fixture.scope, &ctx);
        let Reply::Preview(plan) = recv(&mut editor) else {
            panic!("folder preview expected");
        };
        let Plan::Folder(ref folder) = *plan else {
            panic!("folder route expected");
        };
        let rows = folder.page(0).unwrap();
        let txt = rows[1].path().with_extension("txt");
        let approved = fs::read(&txt).unwrap();
        fs::write(&txt, b"changed since preview").unwrap();
        editor.preview = Some(*plan);
        editor.start(&mut fixture.app, &fixture.scope, &ctx);
        let Reply::Folder(partial) = recv(&mut editor) else {
            panic!("folder receipt expected");
        };
        assert_eq!(partial.completed, 1);
        assert!(partial.stopped.is_some());
        let token = partial.recovery.unwrap();
        fs::write(&txt, &approved).unwrap();
        drop(editor);

        let mut next = Editor::new(dataset, 1, &fixture.scope.catalog);
        next.start_saved(
            &mut fixture.app,
            &fixture.scope,
            &ctx,
            SavedAction::Discover,
        );
        let Reply::SavedNames(tokens) = recv(&mut next) else {
            panic!("recovery list expected");
        };
        assert!(tokens.contains(&token));
        next.start_saved(
            &mut fixture.app,
            &fixture.scope,
            &ctx,
            SavedAction::Inspect(token.clone()),
        );
        let Reply::SavedPreview(view) = recv(&mut next) else {
            panic!("read-only preview expected");
        };
        assert_eq!((view.recorded, view.total, view.terminal), (1, 2, false));
        next.start_saved(
            &mut fixture.app,
            &fixture.scope,
            &ctx,
            SavedAction::Confirm(view.token),
        );
        let Reply::Folder(done) = recv(&mut next) else {
            panic!("recovery result expected");
        };
        assert!(done.stopped.is_none(), "{:?}", done.stopped);
        assert_eq!((done.completed, done.inserted, done.replayed), (2, 2, 1));
        assert!(rows
            .iter()
            .all(|row| row.path().is_file() && row.path().with_extension("txt").is_file()));
        assert_eq!(fs::read(txt).unwrap(), approved);
    }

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
