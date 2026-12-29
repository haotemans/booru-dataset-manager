use super::*;
use crate::agent_board::task_name;
use bdm_infrastructure::agent::monitor::TaskSummary;

fn agent_tab(row: &TaskSummary) -> usize {
    if row.batch.state == "paused" {
        3
    } else if row.batch.unconfirmed.is_some() && row.batch.state != "screen" {
        1
    } else {
        tab(&row.batch.state)
    }
}

fn agent_owner(row: &TaskSummary) -> &'static str {
    if row.batch.handoff_pending.is_some() {
        "交接中"
    } else if row.human {
        "人工"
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
    pub(super) fn task_summary(&mut self, ui: &mut Ui) {
        let mut counts = [0; 3];
        let mut rows = Vec::new();
        let index = &self.surface.agent_index;
        for row in &index.rows {
            let t = agent_tab(row);
            if t < 2 {
                counts[t] += 1;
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
        for j in self
            .ingest
            .jobs
            .iter()
            .filter(|j| !j.dismissed && tab(&j.state) != 2 && !index.has_download(j.id))
        {
            counts[tab(&j.state)] += 1;
            rows.push((
                tab(&j.state),
                format!("下载 · {}", j.tag),
                j.state.clone(),
                None,
            ));
        }
        for j in self
            .workflows
            .jobs
            .iter()
            .filter(|j| !j.dismissed && tab(&j.state) != 2 && !index.has_workflow(j.id))
        {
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
            ui.horizontal(|ui| {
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
            if section != tab && !(tab == 0 && section == 3) {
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
        let mut open = None;
        for (held, group) in [(false, visible), (true, waiting)] {
            if group.is_empty() {
                continue;
            }
            if held {
                let expanded = &mut self.surface.show_waiting;
                let arrow = if *expanded { "⌄" } else { "›" };
                if ui
                    .selectable_label(*expanded, format!("{arrow}  等待继续  {}", group.len()))
                    .clicked()
                {
                    *expanded = !*expanded;
                }
                if !*expanded {
                    continue;
                }
            }
            for (row, title) in group {
                let batch = &row.batch;
                let owner = agent_owner(row);
                let subtitle = if row.total > 0 {
                    format!("{owner}  ·  已完成 {} / {}", row.completed, row.total)
                } else if batch.key > 0 {
                    format!(
                        "{owner}  ·  已检查 {} 张，入库 {} 张",
                        batch.examined, batch.imported
                    )
                } else {
                    owner.to_owned()
                };
                let verify = batch.unconfirmed.is_some() && batch.state != "screen";
                let clicked = task_row(
                    ui,
                    TaskRow {
                        kind: "spark",
                        title: &title,
                        subtitle: &subtitle,
                        state: &batch.state,
                        action: Some(if verify { "核对" } else { "查看" }),
                        enabled: index.error.is_none(),
                        error: batch.problem.as_deref(),
                    },
                    |ui| {
                        if verify {
                            ui.colored_label(AMBER, "有未确认请求");
                        }
                        if row.active > 0 {
                            ui.colored_label(ACCENT, format!("处理中 {}", row.active));
                        }
                        if row.review > 0 {
                            ui.colored_label(AMBER, format!("需检查 {}", row.review));
                        }
                        if row.total > 0 && batch.live() && ui.available_width() > 96.0 {
                            let ratio = row.completed as f32 / row.total as f32;
                            ui.add(
                                egui::ProgressBar::new(ratio)
                                    .desired_height(5.0)
                                    .desired_width(ui.available_width().min(200.0))
                                    .fill(ACCENT),
                            );
                        }
                    },
                );
                if clicked {
                    open = Some(batch.key);
                }
            }
        }
        if let Some(key) = open {
            self.open_agent_batch(key);
        }
        found
    }

    pub(super) fn tasks_page(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("‹ 总览").clicked() {
                self.surface.show_tasks = false;
            }
            ui.heading("任务中心");
            if icon_button(ui, "refresh", "刷新任务", false).clicked() {
                self.surface.agent_index.refresh();
                ui.ctx().request_repaint();
            }
            self.task_tools(ui);
        });
        ui.add_space(10.);
        ui.horizontal_wrapped(|ui| {
            for (i, label) in ["进行中", "待处理", "历史任务"].into_iter().enumerate() {
                ui.selectable_value(&mut self.surface.tasks_tab, i, label);
            }
            ui.separator();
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
                    .hint_text("搜索画师或任务")
                    .desired_width(180.),
            );
            if ui.small_button("重置").clicked() {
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
                });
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
