//! Personal settings contain thresholds only, never a query, provider grant or upload budget.
use super::{Request, Scope};
use crate::{app::BdmApp, model::Preferences};
use bdm_infrastructure::agent::{service::ScreeningRecipe, AgentService};
use eframe::egui;
use std::sync::mpsc::{self, Receiver, TryRecvError};

const MAX_PRESETS: usize = 32;
#[derive(Default)]
pub(super) struct Presets {
    name: String,
    remove_name: Option<String>,
    query: String,
    staged: Option<Submission>,
    sending: Option<Receiver<Result<i64, String>>>,
    notice: String,
}

#[derive(Clone)]
struct Submission {
    request_id: String,
    query: String,
    validated_text: String,
    recipe: ScreeningRecipe,
}

impl Submission {
    fn prepare(query: &str, text: &str) -> Result<Self, &'static str> {
        let query =
            bdm_domain::catalog::normalize_download_query(query).ok_or("请输入有效的标签组合。")?;
        let recipe = serde_json::from_str(text).map_err(|_| "请先预检筛选配方。")?;
        Ok(Self {
            request_id: format!("desktop-screen-{}", crate::model::new_profile_id()),
            query,
            recipe,
            validated_text: text.to_owned(),
        })
    }
    fn send(self, scope: Scope) -> Result<i64, String> {
        scope.catalog.check()?;
        if crate::paths::viewing_received_catalog() {
            return Err("接收图库不能从此面板创建下载任务。".into());
        }
        AgentService::queue_screening_from_desktop(
            (&scope.catalog.path, &scope.project, &scope.library),
            scope.catalog.identity,
            self.request_id,
            self.query,
            self.recipe,
        )
        .map_err(|_| "提交结果尚未确认。请核对工作台；在本页重试会沿用相同请求编号。".to_owned())
    }
}

impl Presets {
    fn save(&self, prefs: &mut Preferences, text: &str) -> Result<(), &'static str> {
        let name = self.name.trim();
        if name.is_empty()
            || name.chars().count() > 32
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        {
            return Err("名称限 1–32 个字母、数字、汉字、空格、横线或下划线。");
        }
        if prefs.screening_presets.contains_key(name) {
            return Err("已有同名配方。请换名另存；已保存配方不会被覆盖。");
        }
        if prefs.screening_presets.len() >= MAX_PRESETS {
            return Err("最多保存 32 个个人筛选配方。");
        }
        let recipe = serde_json::from_str(text).map_err(|_| "配方格式错误。")?;
        prefs.screening_presets.insert(name.to_owned(), recipe);
        Ok(())
    }
    pub(super) fn controls(
        &mut self,
        app: &mut BdmApp,
        ui: &mut egui::Ui,
        scope: &Scope,
        validated: bool,
        text: &str,
        reload: &mut Option<Request>,
    ) {
        if let Some(rx) = self.sending.as_ref() {
            match rx.try_recv() {
                Ok(Ok(id)) => {
                    self.notice =
                        format!("已提交批次 #{id}。可在工作台查看或暂停；已冻结本次阈值。");
                    self.sending = None;
                    self.staged = None;
                    self.query.clear();
                }
                Ok(Err(message)) => {
                    self.notice = message;
                    self.sending = None;
                }
                Err(TryRecvError::Empty) => {
                    ui.spinner();
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    self.notice = "提交回执中断，请核对工作台或使用相同编号重试。".into();
                    self.sending = None;
                }
            }
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("bdm-personal-screening-presets")
                .selected_text("读入个人配方")
                .show_ui(ui, |ui| {
                    if app.prefs.screening_presets.is_empty() {
                        ui.weak("尚未保存配方");
                    }
                    for (name, recipe) in &app.prefs.screening_presets {
                        if ui.selectable_label(false, name).clicked() {
                            self.name = name.clone();
                            self.remove_name = None;
                            if let Ok(raw) = serde_json::to_string(recipe) {
                                *reload = Some(Request::Validate(raw));
                            }
                            self.notice.clear();
                            self.staged = None;
                        }
                    }
                });
            if ui
                .add(
                    egui::TextEdit::singleline(&mut self.name)
                        .hint_text("个人配方名称")
                        .char_limit(32)
                        .desired_width(135.),
                )
                .changed()
            {
                self.remove_name = None;
            }
            if ui
                .add_enabled(
                    validated && reload.is_none(),
                    egui::Button::new("另存个人配方"),
                )
                .clicked()
            {
                self.notice = match scope
                    .catalog
                    .check()
                    .and_then(|_| self.save(&mut app.prefs, text))
                {
                    Ok(()) => "已加入本机偏好，随桌面设置保存。".into(),
                    Err(e) => e.into(),
                };
            }
        });
        let name = self.name.trim().to_owned();
        if app.prefs.screening_presets.contains_key(&name) {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        validated && reload.is_none(),
                        egui::Button::new("更新同名配方"),
                    )
                    .on_hover_text("仅替换个人设置中的阈值，已提交批次保持原值。")
                    .clicked()
                {
                    self.notice = match scope.catalog.check().and_then(|_| {
                        let value = serde_json::from_str(text).map_err(|_| "配方格式错误。")?;
                        app.prefs.screening_presets.insert(name.clone(), value);
                        Ok(())
                    }) {
                        Ok(()) => "已更新个人配方；不影响已有任务。".into(),
                        Err(message) => message.into(),
                    };
                }
                if self.remove_name.as_ref() == Some(&name) {
                    if ui.button(format!("确认移除「{name}」")).clicked() {
                        self.notice = match scope.catalog.check() {
                            Ok(()) => {
                                app.prefs.screening_presets.remove(&name);
                                self.name.clear();
                                "已移除个人配方，批次、图库及当前草稿未更改。".into()
                            }
                            Err(message) => message.into(),
                        };
                        self.remove_name = None;
                    }
                    if ui.button("保留配方").clicked() {
                        self.remove_name = None;
                    }
                } else if ui.button("移除配方…").clicked() {
                    self.remove_name = Some(name.clone());
                }
            });
        }
        if !crate::paths::viewing_received_catalog() {
            ui.horizontal_wrapped(|ui| {
                ui.label("新下载批次");
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut self.query)
                            .hint_text("Safebooru 标签组合")
                            .char_limit(512)
                            .desired_width(180.),
                    )
                    .changed()
                {
                    self.staged = None;
                    self.notice.clear();
                }
                if ui
                    .add_enabled(
                        validated
                            && reload.is_none()
                            && self.staged.is_none()
                            && !self.query.trim().is_empty(),
                        egui::Button::new("预览新任务"),
                    )
                    .clicked()
                {
                    match Submission::prepare(&self.query, text) {
                        Ok(plan) => {
                            self.staged = Some(plan);
                            self.notice.clear();
                        }
                        Err(message) => self.notice = message.into(),
                    }
                }
            });
            if !validated
                || reload.is_some()
                || self
                    .staged
                    .as_ref()
                    .is_some_and(|p| p.validated_text != text)
            {
                self.staged = None;
            }
            if let Some(plan) = self.staged.clone() {
                ui.label(format!("Safebooru：{}；最低短边 {} px，美学线 {}。将下载匹配作品并筛选本批新增图片。在线后台服务可立即联网，未设下载张数上限。模型上传额度为零。", plan.query, plan.recipe.minimum_short_side, plan.recipe.illustration_minimum));
                ui.horizontal_wrapped(|ui| {
                    if ui.button("确认加入下载与筛选队列").clicked() {
                        let (tx, rx) = mpsc::channel();
                        let scope = scope.clone();
                        let ctx = ui.ctx().clone();
                        match std::thread::Builder::new()
                            .name("bdm-recipe-submit".into())
                            .spawn(move || {
                                let _ = tx.send(plan.send(scope));
                                ctx.request_repaint();
                            }) {
                            Ok(_) => self.sending = Some(rx),
                            Err(_) => self.notice = "无法启动本次提交，请重试。".into(),
                        }
                    }
                    if ui.button("取消预览").clicked() {
                        self.staged = None;
                    }
                });
            }
        }
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdm_infrastructure::catalog::SqliteCatalog;
    use serde_json::json;
    #[test]
    fn approved_submission_replays_without_duplicate_and_wrong_catalog_cannot_receive_it() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [dir.path().join("a.sqlite3"), dir.path().join("b.sqlite3")];
        let a = SqliteCatalog::open(&paths[0]).unwrap();
        let b = SqliteCatalog::open(&paths[1]).unwrap();
        let mut scope = Scope {
            catalog: super::super::CatalogBinding::capture(&paths[0]).unwrap(),
            project: dir.path().to_owned(),
            library: dir.path().to_owned(),
        };
        let raw =
            json!({"version":1,"minimum_short_side":1000,"illustration_minimum":6.75}).to_string();
        let plan = Submission::prepare("cloud sky", &raw).unwrap();
        let first = plan.clone().send(scope.clone()).unwrap();
        assert_eq!(plan.clone().send(scope.clone()).unwrap(), first);
        assert_eq!(a.list_jobs().unwrap().len(), 1);
        scope.catalog.path = paths[1].clone();
        assert!(plan.send(scope).is_err());
        assert!(b.list_jobs().unwrap().is_empty());
        assert!(Submission::prepare("user:secret", &raw).is_err());
        assert!(Submission::prepare("cloud", r#"{"version":1,"minimum_short_side":1000,"illustration_minimum":7,"allow_google_upload":true}"#).is_err());
    }
}
