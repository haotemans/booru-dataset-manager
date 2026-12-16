use crate::{
    app::BdmApp, paths, shared_catalog::SharedCatalog, theme::card, widgets::setting_header,
};
use bdm_config::{ModelScopeConfig, ModelScopeSite};
use bdm_infrastructure::{
    credentials::NativeCredentialStore,
    modelscope::{self, BatchTransfer, BatchTransferResult, Transfer, TransferResult},
};
use bdm_ports::{SourceCredentialStore, SourceCredentials};
use eframe::egui::{self, RichText};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
};

#[derive(Default)]
pub struct ModelScopeSettings {
    pub shared: SharedCatalog,
    dataset: String,
    site: ModelScopeSite,
    token: String,
    saved_dataset: String,
    saved_site: ModelScopeSite,
    token_saved: bool,
    config_open: bool,
    confirming_upload: bool,
    config_error: Option<String>,
    error: Option<String>,
    status: Option<String>,
    pending: Option<Receiver<Result<TransferResult, String>>>,
    unconfirmed_backup: Option<String>,
    batch: BatchSettings,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BatchMode {
    #[default]
    Export,
    Import,
    RepoBackup,
    RepoImport,
}

#[derive(Default)]
struct BatchSettings {
    mode: BatchMode,
    job: String,
    source: String,
    destination: String,
    pending: Option<Receiver<Result<BatchTransferResult, String>>>,
    status: Option<String>,
    error: Option<String>,
    received: Option<PathBuf>,
    batch_id: Option<String>,
}

impl BatchSettings {
    fn clear_result(&mut self) {
        self.status = None;
        self.error = None;
        self.received = None;
        self.batch_id = None;
    }

    fn request(&self, library: &Path) -> Result<BatchTransfer, String> {
        fn absolute(text: &str) -> Result<PathBuf, String> {
            let path = PathBuf::from(text.trim());
            if !path.is_absolute() {
                return Err("请填写完整路径。".into());
            }
            Ok(path)
        }
        match self.mode {
            BatchMode::Export => {
                let job = self
                    .job
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .filter(|id| *id > 0)
                    .ok_or("请输入 Agent 工作台的任务 ID。")?;
                Ok(BatchTransfer::Export {
                    data: paths::data_directory(),
                    library: library.to_path_buf(),
                    job,
                    destination: absolute(&self.destination)?,
                })
            }
            BatchMode::Import => Ok(BatchTransfer::Import {
                bundle: absolute(&self.source)?,
                destination: absolute(&self.destination)?,
            }),
            BatchMode::RepoBackup => Ok(BatchTransfer::RepoBackup {
                bundle: absolute(&self.source)?,
            }),
            BatchMode::RepoImport => {
                let selection = self.source.trim();
                if selection.is_empty() {
                    return Err("请输入备份 ID 或 batch.json 的完整路径。".into());
                }
                Ok(BatchTransfer::RepoImport {
                    selection: selection.into(),
                    destination: absolute(&self.destination)?,
                })
            }
        }
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        site: ModelScopeSite,
        transfer: BatchTransfer,
    ) -> Result<(), String> {
        let root = paths::project_root();
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("bdm-batch-transfer".into())
            .spawn(move || {
                let _ = sender.send(modelscope::transfer_batch(&root, site, transfer));
                repaint.request_repaint();
            })
            .map_err(|_| "无法启动批次迁移。".to_owned())?;
        self.status = Some("正在校验批次…".into());
        self.pending = Some(receiver);
        Ok(())
    }
}

impl ModelScopeSettings {
    fn batch_repository_ready(&self) -> bool {
        self.token_saved
            && self.dataset.trim() == self.saved_dataset
            && self.site == self.saved_site
            && self.token.is_empty()
    }

    pub fn load(&mut self, root: &Path) {
        let result = (|| -> Result<(), String> {
            if let Some(config) = modelscope::load_config(root).map_err(|e| e.to_string())? {
                self.dataset.clone_from(&config.dataset_id);
                self.site = config.site.unwrap_or_default();
                self.saved_site = self.site;
                self.saved_dataset.clone_from(&config.dataset_id);
                self.token_saved = NativeCredentialStore::modelscope(&config.dataset_id)
                    .load()
                    .map_err(|e| e.to_string())?
                    .is_some_and(|value| value.username == config.dataset_id);
            }
            Ok(())
        })();
        self.config_error = result.err();
    }

    pub fn cancel_upload_confirmation(&mut self) {
        self.confirming_upload = false;
    }

    fn target_matches_saved(&self) -> bool {
        !self.saved_dataset.is_empty()
            && self.dataset.trim() == self.saved_dataset
            && self.site == self.saved_site
    }

    fn connection_blocker(&self) -> Option<&'static str> {
        if self.saved_dataset.is_empty() {
            Some("先保存魔搭连接配置。")
        } else if !self.target_matches_saved() || !self.token.trim().is_empty() {
            Some("连接配置有未保存的修改。")
        } else if !self.token_saved {
            Some("请保存该数据集的 Access Token。")
        } else {
            None
        }
    }

    fn saved_config(&self) -> Result<ModelScopeConfig, String> {
        if let Some(reason) = self.connection_blocker() {
            return Err(reason.into());
        }
        let mut config = ModelScopeConfig::new(&self.saved_dataset)?;
        config.site = Some(self.saved_site);
        Ok(config)
    }

    fn save(&mut self, root: &Path) -> Result<(), String> {
        let mut config = ModelScopeConfig::new(&self.dataset)?;
        config.site = Some(self.site);
        let token = self.token.trim();
        if token.len() > 1024 || token.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("Access Token 格式无效。".into());
        }
        if !self.saved_dataset.is_empty() && self.site != self.saved_site && token.is_empty() {
            return Err("切换站点后，请填写新站点的 Access Token。".into());
        }
        let store = NativeCredentialStore::modelscope(&config.dataset_id);
        let token_saved = if token.is_empty() {
            store
                .load()
                .map_err(|e| e.to_string())?
                .is_some_and(|value| value.username == config.dataset_id)
        } else {
            store
                .save(&SourceCredentials {
                    username: config.dataset_id.clone(),
                    api_key: token.to_owned(),
                })
                .map_err(|e| e.to_string())?;
            true
        };
        let target_changed = !self.target_matches_saved();
        modelscope::save_config(root, &config).map_err(|e| e.to_string())?;
        if target_changed {
            self.shared.close();
            self.unconfirmed_backup = None;
            self.status = None;
        }
        self.dataset.clone_from(&config.dataset_id);
        self.saved_dataset = config.dataset_id;
        self.saved_site = self.site;
        self.token_saved = token_saved;
        self.token.clear();
        self.config_error = None;
        self.error = None;
        self.status = None;
        Ok(())
    }

    pub fn capture_upload(&mut self, confirming: bool, config_open: bool) {
        self.dataset = "demo/bdm-private-backups".into();
        self.saved_dataset.clone_from(&self.dataset);
        self.token_saved = true;
        self.confirming_upload = confirming;
        self.config_open = config_open;
    }

    fn clear_token(&mut self) -> Result<(), String> {
        NativeCredentialStore::modelscope(&self.saved_dataset)
            .clear()
            .map_err(|e| e.to_string())?;
        self.token.clear();
        self.token_saved = false;
        self.shared.close();
        self.config_error = None;
        self.error = None;
        self.status = None;
        Ok(())
    }

    fn start(&mut self, ctx: &egui::Context, transfer: Transfer) -> Result<(), String> {
        let root = paths::project_root();
        self.saved_config()?;
        self.error = None;
        let message = match transfer {
            Transfer::Upload { .. } => "正在上传并校验本机图库…",
            Transfer::Receive { .. } => "正在下载并校验最新图库…",
            Transfer::CheckPublication { .. } => "正在查询魔搭备份状态…",
        };
        let (sender, receiver) = mpsc::channel();
        let site = self.saved_site;
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("modelscope-transfer".into())
            .spawn(move || {
                let _ = sender.send(modelscope::transfer(&root, site, transfer));
                repaint.request_repaint();
            })
            .map_err(|_| "无法启动魔搭任务。".to_owned())?;
        self.status = Some(message.into());
        self.pending = Some(receiver);
        Ok(())
    }
}

impl BdmApp {
    fn catalog_transfer_idle(&self) -> bool {
        !self.ingest_active()
            && !self.workflow_active()
            && !self.image_editor.active()
            && self.media_review.redownload.is_none()
            && !self.modelscope.shared.busy()
    }

    pub fn poll_modelscope_transfer(&mut self, ctx: &egui::Context) {
        if self.modelscope.shared.take_sync_reload() {
            self.open_catalog(&paths::data_directory().join("catalog.sqlite3"));
        }
        let idle = self.catalog_transfer_idle();
        let settings = &mut self.modelscope;
        if let Some(receiver) = &settings.batch.pending {
            if ctx.input(|input| input.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            let result = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(Err("批次迁移中断。".into())),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                let batch = &mut settings.batch;
                batch.pending = None;
                batch.status = None;
                match result {
                    Ok(result) => {
                        if matches!(batch.mode, BatchMode::Import | BatchMode::RepoImport) {
                            batch.received = result.destination;
                        }
                        batch.batch_id = Some(result.batch_id);
                        batch.status = Some("批次已校验。".into());
                    }
                    Err(error) => batch.error = Some(error),
                }
            }
        }
        let Some(receiver) = &settings.pending else {
            return;
        };
        if ctx.input(|input| input.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("魔搭任务中断。".into()),
        };
        settings.pending = None;
        settings.status = None;
        match result {
            Ok(result) => {
                if result.status.as_deref() == Some("publication_unconfirmed") {
                    settings.status = Some(format!(
                        "备份 {} 的发布状态待确认。请重连后先复核，不要重复上传。",
                        result.backup_id
                    ));
                    settings.unconfirmed_backup = Some(result.backup_id);
                    return;
                }
                if result.status.as_deref() == Some("not_latest") {
                    settings.unconfirmed_backup = None;
                    settings.status = Some(match result.latest_id {
                        Some(latest) => format!(
                            "备份 {} 不是当前最新版本；远端最新为 {latest}。",
                            result.backup_id
                        ),
                        None => format!(
                            "远端没有最新版本指针；备份 {} 仍不能确认为已发布。",
                            result.backup_id
                        ),
                    });
                    return;
                }
                if result.status.as_deref() == Some("verified") {
                    settings.unconfirmed_backup = None;
                    settings.status = Some(format!("已确认最新备份及清单：{}", result.backup_id));
                    return;
                }
                if let Some(directory) = result.destination {
                    if directory == paths::data_directory() {
                        settings.status = Some(format!("当前已打开接收版本 {}", result.backup_id));
                    } else if !idle {
                        settings.status = Some(
                            "图库已校验。请等当前任务结束，再点击下载并打开以切换到本地副本。"
                                .into(),
                        );
                    } else {
                        match paths::request_catalog_restart(Some(directory)) {
                            Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                            Err(error) => settings.error = Some(error.into()),
                        }
                    }
                } else {
                    settings.status = Some(format!("备份已上传并校验，版本 {}", result.backup_id));
                }
            }
            Err(error) => settings.error = Some(error),
        }
    }

    pub fn modelscope_settings_card(&mut self, ui: &mut egui::Ui) {
        let available = !self.demo && !self.is_capture();
        let mut saved = false;
        let mut cleared = false;
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            setting_header(ui, "lock", "魔搭仓库");
            ui.label("魔搭作为长期存放的目标。上传和同步请到「备份与同步」。");
            ui.add_space(8.0);
            let settings = &mut self.modelscope;
            let fields_enabled = available
                && settings.batch.pending.is_none()
                && settings.pending.is_none()
                && !settings.shared.busy()
                && !settings.confirming_upload;
            let blocker = settings.connection_blocker();
            ui.horizontal_wrapped(|ui| {
                let (status, color) = if settings.saved_dataset.is_empty() {
                    ("未配置", crate::theme::AMBER)
                } else if blocker.is_none() {
                    ("令牌已保存", crate::theme::ACCENT)
                } else {
                    ("配置待完成", crate::theme::AMBER)
                };
                crate::widgets::badge(ui, status, color);
                if !settings.saved_dataset.is_empty() {
                    ui.label(format!(
                        "{} · {}",
                        settings.saved_site.endpoint(),
                        settings.saved_dataset
                    ));
                }
                if ui
                    .add_enabled(
                        !settings.confirming_upload,
                        egui::Button::new(if settings.config_open {
                            "收起连接配置"
                        } else {
                            "连接配置"
                        }),
                    )
                    .clicked()
                {
                    settings.config_open = !settings.config_open;
                }
            });
            if let Some(reason) = blocker {
                ui.label(RichText::new(reason).color(crate::theme::MUTED));
            }
            if settings.config_open {
                ui.separator();
                ui.label(RichText::new("连接配置").strong());
                let field_width = ui.available_width().min(360.0);
                ui.label("魔搭站点");
                ui.add_enabled_ui(fields_enabled, |ui| {
                    egui::ComboBox::from_id_salt("modelscope-site")
                        .selected_text(settings.site.endpoint())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut settings.site,
                                ModelScopeSite::China,
                                "中国站 · modelscope.cn",
                            );
                            ui.selectable_value(
                                &mut settings.site,
                                ModelScopeSite::International,
                                "国际站 · modelscope.ai",
                            );
                        });
                });
                ui.label("私有数据集 ID");
                ui.add_enabled(
                    fields_enabled,
                    egui::TextEdit::singleline(&mut settings.dataset)
                        .hint_text("用户名/数据集名")
                        .desired_width(field_width),
                );
                ui.label("Access Token");
                ui.label(RichText::new("上传需写权限，下载可用读权限。令牌仅存本机。").small());
                let has_token = settings.token_saved && settings.target_matches_saved();
                ui.add_enabled(
                    fields_enabled,
                    egui::TextEdit::singleline(&mut settings.token)
                        .password(true)
                        .hint_text(if has_token {
                            "已保存，留空保留"
                        } else {
                            "输入令牌"
                        })
                        .desired_width(field_width),
                );
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(fields_enabled, egui::Button::new("保存魔搭设置"))
                        .clicked()
                    {
                        match settings.save(&paths::project_root()) {
                            Ok(()) => saved = true,
                            Err(error) => settings.config_error = Some(error),
                        }
                    }
                    if ui
                        .add_enabled(fields_enabled && has_token, egui::Button::new("移除令牌"))
                        .clicked()
                    {
                        match settings.clear_token() {
                            Ok(()) => cleared = true,
                            Err(error) => settings.config_error = Some(error),
                        }
                    }
                });
            }
            if let Some(error) = &settings.config_error {
                ui.label(RichText::new(error).color(crate::theme::DANGER));
            }
        });
        if saved {
            self.notify(ui.ctx(), "魔搭设置已保存。");
        } else if cleared {
            self.notify(ui.ctx(), "已移除本机保存的魔搭令牌。");
        }
    }

    pub fn backup_sync_page(&mut self, ui: &mut egui::Ui) {
        let capture = self.is_capture();
        let available = !self.demo && !capture;
        let idle = self.catalog_transfer_idle();
        let mut open_settings = false;
        card().show(ui, |ui| {
            ui.set_width(ui.available_width().min(840.0));
            let settings = &mut self.modelscope;
            let enabled = available
                && settings.batch.pending.is_none()
                && settings.pending.is_none()
                && !settings.shared.busy();
            if !capture && (!enabled || !idle) {
                settings.confirming_upload = false;
            }
            let fields_enabled = enabled && !settings.confirming_upload;
            ui.horizontal_wrapped(|ui| {
                if settings.saved_dataset.is_empty() {
                    ui.label("尚未配置备份仓库");
                } else {
                    ui.label(format!(
                        "魔搭仓库：{} · {}",
                        settings.saved_site.endpoint(),
                        settings.saved_dataset
                    ));
                }
                if ui.button("仓库设置").clicked() {
                    open_settings = true;
                }
            });
            if let Some(reason) = settings.connection_blocker() {
                ui.label(RichText::new(reason).color(crate::theme::MUTED));
            }
            let can_run = fields_enabled && settings.connection_blocker().is_none();
            ui.separator();
            ui.label(RichText::new("长期备份").strong());
            ui.label(RichText::new("保存完整图库快照，供之后下载恢复。").small());
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        can_run && idle && settings.unconfirmed_backup.is_none(),
                        egui::Button::new("上传整库备份"),
                    )
                    .on_disabled_hover_text("请先保存配置，或等当前图库任务结束。")
                    .clicked()
                {
                    settings.error = None;
                    settings.confirming_upload = true;
                }
                if ui
                    .add_enabled(can_run && idle, egui::Button::new("下载备份并打开"))
                    .clicked()
                {
                    let transfer = Transfer::Receive {
                        directory: paths::project_root().join("dist/modelscope-received"),
                    };
                    if let Err(error) = settings.start(ui.ctx(), transfer) {
                        settings.error = Some(error);
                    }
                }
                if paths::viewing_received_catalog()
                    && ui
                        .add_enabled(fields_enabled && idle, egui::Button::new("返回本机图库"))
                        .clicked()
                {
                    match paths::request_catalog_restart(None) {
                        Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                        Err(error) => settings.error = Some(error.into()),
                    }
                }
            });
            if let Some(backup_id) = settings.unconfirmed_backup.clone() {
                ui.label(format!("发布状态待确认：{backup_id}"));
                if ui
                    .add_enabled(can_run && idle, egui::Button::new("复核发布状态"))
                    .clicked()
                {
                    settings.error = settings
                        .start(ui.ctx(), Transfer::CheckPublication { backup_id })
                        .err();
                }
            }
            if settings.confirming_upload {
                ui.separator();
                ui.label(RichText::new("确认上传整库备份").strong());
                ui.label(format!(
                    "目标：{} / {}",
                    settings.saved_site.endpoint(),
                    settings.saved_dataset
                ));
                ui.label("包括图库数据库、关联图片和标注，不受当前筛选或选中项影响。");
                ui.label("图片须符合魔搭的审核要求。上传校验不代表平台审核通过。");
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(enabled && idle, egui::Button::new("确认上传"))
                        .clicked()
                    {
                        settings.confirming_upload = false;
                        let transfer = Transfer::Upload {
                            data: paths::data_directory(),
                            library: PathBuf::from(&self.prefs.root),
                        };
                        if let Err(error) = settings.start(ui.ctx(), transfer) {
                            settings.error = Some(error);
                        }
                    }
                    if ui.button("取消").clicked() {
                        settings.confirming_upload = false;
                    }
                });
            }
            ui.separator();
            ui.label(RichText::new("共享图库").strong());
            ui.label(RichText::new("查看共享目录，或同步标注和图库进度。").small());
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled_ui(can_run && idle, |ui| {
                        crate::widgets::tool_button(ui, "refresh", "同步图库进度", true)
                    })
                    .inner
                    .on_disabled_hover_text("请先保存配置，或等当前图库任务结束。")
                    .clicked()
                {
                    match settings.saved_config() {
                        Ok(config) => settings.shared.sync(
                            ui.ctx(),
                            config,
                            paths::data_directory().join("catalog.sqlite3"),
                            PathBuf::from(&self.prefs.root),
                        ),
                        Err(error) => settings.error = Some(error),
                    }
                }
                if ui
                    .add_enabled(
                        can_run,
                        egui::Button::new(if settings.shared.visible() {
                            "收起共享图库"
                        } else {
                            "打开共享图库"
                        }),
                    )
                    .clicked()
                {
                    match settings.saved_config() {
                        Ok(config) => settings.shared.toggle(ui.ctx(), config),
                        Err(error) => settings.error = Some(error),
                    }
                }
            });
            ui.add_space(8.0);
            let field_width = ui.available_width().min(360.0);
            let batch_site = settings.saved_site;
            let repository_ready = settings.batch_repository_ready();
            ui.collapsing("批次迁移", |ui| {
                let batch = &mut settings.batch;
                ui.add_enabled_ui(fields_enabled && idle, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (mode, text) in [
                            (BatchMode::Export, "导出"),
                            (BatchMode::Import, "从 JSON／目录导入"),
                            (BatchMode::RepoBackup, "仓库备份"),
                            (BatchMode::RepoImport, "从仓库恢复"),
                        ] {
                            if ui.selectable_value(&mut batch.mode, mode, text).changed() {
                                batch.clear_result();
                            }
                        }
                    });
                    let input = if batch.mode == BatchMode::Export {
                        ui.add(
                            egui::TextEdit::singleline(&mut batch.job)
                                .hint_text("审图任务 ID（工作台点击任务编号复制）")
                                .desired_width(field_width),
                        )
                    } else {
                        ui.add(
                            egui::TextEdit::singleline(&mut batch.source)
                                .hint_text(if batch.mode == BatchMode::RepoImport {
                                    "备份 ID 或 batch.json 完整路径"
                                } else {
                                    "batch.json 或批次目录的完整路径"
                                })
                                .desired_width(field_width),
                        )
                    };
                    if input.changed() {
                        batch.clear_result();
                    }
                    if batch.mode != BatchMode::RepoBackup {
                        let destination = ui.add(
                            egui::TextEdit::singleline(&mut batch.destination)
                                .hint_text("目标新目录的完整路径")
                                .desired_width(field_width),
                        );
                        if destination.changed() {
                            batch.clear_result();
                        }
                    }
                    let remote =
                        matches!(batch.mode, BatchMode::RepoBackup | BatchMode::RepoImport);
                    let action = match batch.mode {
                        BatchMode::Export => "导出批次",
                        BatchMode::Import => "校验并导入",
                        BatchMode::RepoBackup => "上传到已保存的私有仓库",
                        BatchMode::RepoImport => "从已保存的仓库导入",
                    };
                    if ui
                        .add_enabled(!remote || repository_ready, egui::Button::new(action))
                        .on_disabled_hover_text("先保存魔搭站点、数据集和令牌。")
                        .clicked()
                    {
                        batch.clear_result();
                        if let Err(error) = batch
                            .request(Path::new(&self.prefs.root))
                            .and_then(|transfer| batch.start(ui.ctx(), batch_site, transfer))
                        {
                            batch.error = Some(error);
                        }
                    }
                });
                if let Some(status) = &batch.status {
                    ui.horizontal_wrapped(|ui| {
                        if batch.pending.is_some() {
                            ui.spinner();
                        }
                        ui.label(status);
                        if let Some(id) = &batch.batch_id {
                            if ui.button("复制批次 ID").clicked() {
                                ui.ctx().copy_text(id.clone());
                            }
                        }
                    });
                }
                if let Some(error) = &batch.error {
                    ui.colored_label(crate::theme::DANGER, error);
                }
                if let Some(directory) = &batch.received {
                    if ui
                        .add_enabled(fields_enabled && idle, egui::Button::new("打开恢复的批次"))
                        .clicked()
                    {
                        match paths::request_catalog_restart(Some(directory.clone())) {
                            Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                            Err(error) => batch.error = Some(error.into()),
                        }
                    }
                }
            });
            if let Some(status) = settings.shared.sync_status() {
                ui.horizontal_wrapped(|ui| {
                    if settings.shared.busy() {
                        ui.spinner();
                    }
                    ui.label(status);
                });
            }
            if let Some(status) = &settings.status {
                ui.horizontal_wrapped(|ui| {
                    if settings.pending.is_some() {
                        ui.spinner();
                    }
                    ui.label(status);
                });
            }
            let error = settings
                .error
                .as_deref()
                .or_else(|| settings.shared.error());
            if let Some(error) = error {
                ui.label(RichText::new(error).color(crate::theme::DANGER));
            }
        });
        let shared_enabled =
            !self.modelscope.confirming_upload && self.modelscope.connection_blocker().is_none();
        ui.add_enabled_ui(shared_enabled, |ui| self.modelscope.shared.show_inline(ui));
        if open_settings {
            self.modelscope.config_open = true;
            self.navigate(crate::model::Page::Settings);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfers_require_saved_target_and_credentials() {
        let mut settings = ModelScopeSettings::default();
        assert!(settings.saved_config().is_err());

        settings.capture_upload(false, false);
        let config = settings.saved_config().unwrap();
        assert_eq!(config.dataset_id, "demo/bdm-private-backups");

        settings.dataset = "demo/other".into();
        assert!(settings.saved_config().is_err());
        settings.dataset.clone_from(&settings.saved_dataset);
        settings.site = ModelScopeSite::International;
        assert!(settings.saved_config().is_err());
        settings.site = settings.saved_site;
        settings.token = "unsaved-token".into();
        assert!(settings.saved_config().is_err());
        settings.token.clear();
        settings.token_saved = false;
        assert!(settings.saved_config().is_err());
    }
    #[test]
    fn clearing_batch_result_drops_old_restart_and_clipboard_targets() {
        let mut batch = BatchSettings {
            received: Some(PathBuf::from("previous-catalog")),
            batch_id: Some("previous-id".into()),
            status: Some("verified".into()),
            error: Some("failed to open".into()),
            ..Default::default()
        };
        batch.clear_result();
        assert!(batch.received.is_none());
        assert!(batch.batch_id.is_none());
        assert!(batch.status.is_none());
        assert!(batch.error.is_none());
    }

    #[test]
    fn remote_batch_requires_saved_site_dataset_and_token() {
        let mut settings = ModelScopeSettings {
            dataset: "test/gallery".into(),
            saved_dataset: "test/gallery".into(),
            token_saved: true,
            ..Default::default()
        };
        assert!(settings.batch_repository_ready());
        settings.site = ModelScopeSite::International;
        assert!(!settings.batch_repository_ready());
        settings.saved_site = settings.site;
        settings.token = "unsaved".into();
        assert!(!settings.batch_repository_ready());
        settings.token.clear();
        settings.dataset = "test/other".into();
        assert!(!settings.batch_repository_ready());
        settings.dataset = settings.saved_dataset.clone();
        settings.token_saved = false;
        assert!(!settings.batch_repository_ready());
    }
}
