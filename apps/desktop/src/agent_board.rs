use crate::{app::BdmApp, theme::*, widgets::*};
use bdm_infrastructure::{
    agent::{
        jobs,
        monitor::{self, Batch, Item, Snapshot},
    },
    catalog::SqliteCatalog,
};
use eframe::egui::{self, vec2, Sense};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct Board {
    data: Snapshot,
    pinned: Option<i64>,
    pending: Option<Receiver<Result<Snapshot, String>>>,
    last: Option<Instant>,
    error: Option<String>,
    control_error: Option<String>,
    filter: usize,
    reason: Option<String>,
    page: usize,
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
    fn poll(&mut self, ctx: &egui::Context, path: Option<PathBuf>) {
        let Some(path) = path else { return };
        ctx.request_repaint_after(Duration::from_secs(1));
        if let Some(receiver) = &self.pending {
            match receiver.try_recv() {
                Ok(Ok(data)) => {
                    if self.data.selected != data.selected {
                        self.page = 0;
                        self.reason = None;
                    }
                    self.data = data;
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
        let pinned = self.pinned;
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        self.pending = Some(rx);
        std::thread::spawn(move || {
            let result = monitor::read(&path, pinned)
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
            },
            ..Default::default()
        });
    }

    pub(crate) fn capture_review_filter(&mut self) {
        if let Some(board) = &mut self.board {
            board.filter = 2;
        }
    }

    pub(crate) fn open_board(&mut self) {
        self.board = Some(Board::default());
    }

    pub(crate) fn board_page(&mut self, ui: &mut egui::Ui) {
        let Some(mut board) = self.board.take() else {
            return;
        };
        let live = !self.demo && !self.is_capture();
        if live {
            board.poll(ui.ctx(), self.catalog.path.clone());
        }
        let mut close = false;
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            close = icon_button(ui, "back", "返回", false).clicked();
            ui.heading("Agent 工作台");
            if board.data.daemon {
                ui.colored_label(ACCENT, "• 守护进程在线");
            } else if live {
                ui.colored_label(MUTED, "未检测到守护进程");
            }
            refresh = icon_button(ui, "refresh", "刷新任务", false).clicked();
        });
        if close {
            return;
        }
        if let Some(error) = &board.error {
            ui.colored_label(DANGER, error);
        }
        if let Some(error) = &board.control_error {
            ui.colored_label(DANGER, error);
        }
        ui.add_space(6.0);
        let mut action = None;
        let mut selection = board.pinned;
        if let Some(batch) = board
            .data
            .batches
            .iter()
            .find(|b| Some(b.key) == board.data.selected)
        {
            let items = &board.data.items;
            let done = items.iter().filter(|i| matches_filter(i, 3)).count();
            let review = items.iter().filter(|i| i.review()).count();
            let checked = items.iter().filter(|i| i.stage != "waiting").count();
            let cached = items.iter().filter(|i| i.cached).count();
            let active = items.iter().filter(|i| i.active).count();
            panel().show(ui,|ui|{
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui|{
                    egui::ComboBox::from_id_salt("agent_runs").width(280.0)
                        .selected_text(name(batch)).show_ui(ui,|ui|{
                            ui.selectable_value(&mut selection,None,"自动跟随进行中的任务");
                            for b in &board.data.batches{
                                ui.selectable_value(&mut selection,Some(b.key),format!("{} · {}",name(b),task_label(&b.state)));
                            }
                        });
                    task_badge(ui, &batch.state);
                    if let Some(job)=batch.job{ui.colored_label(MUTED, format!("任务 #{job}"));}
                    if ui.button("复制接手指令").on_hover_text("粘贴给 Agent，接着当前进度处理").clicked(){
                        let scope=if batch.key>0{format!("download_id={}",batch.key)}else{format!("job_id={}",-batch.key)};
                        ui.ctx().copy_text(format!("接手 BDM {scope}，先查状态，沿用原任务和预算继续。不要重复下载或重试未确认的付费请求，遇到暂停或待复核项先告诉我。"));
                    }
                    let control=match (batch.phase.as_str(),batch.state.as_str()){
                        ("curate"|"download","running"|"queued")=>Some(("pause","暂停")),
                        ("curate"|"download","paused")=>Some(("resume","继续")),
                        _=>None,
                    };
                    if let Some((verb,title))=control{
                        if live && board.error.is_none() && ui.button(title).on_hover_text("控制当前任务。暂停审图会释放空闲租约，继续后请让 Agent 重新领取").clicked(){
                            action=Some((batch.job,batch.key,verb));
                        }
                    }
                });
                ui.add_space(4.0);
                if !items.is_empty(){
                    let total=items.len();
                    let (title,n)=if batch.phase=="screen" {("筛选",checked)}else{("已处理",done+review)};
                    ui.horizontal(|ui|{
                        ui.colored_label(INK,format!("{title}  {n} / {total}"))
                            .on_hover_text("已处理包含待复核图片");
                        let ratio=n as f32/total as f32;
                        let width=(ui.available_width()-66.0).max(40.0);
                        ui.add(egui::ProgressBar::new(ratio).desired_width(width).desired_height(7.0).fill(ACCENT));
                        ui.colored_label(ACCENT,format!("{:.0}%",ratio*100.0));
                    });
                }
                ui.horizontal_wrapped(|ui|{
                    if batch.key>0{
                        ui.colored_label(MUTED, format!("来源检查 {} 张 · 入库 {} 张",batch.examined,batch.imported));
                        ui.separator();
                        if batch.budget>0{
                            ui.colored_label(MUTED, format!("Google 已预留 {} / {} · 剩余 {} 次",batch.uploads,batch.budget,batch.budget.saturating_sub(batch.uploads)));
                        }else{ui.colored_label(MUTED, "由 Agent 评估 · 未启用 Google 上传");}
                        ui.separator();
                        ui.colored_label(MUTED, format!("命中缓存 {cached} 张"));
                    }
                    if let Some(minimum)=batch.minimum{ui.colored_label(MUTED, format!("美学线 {minimum:.1} / 10"));}
                });
                if let Some(message)=&batch.problem{ui.colored_label(DANGER,message);}
                if batch.state=="failed" && batch.unconfirmed.is_some(){
                    ui.colored_label(AMBER,"有未确认的 Google 请求，重试前请先核实计费。");
                }
                if batch.live() && active==0 && batch.job.is_some() {
                    hint(ui,"暂无图片被领取。可让 Agent 继续当前任务。");
                }
            });
            ui.add_space(10.0);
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
                for (i, title) in ["全部图片", "正在处理", "待复核", "已完成"]
                    .iter()
                    .enumerate()
                {
                    let text = format!("{title}  {}", counts[i]);
                    if ui.selectable_value(&mut board.filter, i, text).changed() {
                        board.page = 0;
                        board.reason = None;
                    }
                }
                let n = board
                    .reason
                    .as_deref()
                    .and_then(|key| reasons.get(key))
                    .copied()
                    .unwrap_or(counts[board.filter]);
                let pages = n.div_ceil(12).max(1);
                board.page = board.page.min(pages - 1);
                if pages > 1 {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, "forward", "下一页", false).clicked() {
                            board.page = (board.page + 1).min(pages - 1);
                        }
                        ui.colored_label(MUTED, format!("{} / {pages}", board.page + 1));
                        if icon_button(ui, "back", "上一页", false).clicked() {
                            board.page = board.page.saturating_sub(1);
                        }
                    });
                }
            });
            if board.filter == 2 && !reasons.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_value(&mut board.reason, None, "所有原因")
                        .changed()
                    {
                        board.page = 0;
                    }
                    for (key, count) in &reasons {
                        let title = format!("{}  {count}", label(key));
                        if ui
                            .selectable_value(&mut board.reason, Some(key.to_string()), title)
                            .changed()
                        {
                            board.page = 0;
                        }
                    }
                });
            }
            let mut rows: Vec<_> = items
                .iter()
                .filter(|item| matches_filter(item, board.filter))
                .filter(|item| {
                    board
                        .reason
                        .as_deref()
                        .is_none_or(|key| reason_key(item) == key)
                })
                .collect();
            rows.sort_by_key(|i| (!i.active, !i.review()));
            ui.add_space(10.0);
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
            let limit = if board.filter == 2 { 4.0 } else { 6.0 };
            let columns = (ui.available_width() / 208.0).floor().clamp(1.0, limit) as usize;
            let mut open = None;
            for chunk in rows
                .chunks(12)
                .nth(board.page)
                .unwrap_or_default()
                .chunks(columns)
            {
                ui.columns(columns, |cols| {
                    for (col, item) in cols.iter_mut().zip(chunk) {
                        let color = if item.active {
                            ACCENT
                        } else if item.review() {
                            AMBER
                        } else {
                            INK
                        };
                        let frame = egui::Frame::none()
                            .inner_margin(7.0)
                            .rounding(10.0)
                            .fill(if item.active {
                                SOFT
                            } else if item.review() {
                                egui::Color32::from_rgb(255, 249, 238)
                            } else {
                                PANEL
                            })
                            .stroke(egui::Stroke::new(
                                1.0_f32,
                                if item.active { ACCENT } else { LINE },
                            ));
                        frame.show(col, |ui| {
                            let w = ui.available_width().max(48.0);
                            let can_open = !item.active
                                && !item.changed
                                && (item.review() || item.stage == "completed")
                                && self.ingest.stored.contains_key(&item.id);
                            let (rect, response) = ui.allocate_exact_size(
                                vec2(w, (w * 0.86).clamp(118.0, 260.0)),
                                if can_open {
                                    Sense::click()
                                } else {
                                    Sense::hover()
                                },
                            );
                            self.paint_media(ui, rect, item.id);
                            if can_open && response.clicked() {
                                open = Some(item.id);
                            }
                            ui.horizontal_wrapped(|ui| {
                                let status = label(reason_key(item));
                                ui.colored_label(color, format!("• {status}"));
                                ui.colored_label(MUTED, format!("#{}", item.id));
                                if let Some(score) = item.score {
                                    ui.colored_label(INK, format!("{score:.1}"))
                                        .on_hover_text("美学评分 / 10");
                                }
                                if item.cached {
                                    ui.colored_label(MUTED, "缓存");
                                }
                            });
                        });
                    }
                });
                ui.add_space(10.0);
            }
            if let Some(id) = open {
                let order = rows
                    .iter()
                    .filter(|i| !i.active && !i.changed && (i.review() || i.stage == "completed"))
                    .map(|i| i.id)
                    .collect();
                self.open_review_order(id, order);
            }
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
        if let Some((job, id, verb)) = action {
            let result = (|| {
                let path = self.catalog.path.as_deref().ok_or("未打开图库")?;
                let mut repo =
                    SqliteCatalog::connect_existing(path, false).map_err(|_| "无法打开任务库")?;
                if let Some(job) = job {
                    jobs::control_id(&mut repo, verb, job)
                } else {
                    jobs::control_download(&mut repo, id, verb)
                }
                .map_err(|_| "操作失败，请刷新并检查任务状态")?;
                Ok::<_, &str>(())
            })();
            board.control_error = result.err().map(String::from);
            refresh = true;
        }
        if refresh || selection != board.pinned {
            if selection != board.pinned {
                board.control_error = None;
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
        for sample in ["• 视觉初审", "#1", "8.7", "67%", "复制接手指令"] {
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
