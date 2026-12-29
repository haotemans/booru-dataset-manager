use crate::{app::BdmApp, theme::*, widgets::*};
use bdm_infrastructure::{
    agent::{
        jobs,
        monitor::{self, Batch, Item, Snapshot},
        AgentService,
    },
    catalog::SqliteCatalog,
};
use eframe::egui::{self, vec2};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

mod center;
mod delegation;
mod detail;
mod gallery_handoff;
mod history;
pub(crate) mod limits;
mod recipe;
mod records;
pub(crate) mod subscriptions;

pub(crate) use center::{task_name, TaskIndex};

const PAGE_SIZE: usize = 24;

pub(crate) struct ReviewHistory {
    media: usize,
    page: detail::Page,
}

impl ReviewHistory {
    pub(crate) fn open(app: &BdmApp, ctx: &egui::Context, media: usize) -> Option<Self> {
        let binding = recipe::CatalogBinding::capture(app.catalog.path.as_deref()?)?;
        let scope = detail::Scope::new(app, 0, &binding)?;
        Some(Self {
            media,
            page: history::Pane::open(scope, Some(media as i64), None, ctx),
        })
    }
    pub(crate) fn show(&mut self, app: &mut BdmApp, ctx: &egui::Context, id: usize) -> bool {
        if id != self.media || !app.can_display(id) {
            return false;
        }
        let screen = crate::window_chrome::content_rect(ctx);
        let mut open = true;
        egui::Window::new("单图标注历史")
            .id(egui::Id::new("review_history"))
            .title_bar(false)
            .movable(false)
            .resizable(false)
            .fixed_pos(screen.min)
            .fixed_size((screen.size() - vec2(40.0, 32.0)).max(vec2(120.0, 120.0)))
            .frame(egui::Frame::none().fill(BG).inner_margin(vec2(20.0, 16.0)))
            .show(ctx, |ui| {
                open = !self.page.show(app, ui);
            });
        open
    }
}

type BoardRead = Result<(Snapshot, Option<recipe::CatalogBinding>), String>;

#[derive(Default)]
pub(crate) struct Board {
    return_to_list: bool,
    open_issues: bool,
    detail: Option<detail::Page>,
    open_ledger: bool,
    records: records::Records,
    data: Snapshot,
    data_catalog: Option<recipe::CatalogBinding>,
    subscriptions: Option<subscriptions::Panel>,
    recipe: Option<recipe::Panel>,
    gallery_handoff: Option<gallery_handoff::Panel>,
    pinned: Option<i64>,
    pending: Option<Receiver<BoardRead>>,
    last: Option<Instant>,
    error: Option<String>,
    control_error: Option<String>,
    filter: usize,
    reason: Option<String>,
    page: usize,
    manual: Option<ManualReview>,
    manual_status: Option<String>,
}

struct ManualReview {
    batch_key: i64,
    job_id: i64,
    invalidated: bool,
    service: AgentService,
    lease: serde_json::Value,
    image: egui::TextureHandle,
    score: String,
    minimum: Option<f64>,
    google_score: Option<f64>,
    style: String,
    verified: bool,
}

impl Drop for ManualReview {
    fn drop(&mut self) {
        let _ = self.service.execute("work_release", self.lease.clone());
    }
}

fn reply_error(reply: &bdm_infrastructure::agent::ServiceReply) -> String {
    reply.metadata["message"]
        .as_str()
        .or_else(|| reply.metadata["error"].as_str())
        .unwrap_or("未能提交，请刷新当前任务。")
        .to_owned()
}

fn manual_visible(app: &BdmApp, lease: &serde_json::Value) -> bool {
    if !app.sfw {
        return true;
    }
    let Some(id) = lease["media_id"].as_u64().map(|v| v as usize) else {
        return false;
    };
    app.can_display(id)
        && app.ingest.dashboard.index.data.get(id).is_some_and(|p| {
            lease["expected_sha256"]
                .as_str()
                .and_then(|s| s.get(..16))
                .and_then(|s| u64::from_str_radix(s, 16).ok())
                == Some(p.stamp)
        })
}

fn open_manual(
    app: &BdmApp,
    ctx: &egui::Context,
    batch_key: i64,
    job_id: i64,
) -> Result<ManualReview, String> {
    let path = app.catalog.path.as_deref().ok_or("未打开图库")?;
    let service = AgentService::open(
        path,
        &crate::paths::project_root(),
        &PathBuf::from(&app.prefs.root),
        true,
    )
    .map_err(|error| error.to_string())?;
    let claimed = service.claim_human(job_id);
    if claimed.is_error {
        return Err(reply_error(&claimed));
    }
    let lease = claimed.metadata["items"]
        .get(0)
        .cloned()
        .ok_or("没有可领取的初审或裁后复查；可以交回 Agent 继续裁剪或标注。")?;
    let prepared = (|| {
        if !manual_visible(app, &lease) {
            return Err("当前显示范围不含这张图，已归还审核任务。".into());
        }
        let view = service.execute("work_view", lease.clone());
        if view.is_error {
            return Err(reply_error(&view));
        }
        let bytes = view.image.ok_or("无法读取待确认图像")?;
        let image = image::load_from_memory_with_format(&bytes.bytes, image::ImageFormat::Png)
            .map_err(|_| "无法解码待确认图像")?
            .to_rgba8();
        let color = egui::ColorImage::from_rgba_unmultiplied(
            [image.width() as usize, image.height() as usize],
            image.as_raw(),
        );
        Ok::<_, String>((
            crate::textures::load(ctx, "BDM 人工初审", color, egui::TextureOptions::LINEAR),
            view.metadata["illustration_filter"]["minimum"].as_f64(),
            view.metadata["illustration_filter"]["screened_score"].as_f64(),
        ))
    })();
    let (image, minimum, google_score) = match prepared {
        Ok(data) => data,
        Err(error) => {
            let _ = service.execute("work_release", lease);
            return Err(error);
        }
    };
    Ok(ManualReview {
        batch_key,
        job_id,
        invalidated: false,
        service,
        lease,
        image,
        score: String::new(),
        minimum,
        google_score,
        style: String::new(),
        verified: false,
    })
}

impl ManualReview {
    // A later resume or a replacement worker cannot revive this editor's lease.
    // The service still verifies the exact generation and token on every write.
    fn observe(&mut self, data: &Snapshot) {
        self.invalidated |= !(data.human_turn
            && data.selected == Some(self.batch_key)
            && data.batches.iter().any(|b| {
                b.key == self.batch_key && b.job == Some(self.job_id) && b.state == "running"
            })
            && data.items.iter().any(|i| {
                i.active
                    && !i.changed
                    && i.work_id
                        .is_some_and(|id| self.lease["work_id"].as_i64() == Some(id))
                    && i.generation
                        .is_some_and(|n| self.lease["generation"].as_i64() == Some(n))
                    && self.lease["media_id"].as_u64() == Some(i.id as u64)
                    && self.lease["stage"] == i.stage
            }));
    }

    fn submit(&self) -> Result<(), String> {
        if self.invalidated {
            return Err("审核已失效，请归还后重新领取。".into());
        }
        if !self.verified {
            return Err("请先确认当前画面符合本批要求。".into());
        }
        let aesthetic = if self.minimum.is_some() {
            let value = self
                .score
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|score| (self.minimum.unwrap_or(0.0)..=10.0).contains(score))
                .ok_or("请填写达到本批阈值的人工美学分；未达到时不要通过。")?;
            Some(value)
        } else {
            None
        };
        let mut input = self.lease.clone();
        input["request_id"] = serde_json::json!(format!(
            "desktop-handoff-{}-{}",
            input["work_id"], input["generation"]
        ));
        input["payload"] = serde_json::json!({
            "decision":"keep","reason":"用户确认当前画面无需再裁剪且无需要标框的字样或装饰",
            "model":"human","style":self.style.trim(),"aesthetic":aesthetic,"retained_elements":[]
        });
        if aesthetic.is_some() {
            input["payload"]["screening"] = serde_json::json!("pass");
        }
        if self.lease["stage"] == "final" {
            input["payload"]["crop_outcome"] = serde_json::json!("applied");
        }
        let reply = self.service.execute("work_assess", input);
        if reply.is_error || reply.metadata["next_stage"] != "annotation" {
            return Err(reply_error(&reply));
        }
        Ok(())
    }

    fn ui(&mut self, ui: &mut egui::Ui) -> (bool, bool) {
        let stage = if self.lease["stage"] == "final" {
            "裁后复查"
        } else {
            "初审"
        };
        ui.label(format!(
            "任务 #{} · {stage} · 图 #{}",
            self.job_id, self.lease["media_id"]
        ));
        if self.invalidated {
            ui.colored_label(AMBER, "审核已失效，草稿未保存。请归还后重新领取。");
        }
        let size = self.image.size_vec2();
        let scale = (ui.available_width() / size.x).min(420.0 / size.y).min(1.0);
        ui.image((self.image.id(), size * scale));
        if let Some(score) = self.google_score {
            ui.label(format!("Google 预筛参考：{score:.1} / 10"));
        }
        if let Some(minimum) = self.minimum {
            ui.add(
                egui::TextEdit::singleline(&mut self.score)
                    .hint_text(format!("人工美学分（至少 {minimum:.1}）")),
            );
        }
        ui.add(egui::TextEdit::singleline(&mut self.style).hint_text("画面风格（可选）"));
        ui.checkbox(
            &mut self.verified,
            "符合本批要求，无需裁剪，也没有要标框的元素",
        );
        ui.horizontal(|ui| {
            (
                ui.add_enabled(
                    self.verified && !self.invalidated,
                    egui::Button::new("保存审核 · 转入待标注"),
                )
                .clicked(),
                ui.button("归还，不保存").clicked(),
            )
        })
        .inner
    }
}

fn label(stage: &str) -> &str {
    match stage {
        "queued" | "running" | "paused" | "pausing" | "prepare" | "screen" | "empty" | "failed"
        | "recovery_required" | "completed" | "cancelled" => task_label(stage),
        "waiting" => "等待检查",
        "held" => "筛选拦截",
        "passed" => "预检通过",
        "triage" => "视觉初审",
        "crop" => "裁剪预览",
        "final" => "裁后复查",
        "annotation" => "联合标注",
        "review" => "待人工审核",
        // An individual image can be deliberately deferred, unlike a failed download.
        "deferred" => "已延后",
        "local" | "local_running" => "本地预检",
        "short_side" => "短边不足",
        "low_contrast" => "低对比度",
        "pending_duplicate" => "重复待确认",
        "pending_deletion" => "待删除",
        "upload_limit" => "上传额度用完",
        "existing_annotation" => "已有标注",
        "missing_changed_or_outside_library" => "源文件异常",
        "dimensions_changed" | "changed" => "图像已变更",
        "decode_failed" => "解码失败",
        "curate" => "筛选与标注",
        "annotate" => "独立标注",
        "bucket" => "分桶",
        "export" => "导出",
        _ => stage,
    }
}

fn name(batch: &Batch) -> String {
    if batch.key > 0 {
        format!("#{}  {}", batch.key, batch.label)
    } else {
        format!("任务 #{}  {}", -batch.key, label(&batch.label))
    }
}

// A pipeline key is its download ID. Standalone jobs share the "curate"
// phase in the monitor, but their label is the actual operation.
fn curation_job(batch: &Batch) -> Option<i64> {
    if batch.key > 0 || batch.label == "curate" {
        batch.job
    } else {
        None
    }
}

fn reason_key(item: &Item) -> &str {
    if item.changed {
        "changed"
    } else {
        item.reason.as_deref().unwrap_or(&item.stage)
    }
}

fn matches_filter(item: &Item, filter: usize) -> bool {
    match filter {
        1 => item.active,
        2 => item.review(),
        3 => item.stage == "completed" && !item.changed,
        _ => true,
    }
}

fn panel() -> egui::Frame {
    egui::Frame::none()
        .fill(PANEL)
        .stroke(egui::Stroke::new(1.0_f32, LINE))
        .rounding(12.0)
        .inner_margin(vec2(14.0, 10.0))
}

impl Board {
    fn bound_to(&self, path: Option<&std::path::Path>) -> bool {
        self.error.is_none()
            && self
                .data_catalog
                .as_ref()
                .is_some_and(|binding| path.is_some_and(|path| binding.matches_path(path)))
    }

    fn poll(&mut self, ctx: &egui::Context, path: Option<PathBuf>) {
        let Some(path) = path else { return };
        ctx.request_repaint_after(Duration::from_secs(1));
        if let Some(receiver) = &self.pending {
            match receiver.try_recv() {
                Ok(Ok((data, catalog))) => {
                    if !catalog.as_ref().is_some_and(|c| c.matches_path(&path)) {
                        self.data = Snapshot::default();
                        self.data_catalog = None;
                        self.records.reset();
                        self.pending = None;
                        self.error = Some("图库已更换，请重新打开任务。".into());
                        return;
                    }
                    if let Some(manual) = &mut self.manual {
                        manual.observe(&data);
                    }
                    if self.data.selected != data.selected {
                        let opening = self.open_issues && self.data.selected.is_none();
                        self.page = 0;
                        self.reason = None;
                        self.filter = 0;
                        self.records.reset();
                        if opening {
                            self.open_issues = false;
                            if let Some(batch) =
                                data.batches.iter().find(|b| Some(b.key) == data.selected)
                            {
                                self.records.pending_only = !batch.billing.uncertain.is_empty();
                                self.open_ledger =
                                    self.records.pending_only && batch.standby.revision > 0;
                                self.records.fees = self.records.pending_only
                                    || (batch.unconfirmed.is_some() && batch.state != "screen");
                                if !self.records.fees
                                    && data.items.iter().any(|i| i.review_reason.is_some())
                                {
                                    self.filter = 2;
                                }
                            }
                        }
                        self.manual_status = None;
                        self.control_error = None;
                    }
                    self.records.observe(&self.data.items, &data.items);
                    self.data = data;
                    self.data_catalog = catalog;
                    self.error = None;
                }
                Ok(Err(message)) => self.error = Some(message),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.error = Some("读取中断，请刷新".into()),
            }
            self.pending = None;
        }
        if self
            .last
            .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        self.last = Some(Instant::now());
        // Auto-follow is suspended while typing, not permanently changed.
        let pinned = self.manual.as_ref().map(|m| m.batch_key).or(self.pinned);
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        self.pending = Some(rx);
        std::thread::spawn(move || {
            let catalog = recipe::CatalogBinding::capture(&path);
            let result = monitor::read(&path, pinned)
                .map(|data| (data, catalog.filter(recipe::CatalogBinding::still_current)))
                .map_err(|_| "无法同步任务，当前显示上次读取的结果".to_string());
            let _ = tx.send(result);
            repaint.request_repaint();
        });
    }

    fn reset(&mut self) {
        self.pending = None;
        self.last = None;
    }
}

impl BdmApp {
    pub(crate) fn capture_board(&mut self) {
        let items = (0..24)
            .map(|id| {
                let stage = match id {
                    0 => "triage",
                    1 => "crop",
                    2..=5 => "held",
                    6..=19 => "completed",
                    _ => "waiting",
                };
                Item {
                    id,
                    active: id < 2,
                    stage: stage.into(),
                    reason: match id {
                        2 => Some("short_side".into()),
                        3 => Some("low_contrast".into()),
                        4 => Some("pending_duplicate".into()),
                        5 => Some("upload_limit".into()),
                        _ => None,
                    },
                    cached: (6..10).contains(&id),
                    score: (6..20).contains(&id).then_some(7.0 + (id % 8) as f64 * 0.3),
                    ..Default::default()
                }
            })
            .collect();
        self.board = Some(Board {
            data: Snapshot {
                batches: vec![Batch {
                    key: 28,
                    label: "blue_archive".into(),
                    phase: "curate".into(),
                    state: "running".into(),
                    job: Some(36),
                    imported: 24,
                    examined: 32,
                    uploads: 8,
                    budget: 12,
                    minimum: Some(7.0),
                    ..Default::default()
                }],
                selected: Some(28),
                items,
                daemon: true,
                human_turn: false,
            },
            ..Default::default()
        });
    }

    pub(crate) fn capture_review_filter(&mut self) {
        if let Some(board) = &mut self.board {
            board.filter = 2;
            board.records.preview = true;
        }
    }

    pub(crate) fn capture_batch_details(&mut self, ctx: &egui::Context, step: usize) {
        if !self.is_capture() {
            return;
        }
        if let Some(board) = &mut self.board {
            board.detail = match step {
                2 | 3 => Some(delegation::Pane::capture(step == 3)),
                4 => Some(history::Pane::open(
                    detail::Scope::sample(),
                    None,
                    Some((1..=100).collect()),
                    ctx,
                )),
                _ => None,
            };
        }
    }

    pub(crate) fn open_board(&mut self) {
        self.board = Some(Board::default());
    }

    pub(crate) fn open_annotation_history(&mut self, ctx: &egui::Context, job: i64) {
        let scope = self
            .catalog
            .path
            .as_deref()
            .and_then(recipe::CatalogBinding::capture)
            .and_then(|binding| detail::Scope::new(self, job, &binding));
        if let Some(scope) = scope {
            self.board = Some(Board {
                return_to_list: true,
                detail: Some(history::Pane::open(scope, None, None, ctx)),
                ..Default::default()
            });
        } else {
            self.notify(ctx, recipe::REFRESH_CATALOG);
        }
    }

    pub(crate) fn board_page(&mut self, ui: &mut egui::Ui) {
        let Some(mut board) = self.board.take() else {
            return;
        };
        let live = !self.demo && !self.is_capture();
        if let Some(page) = &mut board.detail {
            if page.show(self, ui) {
                self.surface.agent_index.refresh();
                if board.return_to_list {
                    return;
                }
                board.detail = None;
                board.reset();
                ui.ctx().request_repaint();
            }
            self.board = Some(board);
            return;
        }
        if let Some(panel) = &mut board.gallery_handoff {
            match panel.show(self, ui) {
                gallery_handoff::Outcome::Stay => {}
                gallery_handoff::Outcome::Cancel => return,
                gallery_handoff::Outcome::Submitted(job) => {
                    board.gallery_handoff = None;
                    board.pinned = Some(-job);
                    board.reset();
                    ui.ctx().request_repaint();
                }
            }
            self.board = Some(board);
            return;
        }
        if let Some(panel) = &mut board.recipe {
            if !live || panel.show(self, ui) {
                if board.return_to_list {
                    return;
                }
                board.recipe = None;
                ui.ctx().request_repaint();
            }
            self.board = Some(board);
            return;
        }
        if let Some(panel) = &mut board.subscriptions {
            if !live || panel.show(self, ui) {
                if board.return_to_list {
                    return;
                }
                board.subscriptions = None;
                board.reset();
            }
            self.board = Some(board);
            return;
        }
        if live {
            board.poll(ui.ctx(), self.catalog.path.clone());
            if board.data_catalog.is_some()
                && !board.bound_to(self.catalog.path.as_deref())
                && board.error.is_none()
            {
                board.error = Some("图库已更换，请重新打开任务。".into());
                board.data = Snapshot::default();
                board.records.reset();
                board.data_catalog = None;
            }
        }
        let mut close = false;
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            close = icon_button(ui, "back", "返回", false).clicked();
            ui.heading("任务监控");
            if board.data.daemon {
                ui.colored_label(ACCENT, "●").on_hover_text("守护进程在线");
            } else if live {
                ui.colored_label(MUTED, "○")
                    .on_hover_text("未检测到守护进程");
            }
            refresh = icon_button(ui, "refresh", "刷新任务", false).clicked();
            if live
                && ui
                    .add_enabled(
                        board.manual.is_none() && self.catalog.path.is_some(),
                        egui::Button::new("筛选配方"),
                    )
                    .on_disabled_hover_text("请先打开图库，并完成或归还当前人工审核。")
                    .clicked()
            {
                let download = board.data.selected.filter(|id| *id > 0);
                // Resetting a stale snapshot also clears the download ID. Do not
                // reinterpret that as permission to open a new catalog's recipe.
                let panel = if board.bound_to(self.catalog.path.as_deref()) {
                    let observed = board.data_catalog.as_ref();
                    recipe::Panel::open(self, ui.ctx(), download, observed)
                } else {
                    Err(recipe::REFRESH_CATALOG)
                };
                match panel {
                    Ok(recipe) => board.recipe = Some(recipe),
                    Err(message) => {
                        board.control_error = Some(message.into());
                        refresh = true;
                    }
                }
            }
            if live
                && !crate::paths::viewing_received_catalog()
                && ui
                    .add_enabled(board.manual.is_none(), egui::Button::new("下载订阅"))
                    .on_disabled_hover_text("请先完成或归还当前人工审核。")
                    .clicked()
            {
                board.subscriptions = Some(subscriptions::Panel::new(self));
            }
        });
        if close && board.manual.is_none() {
            self.surface.agent_index.refresh();
            return;
        }
        if close {
            board.control_error = Some("请先保存或归还当前人工审核。".into());
        }
        if let Some(error) = &board.error {
            ui.colored_label(DANGER, error);
        }
        if let Some(error) = &board.control_error {
            ui.colored_label(DANGER, error);
        }
        ui.add_space(6.0);
        let mut action = None;
        let mut finish_inflight = false;
        let mut budget_update = None;
        let mut delegation_open = board.open_ledger.then_some(true);
        board.open_ledger = false;
        let mut rollback_open = false;
        let mut manual_open = None;
        let mut selection = board.pinned;
        if let Some(status) = &board.manual_status {
            ui.colored_label(ACCENT, status);
        }
        if let Some(manual) = &mut board.manual {
            let (save, release) = if manual_visible(self, &manual.lease) {
                manual.ui(ui)
            } else {
                ui.weak("当前图片已隐藏，审核草稿已保留。");
                (false, ui.button("归还审核任务").clicked())
            };
            if save {
                match manual.submit() {
                    Ok(()) => {
                        board.manual_status = Some("审核已保存 · 待标注".into());
                        board.control_error = None;
                        board.manual = None;
                        refresh = true;
                    }
                    Err(error) => board.control_error = Some(error),
                }
            } else if release {
                board.manual = None;
                refresh = true;
            }
        }
        if let Some(batch) = board
            .data
            .batches
            .iter()
            .find(|b| Some(b.key) == board.data.selected)
        {
            let items = &board.data.items;
            let done = items.iter().filter(|i| matches_filter(i, 3)).count();
            let review = items.iter().filter(|i| i.review()).count();
            let questions = items.iter().filter(|i| i.review_reason.is_some()).count();
            let checked = items.iter().filter(|i| i.stage != "waiting").count();
            let cached = items.iter().filter(|i| i.cached).count();
            let active = items.iter().filter(|i| i.active).count();
            panel().show(ui,|ui|{
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui|{
                    ui.add_enabled_ui(board.manual.is_none(), |ui| {
                        egui::ComboBox::from_id_salt("agent_runs").width(190.0)
                            .selected_text(name(batch)).show_ui(ui,|ui|{
                                ui.selectable_value(&mut selection,None,"自动跟随进行中的任务");
                                for b in &board.data.batches{
                                    ui.selectable_value(&mut selection,Some(b.key),format!("{} · {}",name(b),task_label(&b.state)));
                                }
                            });
                    }).response.on_disabled_hover_text("请先完成或归还当前人工审核。");
                    task_badge(ui, &batch.state);
                    let delegated = batch.standby.policy.is_some() || batch.standby.phase.starts_with("to_");
                    if delegated && batch.handoff_pending.is_none() && !board.data.human_turn && batch.live() {
                        let phase = batch.standby.phase.as_str();
                        if phase.starts_with("to_") {
                            let count=items.iter().filter(|i| i.writing || i.active).count();
                            detail::chip(ui,&format!("交接中 · 等待 {count} 张"),StatusTone::Active);
                        } else {
                            let tone=match phase {
                                "standby"|"cooperate"=>StatusTone::Success,
                                "waiting"=>StatusTone::Attention,
                                _=>StatusTone::Quiet,
                            };
                            detail::chip(ui,batch.standby.label(),tone);
                        }
                        if matches!(phase,"standby"|"cooperate") && batch.state=="running"
                            && ui.add_enabled(live && board.error.is_none() && board.manual.is_none(),egui::Button::new("交还原 Agent"))
                                .on_hover_text("停止派新图，已发出的请求收尾后交还。").clicked() {
                            action=Some((batch.job,batch.key,"return_agent"));
                        }
                    }
                    if questions > 0 && ui.add_enabled(
                        board.manual.is_none() && board.error.is_none(),
                        egui::Button::new(format!("待复核 {questions} 张")),
                    ).on_hover_text("直接查看这批图片和 Agent 给出的原因").clicked() {
                        self.open_agent_questions(items);
                    }
                    if ui.button("复制接手").on_hover_text("复制接手指令，粘贴给 Agent 接着当前进度处理").clicked(){
                        let scope=if batch.key>0{format!("download_id={}",batch.key)}else{format!("job_id={}",-batch.key)};
                        ui.ctx().copy_text(format!("接手 BDM {scope}，先查状态，沿用原任务和预算继续。不要重复下载或重试未确认的付费请求，遇到暂停或待复核项先告诉我。"));
                        self.notify(ui.ctx(),"接手指令已复制，执行方未改变。");
                    }
                    if board.error.is_none() && batch.phase == "curate" && batch.state == "running" {
                        if let Some(job) = curation_job(batch) {
                            if let Some(human) = batch.handoff_pending {
                                let owner = if human { "我" } else { "Agent" };
                                let count = items.iter().filter(|i| i.writing || i.active).count();
                                ui.colored_label(ACCENT, format!("交接给{owner}中 · 等待 {count} 张"));
                                if ui.add_enabled(live, egui::Button::new("取消交接")).clicked() {
                                    action = Some((Some(job), batch.key, "cancel_handoff"));
                                }
                            } else if board.data.human_turn {
                                ui.colored_label(ACCENT, "当前：我");
                                if ui.add_enabled(live && board.manual.is_none(), egui::Button::new("交给 Agent")).on_disabled_hover_text("请先完成或归还当前人工审核。").clicked() {
                                    action = Some((Some(job), batch.key, "handoff_agent"));
                                }
                                if ui.add_enabled(live && board.manual.is_none(), egui::Button::new("领取下一张")).clicked() {
                                    manual_open = Some((batch.key, job));
                                }
                            } else {
                                if !delegated {
                                    ui.colored_label(MUTED, "当前执行方  Agent");
                                }
                                if batch.billing.in_flight > 0 && live && board.manual.is_none() {
                                    ui.menu_button("我来继续", |ui| {
                                        ui.weak(format!("还有 {} 个请求在等回执", batch.billing.in_flight));
                                        if ui.button("接手，不自动保存返回结果").clicked() {
                                            action = Some((Some(job), batch.key, "handoff_human"));
                                            ui.close_menu();
                                        }
                                        if ui.button("等已发出的结果保存后接手").clicked() {
                                            finish_inflight = true;
                                            action = Some((Some(job), batch.key, "handoff_human"));
                                            ui.close_menu();
                                        }
                                    });
                                } else if ui.add_enabled(live && board.manual.is_none(), egui::Button::new("我来继续")).on_disabled_hover_text("请先归还当前人工审核。").clicked() {
                                    action = Some((Some(job), batch.key, "handoff_human"));
                                }
                            }
                        }
                    }
                    let control=match (batch.phase.as_str(),batch.state.as_str()){
                        ("curate"|"download","running"|"queued")=>Some(("pause","暂停")),
                        ("curate"|"download","paused")=>Some(("resume","继续")),
                        _=>None,
                    };
                    if let Some((verb,title))=control{
                        if ui.add_enabled(live && board.error.is_none(),egui::Button::new(title)).on_hover_text("控制当前任务。暂停审图会释放空闲租约，继续后请让 Agent 重新领取").clicked(){
                            action=Some((batch.job,batch.key,verb));
                        }
                    }
                    ui.menu_button("更多", |ui| {
                        if limits::can_limit(batch) && live && board.manual.is_none() && board.error.is_none() {
                            if ui.button("备用模型接管").clicked(){delegation_open=Some(false);ui.close_menu();}
                            if ui.button("核对请求").clicked(){delegation_open=Some(true);ui.close_menu();}
                            if ui.button("标注回退").clicked(){rollback_open=true;ui.close_menu();}
                        }
                        let has_fees = limits::can_limit(batch) || batch.budget > 0 || batch.billing.attempts > 0 || batch.unconfirmed.is_some();
                        if has_fees && ui.selectable_label(board.records.fees,"费用与限额").clicked() {
                            board.records.fees = !board.records.fees;
                            board.records.editor = None;
                            ui.close_menu();
                        }
                        if let Some(job) = batch.job {
                            if ui.button(format!("复制任务编号  #{job}")).clicked() {
                                ui.ctx().copy_text(job.to_string());
                                ui.close_menu();
                            }
                            if live && board.error.is_none() && board.manual.is_none()
                                && matches!(batch.state.as_str(),"queued"|"running"|"paused")
                                && ui.button("取消任务").clicked() {
                                board.records.cancel = true;
                                ui.close_menu();
                            }
                        }
                    });
                });
                if board.records.cancel {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(AMBER, format!("取消 {} 的剩余任务？已完成的结果和记录会保留。", name(batch)));
                        if ui.button("保留任务").clicked() {
                            board.records.cancel=false;
                        }
                        if ui.add_enabled(live && board.manual.is_none() && batch.job.is_some(), egui::Button::new("确认取消")).clicked() {
                            action=Some((batch.job,batch.key,"cancel"));
                            board.records.cancel=false;
                        }
                    });
                }
                if !items.is_empty(){
                    let total=items.len();
                    let annotation=batch.label=="annotate" && batch.key<0;
                    let n=if batch.phase=="screen" {checked}else if annotation {done} else {done+review};
                    let title=if batch.phase=="screen" {"筛选进度"}else if annotation {"已保存标注"}else{"已处理（含待复核）"};
                    let mut details=format!("{title} · {n}/{total}");
                    if batch.key>0 {
                        details.push_str(&format!("\n来源检查 {} 张 · 入库 {} 张",batch.examined,batch.imported));
                        if batch.budget==0 {
                            details.push_str("\n未启用 Google 上传");
                        }
                    }
                    if let Some(minimum)=batch.minimum {
                        details.push_str(&format!("\n美学线 {minimum:.1}/10"));
                    }
                    ui.horizontal(|ui|{
                        ui.colored_label(INK,format!("{n}/{total}")).on_hover_text(details.as_str());
                        let ratio=n as f32/total as f32;
                        let width=ui.available_width().max(1.0);
                        task_progress(ui,width,ratio)
                            .on_hover_text(details.as_str());
                    });
                }
                if let Some(message)=&batch.problem{ui.colored_label(DANGER,message);}
                if board.records.fees {
                    records::billing(ui,batch,cached);
                    if let Some(next) = limits::show(ui,batch,&mut board.records.editor,live && board.error.is_none()) {
                        budget_update = batch.job.map(|job| (batch.key,job,next));
                    }
                }
                if !batch.billing.uncertain.is_empty() {
                    let count=batch.billing.uncertain.len();
                    if live && batch.standby.revision>0 && board.manual.is_none() && ui.button("核对请求").clicked() {
                        delegation_open=Some(true);
                    }
                    if ui.selectable_label(board.records.pending_only,format!("需核对 {count} 张")).clicked() {
                        board.records.pending_only = !board.records.pending_only;
                        board.filter=0;
                        board.reason=None;
                        board.records.search.clear();
                        board.page=0;
                    }
                } else {
                    board.records.pending_only=false;
                }
                if batch.state=="failed" && batch.unconfirmed.is_some(){
                    ui.colored_label(AMBER,"有未确认的 Google 请求，重试前请先核实计费。");
                }
            });
            ui.add_space(6.0);
            let counts = [items.len(), active, review, done];
            let mut reasons = std::collections::BTreeMap::new();
            for item in items.iter().filter(|item| item.review()) {
                *reasons.entry(reason_key(item)).or_insert(0usize) += 1;
            }
            let selected_reason = board.reason.as_deref();
            if selected_reason.is_some_and(|key| !reasons.contains_key(key)) {
                board.reason = None;
                board.page = 0;
            }
            ui.horizontal_wrapped(|ui| {
                for (i, title) in ["全部", "处理中", "需检查", "完成"].iter().enumerate()
                {
                    let text = format!("{title}  {}", counts[i]);
                    if ui.selectable_value(&mut board.filter, i, text).clicked() {
                        board.page = 0;
                        board.reason = None;
                        board.records.pending_only = false;
                    }
                }
                ui.separator();
                if board.records.controls(ui) {
                    board.page = 0;
                }
                if board.filter == 2 && !reasons.is_empty() {
                    let selected = board.reason.as_deref().map_or("原因", label);
                    egui::ComboBox::from_id_salt("review_reason")
                        .width(96.0)
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_value(&mut board.reason, None, "所有原因")
                                .changed()
                            {
                                board.page = 0;
                            }
                            for (key, count) in &reasons {
                                let title = format!("{} {count}", label(key));
                                if ui
                                    .selectable_value(
                                        &mut board.reason,
                                        Some(key.to_string()),
                                        title,
                                    )
                                    .changed()
                                {
                                    board.page = 0;
                                }
                            }
                        });
                }
            });
            let query = board.records.search.trim().trim_start_matches('#');
            let mut rows: Vec<_> = items
                .iter()
                .filter(|item| matches_filter(item, board.filter))
                .filter(|item| query.is_empty() || item.id.to_string().contains(query))
                .filter(|item| {
                    !board.records.pending_only || batch.billing.uncertain.contains(&item.id)
                })
                .filter(|item| {
                    board
                        .reason
                        .as_deref()
                        .is_none_or(|key| reason_key(item) == key)
                })
                .collect();
            let pages = rows.len().div_ceil(PAGE_SIZE).max(1);
            board.page = board.page.min(pages - 1);
            if pages > 1 {
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, "forward", "下一页", false).clicked() {
                            board.page = (board.page + 1).min(pages - 1);
                        }
                        ui.colored_label(MUTED, format!("{} / {pages}", board.page + 1));
                        if icon_button(ui, "back", "上一页", false).clicked() {
                            board.page = board.page.saturating_sub(1);
                        }
                    });
                });
            }
            rows.sort_by_key(|i| (!i.active, !i.review()));
            ui.add_space(6.0);
            if rows.is_empty() {
                hint(
                    ui,
                    if items.is_empty() && batch.live() {
                        "正在准备本批图片，完成后会自动显示。"
                    } else {
                        "此范围暂时没有图片。"
                    },
                );
            }
            let current = rows.chunks(PAGE_SIZE).nth(board.page).unwrap_or_default();
            let open = board.records.show(self, ui, current, items);
            let single = board.records.history.take();
            if delegation_open.is_some() || rollback_open || single.is_some() {
                if let Some(scope) = batch
                    .job
                    .and_then(|job| {
                        board
                            .data_catalog
                            .as_ref()
                            .and_then(|b| detail::Scope::new(self, job, b))
                    })
                    .filter(|_| selection == board.pinned && board.manual.is_none())
                {
                    board.detail = Some(if let Some(ledger) = delegation_open {
                        delegation::Pane::open(scope, batch.label != "annotate", ledger, ui.ctx())
                    } else {
                        let selected = rows.iter().map(|i| i.id as i64).collect();
                        history::Pane::open(
                            scope,
                            single.map(|id| id as i64),
                            Some(selected),
                            ui.ctx(),
                        )
                    });
                    ui.ctx().request_repaint();
                } else {
                    board.control_error = Some("请先确认当前图库与任务范围。".into());
                }
            }
            if let Some(id) = open {
                let order = rows
                    .iter()
                    .filter(|i| {
                        !i.active
                            && !i.writing
                            && !i.changed
                            && self.can_display(i.id)
                            && (i.review() || i.stage == "completed")
                    })
                    .map(|i| i.id)
                    .collect();
                if let Err(error) = self.cache_rows(&[id]) {
                    board.control_error = Some(error);
                } else if self.can_display(id) && self.ingest.stored.contains_key(&id) {
                    self.open_review_order(id, order);
                    self.media_review.questions = items
                        .iter()
                        .filter_map(|item| Some((item.id, item.review_reason.clone()?)))
                        .collect();
                }
            }
        } else if board.pending.is_some() && board.data_catalog.is_none() {
            ui.spinner();
        } else if board.pinned.is_some() {
            ui.colored_label(MUTED, "找不到指定批次，请返回任务中心刷新。");
        } else {
            panel().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.heading("等待 Agent 任务");
                hint(
                    ui,
                    "在 Agent 中发出下载指令，这里会自动显示进度和待复核图片。",
                );
                ui.add_space(10.0);
                ui.colored_label(ACCENT, "下载 blue_archive，开干");
                if ui.button("复制示例指令").clicked() {
                    ui.ctx().copy_text("下载 blue_archive，开干".into());
                }
                if !live {
                    ui.colored_label(MUTED, "演示模式不连接真实任务。");
                }
            });
        }
        if let Some((key, job, next)) = budget_update {
            let updated = self
                .catalog
                .path
                .as_deref()
                .filter(|_| selection == board.pinned && board.data.selected == Some(key))
                .filter(|path| board.bound_to(Some(path)))
                .and_then(|path| {
                    let mut repo = SqliteCatalog::connect_existing(path, false).ok()?;
                    if !board.bound_to(Some(path)) {
                        return None;
                    }
                    bdm_infrastructure::agent::budget::save(&mut repo, job, next).ok()
                });
            if updated == Some(true) {
                self.notify(ui.ctx(), "本批调用限额已更新。");
                board.control_error = None;
            } else {
                board.control_error = Some("未改动限额，请刷新后核对批次与额度。".into());
            }
            refresh = true;
        }
        if (manual_open.is_some() || action.is_some())
            && (selection != board.pinned || !board.bound_to(self.catalog.path.as_deref()))
        {
            board.control_error = Some("任务已变化，请刷新后重试。".into());
            manual_open = None;
            action = None;
            refresh = true;
        }
        if let Some((key, job)) = manual_open {
            match open_manual(self, ui.ctx(), key, job) {
                Ok(manual) => {
                    // Discard any pre-claim read: it cannot know this lease yet.
                    refresh = true;
                    board.manual = Some(manual);
                    board.manual_status = None;
                    board.control_error = None;
                }
                Err(error) => board.control_error = Some(error),
            }
        }
        if let Some((job, id, verb)) = action {
            let result = (|| {
                let path = self.catalog.path.as_deref().ok_or("未打开图库")?;
                let mut repo =
                    SqliteCatalog::connect_existing(path, false).map_err(|_| "无法打开任务库")?;
                if !board.bound_to(Some(path)) || board.data.selected != Some(id) {
                    return Err("任务已变化，请刷新后重试。");
                }
                if verb == "cancel_handoff" {
                    jobs::handoff::cancel(&mut repo, job.ok_or("缺少任务编号")?)
                        .map_err(|_| "取消交接失败，请刷新任务")?;
                    return Ok(false);
                }
                if verb == "return_agent" {
                    use bdm_infrastructure::agent::standby::{self, Action, Command};
                    let batch = board
                        .data
                        .batches
                        .iter()
                        .find(|b| b.key == id)
                        .ok_or("任务已变化")?;
                    let mut c = Command::new(
                        job.ok_or("缺少任务编号")?,
                        Action::Return,
                        batch.standby.revision,
                    );
                    c.confirm = true;
                    standby::change(&mut repo, &crate::paths::project_root(), &c)
                        .map_err(|_| "执行方已变化，请刷新后重试。")?;
                    return Ok(false);
                }
                let outcome = if let Some(job) = job {
                    let args = serde_json::json!({"job_id":job,"finish_inflight":finish_inflight});
                    jobs::control(&mut repo, verb, &args)
                } else {
                    jobs::control_download(&mut repo, id, verb)
                }
                .map_err(|_| {
                    if verb.starts_with("handoff_") {
                        "暂不能交接。请等当前写入完成后刷新重试。"
                    } else {
                        "操作失败，请刷新并检查任务状态"
                    }
                })?;
                Ok::<_, &str>(outcome.get("handoff_pending").is_some())
            })();
            if result.is_ok() && verb == "pause" {
                if let Some(manual) = &mut board.manual {
                    manual.invalidated = true;
                }
            }
            if result.is_ok() && verb.starts_with("handoff_") {
                board.manual = None;
                let human = verb == "handoff_human";
                if result == Ok(true) {
                    if let Some(batch) = board.data.batches.iter_mut().find(|b| b.key == id) {
                        batch.handoff_pending = Some(human);
                    }
                } else {
                    board.data.human_turn = human;
                    self.notify(
                        ui.ctx(),
                        if human {
                            "已交给你，进度已保留。"
                        } else {
                            "已交给 Agent，进度已保留。"
                        },
                    );
                }
                board.manual_status = None;
            }
            if result.is_ok() {
                self.surface.agent_index.refresh();
            }
            board.control_error = result.err().map(String::from);
            refresh = true;
        }
        if refresh || selection != board.pinned {
            if selection != board.pinned {
                board.control_error = None;
                board.data = Snapshot::default();
                board.data_catalog = None;
                board.records.reset();
            }
            board.pinned = selection;
            board.reset();
            ui.ctx().request_repaint();
        }
        self.board = Some(board);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Page, Preferences};

    #[test]
    fn handoff_and_export_use_curation_job_not_download_id() {
        let mut batch = Batch {
            key: 28,
            label: "blue_archive".into(),
            phase: "curate".into(),
            ..Default::default()
        };
        assert_eq!(curation_job(&batch), None);
        batch.job = Some(36);
        assert_eq!(curation_job(&batch), Some(36));
        batch.key = -36;
        batch.label = "curate".into();
        assert_eq!(curation_job(&batch), Some(36));
        for mode in ["annotate", "bucket", "export"] {
            batch.label = mode.into();
            assert_eq!(curation_job(&batch), None);
        }
    }

    #[test]
    fn task_center_and_monitor_share_the_same_dashboard_state() {
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.navigate(Page::Artist);
        app.open_task_center();
        assert!(app.surface.show_tasks);
        assert_eq!(app.prefs.page, Page::Dashboard);
        app.surface.task_query = "example".into();
        app.surface.tasks_tab = 2;
        app.open_board();
        app.open_task_center();
        assert!(app.board.is_none());
        assert!(app.surface.show_tasks);
        assert_eq!(app.surface.tasks_tab, 2);
        assert_eq!(app.surface.task_query, "example");
    }

    #[test]
    fn agent_board_renders_live_review_and_completed_items() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.open_board();
        let board = app.board.as_mut().unwrap();
        board.data.selected = Some(1);
        board.data.batches.push(Batch {
            key: 1,
            label: "example".into(),
            state: "running".into(),
            ..Default::default()
        });
        board.data.items = vec![
            Item {
                id: 1,
                active: true,
                stage: "triage".into(),
                ..Default::default()
            },
            Item {
                id: 2,
                stage: "held".into(),
                ..Default::default()
            },
            Item {
                id: 3,
                stage: "completed".into(),
                score: Some(8.7),
                ..Default::default()
            },
        ];
        assert!(matches_filter(&board.data.items[1], 2));
        assert!(!matches_filter(&board.data.items[0], 2));
        let output = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.board_page(ui));
        });
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == "进行中")
        }));
        let body = egui::TextStyle::Body.resolve(&ctx.style());
        for sample in ["视觉初审", "8.7", "2/3", "复制接手"] {
            let text = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == sample => Some(t),
                _ => None,
            });
            let job = &text
                .unwrap_or_else(|| panic!("missing {sample}"))
                .galley
                .job;
            for section in &job.sections {
                assert_eq!(section.format.font_id, body, "{sample}");
            }
        }
        let board = app.board.as_mut().unwrap();
        board.filter = 2;
        board.reason = Some("held".into());
        board.page = 3;
        board.data.items[1].changed = true;
        assert_eq!(reason_key(&board.data.items[1]), "changed");
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.board_page(ui));
        });
        let board = app.board.as_ref().unwrap();
        assert!(board.reason.is_none());
        assert_eq!(board.page, 0);
        app.navigate(Page::Artist);
        assert!(app.board.is_none());
    }
}

#[cfg(test)]
mod handoff_tests;
