//! The desktop is a client of the same subscription operations as CLI/MCP.
//! It cannot start a schedule by loading a catalog, or invent a checkpoint.
mod worker;
use super::{icon_button, panel, task_badge, BdmApp, ACCENT, AMBER, DANGER, MUTED};
use bdm_domain::{ingest::IngestProgress, sources::SourceProvider};
use bdm_infrastructure::agent::CatalogObserver;
use eframe::egui;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    sync::mpsc::{sync_channel, Receiver, TryRecvError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
pub(crate) use worker::run_daemon;
use worker::{Action, Scope};

#[derive(Default, Clone, Copy)]
struct Page {
    after: Option<i64>,
    before: Option<i64>,
}

#[derive(Default, Deserialize)]
struct Dashboard {
    #[serde(skip)]
    needs_directory: bool,
    #[serde(default)]
    local_binding: bool,
    daemon: Option<Daemon>,
    subscriptions: Vec<Schedule>,
    next_after_id: Option<i64>,
    #[serde(default)]
    downloads: Vec<Download>,
    next_before_download_id: Option<i64>,
}

#[derive(Deserialize)]
struct Daemon {
    pid: u32,
    owner_locked: bool,
    alive: bool,
    stop_requested: bool,
}

#[derive(Deserialize)]
struct Schedule {
    subscription_id: i64,
    version: String,
    tag: String,
    source: String,
    interval_seconds: i64,
    next_due_unix: i64,
    bound_here: bool,
    state: String,
    head_state: String,
    head_download_id: i64,
    progress: IngestProgress,
}

#[derive(Deserialize)]
struct Download {
    download_id: i64,
    collection_id: i64,
    tag: String,
    source: String,
    state: String,
    progress: IngestProgress,
    eligible: bool,
    subscribed: bool,
    minimum_short_side: u32,
}

fn request_id() -> String {
    format!(
        "desktop-subscription-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )
}

impl Schedule {
    fn control(&self, command: &str) -> Action {
        Action::subscription(
            json!({"action":"control","subscription_id":self.subscription_id,
          "expected_version":self.version,"command":command}),
        )
    }

    fn change(&self, minutes: i64) -> Action {
        Action::subscription(
            json!({"action":"reschedule","subscription_id":self.subscription_id,
         "expected_version":self.version,"interval_seconds":minutes*60}),
        )
    }

    fn due(&self) -> bool {
        self.bound_here && self.state == "active" && self.head_state == "completed"
    }

    fn revision(&self) -> Value {
        json!({"subscription_id":self.subscription_id,"expected_version":self.version})
    }
}

fn expedite(rows: Vec<Value>) -> Action {
    Action::subscription(json!({"action":"expedite","items":rows}))
}

impl Download {
    fn subscribe(&self, minutes: i64) -> Action {
        Action::subscription(json!({"action":"create","request_id":request_id(),
          "download_id":self.download_id,"collection_id":self.collection_id,
          "source":self.source,"interval_seconds":minutes*60}))
    }
}

fn datestr(unix: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    match unix.saturating_sub(now) {
        i64::MIN..=0 => "已到期，等待领取".to_owned(),
        1..=59 => "1 分钟内".to_owned(),
        rest => format!("{} 分钟后", rest.saturating_add(59) / 60),
    }
}

fn counters(ui: &mut egui::Ui, p: &IngestProgress) {
    ui.colored_label(
        MUTED,
        format!(
            "已检查 {}  ·  入库 {}  ·  重复 {}  ·  跳过 {}  ·  失败 {}",
            p.examined, p.imported, p.duplicates, p.skipped, p.failed
        ),
    );
}

fn job_buttons(ui: &mut egui::Ui, id: i64, state: &str, action: &mut Option<Action>) {
    let (command, title) = match state {
        "queued" | "running" => ("pause", "暂停下载"),
        "paused" => ("resume", "继续下载"),
        "deferred" | "failed" => ("retry", "重试下载"),
        _ => return,
    };
    if ui.button(title).clicked() {
        *action = Some(Action::Call(
            "download_control",
            json!({"download_id":id,"action":command}),
        ));
    }
}

type ResultPage = Result<(Dashboard, Option<String>), String>;
pub(super) struct Panel {
    data: Option<Dashboard>,
    last: Option<Instant>,
    pending: Option<Receiver<ResultPage>>,
    page: Page,
    scope: Option<Scope>,
    notice: Option<String>,
    error: Option<String>,
    query: String,
    collection: Option<(usize, String)>,
    source: &'static str,
    interval_minutes: i64,
    confirm_start: bool,
    confirm_cancel: Option<i64>,
    edit: Option<(i64, i64, String)>,
}

impl Panel {
    pub fn new(app: &BdmApp) -> Self {
        let scope = app.catalog.path.as_ref().and_then(|catalog| {
            Some(Scope {
                catalog: catalog.clone(),
                project: crate::paths::project_root(),
                library: app.prefs.root.clone().into(),
                identity: CatalogObserver::file_identity(catalog)?,
            })
        });
        Self {
            data: None,
            last: None,
            pending: None,
            scope,
            page: Page::default(),
            notice: None,
            error: None,
            query: String::new(),
            collection: None,
            source: "safebooru",
            interval_minutes: 360,
            confirm_start: false,
            confirm_cancel: None,
            edit: None,
        }
    }

    fn dispatch(&mut self, ctx: &egui::Context, action: Action) {
        if self.pending.is_some() {
            return;
        }
        let Some(scope) = self.scope.clone() else {
            return;
        };
        let page = self.page;
        let (send, receive) = sync_channel(1);
        let paint = ctx.clone();
        if !matches!(action, Action::Observe) {
            self.notice = None;
        }
        self.last = Some(Instant::now());
        let spawn = std::thread::Builder::new()
            .name("bdm-subscription-ui".into())
            .spawn(move || {
                let _ = send.send(scope.run(page, action));
                paint.request_repaint();
            });
        if spawn.is_ok() {
            self.pending = Some(receive);
        } else {
            self.error = Some("无法创建订阅读取任务。".into());
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = self.pending.as_ref() {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(300));
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    self.error = Some("同步中断，请刷新后核对结果。".into())
                }
                Ok(Ok((data, notice))) => {
                    self.data = Some(data);
                    self.error = None;
                    if notice.is_some() {
                        self.notice = notice;
                    }
                }
                Ok(Err(error)) => self.error = Some(error),
            }
            self.pending = None;
            self.last = Some(Instant::now());
        }
        ctx.request_repaint_after(Duration::from_secs(5));
        if self
            .last
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
            && self.error.is_none()
        {
            self.dispatch(ctx, Action::Observe);
        }
    }

    fn first_run(&self, minimum: u32) -> Action {
        let mut args =
            json!({"request_id":request_id(),"source":self.source,"minimum_short_side":minimum});
        if let Some((id, _)) = &self.collection {
            args["collection_id"] = json!(id);
            Action::Call("download_submit", args)
        } else {
            args["query"] = json!(self.query.trim());
            Action::Call("download_query_submit", args)
        }
    }

    fn new_query(&mut self, app: &BdmApp, ui: &mut egui::Ui, action: &mut Option<Action>) {
        panel().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong("首次下载");
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("subscription-collection")
                    .width(160.0)
                    .selected_text(
                        self.collection
                            .as_ref()
                            .map_or("输入作品或组合标签", |c| &c.1),
                    )
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.collection, None, "输入作品或组合标签");
                        let filter = self.query.trim();
                        for (kind, rows) in [
                            ("画师", &app.library.artists),
                            ("角色", &app.library.characters),
                            ("合集", &app.library.queries),
                        ] {
                            for c in rows
                                .iter()
                                .filter(|c| {
                                    c.provider != SourceProvider::Pixiv && c.tag.contains(filter)
                                })
                                .take(24)
                            {
                                let name = format!("{kind} · {}", c.tag);
                                ui.selectable_value(
                                    &mut self.collection,
                                    Some((c.id, name.clone())),
                                    name,
                                );
                            }
                        }
                    });
                ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .char_limit(512)
                        .hint_text("标签 / 搜索已存收藏")
                        .desired_width(185.0),
                )
                .on_hover_text(
                    "先输入片段再展开收藏。选中收藏后按该收藏下载；自定义多个正向标签以空格分隔。",
                );
                egui::ComboBox::from_id_salt("subscription-source")
                    .selected_text(self.source)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.source, "safebooru", "Safebooru · General");
                        ui.selectable_value(&mut self.source, "danbooru", "Danbooru");
                        ui.selectable_value(&mut self.source, "gelbooru", "Gelbooru");
                    });
                let valid = self.collection.is_some()
                    || bdm_domain::catalog::normalize_download_query(&self.query).is_some();
                if ui
                    .add_enabled(valid, egui::Button::new("加入下载队列"))
                    .clicked()
                {
                    self.page.before = None;
                    *action = Some(self.first_run(app.prefs.minimum_short_side));
                }
            });
            ui.colored_label(
                MUTED,
                format!(
                    "固定来源 · 最短边 {} px · 首次下载完成并核对范围后，才可启用定时订阅。",
                    app.prefs.minimum_short_side
                ),
            );
        });
    }

    fn controls(&mut self, ui: &mut egui::Ui, d: &Dashboard, action: &mut Option<Action>) {
        ui.horizontal_wrapped(|ui| {
            if let Some(owner) = d.daemon.as_ref().filter(|v| v.owner_locked) {
                self.confirm_start = false;
                let state = if owner.stop_requested {
                    "正在停止"
                } else if owner.alive {
                    "后台服务在线"
                } else {
                    "心跳暂未更新"
                };
                ui.colored_label(ACCENT, format!("{state} · PID {}", owner.pid));
                ui.label("在线不代表已启用定时刷新。");
                if !owner.stop_requested
                    && ui
                        .button("停止后台服务")
                        .on_hover_text("停止整个图库的后台服务，不只是本页订阅。")
                        .clicked()
                {
                    *action = Some(Action::Call(
                        "daemon_stop",
                        json!({"expected_pid":owner.pid}),
                    ));
                }
            } else {
                ui.colored_label(MUTED, "未检测到后台服务");
                if ui
                    .add_enabled(d.local_binding, egui::Button::new("启动定时服务…"))
                    .clicked()
                {
                    self.confirm_start = true;
                }
            }
        });
        if self.confirm_start {
            ui.colored_label(AMBER,"将启动独立进程，允许写入本机图库并运行队列中其他已有任务。到期订阅会联网下载，退出界面后继续，直到停止服务。");
            ui.horizontal(|ui| {
                if ui.button("确认启动并启用定时刷新").clicked() {
                    self.confirm_start = false;
                    *action = Some(Action::Start);
                }
                if ui.button("取消").clicked() {
                    self.confirm_start = false;
                }
            });
        }
    }

    fn schedules(&mut self, ui: &mut egui::Ui, d: &Dashboard, action: &mut Option<Action>) {
        ui.horizontal_wrapped(|ui| {
            ui.strong("定时订阅");
            let ready: Vec<_> = d
                .subscriptions
                .iter()
                .filter(|r| r.due())
                .map(Schedule::revision)
                .collect();
            if ui
                .add_enabled(
                    !ready.is_empty(),
                    egui::Button::new(format!("本页立即更新（{}）", ready.len())),
                )
                .clicked()
            {
                *action = Some(expedite(ready));
            }
            if self.page.after.is_some() && ui.button("首页").clicked() {
                self.page.after = None;
                *action = Some(Action::Observe);
            }
            if d.next_after_id.is_some() && ui.button("下一页").clicked() {
                self.page.after = d.next_after_id;
                *action = Some(Action::Observe);
            }
        });
        ui.colored_label(
            MUTED,
            "立即更新只提前下一次到期时间。暂停订阅不打断已领取的下载。",
        );
        if d.subscriptions.is_empty() {
            ui.label("暂无订阅。可从下方已完成的固定来源下载启用。");
        }
        for r in &d.subscriptions {
            ui.push_id(("subscription", r.subscription_id), |ui| {
                ui.horizontal_wrapped(|ui| {
                    let state = match r.state.as_str() {
                        "active" => "已启用",
                        "paused" => "已暂停",
                        "blocked" => "等待修复",
                        "cancelled" => "已取消",
                        _ => "未知",
                    };
                    ui.strong(format!("#{}  {} · {}", r.subscription_id, r.tag, r.source));
                    ui.label(format!("{state} · 每 {} 分钟", r.interval_seconds / 60));
                    if !r.bound_here {
                        ui.colored_label(AMBER, "非本机授权");
                        return;
                    }
                    if r.state == "cancelled" {
                        return;
                    }
                    if r.state == "active" {
                        ui.colored_label(MUTED, datestr(r.next_due_unix))
                            .on_hover_text(format!("Unix: {}", r.next_due_unix));
                        if ui.button("暂停订阅").clicked() {
                            *action = Some(r.control("pause"));
                        }
                        if ui
                            .add_enabled(r.due(), egui::Button::new("立即更新"))
                            .clicked()
                        {
                            *action = Some(expedite(vec![r.revision()]));
                        }
                    } else if ui
                        .add_enabled(r.head_state == "completed", egui::Button::new("恢复订阅"))
                        .clicked()
                    {
                        *action = Some(r.control("resume"));
                    }
                    if ui.button("修改周期").clicked() {
                        self.edit = Some((
                            r.subscription_id,
                            r.interval_seconds / 60,
                            r.version.clone(),
                        ));
                    }
                    if ui.button("取消订阅…").clicked() {
                        self.confirm_cancel = Some(r.subscription_id);
                    }
                });
                if let Some((id, minutes, version)) = &mut self.edit {
                    if *id == r.subscription_id {
                        let close = ui
                            .horizontal(|ui| {
                                ui.add(
                                    egui::DragValue::new(minutes)
                                        .range(30..=43200)
                                        .suffix(" 分钟"),
                                );
                                if *version != r.version {
                                    ui.colored_label(AMBER, "记录已更新，请重新编辑。");
                                }
                                if ui
                                    .add_enabled(
                                        *version == r.version,
                                        egui::Button::new("保存周期"),
                                    )
                                    .clicked()
                                {
                                    *action = Some(r.change(*minutes));
                                    return true;
                                }
                                ui.button("放弃").clicked()
                            })
                            .inner;
                        if close {
                            self.edit = None;
                        }
                    }
                }
                if self.confirm_cancel == Some(r.subscription_id) {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(AMBER, "取消后不能恢复该计划，下载历史仍保留。");
                        if ui.button("确认取消订阅").clicked() {
                            self.confirm_cancel = None;
                            *action = Some(r.control("cancel"));
                        }
                        if ui.button("返回").clicked() {
                            self.confirm_cancel = None;
                        }
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("最近下载 #{}", r.head_download_id));
                    task_badge(ui, &r.head_state);
                    counters(ui, &r.progress);
                    if r.bound_here && r.state != "cancelled" {
                        job_buttons(ui, r.head_download_id, &r.head_state, action);
                    }
                });
                ui.separator();
            });
        }
    }

    fn downloads(&mut self, ui: &mut egui::Ui, d: &Dashboard, action: &mut Option<Action>) {
        ui.horizontal_wrapped(|ui| {
            ui.strong("固定来源下载");
            ui.label("新订阅周期");
            ui.add(
                egui::DragValue::new(&mut self.interval_minutes)
                    .range(30..=43200)
                    .suffix(" 分钟"),
            );
            if self.page.before.is_some() && ui.button("最新").clicked() {
                self.page.before = None;
                *action = Some(Action::Observe);
            }
            if d.next_before_download_id.is_some() && ui.button("更早一页").clicked() {
                self.page.before = d.next_before_download_id;
                *action = Some(Action::Observe);
            }
        });
        if d.downloads.is_empty() {
            ui.label("本页暂无可展示的固定来源任务。");
        }
        for job in &d.downloads {
            ui.push_id(("download", job.download_id), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "#{}  {} · {} · {} px",
                        job.download_id, job.tag, job.source, job.minimum_short_side
                    ));
                    task_badge(ui, &job.state);
                    if job.subscribed {
                        ui.colored_label(ACCENT, "已订阅");
                    } else if job.eligible {
                        if ui.button("启用订阅").clicked() {
                            *action = Some(job.subscribe(self.interval_minutes));
                        }
                    } else if job.state == "completed" {
                        ui.colored_label(MUTED, "进度或来源不满足增量要求");
                    } else {
                        job_buttons(ui, job.download_id, &job.state, action);
                    }
                });
                counters(ui, &job.progress);
                ui.separator();
            });
        }
    }

    pub fn show(&mut self, app: &BdmApp, ui: &mut egui::Ui) -> bool {
        let mut close = false;
        let mut action = None;
        ui.horizontal(|ui| {
            close = icon_button(ui, "back", "返回工作台", false).clicked();
            ui.heading("下载订阅");
            if ui
                .add_enabled(self.pending.is_none(), egui::Button::new("刷新"))
                .clicked()
            {
                action = Some(Action::Observe);
            }
        });
        if close {
            return true;
        }
        if self.scope.is_none() || app.catalog.error.is_some() {
            ui.colored_label(
                AMBER,
                "图库未就绪或卷不支持文件身份核对。请先打开本地图库。",
            );
            return false;
        }
        self.poll(ui.ctx());
        if let Some(message) = &self.notice {
            ui.colored_label(ACCENT, message);
        }
        if let Some(error) = &self.error {
            ui.colored_label(DANGER, error);
        }
        if let Some(data) = self.data.take() {
            ui.add_enabled_ui(self.pending.is_none() && self.error.is_none(), |ui| {
                if data.needs_directory {
                    ui.label(format!("尚未建立图库目录：{}", app.prefs.root));
                    if ui.button("建立图库目录").clicked() {
                        action = Some(Action::CreateDirectory);
                    }
                    return;
                }
                self.controls(ui, &data, &mut action);
                ui.add_space(8.0);
                self.new_query(app, ui, &mut action);
                ui.add_space(12.0);
                self.schedules(ui, &data, &mut action);
                ui.add_space(12.0);
                self.downloads(ui, &data, &mut action);
            });
            self.data = Some(data);
        } else if self.error.is_none() {
            ui.colored_label(MUTED, "正在读取订阅…");
        }
        if let Some(action) = action {
            self.dispatch(ui.ctx(), action);
        }
        false
    }
}

#[cfg(test)]
mod tests;
