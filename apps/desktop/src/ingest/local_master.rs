//! Local GUI entry for the same source-preserving training master import as CLI/MCP.
use crate::{
    app::BdmApp,
    theme::{DANGER, MUTED},
};
use bdm_domain::ingest::TrainingMaster;
use bdm_infrastructure::agent::{AgentService, DesktopLocalMasterScope};
use bdm_ports::IngestError;
use eframe::egui;
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::Duration,
};

enum Reply {
    Preview(Value),
    Saved(Value),
}

#[derive(Default)]
pub(super) struct Dialog {
    open: bool,
    blocked: bool,
    scope: Option<DesktopLocalMasterScope>,
    path: String,
    preview: Option<Value>,
    receipt: Option<Value>,
    error: Option<&'static str>,
    pending: Option<Receiver<Result<Reply, &'static str>>>,
}

const RECEIVED_DENIED: &str = "收到的备份不支持导入训练母版；请先返回本机图库。";

fn local_mode_allowed(demo: bool, capture: bool, received: bool) -> bool {
    !demo && !capture && !received
}

fn message(e: IngestError) -> &'static str {
    match e {
        IngestError::Feedback {
            code: "desktop_master_storage_missing",
            ..
        } => "托管根目录尚未建立或不是目录。请先建立目录，或在 设置 → 存储位置 → 托管根目录 中填写已存在的本地目录，然后重新打开。",
        IngestError::Feedback {
            code: "desktop_master_storage_unavailable",
            ..
        } => "托管根目录无法读取。请检查权限、磁盘连接和 设置 → 存储位置，然后重新打开。",
        IngestError::DatabaseBusy => "图库或磁盘空间预留正忙，请重新预检。",
        IngestError::DiskFull => "目标空间不足；本地源图未改动。",
        IngestError::Feedback {
            code: "catalog_changed" | "stale_import_plan",
            ..
        } => "图库、图片或导入选项已变化；请重新预检。",
        IngestError::InvalidMedia | IngestError::Integrity => {
            "无法验证此图片。请检查文件、格式和尺寸；源图未改动。"
        }
        _ => "未能确认导入结果；源图未改动，请刷新图库核对后再试。",
    }
}

impl Dialog {
    fn receive(&mut self) -> bool {
        let Some(worker) = &self.pending else {
            return false;
        };
        let reply = match worker.try_recv() {
            Ok(reply) => reply,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("未收到回执；请刷新图库核对。"),
        };
        self.pending = None;
        match reply {
            Ok(Reply::Preview(plan)) => self.preview = Some(plan),
            Ok(Reply::Saved(receipt)) => {
                self.receipt = Some(receipt);
                return true;
            }
            Err(error) => self.error = Some(error),
        }
        false
    }

    fn start(&mut self, ctx: &egui::Context, scope: DesktopLocalMasterScope, confirm: bool) {
        if self.pending.is_some() || self.blocked {
            return;
        }
        // Do not dispatch if the host is displaying a received snapshot. Do
        // not reinterpret a received catalog as a request for the live library.
        if !local_mode_allowed(false, false, crate::paths::viewing_received_catalog()) {
            self.preview = None;
            self.error = Some(RECEIVED_DENIED);
            return;
        }
        let expected = if confirm {
            self.preview
                .take()
                .and_then(|plan| plan["plan_sha256"].as_str().map(str::to_owned))
        } else {
            self.preview = None;
            None
        };
        if confirm && expected.is_none() {
            return;
        }
        let path = PathBuf::from(self.path.trim());
        self.error = None;
        self.receipt = None;
        let (tx, rx) = mpsc::sync_channel(1);
        let repaint = ctx.clone();
        if std::thread::Builder::new()
            .name("local-training-master".into())
            .spawn(move || {
                let result =
                    AgentService::desktop_training_master(&scope, &path, expected.as_deref())
                        .map_err(message);
                let _ = tx.send(result.map(if confirm {
                    Reply::Saved
                } else {
                    Reply::Preview
                }));
                repaint.request_repaint();
            })
            .is_ok()
        {
            self.pending = Some(rx);
            ctx.request_repaint_after(Duration::from_millis(125));
        } else {
            self.error = Some("无法启动导入任务。");
        }
    }
}

impl BdmApp {
    fn local_master_scope(&self) -> Option<DesktopLocalMasterScope> {
        if !local_mode_allowed(
            self.demo,
            self.is_capture(),
            crate::paths::viewing_received_catalog(),
        ) || self.catalog.error.is_some()
        {
            return None;
        }
        let id = self.context.or_else(|| {
            (self.selected.len() == 1)
                .then(|| self.selected.first().copied())
                .flatten()
        })?;
        if !self
            .library
            .collections(self.prefs.page)
            .iter()
            .any(|c| c.id == id)
        {
            return None;
        }
        let catalog = self.catalog.path.clone()?;
        let identity = self.agent_sync.projection_file(&catalog)?;
        // Snapshot of the on-screen identity; stat and permission checks
        // run only when opening this dialog or dispatching the worker.
        Some(DesktopLocalMasterScope {
            identity,
            catalog,
            project: crate::paths::project_root(),
            library: if self.prefs.root.is_empty() {
                crate::paths::library_directory()
            } else {
                PathBuf::from(&self.prefs.root)
            },
            collection_id: i64::try_from(id).ok()?,
            minimum_short_side: self.prefs.minimum_short_side,
        })
    }

    pub(super) fn local_master_menu(&mut self, ui: &mut egui::Ui) {
        let scope = self.local_master_scope();
        if ui
            .add_enabled(scope.is_some(), egui::Button::new("导入训练母版"))
            .on_disabled_hover_text(if crate::paths::viewing_received_catalog() {
                RECEIVED_DENIED
            } else {
                "请先打开一个收藏图库。"
            })
            .clicked()
        {
            let dialog = &mut self.ingest.local_master;
            if let Some(selected) = scope.as_ref().filter(|_| dialog.pending.is_none()) {
                let error = AgentService::verify_desktop_training_master_scope(selected)
                    .err()
                    .map(message);
                *dialog = Dialog {
                    open: true,
                    blocked: error.is_some(),
                    error,
                    scope: scope.clone(),
                    ..Dialog::default()
                };
                ui.close_menu();
            }
        }
    }

    pub(super) fn show_local_master(&mut self, ui: &mut egui::Ui) {
        if !self.ingest.local_master.open && self.ingest.local_master.pending.is_none() {
            return;
        }
        let scope = self.local_master_scope();
        let dialog = &mut self.ingest.local_master;
        let saved = dialog.receive();
        if dialog.open {
            let mut close = false;
            let busy = dialog.pending.is_some();
            let valid = scope.is_some() && dialog.scope == scope;
            egui::Window::new("本地图像 → 训练母版")
                .id(egui::Id::new("desktop-local-master"))
                .collapsible(false)
                .default_width(440.0)
                .show(ui.ctx(), |ui| {
                    ui.label("超过 2048² 像素时才尝试压缩；不裁剪。图库只存母版，所选本地源图不会移动或删除。本入口不读取同名 TXT。");
                    if !valid {
                        ui.colored_label(DANGER, "当前收藏、图库或导入设置已变化，请关闭后重新预检。");
                    }
                    ui.add_enabled_ui(valid && !busy && !dialog.blocked, |ui| {
                        let dropped = ui.input(|i| {
                            let mut dropped = i.raw.dropped_files.iter();
                            let first = dropped.next()?.path.as_ref()?.to_str()?.to_owned();
                            dropped.next().is_none().then_some(first)
                        });
                        if let Some(path) = dropped {
                            dialog.path = path;
                            dialog.preview = None;
                            dialog.receipt = None;
                        }
                        if ui.text_edit_singleline(&mut dialog.path).changed() {
                            dialog.preview = None;
                            dialog.receipt = None;
                        }
                        ui.colored_label(MUTED, "拖入一张图片，或粘贴图片的绝对路径。");
                        if ui.add_enabled(!dialog.path.trim().is_empty(), egui::Button::new("预检")).clicked() {
                            if let Some(scope) = scope.clone() {
                                dialog.start(ui.ctx(), scope, false);
                            }
                        }
                        if let Some(plan) = &dialog.preview {
                            let i = &plan["plan"]["items"][0];
                            let dim = &i["dimensions"];
                            if let (Some(w), Some(h), Some(n)) = (dim[0].as_u64(), dim[1].as_u64(), i["source_bytes"].as_u64()) {
                                ui.label(format!("源图 {w} × {h} · {n} 字节"));
                            }
                            if plan["can_import"] != true {
                                ui.colored_label(DANGER, "所选文件不符合当前母版策略；可改用常规导入。");
                            } else if ui.button("确认保存到当前收藏").clicked() {
                                if let Some(scope) = scope.clone() {
                                    dialog.start(ui.ctx(), scope, true);
                                }
                            }
                        }
                    });
                    if dialog.pending.is_some() {
                        ui.spinner();
                        ui.ctx().request_repaint_after(Duration::from_millis(125));
                    }
                    if let Some(receipt) = &dialog.receipt {
                        let item = &receipt["items"][0];
                        if let Ok(master) = serde_json::from_value::<TrainingMaster>(item["training_master"].clone()) {
                            let [w, h] = master.master_dimensions;
                            ui.label(format!("母版已入库：{w} × {h}，{} → {} 字节。源图仍在原位置。", master.source_bytes, master.master_bytes));
                        } else if item["status"] == "duplicate_attached" {
                            ui.label("已关联受管图片，源图仍在原位置。");
                        } else {
                            ui.label("无需压缩，已保存图片。源图仍在原位置。");
                        }
                    }
                    if let Some(error) = dialog.error {
                        ui.colored_label(DANGER, error);
                    }
                    close = ui.add_enabled(dialog.pending.is_none(), egui::Button::new("关闭")).clicked();
                });
            if close {
                *dialog = Dialog::default();
            }
        }
        if let Some(error) = saved
            .then(|| self.sync_catalog(ui.ctx()))
            .and_then(Result::err)
        {
            self.notify(ui.ctx(), &format!("导入已提交，图库刷新失败：{error}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdm_domain::{
        catalog::{CollectionKind, SourceTag},
        sources::SourceProvider,
    };
    use bdm_infrastructure::{agent::CatalogObserver, catalog::SqliteCatalog};
    use bdm_ports::{CollectionRepository, IngestRepository};

    #[test]
    fn gui_master_only_allows_local_active_catalogs() {
        assert!(local_mode_allowed(false, false, false));
        assert!(!local_mode_allowed(false, false, true));
        assert!(!local_mode_allowed(true, false, false));
        assert!(!local_mode_allowed(false, true, false));
    }

    #[test]
    fn gui_master_requires_an_existing_storage_directory_without_creating_it() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let catalog = root.join("catalog.sqlite3");
        drop(SqliteCatalog::open(&catalog).unwrap());
        let mut scope = DesktopLocalMasterScope {
            identity: CatalogObserver::file_identity(&catalog).unwrap(),
            catalog,
            project: root.clone(),
            library: root.join("missing-library"),
            collection_id: 1,
            minimum_short_side: 1,
        };
        let source = root.join("unused.png");
        for confirmed in [None, Some("unexecuted")] {
            let error = match AgentService::desktop_training_master(&scope, &source, confirmed) {
                Err(error) => error,
                Ok(_) => panic!("missing library was accepted"),
            };
            assert!(matches!(
                &error,
                IngestError::Feedback {
                    code: "desktop_master_storage_missing",
                    ..
                }
            ));
            assert!(message(error).contains("托管根目录"));
            assert!(!scope.library.exists());
        }
        scope.library = scope.catalog.clone();
        assert!(matches!(
            AgentService::verify_desktop_training_master_scope(&scope),
            Err(IngestError::Feedback {
                code: "desktop_master_storage_missing",
                ..
            })
        ));
    }

    #[test]
    fn gui_master_preflight_is_read_only_and_confirmation_reads_actual_encoded_receipt() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let library = root.join("media");
        std::fs::create_dir(&library).unwrap();
        let catalog = root.join("catalog.sqlite3");
        let mut repo = SqliteCatalog::open(&catalog).unwrap();
        let collection_id = repo
            .add(
                CollectionKind::Character,
                &SourceTag {
                    provider: SourceProvider::Danbooru,
                    id: 23,
                    name: "fixture".to_string(),
                    category: 4,
                    post_count: 1,
                },
            )
            .unwrap()
            .record
            .id;
        drop(repo);
        let scope = DesktopLocalMasterScope {
            identity: CatalogObserver::file_identity(&catalog).unwrap(),
            catalog: catalog.clone(),
            project: root.clone(),
            library: library.clone(),
            collection_id,
            minimum_short_side: 1,
        };
        let source = root.join("input.png");
        let mut noise = 0x81024_u32;
        image::RgbImage::from_fn(2304, 2048, |_, _| {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let [r, g, b, _] = noise.to_le_bytes();
            image::Rgb([r, g, b])
        })
        .save(&source)
        .unwrap();
        let original = std::fs::read(&source).unwrap();
        let ctx = egui::Context::default();
        let mut dialog = Dialog {
            path: source.to_str().unwrap().to_owned(),
            ..Dialog::default()
        };
        fn wait(d: &mut Dialog) -> bool {
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            while d.pending.is_some() {
                if d.receive() {
                    return true;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "master fixture worker did not reply"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        }
        dialog.start(&ctx, scope.clone(), false);
        assert!(!wait(&mut dialog));
        assert!(dialog.error.is_none(), "{:?}", dialog.error);
        assert_eq!(dialog.preview.as_ref().unwrap()["can_import"], true);
        assert!(!library.join("originals").exists());
        dialog.start(&ctx, scope, true);
        assert!(wait(&mut dialog), "{:?}", dialog.error);
        let item = &dialog.receipt.as_ref().unwrap()["items"][0];
        let master: TrainingMaster =
            serde_json::from_value(item["training_master"].clone()).unwrap();
        assert_eq!(master.source_dimensions, [2304, 2048]);
        assert!(
            u64::from(master.master_dimensions[0]) * u64::from(master.master_dimensions[1])
                <= 2048_u64.pow(2)
        );
        assert!(master.master_bytes < master.source_bytes);
        assert_eq!(std::fs::read(&source).unwrap(), original);
        let repo = SqliteCatalog::connect_existing_metadata(&catalog, true).unwrap();
        let saved = repo
            .media_by_id(item["id"].as_i64().unwrap())
            .unwrap()
            .unwrap();
        let working = image::open(&saved.path).unwrap();
        assert_eq!(
            [working.width(), working.height()],
            master.master_dimensions
        );
        assert_eq!(saved.training_master, Some(master));
    }
}
