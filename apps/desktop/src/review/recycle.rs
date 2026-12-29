//! Desktop review of the deletion queue and of the recycle bin. The dialog
//! checks its whole list by itself, one bounded batch at a time off the render
//! thread. Only an explicit click can write, and it repeats the checked plan.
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
    Reviewed(Vec<(i64, String)>),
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
    pub(crate) reviewed: bool,
    pending: Option<Receiver<Result<Completed, String>>>,
    preview: Option<Completed>,
    page: Value,
    error: Option<String>,
    selected: Option<crate::gallery::selection::MediaSelection>,
    skip: std::collections::BTreeSet<usize>,
    /// The list the open dialog shows and checks, in queue order.
    scope: Vec<(i64, String)>,
    /// Requests waiting for the worker, oldest first, each with the plan it echoes.
    todo: std::collections::VecDeque<(Action, Option<String>)>,
    /// Checked batches. A commit repeats the plan of exactly the images it names.
    plans: Vec<Completed>,
    /// The request in flight, to tell its reply a check from a commit.
    inflight: Option<(Action, Option<String>)>,
    /// A reply is coming for a list that no longer matches the dialog.
    stale: bool,
    /// The list changed; build its checks again.
    restart: bool,
    /// A click is being written, batch by batch.
    committing: bool,
    /// Images held by a running task are checked again once the tasks end.
    wait_tasks: bool,
    tasks_seen: bool,
    retries: u8,
    retry_at: Option<std::time::Instant>,
    /// Images written by the commit in progress, for one message at the end.
    moved: usize,
    note: Option<String>,
}

impl RecyclePanel {
    pub(crate) fn busy(&self) -> bool {
        self.pending.is_some()
    }
    /// The open list is still being checked, or about to be checked again.
    pub(crate) fn checking(&self) -> bool {
        self.pending.is_some()
            || !self.todo.is_empty()
            || self.stale
            || self.restart
            || self.retry_at.is_some()
    }
}

fn run(service: &AgentService, action: Action, plan: Option<String>) -> Result<Completed, String> {
    let output=match &action {
        Action::Reviewed(items)=>service.desktop_purge_reviewed(items,plan.as_deref()).map_err(|e|format!("永久删除核验失败。{e}"))?,
        Action::Purge(items, bin)=>service.desktop_purge(items,*bin,plan.as_deref()).map_err(|e|format!("永久删除核验失败。{e}"))?,
        Action::Page(n) => service.execute("recycle",json!({"action":"list","after_id":n,"limit":24})),
        Action::Hold(items)=> match plan {
            None=>service.preview_desktop_recycle(items),
            Some(hash)=>service.desktop_recycle_review(items,Some(hash)),
        }.map_err(|e|format!("回收核验失败。{e}"))?,
        Action::RestoreItem(id)=>service.execute("recycle",json!({"action":"restore","actor":"desktop-human","media_ids":[id],"expected_plan_sha256":plan})),
        Action::RestoreBatch(batch)=>service.execute("recycle",json!({"action":"restore","actor":"desktop-human","batch_id":batch,"expected_plan_sha256":plan})),
    };
    if output.is_error {
        return Err("无法读取或恢复，请稍后重试。".into());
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
        if matches!(action, Action::Purge(..) | Action::Reviewed(_))
            && crate::paths::viewing_received_catalog()
        {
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
        let request = action.clone();
        let was_plan = plan.clone();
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
            panel.inflight = Some((request, was_plan));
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
        let (action, plan) = panel.inflight.take().unwrap_or((Action::Page(0), None));
        let commit = plan.is_some() && matches!(action, Action::Hold(_));
        let check = plan.is_none() && matches!(action, Action::Hold(_));
        if panel.stale {
            // The list changed under this request; its result describes nothing
            // on screen. A batch it wrote is still real, so show the catalog.
            panel.stale = false;
            panel.restart = true;
            if commit {
                let _ = self.sync_catalog_all(ctx);
            }
            return false;
        }
        match reply {
            Err(e) => {
                panel.preview = None;
                panel.error = Some(e);
                if commit {
                    // Something changed under the plan. Show the list as it is now
                    // and let the person decide again.
                    panel.committing = false;
                    panel.plans.clear();
                    panel.todo.clear();
                    panel.error = None;
                    panel.note = Some("清单有更新，已重新检查。".into());
                    panel.restart = true;
                } else if check {
                    panel.plans.clear();
                    panel.todo.clear();
                    panel.retries += 1;
                    if panel.retries <= 3 {
                        // A busy catalog usually clears on its own.
                        panel.error = None;
                        let wait = std::time::Duration::from_secs(2);
                        panel.retry_at = Some(std::time::Instant::now() + wait);
                    }
                }
            }
            Ok(done) if matches!(done.action, Action::Page(_)) => panel.page = done.response,
            Ok(done)
                if matches!(done.action, Action::Purge(..) | Action::Reviewed(_))
                    && done.response["applied"] == true =>
            {
                let count = done.response["items"].as_array().map_or(0, Vec::len);
                let skipped = done.response["blocked"].as_array().map_or(0, Vec::len);
                let message = format!("已永久删除 {count} 张，执行时未完成 {skipped} 张。");
                panel.preview = Some(done);
                self.log("INFO", &message);
                self.notify(ctx, &message);
                if let Err(e) = self.sync_catalog_all(ctx) {
                    self.media_review.recycle.error = Some(format!("请重新打开图库。{e}"));
                }
            }
            Ok(done) if check => {
                // One checked batch of the open list.
                if let Some(rows) = done.response["blocked"].as_array() {
                    panel.wait_tasks |= rows.iter().any(|row| row["code"] == "media_leased");
                }
                panel.plans.push(done);
                if let Some((next, plan)) = panel.todo.pop_front() {
                    self.start_recycle(ctx, next, plan);
                }
            }
            Ok(done) if done.response["applied"] == true => {
                let held = matches!(done.action, Action::Hold(_));
                if held {
                    panel.moved += done.response["items"].as_array().map_or(0, Vec::len);
                    if let Some((next, plan)) = panel.todo.pop_front() {
                        self.start_recycle(ctx, next, plan);
                        return false;
                    }
                    panel.committing = false;
                }
                let count = if held {
                    panel.moved
                } else {
                    done.response["items"].as_array().map_or(0, Vec::len)
                };
                let label = if held {
                    "已移入回收站"
                } else {
                    "已恢复为待定"
                };
                let message = format!("{label} {count} 张，原件未改动。");
                self.log("INFO", &message);
                self.notify(ctx, &message);
                // Never consume an event cursor before the projection commits.
                if let Err(e) = self.sync_catalog_all(ctx) {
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
        let (scope, bin, reviewed) = match &done.action {
            Action::Purge(scope, bin) => (scope, *bin, false),
            Action::Reviewed(scope) => (scope, false, true),
            _ => return None,
        };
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
            if reviewed {
                ui.weak("仅处理本批已标记的图片。删除后自动跳过相同来源和相同文件。");
            }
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
                    if reviewed {
                        continue;
                    }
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
            if reviewed {
                return Some(true);
            }
        } else if reviewed
            && scope.iter().any(|(id, _)| {
                !self.can_display(*id as usize) || !self.agent_sync.is_agent_rejection(*id as usize)
            })
        {
            ui.colored_label(DANGER, "本批审核状态或显示范围已变化，请关闭后重新核对。");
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

    pub(crate) fn review_visible_rejections(&mut self) {
        let mut selection = crate::gallery::selection::MediaSelection::default();
        if let Some(ids) = self.installed_gallery_ids() {
            selection.extend(
                ids.iter()
                    .copied()
                    .filter(|id| self.pending_deletion.contains(id)),
            );
        }
        if selection.is_empty() {
            return;
        }
        self.open_deletion_review(None);
        self.media_review.recycle.selected = Some(selection);
    }

    pub(crate) fn review_gallery_selection(&mut self) {
        self.open_deletion_review(None);
        self.media_review.recycle.selected = Some(self.selected_media.clone());
    }
    /// The queue entries the open dialog may act on: not skipped and inside
    /// the gallery selection it was opened from.
    fn hold_scope(&self) -> Vec<usize> {
        let queue = self
            .pending_deletion
            .iter()
            .filter(|id| {
                self.can_display(**id)
                    && (!self.media_review.recycle.reviewed
                        || self.agent_sync.is_agent_rejection(**id))
                    && !self.media_review.recycle.skip.contains(id)
                    && self
                        .media_review
                        .recycle
                        .selected
                        .as_ref()
                        .is_none_or(|s| s.contains(id))
            })
            .copied()
            .collect::<Vec<_>>();
        queue
    }

    /// Approval is the one conclusion a batch never touches.
    fn is_approved(&self, id: usize) -> bool {
        self.ingest.stored.get(&id).is_some_and(|m| m.keep)
    }

    /// Check the whole list in bounded batches, oldest first.
    fn check_hold(&mut self, ctx: &egui::Context) {
        let scope = self.media_review.recycle.scope.clone();
        let mut todo = std::collections::VecDeque::new();
        for chunk in scope.chunks(64) {
            todo.push_back((Action::Hold(chunk.to_vec()), None));
        }
        let first = todo.pop_front();
        let panel = &mut self.media_review.recycle;
        panel.plans.clear();
        panel.stale = false;
        panel.restart = false;
        panel.committing = false;
        panel.wait_tasks = false;
        panel.tasks_seen = false;
        panel.todo = todo;
        if let Some((action, plan)) = first {
            self.start_recycle(ctx, action, plan);
        }
    }

    /// Move every checked image. Each batch repeats the plan the person saw.
    fn commit_hold(&mut self, ctx: &egui::Context) {
        let panel = &mut self.media_review.recycle;
        let mut todo = std::collections::VecDeque::new();
        for plan in panel.plans.drain(..) {
            let items = plan.response["items"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let mut ready = Vec::new();
            for item in items {
                if let (Some(id), Some(sha)) =
                    (item["media_id"].as_i64(), item["image_sha256"].as_str())
                {
                    ready.push((id, sha.to_owned()));
                }
            }
            if ready.is_empty() {
                continue;
            }
            if let Some(hash) = plan.response["plan_sha256"].as_str() {
                todo.push_back((Action::Hold(ready), Some(hash.to_owned())));
            }
        }
        panel.plans.clear();
        panel.note = None;
        let first = todo.pop_front();
        panel.todo = todo;
        if let Some((action, plan)) = first {
            panel.committing = true;
            self.start_recycle(ctx, action, plan);
        }
    }

    pub(super) fn hold_dialog(&mut self, ui: &mut egui::Ui, return_media: Option<usize>) -> bool {
        if self.poll_recycle(ui.ctx()) {
            // Approved images were only counted. Their proposal ends with this batch.
            let stored = &self.ingest.stored;
            self.pending_deletion
                .retain(|id| !stored.get(id).is_some_and(|m| m.keep));
            self.media_review.recycle.applied = true;
            self.dialog = return_media
                .filter(|id| self.ingest.stored.contains_key(id))
                .map(Dialog::Media);
            return true;
        }
        if let Some(close) = self.purge_dialog(ui) {
            if close {
                let stored = &self.ingest.stored;
                self.pending_deletion
                    .retain(|id| !stored.get(id).is_some_and(|m| m.keep));
            }
            return close;
        }
        if self.media_review.recycle.reviewed {
            if self.media_review.recycle.busy() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("正在核验本批文件和审核状态…");
                });
                return false;
            }
            if let Some(error) = &self.media_review.recycle.error {
                ui.colored_label(DANGER, error);
                return ui.button("返回图库").clicked();
            }
            let mut queue = self.hold_scope();
            if return_media.is_some() && !self.review_order.is_empty() {
                let set = self
                    .review_order
                    .iter()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>();
                queue.retain(|id| set.contains(id));
            }
            if queue.is_empty() {
                ui.weak("本批没有可处理的待删除图片。");
                return ui.button("返回图库").clicked();
            }
            if let Err(e) = self.cache_rows(&queue) {
                self.media_review.recycle.error = Some(e);
                return false;
            }
            let images: Vec<_> = queue
                .iter()
                .filter_map(|id| self.ingest.stored.get(id).map(|m| (m.id, m.sha256.clone())))
                .collect();
            if images.len() != queue.len() {
                self.media_review.recycle.error = Some("图片已变化，请关闭后重新核对。".into());
                return false;
            }
            self.start_recycle(ui.ctx(), Action::Reviewed(images), None);
            return false;
        }
        let queue = self.hold_scope();
        if let Err(error) = self.cache_rows(&queue) {
            self.media_review.recycle.error = Some(error);
        }
        let approved = queue.iter().filter(|id| self.is_approved(**id)).count();
        let images: Vec<(i64, String)> = queue
            .iter()
            .filter(|id| !self.is_approved(**id))
            .filter_map(|id| self.ingest.stored.get(id).map(|m| (m.id, m.sha256.clone())))
            .collect();
        let tasks = self.ingest_active() || self.workflow_active() || self.image_editor.active();
        let restart = {
            let panel = &mut self.media_review.recycle;
            panel.tasks_seen |= tasks;
            if panel
                .retry_at
                .is_some_and(|at| std::time::Instant::now() >= at)
            {
                panel.retry_at = None;
                panel.restart = true;
            }
            if panel.wait_tasks && panel.tasks_seen && !tasks && !panel.busy() {
                panel.restart = true;
            }
            if images != panel.scope {
                // A commit in progress keeps its remaining batches; the list
                // only shrinks by what that commit has already written.
                if !panel.committing {
                    panel.plans.clear();
                    panel.todo.clear();
                    panel.retry_at = None;
                    panel.retries = 0;
                    panel.restart = true;
                }
                panel.scope = images.clone();
            }
            if panel.restart {
                panel.stale = panel.busy();
            }
            panel.restart && !panel.busy()
        };
        if restart {
            self.check_hold(ui.ctx());
        }
        if approved > 0 {
            ui.label(RichText::new(format!("另有 {approved} 张已通过，未改动。")).color(MUTED));
        }
        let panel = &self.media_review.recycle;
        // Associate results by stable ID, never by position after filtering.
        let mut ready = 0;
        let mut checked = 0;
        let mut problems = std::collections::BTreeMap::new();
        for plan in &panel.plans {
            if let Action::Hold(batch) = &plan.action {
                checked += batch.len();
            }
            if let Some(rows) = plan.response["items"].as_array() {
                ready += rows.len();
            }
            if let Some(rows) = plan.response["blocked"].as_array() {
                for row in rows {
                    if let (Some(id), Some(message)) =
                        (row["media_id"].as_u64(), row["message"].as_str())
                    {
                        problems.insert(id as usize, message.to_owned());
                    }
                }
            }
        }
        if !problems.is_empty() {
            ui.colored_label(DANGER, format!("{} 张暂不能移入。", problems.len()));
        }
        let committing = panel.committing;
        let checking = !committing && panel.checking();
        let purging = matches!(panel.inflight, Some((Action::Purge(..), _)));
        let skipped = !panel.skip.is_empty();
        let count = images.len();
        egui::ScrollArea::vertical().max_height(270.0).show_rows(
            ui,
            48.0,
            images.len(),
            |ui, range| {
                for (id, _) in &images[range] {
                    let id = *id as usize;
                    ui.push_id(id, |ui| {
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(vec2(66.0, 48.0), Sense::hover());
                            self.paint_media(ui, rect, id);
                            ui.vertical(|ui| {
                                ui.set_max_width(288.0);
                                ui.add(egui::Label::new(self.media_name(id)).truncate());
                                if let Some(problem) = problems.get(&id) {
                                    ui.colored_label(DANGER, problem);
                                }
                            });
                            if ui
                                .add_enabled_ui(!committing, |ui| {
                                    icon_button(ui, "close", "跳过此项，不改审核结论", false)
                                })
                                .inner
                                .clicked()
                            {
                                self.media_review.recycle.skip.insert(id);
                            }
                        });
                    });
                }
            },
        );
        if let Some(error) = &self.media_review.recycle.error {
            ui.colored_label(DANGER, error);
        }
        if let Some(note) = &self.media_review.recycle.note {
            ui.label(RichText::new(note).color(MUTED));
        }
        let mut cancel = false;
        let mut reselect = false;
        ui.horizontal(|ui| {
            let leave = ui.add_enabled(!committing, egui::Button::new("取消"));
            cancel = leave.clicked();
            if skipped {
                let again = ui.add_enabled(!committing, egui::Button::new("重选"));
                reselect = again.clicked();
            }
            let settle = !committing && !checking;
            let main = if committing {
                "正在移入…".to_owned()
            } else if purging {
                "正在核验文件…".to_owned()
            } else if checking {
                format!("正在检查 {checked}/{count}")
            } else if ready == 0 {
                "没有可移入的图片".to_owned()
            } else {
                format!("移入回收站 · {ready} 张")
            };
            let mut moved = false;
            let mut purge = false;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut button =
                    ui.add_enabled(settle && ready > 0 && !tasks, egui::Button::new(main));
                if settle && tasks {
                    button = button.on_disabled_hover_text("任务进行中，结束后会自动重新检查。");
                }
                moved = button.clicked();
                purge = ui
                    .add_enabled(
                        settle && !tasks && count > 0,
                        egui::Button::new(RichText::new("永久删除…").color(DANGER)),
                    )
                    .clicked();
            });
            if moved {
                self.commit_hold(ui.ctx());
            }
            if purge {
                self.start_recycle(ui.ctx(), Action::Purge(images.clone(), false), None);
            }
        });
        if cancel {
            self.cancel_deletion(return_media);
            return true;
        }
        if reselect {
            self.media_review.recycle.skip.clear();
        }
        false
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
