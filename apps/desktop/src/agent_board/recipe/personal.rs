//! Personal settings contain thresholds only, never a query, provider grant or upload budget.
use super::{Request, Scope};
use crate::{app::BdmApp, model::Preferences};
use eframe::egui;

const MAX_PRESETS: usize = 32;
#[derive(Default)]
pub(super) struct Presets {
    name: String,
    remove_name: Option<String>,
    notice: String,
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
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
    }
}
