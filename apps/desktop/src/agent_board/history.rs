use super::{
    detail::{self, Scope, Task},
    panel, BdmApp,
};
use crate::{theme::*, widgets::primary};
use bdm_infrastructure::agent::history::{
    self, Disposition, Field, Plan, Report, Selection, Target, Timeline, FIELDS,
};
use eframe::egui;
use std::collections::BTreeSet;

#[cfg(test)]
mod tests;

enum Output {
    Timeline(Timeline),
    Preview(Plan),
    Report(Report),
}
enum Command {
    Timeline(i64),
    Preview(Target, Selection),
    Lock(i64, String, Field, bool, i64),
    Apply(Plan, BTreeSet<(i64, Field)>),
}
fn execute(scope: Scope, cmd: Command) -> Result<Output, String> {
    let mut repo = scope.connect(matches!(cmd, Command::Timeline(_) | Command::Preview(..)))?;
    let media = match cmd {
        Command::Timeline(id) => id,
        Command::Preview(target, selection) => {
            return history::preview(&repo, target, selection)
                .map(Output::Preview)
                .map_err(|_| "无法读取该范围的历史，请刷新任务。".into())
        }
        Command::Apply(plan, allow) => {
            return history::apply(&mut repo, &plan, &allow)
                .map(Output::Report)
                .map_err(|_| "回退未能完成，请刷新核对版本与文件。".into())
        }
        Command::Lock(id, sha, field, lock, rev) => {
            history::set_lock(&mut repo, id, &sha, field, lock, rev)
                .map_err(|_| "图片或锁定状态已变化，请刷新。")?;
            id
        }
    };
    history::timeline(&repo, media)
        .map(Output::Timeline)
        .map_err(|_| "此图的当前版本已不可用。".into())
}

pub(super) struct Pane {
    scope: Scope,
    media: Option<i64>,
    selection: Selection,
    pending: Option<Task<Output>>,
    timeline: Option<Timeline>,
    plan: Option<Plan>,
    report: Option<Report>,
    error: Option<String>,
    allow: BTreeSet<(i64, Field)>,
    omit: BTreeSet<(i64, Field)>,
    confirm: bool,
    tab: u8,
    page: usize,
    query: String,
    field: Option<Field>,
    input: String,
}
impl Pane {
    pub(super) fn open(
        scope: Scope,
        media: Option<i64>,
        subset: Option<BTreeSet<i64>>,
        ctx: &egui::Context,
    ) -> detail::Page {
        let mut p = Self {
            scope,
            media,
            selection: Selection {
                media: subset,
                fields: FIELDS.into_iter().collect(),
                artist: String::new(),
            },
            pending: None,
            timeline: None,
            plan: None,
            report: None,
            error: None,
            allow: BTreeSet::new(),
            omit: BTreeSet::new(),
            confirm: false,
            tab: 0,
            page: 0,
            query: String::new(),
            field: None,
            input: String::new(),
        };
        if let Some(id) = media {
            p.start(ctx, Command::Timeline(id));
        }
        detail::Page::History(Box::new(p))
    }
    fn start(&mut self, ctx: &egui::Context, cmd: Command) {
        self.error = None;
        self.pending = Some(Task::new(&self.scope, ctx, move |scope| {
            execute(scope, cmd)
        }));
    }
    fn reset(&mut self) {
        self.confirm = false;
        self.plan = None;
        self.report = None;
        self.tab = 0;
        self.page = 0;
        self.field = None;
        self.allow.clear();
        self.omit.clear();
        self.query.clear();
        self.error = None;
    }
    pub(super) fn show(&mut self, app: &mut BdmApp, ui: &mut egui::Ui) -> bool {
        if let Some(result) = Task::take(&mut self.pending, ui) {
            match result {
                Err(e) => {
                    self.error = Some(e);
                    self.confirm = false;
                }
                Ok(Output::Timeline(t)) => {
                    self.timeline = Some(t);
                }
                Ok(Output::Preview(plan)) => {
                    self.reset();
                    self.plan = Some(plan);
                }
                Ok(Output::Report(report)) => {
                    self.reset();
                    self.timeline = None;
                    if report.fields > 0
                        && self.scope.live(app)
                        && app.reload_workflow_data().is_err()
                    {
                        self.error = Some("回退已保存，图库列表需刷新。".into());
                    }
                    self.report = Some(report);
                }
            }
        }
        let title = if self.report.is_some() {
            "回退结果"
        } else if self.plan.is_some() {
            "回退预览"
        } else if self.media.is_some() {
            "单图标注历史"
        } else {
            "标注回退"
        };
        let busy = self.pending.is_some();
        let job = self.scope.job;
        if detail::header(ui, title, job, busy) {
            if self.plan.is_some() || self.report.is_some() {
                self.reset();
                if let Some(id) = self.media {
                    self.start(ui.ctx(), Command::Timeline(id));
                }
                return false;
            }
            return true;
        }
        if !self.scope.visible(app) {
            ui.colored_label(DANGER, super::recipe::REFRESH_CATALOG);
            return false;
        }
        if let Some(error) = &self.error {
            ui.colored_label(DANGER, error);
        }
        let mut action = None;
        ui.add_enabled_ui(!busy, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("annotation_history", title, self.media))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if let Some(report) = &self.report {
                        panel().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "已恢复 {} 张 · {} 个字段",
                                        report.images, report.fields
                                    ))
                                    .font(medium(17.0)),
                                );
                                if report.operation > 0 && ui.button("预览撤销本次回退").clicked()
                                {
                                    action = Some(Command::Preview(
                                        Target::Undo(report.operation),
                                        all(),
                                    ));
                                }
                            });
                            if !report.skipped.is_empty() {
                                ui.colored_label(
                                    AMBER,
                                    format!("跳过 {} 个字段", report.skipped.len()),
                                );
                                pagination(ui, &mut self.page, report.skipped.len());
                                for (id, field, why) in
                                    report.skipped.iter().skip(self.page * 20).take(20)
                                {
                                    ui.label(format!("#{id}  ·  {}  ·  {why}", field.label()));
                                }
                            }
                        });
                    } else if self.plan.is_some() {
                        action = self.preview(ui);
                    } else if let Some(id) = self.media {
                        if let Some(t) = &self.timeline {
                            action = timeline(ui, id, job, t, &mut self.page, &mut self.field);
                        }
                    } else {
                        action = self.options(ui);
                    }
                });
        });
        if let Some(cmd) = action.filter(|_| self.scope.live(app)) {
            self.start(ui.ctx(), cmd);
        }
        false
    }

    fn options(&mut self, ui: &mut egui::Ui) -> Option<Command> {
        let mut cmd = None;
        panel().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new("回退范围").font(medium(16.0)));
            ui.horizontal_wrapped(|ui| {
                let label = self
                    .selection
                    .media
                    .as_ref()
                    .map(|s| format!("当前筛选 · {} 张", s.len()))
                    .unwrap_or_else(|| "整个批次".into());
                detail::chip(ui, &label, StatusTone::Active);
                ui.add(
                    egui::TextEdit::singleline(&mut self.selection.artist)
                        .margin(egui::vec2(8.0, 6.0))
                        .hint_text("画师名，可留空")
                        .desired_width(160.0),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.input)
                        .margin(egui::vec2(8.0, 6.0))
                        .hint_text("图片编号，用逗号分隔")
                        .desired_width(220.0),
                );
            });
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("标注字段").font(medium(16.0)));
                if ui.link("全选").clicked() {
                    self.selection.fields = FIELDS.into_iter().collect();
                }
                if ui.link("清空").clicked() {
                    self.selection.fields.clear();
                }
            });
            ui.horizontal_wrapped(|ui| {
                for f in FIELDS {
                    let mut on = self.selection.fields.contains(&f);
                    if ui.checkbox(&mut on, f.label()).clicked() {
                        if on {
                            self.selection.fields.insert(f);
                        } else {
                            self.selection.fields.remove(&f);
                        }
                    }
                }
            });
            ui.colored_label(
                MUTED,
                "画风标签和对应描述一同恢复。后续人工修改、已锁定字段和成图变化的内容会跳过。",
            );
            ui.add_space(8.0);
            if ui
                .add_enabled_ui(!self.selection.fields.is_empty(), |ui| {
                    primary(ui, "预览回退")
                })
                .inner
                .clicked()
            {
                let mut s = self.selection.clone();
                if !self.input.trim().is_empty() {
                    let Ok(mut ids) = self
                        .input
                        .split([',', '，', ' ', '、'])
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| s.trim().trim_start_matches('#').parse::<i64>())
                        .collect::<Result<BTreeSet<_>, _>>()
                    else {
                        self.error = Some("图片编号需要填写整数。".into());
                        return;
                    };
                    if let Some(allowed) = s.media.as_ref() {
                        ids.retain(|id| allowed.contains(id));
                    }
                    if ids.is_empty() || ids.iter().any(|id| *id <= 0) {
                        self.error = Some("请选择当前范围内的图片编号。".into());
                        return;
                    }
                    s.media = Some(ids);
                }
                cmd = Some(Command::Preview(Target::Batch(self.scope.job), s));
            }
        });
        cmd
    }

    fn preview(&mut self, ui: &mut egui::Ui) -> Option<Command> {
        let plan = self.plan.as_ref()?;
        let (ready, conflict, unchanged) = plan.counts();
        let mut cmd = None;
        let n = plan
            .rows
            .iter()
            .filter(|r| match r.state {
                Disposition::Ready => !self.omit.contains(&(r.media, r.field)),
                Disposition::LaterAgent(..) => self.allow.contains(&(r.media, r.field)),
                _ => false,
            })
            .count();
        panel().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(format!("范围  {} 张", plan.total)).font(medium(15.0)),
                );
                detail::chip(ui, &format!("可恢复 {ready}"), StatusTone::Success);
                detail::chip(ui, &format!("冲突 {conflict}"), StatusTone::Attention);
                detail::chip(ui, &format!("未改动 {unchanged}"), StatusTone::Quiet);
            });
            if plan.rows.is_empty() {
                ui.colored_label(
                    MUTED,
                    "此范围没有可回退的字段。旧版未记录的历史值无法还原。",
                );
                return;
            }
            if ready + conflict + unchanged > plan.total {
                ui.weak("部分图片同时包含可恢复和受保护的字段。");
            }
            ui.horizontal_wrapped(|ui| {
                if self.confirm {
                    let verb = if matches!(plan.target, Target::Undo(_)) {
                        "确认撤销回退"
                    } else {
                        "确认回退"
                    };
                    ui.colored_label(
                        AMBER,
                        format!(
                            "将写入 {n} 个字段，含 {} 个后续 Agent 修改。",
                            self.allow.len()
                        ),
                    );
                    if primary(ui, verb).clicked() {
                        let mut approved = plan.clone();
                        approved
                            .rows
                            .retain(|r| !self.omit.contains(&(r.media, r.field)));
                        cmd = Some(Command::Apply(approved, self.allow.clone()));
                    }
                    if ui.button("取消").clicked() {
                        self.confirm = false;
                    }
                } else {
                    if ui
                        .add_enabled_ui(n > 0, |ui| primary(ui, &format!("回退已选 {n} 个字段…")))
                        .inner
                        .clicked()
                    {
                        self.confirm = true;
                    }
                    ui.colored_label(MUTED, "列表筛选只影响查看，勾选决定写入范围。");
                }
            });
        });
        if plan.rows.is_empty() {
            return cmd;
        }
        ui.add_enabled_ui(!self.confirm, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (i, label) in ["全部", "可恢复", "冲突", "后续 Agent"].iter().enumerate()
                {
                    if ui
                        .selectable_value(&mut self.tab, i as u8, *label)
                        .clicked()
                    {
                        self.page = 0;
                    }
                }
                field_filter(ui, &mut self.field, &mut self.page);
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut self.query)
                            .margin(egui::vec2(8.0, 6.0))
                            .hint_text("图片编号、批次或执行方")
                            .desired_width(200.0),
                    )
                    .changed()
                {
                    self.page = 0;
                }
            });
            let query = self.query.trim().trim_start_matches('#').to_lowercase();
            let rows: Vec<_> = plan
                .rows
                .iter()
                .filter(|r| {
                    if self.field.is_some_and(|f| f != r.field) {
                        return false;
                    }
                    let (tab, search) = match &r.state {
                        Disposition::Ready => (1, String::new()),
                        Disposition::Blocked(why) => (2, why.clone()),
                        Disposition::LaterAgent(by, job) => (3, format!("{by} {job}")),
                        Disposition::Already => (4, String::new()),
                    };
                    (self.tab == 0 || self.tab == tab || (self.tab == 2 && tab == 3))
                        && (query.is_empty()
                            || r.media.to_string().contains(&query)
                            || search.to_lowercase().contains(&query))
                })
                .collect();
            if self.tab == 3 && !rows.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("选中筛选出的后续修改").clicked() {
                        self.allow.extend(rows.iter().map(|r| (r.media, r.field)));
                    }
                    if ui.button("清除覆盖授权").clicked() {
                        self.allow.clear();
                    }
                });
            }
            pagination(ui, &mut self.page, rows.len());
            for row in rows.iter().skip(self.page * 20).take(20) {
                let key = (row.media, row.field);
                ui.push_id(key, |ui| {
                    panel().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new(format!(
                                    "#{}   {}",
                                    row.media,
                                    row.field.label()
                                ))
                                .font(medium(14.0)),
                            );
                            match &row.state {
                                Disposition::Ready => {
                                    let mut checked = !self.omit.contains(&key);
                                    if ui.checkbox(&mut checked, "恢复").clicked() {
                                        if checked {
                                            self.omit.remove(&key);
                                        } else {
                                            self.omit.insert(key);
                                        }
                                    }
                                }
                                Disposition::LaterAgent(actor, job) => {
                                    let mut checked = self.allow.contains(&key);
                                    if ui
                                        .checkbox(
                                            &mut checked,
                                            format!("覆盖 {actor} · 批次 #{job}"),
                                        )
                                        .clicked()
                                    {
                                        if checked {
                                            self.allow.insert(key);
                                        } else {
                                            self.allow.remove(&key);
                                        }
                                    }
                                }
                                Disposition::Already => {
                                    detail::chip(ui, "当前值相同", StatusTone::Quiet)
                                }
                                Disposition::Blocked(reason) => {
                                    detail::chip(ui, reason, StatusTone::Attention)
                                }
                            }
                        });
                        differences(ui, row.field, &row.target, &row.saved, &row.current);
                    });
                });
            }
        });
        cmd
    }
}

fn all() -> Selection {
    Selection {
        fields: FIELDS.into_iter().collect(),
        ..Default::default()
    }
}
fn field_filter(ui: &mut egui::Ui, field: &mut Option<Field>, page: &mut usize) {
    egui::ComboBox::from_id_salt("history_field")
        .width(105.0)
        .selected_text(field.map(Field::label).unwrap_or("全部字段"))
        .show_ui(ui, |ui| {
            if ui.selectable_value(field, None, "全部字段").clicked() {
                *page = 0;
            }
            for f in FIELDS {
                if ui.selectable_value(field, Some(f), f.label()).clicked() {
                    *page = 0;
                }
            }
        });
}
pub(super) fn pagination(ui: &mut egui::Ui, page: &mut usize, n: usize) {
    let pages = n.div_ceil(20).max(1);
    *page = (*page).min(pages - 1);
    if pages == 1 {
        return;
    }
    ui.horizontal(|ui| {
        if ui
            .add_enabled(*page > 0, egui::Button::new("上一页"))
            .clicked()
        {
            *page = page.saturating_sub(1);
        }
        ui.colored_label(MUTED, format!("{} / {pages}", *page + 1));
        if ui
            .add_enabled(*page + 1 < pages, egui::Button::new("下一页"))
            .clicked()
        {
            *page += 1;
        }
    });
}

fn value(ui: &mut egui::Ui, label: &str, field: Field, v: &serde_json::Value) {
    let text = history::describe(field, v);
    ui.horizontal(|ui| {
        ui.colored_label(MUTED, label);
        if !text.is_empty() && ui.link("复制").clicked() {
            ui.ctx().copy_text(text.clone());
        }
    });
    if text.is_empty() {
        ui.weak("空");
    } else {
        ui.add(egui::Label::new(text).wrap());
    }
}
fn differences(
    ui: &mut egui::Ui,
    field: Field,
    before: &serde_json::Value,
    after: &serde_json::Value,
    current: &serde_json::Value,
) {
    ui.collapsing("对比内容", |ui| {
        if ui.available_width() > 700.0 {
            ui.columns(3, |cols| {
                value(&mut cols[0], "处理前 / 目标", field, before);
                value(&mut cols[1], "当次保存", field, after);
                value(&mut cols[2], "当前版本", field, current);
            });
        } else {
            value(ui, "处理前 / 目标", field, before);
            value(ui, "当次保存", field, after);
            value(ui, "当前版本", field, current);
        }
    });
}
fn timeline(
    ui: &mut egui::Ui,
    id: i64,
    job: i64,
    t: &Timeline,
    page: &mut usize,
    field: &mut Option<Field>,
) -> Option<Command> {
    let mut cmd = None;
    panel().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(format!("图片 #{id}")).font(medium(16.0)));
            field_filter(ui, field, page);
            if ui.button("刷新").clicked() {
                cmd = Some(Command::Timeline(id));
            }
        });
        ui.collapsing("当前版本与字段锁", |ui| {
            for f in FIELDS {
                let (locked, rev) = t.locks.get(&f).copied().unwrap_or_default();
                ui.push_id(f, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(if locked { "解锁" } else { "锁定" }).clicked() {
                            cmd = Some(Command::Lock(id, t.sha.clone(), f, !locked, rev));
                        }
                        if locked {
                            detail::chip(ui, "已锁定", StatusTone::Attention);
                        }
                        ui.collapsing(f.label(), |ui| value(ui, "当前值", f, &t.current[&f]));
                    });
                });
            }
        });
    });
    let changes: Vec<_> = t
        .changes
        .iter()
        .filter(|v| field.is_none_or(|f| f == v.field))
        .collect();
    if changes.is_empty() {
        ui.colored_label(MUTED, "没有该范围的版本记录。旧版未保存的变更无法回退。");
    }
    pagination(ui, page, changes.len());
    for change in changes.iter().skip(*page * 20).take(20) {
        let f = change.field;
        ui.push_id(change.seq, |ui| {
            panel().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(f.label()).font(medium(14.0)));
                    if change.job == Some(job) {
                        detail::chip(ui, "本次任务", StatusTone::Active);
                    } else if let Some(batch) = change.job {
                        ui.colored_label(MUTED, format!("批次 #{batch}"));
                    }
                    ui.label(&change.actor);
                    ui.colored_label(MUTED, format!("{} UTC", change.at));
                    if change.sha != t.sha {
                        detail::chip(ui, "成图已变化", StatusTone::Attention);
                    } else if t.locks.get(&f).is_some_and(|v| v.0) {
                        detail::chip(ui, "已锁定", StatusTone::Attention);
                    } else {
                        if change.previous_pixels.is_some() {
                            detail::chip(ui, "旧值属于其他成图", StatusTone::Attention);
                        } else if ui.button("回到处理前").clicked() {
                            cmd = Some(Command::Preview(Target::Before(change.seq), all()));
                        }
                        if ui.button("恢复此版本").clicked() {
                            cmd = Some(Command::Preview(Target::Saved(change.seq), all()));
                        }
                        if let Some(op) = change.operation {
                            if ui.button("撤销此字段回退").clicked() {
                                cmd = Some(Command::Preview(
                                    Target::Undo(op),
                                    Selection {
                                        media: Some([id].into()),
                                        fields: [f].into(),
                                        ..Default::default()
                                    },
                                ));
                            }
                        }
                    }
                });
                differences(ui, f, &change.before, &change.saved, &t.current[&f]);
            });
        });
    }
    cmd
}
