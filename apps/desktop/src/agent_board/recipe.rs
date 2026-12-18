//! Validation and frozen batch reads never mutate the catalog. Names and thresholds live in local preferences.
mod personal;
use super::{icon_button, panel, BdmApp, DANGER, MUTED};
use bdm_infrastructure::agent::{AgentService, CatalogObserver};
use eframe::egui;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::SystemTime,
};

const MAX_RECIPE_BYTES: usize = 4096;

const REFRESH_CATALOG: &str = "图库已更换或无法核验，请返回工作台刷新任务后重试。";

#[derive(Clone)]
pub(super) struct CatalogBinding {
    path: PathBuf,
    identity: (u64, u64, SystemTime),
}

impl CatalogBinding {
    pub(super) fn capture(path: &Path) -> Option<Self> {
        Some(Self {
            path: path.to_owned(),
            identity: CatalogObserver::file_identity(path)?,
        })
    }

    pub(super) fn still_current(&self) -> bool {
        CatalogObserver::file_identity(&self.path) == Some(self.identity)
    }

    fn check(&self) -> Result<(), &'static str> {
        self.still_current().then_some(()).ok_or(REFRESH_CATALOG)
    }
}

#[derive(Clone)]
struct Scope {
    catalog: CatalogBinding,
    library: PathBuf,
    project: PathBuf,
}

impl Scope {
    fn matches(&self, app: &BdmApp) -> bool {
        app.catalog.path.as_ref() == Some(&self.catalog.path)
            && self.library.as_path() == Path::new(&app.prefs.root)
    }

    fn read(&self, request: Request) -> Result<String, String> {
        let input = match &request {
            Request::Defaults => json!({"action":"preview_recipe"}),
            Request::Saved(id) => json!({"action":"status","download_id":id}),
            Request::Validate(raw) => {
                if raw.len() > MAX_RECIPE_BYTES {
                    return Err("配方不得超过 4 KiB。".into());
                }
                let recipe: Value =
                    serde_json::from_str(raw).map_err(|_| "请输入有效的配方 JSON。")?;
                // A JSON null must not silently become preview_recipe's default.
                if !recipe.is_object() {
                    return Err("配方应为一个 JSON 对象。".into());
                }
                json!({"action":"preview_recipe","recipe":recipe})
            }
        };
        self.catalog.check()?;
        let service = AgentService::open(&self.catalog.path, &self.project, &self.library, false)
            .map_err(|_| "无法读取配方，请检查图库目录和数据库权限。")?;
        self.catalog.check()?;
        let reply = service.execute("pipeline", input);
        self.catalog.check()?;
        if reply.is_error {
            return Err(match request {
                Request::Defaults => "无法读取默认筛选配方。",
                Request::Saved(_) => "无法读取该批次保存的配方。",
                Request::Validate(_) => {
                    "不支持此配方。请检查版本、字段、短边（1–16384）和美学线（0–10）。"
                }
            }
            .into());
        }
        let recipe = reply
            .metadata
            .get("recipe")
            .filter(|recipe| recipe.is_object())
            .ok_or("当前程序未返回可用的筛选配方。")?;
        serde_json::to_string_pretty(recipe).map_err(|_| "无法格式化配方。".into())
    }
}

enum Request {
    Defaults,
    Saved(i64),
    Validate(String),
}

pub(super) struct Panel {
    scope: Scope,
    download: Option<i64>,
    personal: personal::Presets,
    text: String,
    validated: bool,
    error: Option<String>,
    pending: Option<Receiver<Result<String, String>>>,
}

impl Panel {
    pub(super) fn open(
        app: &BdmApp,
        ctx: &egui::Context,
        download: Option<i64>,
        observed: Option<&CatalogBinding>,
    ) -> Result<Self, &'static str> {
        let path = app.catalog.path.as_deref().ok_or("未打开图库。")?;
        let catalog = if download.is_some() {
            // A positive ID has meaning only in the same catalog that populated
            // the board. Do not rebind a stale batch to the current path.
            observed
                .filter(|binding| binding.path == path)
                .cloned()
                .ok_or(REFRESH_CATALOG)?
        } else {
            CatalogBinding::capture(path).ok_or(REFRESH_CATALOG)?
        };
        catalog.check()?;
        let scope = Scope {
            catalog,
            library: PathBuf::from(&app.prefs.root),
            project: crate::paths::project_root(),
        };
        let mut panel = Self {
            scope,
            download,
            personal: Default::default(),
            text: String::new(),
            validated: false,
            error: None,
            pending: None,
        };
        panel.start(ctx, download.map_or(Request::Defaults, Request::Saved));
        Ok(panel)
    }

    fn start(&mut self, ctx: &egui::Context, req: Request) {
        self.validated = false;
        self.error = None;
        let (tx, rx) = mpsc::channel();
        let scope = self.scope.clone();
        let ctx = ctx.clone();
        self.pending = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(scope.read(req));
            ctx.request_repaint();
        });
    }

    fn poll(&mut self) {
        let Some(receiver) = &self.pending else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(text)) => match self.scope.catalog.check() {
                Ok(()) => {
                    self.text = text;
                    self.validated = true;
                }
                Err(message) => self.invalidated(message),
            },
            Ok(Err(error)) => self.error = Some(error),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => self.error = Some("读取中断，请重试。".into()),
        }
        self.pending = None;
    }

    fn invalidated(&mut self, message: &str) {
        self.text.clear();
        self.validated = false;
        self.error = Some(message.into());
    }

    pub(super) fn show(&mut self, app: &mut BdmApp, ui: &mut egui::Ui) -> bool {
        if !self.scope.matches(app) {
            return true;
        }
        self.poll();
        let close = ui
            .horizontal(|ui| {
                let close = icon_button(ui, "back", "返回 Agent 工作台", false).clicked();
                ui.heading("筛选配方");
                close
            })
            .inner;
        if close {
            return true;
        }
        ui.add_space(6.0);
        panel().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.colored_label(
                MUTED,
                "个人配方保存在本机。本页不创建任务、不联网、不写入图库。",
            );
            let ready = self.pending.is_none();
            let mut request = None;
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(ready, egui::Button::new("读入默认"))
                    .clicked()
                {
                    request = Some(Request::Defaults);
                }
                if let Some(id) = self.download {
                    if ui
                        .add_enabled(ready, egui::Button::new(format!("读入批次 #{id}")))
                        .on_hover_text("读入提交时冻结的阈值，不修改正在运行的任务。")
                        .clicked()
                    {
                        request = Some(Request::Saved(id));
                    }
                }
            });

            if ui
                .add_enabled(
                    ready,
                    egui::TextEdit::multiline(&mut self.text)
                        .font(egui::TextStyle::Monospace)
                        .desired_width(420.0_f32.min(ui.available_width()))
                        .desired_rows(6)
                        .hint_text("粘贴筛选配方 JSON"),
                )
                .changed()
            {
                self.validated = false;
                self.error = None;
            }
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        ready && !self.text.trim().is_empty(),
                        egui::Button::new("预检配方"),
                    )
                    .clicked()
                {
                    request = Some(Request::Validate(self.text.clone()));
                }
                if ui
                    .add_enabled(ready && self.validated, egui::Button::new("复制配方"))
                    .on_disabled_hover_text("请先预检当前编辑内容。")
                    .clicked()
                {
                    match self.scope.catalog.check() {
                        Ok(()) => ui.ctx().copy_text(self.text.clone()),
                        Err(message) => self.invalidated(message),
                    }
                }
                if !ready {
                    ui.spinner();
                } else if self.validated {
                    ui.colored_label(MUTED, "已验证");
                }
            });
            ui.add_enabled_ui(ready, |ui| {
                self.personal.controls(
                    app,
                    ui,
                    &self.scope,
                    self.validated,
                    &self.text,
                    &mut request,
                );
            });
            if let Some(error) = &self.error {
                ui.colored_label(DANGER, error);
            }
            if let Some(req) = request {
                self.start(ui.ctx(), req);
            }
        });
        false
    }
}

#[cfg(test)]
mod tests;
