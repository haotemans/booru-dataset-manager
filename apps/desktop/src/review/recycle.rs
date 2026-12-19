//! Two-step desktop review. File hashing is off the render thread and limited
//! to one bounded batch. Only the second, explicit confirmation can write.
use crate::{
    app::{BdmApp, Dialog},
    theme::{DANGER, MUTED},
    widgets::icon_button,
};
use bdm_infrastructure::agent::{AgentService, CatalogObserver};
use eframe::egui::{self, vec2, RichText, Sense};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
};

#[derive(Clone, PartialEq)]
enum Action {
    Page(i64),
    Hold(Vec<(i64, String)>),
    Purge(Vec<(i64, String)>, bool),
    RestoreItem(i64),
    RestoreBatch(String),
}

struct Completed {
    action: Action,
    response: Value,
}
#[derive(Default)]
pub(crate) struct RecyclePanel {
    pub(crate) applied: bool,
    pending: Option<Receiver<Result<Completed, String>>>,
    preview: Option<Completed>,
    page: Value,
    error: Option<String>,
    selected: Option<crate::gallery::selection::MediaSelection>,
    skip: std::collections::BTreeSet<usize>,
}

impl RecyclePanel {
    pub(crate) fn busy(&self) -> bool {
        self.pending.is_some()
    }
}

fn run(service: &AgentService, action: Action, plan: Option<String>) -> Result<Completed, String> {
    let output=match &action {
        Action::Purge(items, bin)=>service.desktop_purge(items,*bin,plan.as_deref()).map_err(|e|format!("永久删除核验失败。{e}"))?,
        Action::Page(n) => service.execute("recycle",json!({"action":"list","after_id":n,"limit":24})),
        Action::Hold(items)=> match plan {
            None=>service.preview_desktop_recycle(items),
            Some(hash)=>service.desktop_recycle_review(items,Some(hash)),
        }.map_err(|e|format!("回收核验失败，请刷新后重新预检。{e}"))?,
        Action::RestoreItem(id)=>service.execute("recycle",json!({"action":"restore","actor":"desktop-human","media_ids":[id],"expected_plan_sha256":plan})),
        Action::RestoreBatch(batch)=>service.execute("recycle",json!({"action":"restore","actor":"desktop-human","batch_id":batch,"expected_plan_sha256":plan})),
    };
    if output.is_error {
        return Err("无法读取或恢复。请核对原件、标注、占用情况和批次，有变化请重新预检。".into());
    }
    Ok(Completed {
        action,
        response: output.metadata,
    })
}

impl BdmApp {
    fn start_recycle(&mut self, ctx: &egui::Context, action: Action, plan: Option<String>) {
        if self.demo || self.is_capture() || self.media_review.recycle.busy() {
            return;
        }
        if matches!(action, Action::Purge(..)) && crate::paths::viewing_received_catalog() {
            self.media_review.recycle.error = Some("接收的图库为只读。".into());
            return;
        }
        if let Err(e) = self.check_catalog_identity() {
            self.media_review.recycle.error = Some(e);
            return;
        }
        let panel = &mut self.media_review.recycle;
        let Some(path) = self.catalog.path.clone() else {
            panel.error = Some("本地数据库未打开。".into());
            return;
        };
        if self.catalog.error.is_some() {
            panel.error = Some("请先重新打开图库。".into());
            return;
        }
        let identity = CatalogObserver::file_identity(&path);
        let root = PathBuf::from(&self.prefs.root);
        let project = crate::paths::project_root();
        let ctx = ctx.clone();
        let (send, receive) = mpsc::sync_channel(1);
        panel.preview = None;
        panel.error = None;
        let worker = std::thread::Builder::new()
            .name("bdm-review-check".into())
            .spawn(move || {
                let result = (|| {
                    if identity.is_some() && identity != CatalogObserver::file_identity(&path) {
                        return Err("图库文件已替换，请重新打开。".to_string());
                    }
                    let service = AgentService::open(&path, &project, &root, plan.is_some())
                        .map_err(|_| "无法打开图库或图片目录，请先检查存储设置。")?;
                    run(&service, action, plan)
                })();
                let _ = send.send(result);
                ctx.request_repaint();
            });
        if worker.is_ok() {
            panel.pending = Some(receive);
        } else {
            panel.error = Some("无法启动文件校验。".into());
        }
    }

    fn poll_recycle(&mut self, ctx: &egui::Context) -> bool {
        let panel = &mut self.media_review.recycle;
        let Some(pending) = &panel.pending else {
            return false;
        };
        let reply = match pending.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("无法确认结果，请刷新回收站。".into()),
        };
        panel.pending = None;
        match reply {
            Err(e) => {
                panel.preview = None;
                panel.error = Some(e);
            }
            Ok(done) if matches!(done.action, Action::Page(_)) => panel.page = done.response,
            Ok(done)
                if matches!(done.action, Action::Purge(..)) && done.response["applied"] == true =>
            {
                let count = done.response["items"].as_array().map_or(0, Vec::len);
                let skipped = done.response["blocked"].as_array().map_or(0, Vec::len);
                let message = format!("已永久删除 {count} 张，执行时未完成 {skipped} 张。");
                panel.preview = Some(done);
                self.log("INFO", &message);
                self.notify(ctx, &message);
                if let Err(e) = self.sync_catalog(ctx) {
                    self.media_review.recycle.error = Some(format!("请重新打开图库。{e}"));
                }
            }
            Ok(done) if done.response["applied"] == true => {
                let held = matches!(done.action, Action::Hold(_));
                let count = done.response["items"].as_array().map_or(0, Vec::len);
                let label = if held {
                    "已移入回收站"
                } else {
                    "已恢复为待定"
                };
                let message = format!("{label} {count} 张，原件未改动。");
                self.log("INFO", &message);
                self.notify(ctx, &message);
                // Never consume an event cursor before the projection commits.
                if let Err(e) = self.sync_catalog(ctx) {
                    self.notify(ctx, &format!("{message} 同步失败：{e}"));
                }
                if !held && self.catalog.error.is_none() {
                    self.start_recycle(ctx, Action::Page(0), None);
                }
                return held;
            }
            Ok(done) => panel.preview = Some(done),
        }
        false
    }

    fn purge_dialog(&mut self, ui: &mut egui::Ui) -> Option<bool> {
        let done = self.media_review.recycle.preview.as_ref()?;
        let Action::Purge(scope, bin) = &done.action else {
            return None;
        };
        let bin = *bin;
        let applied = done.response["applied"] == true;
        let items = done.response["items"].as_array()?;
        let blocked = done.response["blocked"].as_array()?;
        let bytes: u64 = items
            .iter()
            .filter_map(|row| row["files"].as_object())
            .flat_map(|files| files.values())
            .filter_map(|entry| entry[0].as_u64())
            .sum();
        ui.set_max_width(490.0);
        if applied {
            ui.label(format!(
                "永久删除完成 {} 张 · 未完成或跳过 {} 张",
                items.len(),
                scope.len() - items.len()
            ));
        } else {
            ui.colored_label(DANGER,"永久删除不可撤销。受管图片、保留原图、预览和标注文件将从磁盘删除，所有集合都会失去这些图片。若其他图库共用此目录，请先取消并核对。");
            ui.label(format!(
                "将删除 {} 张 · 跳过 {} 张",
                items.len(),
                blocked.len()
            ));
        }
        ui.label(format!(
            "文件大小合计 {:.2} MiB，实际释放以磁盘为准。",
            bytes as f64 / 1048576.0
        ));
        egui::ScrollArea::vertical()
            .max_height(270.0)
            .show(ui, |ui| {
                for row in blocked {
                    ui.colored_label(
                        DANGER,
                        format!(
                            "#{} · {}",
                            row["media_id"],
                            row["message"].as_str().unwrap_or_default()
                        ),
                    );
                }
                for row in items {
                    let id = row["media_id"].as_u64().unwrap_or_default() as usize;
                    let name = if bin || applied {
                        format!("#{id}")
                    } else {
                        self.media_name(id)
                    };
                    ui.label(format!(
                        "{name} · {} 个集合{}",
                        row["collections"],
                        if row["keep"] == true {
                            " · 已通过"
                        } else {
                            ""
                        }
                    ));
                    ui.label(row["path"].as_str().unwrap_or_default());
                    if let Some(files) = row["files"].as_object() {
                        ui.small(files.keys().cloned().collect::<Vec<_>>().join("、"));
                    }
                    ui.separator();
                }
            });
        if let Some(reason) = &self.media_review.recycle.error {
            ui.colored_label(DANGER, reason);
        }
        if applied {
            if ui.button("完成").clicked() {
                self.media_review.recycle.applied = true;
                self.media_review.recycle.preview = None;
                if bin {
                    self.start_recycle(ui.ctx(), Action::Page(0), None);
                    return Some(false);
                }
                return Some(true);
            }
        } else if ui.button("取消永久删除").clicked() {
            self.media_review.recycle.preview = None;
        } else if !items.is_empty()
            && ui
                .add_enabled(
                    !self.ingest_active() && !self.workflow_active() && !self.image_editor.active(),
                    egui::Button::new(
                        RichText::new(format!("确认永久删除 · {} 张", items.len())).color(DANGER),
                    ),
                )
                .clicked()
        {
            let action = done.action.clone();
            if let Some(tokens) = done.response["plan_sha256"].as_str() {
                self.start_recycle(ui.ctx(), action, Some(tokens.to_owned()));
            }
        }
        Some(false)
    }

    pub(crate) fn review_gallery_selection(&mut self) {
        self.open_deletion_review(None);
        self.media_review.recycle.selected = Some(self.selected_media.clone());
    }
    fn hold_scope(&self) -> Option<Action> {
        let items = self
            .pending_deletion
            .iter()
            .filter(|id| {
                !self.media_review.recycle.skip.contains(id)
                    && self
                        .media_review
                        .recycle
                        .selected
                        .as_ref()
                        .is_none_or(|s| s.contains(*id))
            })
            .take(64)
            .map(|id| self.ingest.stored.get(id).map(|m| (m.id, m.sha256.clone())))
            .collect::<Option<Vec<_>>>()?;
        (!items.is_empty()).then_some(Action::Hold(items))
    }

    pub(super) fn hold_dialog(&mut self, ui: &mut egui::Ui, return_media: Option<usize>) -> bool {
        if self.poll_recycle(ui.ctx()) {
            self.media_review.recycle.applied = true;
            // Keep other proposals in the review queue, even in a batch >64.
            self.dialog = return_media
                .filter(|id| self.ingest.stored.contains_key(id))
                .map(Dialog::Media);
            return true;
        }
        if let Some(close) = self.purge_dialog(ui) {
            return close;
        }
        ui.label("移入回收站可恢复。永久删除会清除磁盘文件。");
        let busy = self.media_review.recycle.busy();
        let ids = self
            .pending_deletion
            .iter()
            .filter(|id| {
                !self.media_review.recycle.skip.contains(id)
                    && self
                        .media_review
                        .recycle
                        .selected
                        .as_ref()
                        .is_none_or(|s| s.contains(*id))
            })
            .copied()
            .take(64)
            .collect::<Vec<_>>();
        if let Err(error) = self.cache_rows(&ids) {
            self.media_review.recycle.error = Some(error);
        }
        let current = self.hold_scope();
        if self
            .media_review
            .recycle
            .preview
            .as_ref()
            .is_some_and(|p| Some(&p.action) != current.as_ref())
        {
            self.media_review.recycle.preview = None;
            self.media_review.recycle.error = Some("清单已变化，请重新预检。".into());
        }
        ui.label(
            RichText::new(format!(
                "本批 {} 张  /  待核对 {} 张 · 每批最多 64 张",
                ids.len(),
                self.media_review
                    .recycle
                    .selected
                    .as_ref()
                    .map_or(self.pending_deletion.len(), |s| s.len())
            ))
            .color(MUTED),
        );
        // Associate results by stable ID, never by position after filtering.
        let panel = &self.media_review.recycle;
        let mut ready = Vec::new();
        let mut problems = std::collections::BTreeMap::new();
        if let Some(done) = &panel.preview {
            if let Some(rows) = done.response["items"].as_array() {
                for item in rows {
                    if let (Some(id), Some(sha)) =
                        (item["media_id"].as_i64(), item["image_sha256"].as_str())
                    {
                        ready.push((id, sha.to_owned()));
                    }
                }
            }
            if let Some(rows) = done.response["blocked"].as_array() {
                for item in rows {
                    if let Some(id) = item["media_id"].as_u64() {
                        problems.insert(
                            id as usize,
                            format!(
                                "{} [{}]",
                                item["message"].as_str().unwrap_or("请核对图片"),
                                item["code"].as_str().unwrap_or("unknown")
                            ),
                        );
                    }
                }
            }
            ui.label(format!(
                "可回收 {} 张，跳过 {} 张。未通过项保留原状。",
                ready.len(),
                problems.len()
            ));
        }
        egui::ScrollArea::vertical()
            .max_height(270.0)
            .show(ui, |ui| {
                for id in &ids {
                    ui.push_id(id, |ui| {
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(vec2(66.0, 48.0), Sense::hover());
                            self.paint_media(ui, rect, *id);
                            ui.vertical(|ui| {
                                ui.set_max_width(288.0);
                                ui.add(egui::Label::new(self.media_name(*id)).truncate());
                                if let Some(problem) = problems.get(id) {
                                    ui.colored_label(DANGER, problem);
                                } else if self.media_review.recycle.preview.is_some() {
                                    ui.colored_label(MUTED, "可回收");
                                }
                            });
                            if ui
                                .add_enabled_ui(!busy, |ui| {
                                    icon_button(ui, "close", "跳过此项，不改审核结论", false)
                                })
                                .inner
                                .clicked()
                            {
                                self.media_review.recycle.skip.insert(*id);
                                self.media_review.recycle.preview = None;
                            }
                        })
                    });
                }
            });
        if let Some(error) = &self.media_review.recycle.error {
            ui.colored_label(DANGER, error);
        }
        ui.horizontal(|ui| {
            if ui.add_enabled(!busy, egui::Button::new("取消")).clicked() {
                self.cancel_deletion(return_media);
                return true;
            }
            if busy {
                ui.label("正在核验原件与标注…");
                return false;
            }
            if ui.button("重选本批").clicked() {
                self.media_review.recycle.skip.clear();
                self.media_review.recycle.preview = None;
                self.media_review.recycle.error = None;
                return false;
            }
            let plan = self
                .media_review
                .recycle
                .preview
                .as_ref()
                .and_then(|p| p.response["plan_sha256"].as_str())
                .filter(|_| !ready.is_empty())
                .map(str::to_string);
            let blocked =
                self.ingest_active() || self.workflow_active() || self.image_editor.active();
            let label = if plan.is_some() {
                format!("确认移入回收站 · {} 张", ready.len())
            } else {
                "预检本批".to_string()
            };
            if ui
                .add_enabled(!blocked && current.is_some(), egui::Button::new(label))
                .on_disabled_hover_text("请等待任务结束，并选择需要审核的图片。")
                .clicked()
            {
                if let Some(action) = current.clone() {
                    let action = if plan.is_some() {
                        Action::Hold(ready)
                    } else {
                        action
                    };
                    self.start_recycle(ui.ctx(), action, plan);
                }
            }
            if ui
                .add_enabled(
                    !blocked && current.is_some() && !self.media_review.recycle.busy(),
                    egui::Button::new(RichText::new("永久删除…").color(DANGER)),
                )
                .clicked()
            {
                if let Some(Action::Hold(images)) = current {
                    self.start_recycle(ui.ctx(), Action::Purge(images, false), None);
                }
            }
            false
        })
        .inner
    }

    pub(crate) fn open_recycle(&mut self, ctx: &egui::Context) {
        if self.demo || self.is_capture() || self.media_review.recycle.busy() {
            return;
        }
        self.dialog = Some(Dialog::Recycle);
        self.media_review.recycle = Default::default();
        self.start_recycle(ctx, Action::Page(0), None);
    }

    pub(crate) fn recycle_dialog(&mut self, ui: &mut egui::Ui) -> bool {
        self.poll_recycle(ui.ctx());
        if let Some(close) = self.purge_dialog(ui) {
            return close;
        }
        let panel = &mut self.media_review.recycle;
        if let Some(error) = &panel.error {
            ui.colored_label(DANGER, error);
        }
        if panel.busy() {
            ui.label("正在核验回收记录…");
            return false;
        }
        let mut next = None;
        if let Some(done) = &panel.preview {
            let items = done.response["items"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let Some(plan) = done.response["plan_sha256"].as_str() else {
                return false;
            };
            ui.label(format!("已核验 {} 张，确认恢复？", items.len()));
            egui::ScrollArea::vertical()
                .max_height(250.0)
                .show(ui, |ui| {
                    for item in items {
                        ui.label(format!(
                            "#{} · {}",
                            item["media_id"],
                            item["reason"].as_str().unwrap_or_default()
                        ));
                    }
                });
            let confirm = ui.button("确认恢复").clicked();
            if confirm {
                next = Some((done.action.clone(), Some(plan.to_string())));
            } else if ui.button("返回清单").clicked() {
                panel.preview = None;
            }
        } else {
            let items = panel.page["items"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            if items.is_empty() && panel.error.is_none() {
                crate::widgets::empty(ui, "回收站为空", "", "trash");
            }
            egui::ScrollArea::vertical()
                .max_height(300.0)
                .show(ui, |ui| {
                    for item in items {
                        let Some(id) = item["media_id"].as_i64() else {
                            continue;
                        };
                        let batch = item["recycle"]["batch_id"].as_str().unwrap_or_default();
                        ui.push_id(id, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(format!(
                                    "#{id} · {}",
                                    item["model"].as_str().unwrap_or("人工审核")
                                ));
                                if ui
                                    .button("恢复此项")
                                    .on_hover_text("恢复后为待定，不自动进入训练集")
                                    .clicked()
                                {
                                    next = Some((Action::RestoreItem(id), None));
                                }
                                if ui
                                    .button(RichText::new("永久删除…").color(DANGER))
                                    .clicked()
                                {
                                    if let Some(sha) = item["image_sha256"].as_str() {
                                        next = Some((
                                            Action::Purge(vec![(id, sha.to_owned())], true),
                                            None,
                                        ));
                                    }
                                }
                                if ui.button("恢复整批").on_hover_text(batch).clicked() {
                                    next = Some((Action::RestoreBatch(batch.to_string()), None));
                                }
                            });
                            let reason = item["reason"].as_str().unwrap_or_default();
                            ui.add(
                                egui::Label::new(RichText::new(reason).small().color(MUTED))
                                    .truncate(),
                            )
                            .on_hover_text(reason);
                            ui.separator();
                        });
                    }
                });
            ui.horizontal(|ui| {
                if (!items.is_empty() || panel.error.is_some())
                    && ui.button("刷新 / 首页").clicked()
                {
                    next = Some((Action::Page(0), None));
                }
                if !items.is_empty()
                    && ui
                        .button(RichText::new("永久删除本页…").color(DANGER))
                        .clicked()
                {
                    let scope = items
                        .iter()
                        .filter_map(|item| {
                            Some((
                                item["media_id"].as_i64()?,
                                item["image_sha256"].as_str()?.to_owned(),
                            ))
                        })
                        .collect();
                    next = Some((Action::Purge(scope, true), None));
                }
                if let Some(id) = panel.page["next_after_id"].as_i64() {
                    if ui.button("下一页").clicked() {
                        next = Some((Action::Page(id), None));
                    }
                }
            });
        }
        if let Some((action, plan)) = next {
            self.start_recycle(ui.ctx(), action, plan);
        }
        false
    }
}
