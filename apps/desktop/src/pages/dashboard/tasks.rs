use super::*;
use crate::agent_board::task_name;
use bdm_infrastructure::agent::monitor::TaskSummary;

type SummaryRow = (usize, String, String, Option<i64>);

fn needs_attention(row: &TaskSummary) -> bool {
    (row.batch.unconfirmed.is_some() && row.batch.state != "screen")
        || row.uncertain > 0
        || row.questions > 0
}

fn agent_tab(row: &TaskSummary) -> usize {
    if row.batch.state == "paused" {
        3
    } else if needs_attention(row) && !(row.active > 0 && row.batch.live()) {
        1
    } else {
        tab(&row.batch.state)
    }
}

#[test]
fn mixed_review_is_visible_in_both_tabs_but_once_on_the_dashboard() {
    let mut app = BdmApp::from_preferences(Default::default(), false, None);
    app.surface.agent_index.capture_sample();
    app.surface.agent_index.rows[0].questions = 1;
    let (counts, rows) = app.current_tasks();
    assert_eq!(counts, [2, 1, 0]);
    assert_eq!(rows.len(), 2);
    app.surface.agent_index.rows[0].active = 0;
    assert_eq!(app.current_tasks().0, [1, 1, 0]);
    app.surface.agent_index.rows[0].batch.state = "completed".into();
    assert_eq!(app.current_tasks().0, [1, 1, 0]);
    app.surface.agent_index.rows[0].questions = 0;
    assert_eq!(app.current_tasks().0, [1, 0, 0]);
}

#[test]
fn task_filters_and_actions_stay_in_the_viewport() {
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let mut app = BdmApp::from_preferences(Default::default(), true, None);
    app.open_tasks(0);
    app.surface.agent_index.capture_sample();
    app.surface.agent_index.rows[0].batch.label = "blue_archive".repeat(20);
    for width in [440.0, 590.0, 820.0, 1176.0] {
        for query in ["", "blue_archive"] {
            app.surface.task_query = query.into();
            let output = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_width(width);
                    let right = ui.max_rect().right();
                    app.tasks_page(ui);
                    assert!(ui.min_rect().right() <= right + 1.0, "{width} {query}");
                });
            });
            assert!(output.shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "查看")
            }));
        }
    }
}

fn agent_owner(row: &TaskSummary) -> &'static str {
    if row.batch.handoff_pending.is_some() || row.batch.standby.phase.starts_with("to_") {
        "交接中"
    } else if row.human {
        "人工"
    } else if row.batch.standby.phase == "standby" {
        "备用模型"
    } else if row.batch.standby.phase == "cooperate" {
        "协同"
    } else if row.batch.standby.phase == "waiting" {
        "等待重连"
    } else if row.batch.phase == "curate" {
        "Agent"
    } else {
        "BDM"
    }
}

fn tab(state: &str) -> usize {
    match state {
        "running" | "queued" | "pending" | "prepare" | "screen" | "pausing" => 0,
        "completed" | "cancelled" | "empty" => 2,
        _ => 1,
    }
}

fn agent_task_row(ui: &mut Ui, row: &TaskSummary, title: &str, pending: bool) -> bool {
    let batch = &row.batch;
    let verify = pending && (batch.unconfirmed.is_some() || row.uncertain > 0);
    let action = if verify {
        "核对请求"
    } else if pending && row.questions > 0 {
        "去复核"
    } else {
        "查看"
    };
    let wide = ui.available_width() >= 590.0;
    let mut clicked = false;
    let mut identity = |ui: &mut Ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
        icon(ui, rect.shrink(2.0), "spark", ACCENT);
        let text = egui::Label::new(RichText::new(title).font(medium(13.0)))
            .selectable(false)
            .sense(Sense::click())
            .truncate();
        clicked |= ui
            .add(text)
            .on_hover_text(title)
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked();
    };
    let progress = |ui: &mut Ui| {
        if verify {
            let n = row.uncertain + usize::from(batch.unconfirmed.is_some());
            ui.colored_label(AMBER, format!("需核对 {n} 张"));
        } else if pending && row.questions > 0 {
            ui.colored_label(AMBER, format!("待复核 {} 张", row.questions));
        } else if let Some(problem) = &batch.problem {
            ui.add(egui::Label::new(RichText::new(problem).color(DANGER)).truncate())
                .on_hover_text(problem);
        } else if batch.state == "queued" {
            if row.total > 0 {
                ui.colored_label(MUTED, format!("{} 张", row.total));
            }
        } else if row.total > 0 {
            let count = format!("{} / {}", row.completed, row.total);
            let tip = format!("处理中 {} 张，需检查 {} 张", row.active, row.review);
            ui.colored_label(INK, count).on_hover_text(&tip);
            let free = ui.available_rect_before_wrap().width();
            if batch.live() && row.completed > 0 && free > 60.0 {
                let ratio = row.completed as f32 / row.total as f32;
                task_progress(ui, free.min(248.0), ratio).on_hover_text(tip);
            }
        } else if batch.key > 0 {
            ui.colored_label(
                MUTED,
                format!("检查 {} · 入库 {}", batch.examined, batch.imported),
            );
        }
    };
    let owner = agent_owner(row);
    let open = if wide {
        let width = ui.available_width();
        let label_width = (width * 0.32).min(420.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let layout = egui::Layout::left_to_right(egui::Align::Center);
            ui.allocate_ui_with_layout(vec2(label_width, 34.0), layout, |ui| {
                ui.set_width(label_width);
                identity(ui);
            });
            ui.allocate_ui_with_layout(vec2(68.0, 34.0), layout, |ui| {
                ui.set_width(68.0);
                ui.colored_label(MUTED, owner);
            });
            let remaining = (width - label_width - 68.0 - 94.0 - 78.0 - 32.0).max(1.0);
            ui.allocate_ui_with_layout(vec2(remaining, 34.0), layout, |ui| {
                ui.set_width(remaining);
                progress(ui);
            });
            ui.allocate_ui_with_layout(vec2(94.0, 34.0), layout, |ui| {
                ui.set_width(94.0);
                task_badge(ui, &batch.state);
            });
            ui.add_sized([78.0, 29.0], egui::Button::new(action))
                .clicked()
        })
        .inner
    } else {
        ui.horizontal(identity);
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(MUTED, owner);
            task_badge(ui, &batch.state);
            let open = ui.button(action).clicked();
            progress(ui);
            open
        })
        .inner
    };
    open || clicked
}

fn skip_detail(app: &BdmApp, id: i64) -> String {
    if app.demo || app.is_capture() {
        return "示例任务".to_owned();
    }
    let Some(path) = app.catalog.path.as_deref() else {
        return "本地数据库未打开".into();
    };
    let Some(reasons) =
        bdm_infrastructure::catalog::SqliteCatalog::connect_existing_metadata(path, true)
            .ok()
            .and_then(|repo| repo.download_skip_reasons(id).ok())
    else {
        return "未能读取跳过明细".into();
    };
    if reasons.is_empty() {
        return "该任务未留下逐图明细".into();
    }
    reasons
        .into_iter()
        .map(|(reason, n)| {
            let label = match reason.as_str() {
                "source_unavailable" => "来源不可用",
                "resolution_below_minimum" => "短边不足",
                "previously_deleted" => "曾永久删除",
                "unsupported_media_type" => "不支持的格式",
                "animated_media" => "动图",
                "file_size_limit" => "超过文件大小限制",
                "invalid_media" => "无效媒体",
                "training_master_ineligible" => "不符合训练成图条件",
                _ => "其他",
            };
            format!("{label} {n}")
        })
        .collect::<Vec<_>>()
        .join("  ·  ")
}

fn title(kind: &str) -> &'static str {
    match kind {
        "export" => "导出",
        "optimize" => "AI 标注 · 文本优化",
        "download" => "图片下载",
        "style" => "画风聚类",
        k if k.starts_with("dedup") => "去重",
        _ => "Agent 数据处理",
    }
}

impl BdmApp {
    pub(crate) fn task_matches(&self, kind: &str, label: &str, state: &str) -> bool {
        if !self.surface.show_tasks {
            return true;
        }
        let t = title(kind);
        self.surface.tasks_tab == tab(state)
            && (self.surface.task_type == 0
                || t.contains(
                    ["", "下载", "标注", "去重", "导出", "Agent", "画风"][self.surface.task_type],
                ))
            && format!("{t} {label} {}", task_label(state))
                .to_lowercase()
                .contains(&self.surface.task_query.trim().to_lowercase())
    }
    fn refresh_task_members(&mut self) {
        let query = self.surface.task_query.trim().to_lowercase();
        let index = &self.ingest.dashboard.index;
        if query.is_empty() {
            self.surface.task_members = None;
        } else if !self
            .surface
            .task_members
            .as_ref()
            .is_some_and(|(q, rev, _)| q == &query && *rev == index.revision)
        {
            let members = self
                .library
                .artists
                .iter()
                .chain(&self.library.characters)
                .filter(|c| c.tag.to_lowercase().contains(&query))
                .filter_map(|c| index.data.links.get(&c.id))
                .flatten()
                .copied()
                .collect();
            self.surface.task_members = Some((query, index.revision, members));
        }
    }

    pub(crate) fn workflow_matches(&self, j: &bdm_infrastructure::workflows::WorkflowJob) -> bool {
        if !self.surface.show_tasks {
            return true;
        }
        if self.surface.agent_index.has_workflow(j.id) {
            return false;
        }
        if self.task_matches(
            &j.kind,
            &format!("{} {}", j.id, j.full_artists.join(" ")),
            &j.state,
        ) {
            return true;
        }
        if self.surface.tasks_tab != tab(&j.state) {
            return false;
        }
        let Some((query, _, ids)) = &self.surface.task_members else {
            return false;
        };
        self.task_matches(&j.kind, query, &j.state)
            && j.ids.iter().any(|&id| ids.contains(&(id as usize)))
    }

    pub(crate) fn open_tasks(&mut self, tab: usize) {
        if self.prefs.page != Page::Dashboard || self.gallery {
            self.navigate(Page::Dashboard);
        }
        self.surface.show_tasks = true;
        self.surface.show_rounds = false;
        self.surface.agent_index.refresh();
        self.surface.tasks_tab = tab;
        self.surface.task_query.clear();
        self.surface.task_type = 0;
    }
    fn current_tasks(&self) -> ([usize; 3], Vec<SummaryRow>) {
        let mut counts = [0; 3];
        let mut rows = Vec::new();
        let index = &self.surface.agent_index;
        for row in &index.rows {
            let t = agent_tab(row);
            if t < 2 {
                counts[t] += 1;
                if t == 0 && needs_attention(row) {
                    counts[1] += 1;
                }
                rows.push((
                    t,
                    task_name(row),
                    row.batch.state.clone(),
                    Some(row.batch.key),
                ));
            }
        }
        for (_, name, state) in self.style_jobs() {
            if tab(state) != 2 {
                counts[tab(state)] += 1;
                rows.push((
                    tab(state),
                    format!("画风聚类 · {name}"),
                    state.to_owned(),
                    None,
                ));
            }
        }
        let mut submissions = std::collections::BTreeSet::new();
        for j in self
            .ingest
            .jobs
            .iter()
            .filter(|j| !j.dismissed && tab(&j.state) != 2 && !index.has_download(j.id))
        {
            if j.state == "paused" {
                continue;
            }
            let name = if let Some(key) = j.submission {
                if !submissions.insert((key, tab(&j.state))) {
                    continue;
                }
                let size = self
                    .ingest
                    .jobs
                    .iter()
                    .filter(|k| k.submission == Some(key))
                    .count();
                format!("下载 · {} 等 {size} 项", j.tag)
            } else {
                format!("下载 · {}", j.tag)
            };
            counts[tab(&j.state)] += 1;
            rows.push((tab(&j.state), name, j.state.clone(), None));
        }
        for j in self.workflows.jobs.iter().filter(|j| {
            !j.dismissed && j.state != "paused" && tab(&j.state) != 2 && !index.has_workflow(j.id)
        }) {
            counts[tab(&j.state)] += 1;
            rows.push((
                tab(&j.state),
                format!("{}  #{}", title(&j.kind), j.id),
                j.state.clone(),
                None,
            ));
        }
        if self.workflow_active() && !rows.iter().any(|row| row.0 == 0) {
            counts[0] += 1;
            rows.push((0, "数据处理".into(), "running".into(), None));
        }
        let pairs = self.pending_similarity_pairs().len();
        if pairs > 0 {
            counts[1] += 1;
            rows.push((
                1,
                format!("去重 · {pairs} 组"),
                "awaiting_approval".into(),
                None,
            ));
        }
        (counts, rows)
    }

    pub(super) fn task_summary(&mut self, ui: &mut Ui) {
        let (counts, mut rows) = self.current_tasks();
        ui.horizontal(|ui| {
            headline(ui, "任务");
            if counts[0] > 0 {
                badge(ui, &format!("进行中 {}", counts[0]), ACCENT);
            }
            if counts[1] > 0 {
                badge(ui, &format!("需处理 {}", counts[1]), AMBER);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.link("全部任务  ›").clicked() {
                    self.open_tasks(usize::from(counts[0] == 0 && counts[1] > 0));
                }
            });
        });
        ui.add_space(3.);
        if self.ingest_active() {
            ui.horizontal_wrapped(|ui| {
                ui.label("图片下载");
                self.cancel_batch_button(ui);
            });
        } else if rows.is_empty() {
            if let Some(j) = self
                .ingest
                .jobs
                .iter()
                .rev()
                .find(|j| !j.dismissed && j.state == "cancelled")
            {
                let id = j.id;
                ui.horizontal(|ui| {
                    task_badge(ui, "cancelled");
                    if ui.small_button("重试").clicked() {
                        if let Err(e) = self.start_ingest(ui.ctx(), Some(id)) {
                            self.ingest.error = Some(e);
                        }
                    }
                });
            } else if let Some(e) = self.ingest.error.as_ref().or(self.workflows.error.as_ref()) {
                ui.add(egui::Label::new(RichText::new(e).color(DANGER)).truncate())
                    .on_hover_text(e);
            } else {
                ui.add_space(15.);
                ui.weak("暂无进行中的任务");
            }
        }
        rows.sort_by_key(|r| r.0);
        for (t, name, state, key) in rows
            .into_iter()
            .take(if self.ingest_active() { 2 } else { 3 })
        {
            ui.horizontal(|ui| {
                task_badge(ui, &state);
                let label = egui::Label::new(name.as_str())
                    .selectable(false)
                    .truncate()
                    .sense(Sense::click());
                if ui
                    .add(label)
                    .on_hover_text(name)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.open_tasks(t);
                    if let Some(id) = key {
                        self.open_agent_batch(id);
                    }
                }
            });
        }
    }

    fn agent_center_rows(&mut self, ui: &mut Ui) -> bool {
        let index = &self.surface.agent_index;
        if let Some(message) = index.error {
            ui.colored_label(AMBER, message);
        }
        let query = self.surface.task_query.trim().to_lowercase();
        let category = self.surface.task_type;
        let tab = self.surface.tasks_tab;
        let mut visible = Vec::new();
        let mut waiting = Vec::new();
        for row in &index.rows {
            let batch = &row.batch;
            let section = agent_tab(row);
            let mixed = tab == 1 && section == 0 && needs_attention(row);
            if section != tab && !(tab == 0 && section == 3) && !mixed {
                continue;
            }
            let title = task_name(row);
            let category_matches = match category {
                0 | 5 => true,
                1 => batch.key > 0,
                2 => title.contains("标注"),
                3 => title.contains("去重"),
                4 => title.contains("导出"),
                _ => false,
            };
            if !category_matches {
                continue;
            }
            if !query.is_empty() {
                let desc = format!(
                    "Agent {} {} {} {} {}",
                    title,
                    agent_owner(row),
                    batch.key.abs(),
                    batch.job.unwrap_or_default(),
                    task_label(&batch.state)
                );
                if !desc.to_lowercase().contains(&query) {
                    continue;
                }
            }
            if section == 3 {
                waiting.push((row, title));
            } else {
                visible.push((row, title));
            }
        }
        let found = !visible.is_empty() || !waiting.is_empty();
        if tab == 0 {
            visible.sort_by_key(|(row, _)| row.batch.state == "queued");
        }
        let mut open = None;
        for (held, group) in [(false, visible), (true, waiting)] {
            if group.is_empty() {
                continue;
            }
            if held {
                let expanded = &mut self.surface.show_waiting;
                let arrow = if *expanded { "−" } else { "›" };
                if ui
                    .selectable_label(*expanded, format!("{arrow}  等待继续  {}", group.len()))
                    .clicked()
                {
                    *expanded = !*expanded;
                }
                if !*expanded && query.is_empty() {
                    continue;
                }
            }
            card().inner_margin(vec2(14.0, 10.0)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 6.0;
                if ui.available_width() >= 590.0 {
                    let width = ui.available_width();
                    let first = (width * 0.32).min(420.0);
                    let (rect, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
                    for (x, text) in [
                        (0.0, "任务"),
                        (first + 8.0, "执行方"),
                        (first + 84.0, "进度"),
                        (width - 180.0, "状态"),
                    ] {
                        ui.painter().text(
                            rect.left_center() + vec2(x, 0.0),
                            egui::Align2::LEFT_CENTER,
                            text,
                            medium(12.0),
                            MUTED,
                        );
                    }
                    ui.add(egui::Separator::default().spacing(4.0));
                }
                for (i, (row, title)) in group.into_iter().enumerate() {
                    if i != 0 {
                        ui.add(egui::Separator::default().spacing(4.0));
                    }
                    let batch = &row.batch;
                    let clicked = ui
                        .push_id(batch.key, |ui| {
                            ui.add_enabled_ui(index.error.is_none(), |ui| {
                                agent_task_row(ui, row, &title, tab == 1)
                            })
                            .inner
                        })
                        .inner;
                    if clicked {
                        open = Some(batch.key);
                    }
                }
            });
        }
        if let Some(key) = open {
            self.open_agent_batch(key);
        }
        found
    }

    pub(super) fn tasks_page(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            if icon_button(ui, "back", "返回总览", false).clicked() {
                self.surface.show_tasks = false;
            }
            ui.heading("任务中心");
            if icon_button(ui, "refresh", "刷新任务", false).clicked() {
                self.surface.agent_index.refresh();
                ui.ctx().request_repaint();
            }
            if ui.available_rect_before_wrap().width() > 240.0 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.task_tools(ui);
                });
            } else {
                self.task_tools(ui);
            }
        });
        ui.add_space(10.);
        ui.horizontal_wrapped(|ui| {
            let (counts, _) = self.current_tasks();
            for (i, label) in [
                format!("进行中  {}", counts[0]),
                format!("待处理  {}", counts[1]),
                "历史任务".to_owned(),
            ]
            .into_iter()
            .enumerate()
            {
                ui.selectable_value(&mut self.surface.tasks_tab, i, label);
            }
            let filtered = self.surface.task_type != 0 || !self.surface.task_query.is_empty();
            // A wrapping row reports its full width even after the tabs were drawn.
            // Using it for the spacer widens the parent and clips all row actions.
            let space = if filtered { 376.0 } else { 312.0 };
            ui.add_space((ui.available_rect_before_wrap().width() - space).max(0.0));
            let categories = ["全部任务", "下载", "标注", "去重", "导出", "Agent", "画风"];
            egui::ComboBox::from_id_salt("task_type")
                .width(88.)
                .selected_text(categories[self.surface.task_type])
                .show_ui(ui, |ui| {
                    for (i, label) in categories.into_iter().enumerate() {
                        ui.selectable_value(&mut self.surface.task_type, i, label);
                    }
                });
            ui.add(
                egui::TextEdit::singleline(&mut self.surface.task_query)
                    .hint_text("搜索任务、画师或角色")
                    .margin(egui::vec2(9.0, 8.0))
                    .desired_width(180.),
            );
            if filtered && ui.small_button("重置").clicked() {
                self.surface.task_type = 0;
                self.surface.task_query.clear();
            }
        });
        self.refresh_task_members();
        ui.add_space(10.);
        let agent_rows = self.agent_center_rows(ui);
        if self.surface.tasks_tab == 2 {
            if self.workflows.older_records && ui.button("载入全部历史记录").clicked() {
                if let Err(e) = self.load_task_history() {
                    self.workflows.error = Some(e);
                }
            }
            let mut found = agent_rows
                || self
                    .style_jobs()
                    .iter()
                    .any(|(_, tag, state)| self.task_matches("style", tag, state));
            self.style_task_rows(ui);
            let mut inspect = None;
            let mut downloads = self
                .ingest
                .jobs
                .iter()
                .filter(|j| {
                    !self.surface.agent_index.has_download(j.id)
                        && self.task_matches(
                            "download",
                            &format!("{} {} {}", j.id, j.tag, j.source_label()),
                            &j.state,
                        )
                })
                .collect::<Vec<_>>();
            downloads.sort_by_key(|j| std::cmp::Reverse(j.id));
            for j in downloads {
                found = true;
                ui.horizontal(|ui| {
                    task_badge(ui, &j.state);
                    ui.label(format!(
                        "#{}  下载 · {}  ·  {}  ·  短边 ≥ {} px",
                        j.id,
                        j.tag,
                        j.source_label(),
                        j.minimum_short_side
                    ));
                });
                let p = &j.progress;
                ui.horizontal_wrapped(|ui| {
                    for (label, value, color) in [
                        ("检查", p.examined, MUTED),
                        ("入库", p.imported, ACCENT),
                        ("重复", p.duplicates, MUTED),
                        (
                            "跳过",
                            p.skipped.saturating_sub(p.previously_deleted),
                            if p.skipped > 0 { AMBER } else { MUTED },
                        ),
                        ("失败", p.failed, if p.failed > 0 { DANGER } else { MUTED }),
                    ] {
                        ui.colored_label(color, format!("{label} {value}"));
                    }
                    if p.previously_deleted > 0 {
                        ui.weak(format!("已删除跳过 {}", p.previously_deleted));
                    }
                    if p.skipped > 0 && ui.link("跳过原因").clicked() {
                        inspect = Some(j.id);
                    }
                });
                if let Some((_, text)) = self
                    .surface
                    .skip_detail
                    .as_ref()
                    .filter(|(id, _)| *id == j.id)
                {
                    ui.weak(text);
                }
                ui.add_space(8.);
            }
            if let Some(id) = inspect {
                self.surface.skip_detail = if self
                    .surface
                    .skip_detail
                    .as_ref()
                    .is_some_and(|(previous, _)| *previous == id)
                {
                    None
                } else {
                    Some((id, skip_detail(self, id)))
                };
            }
            let mut rollback = None;
            for j in self
                .workflows
                .jobs
                .iter()
                .rev()
                .filter(|j| self.workflow_matches(j))
            {
                found = true;
                ui.horizontal(|ui| {
                    task_badge(ui, &j.state);
                    ui.label(format!(
                        "#{}  {} · {} / {}",
                        j.id,
                        title(&j.kind),
                        j.accepted.len(),
                        j.ids.len()
                    ));
                    if j.kind == "optimize"
                        && !self.demo
                        && !self.is_capture()
                        && ui.button("标注回退").clicked()
                    {
                        rollback = Some(j.id);
                    }
                });
            }
            if let Some(job) = rollback {
                self.open_annotation_history(ui.ctx(), job);
            }
            if !found {
                ui.weak("没有匹配的历史记录");
            }
        } else {
            let y = ui.cursor().top();
            self.style_task_rows(ui);
            self.ingestion_status(ui);
            self.workflow_status(ui);
            if !agent_rows && ui.cursor().top() - y < 2. {
                ui.weak(if self.surface.tasks_tab == 0 {
                    "暂无进行中的任务"
                } else {
                    "暂无需要处理的任务"
                });
            }
        }
        ui.add_space(8.);
        self.task_cleanup_controls(ui);
    }
}
