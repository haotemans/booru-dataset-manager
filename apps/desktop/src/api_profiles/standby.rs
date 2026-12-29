use crate::{
    agent_board::limits::{amount, usd},
    app::BdmApp,
    model::ApiProfile,
    theme::*,
    widgets::primary,
};
use bdm_infrastructure::agent::standby::{self, Profile};
use eframe::egui;

pub(crate) struct Editor {
    profile: Profile,
    price: String,
    installed: bool,
    invalid: Option<String>,
}

impl BdmApp {
    pub(crate) fn capture_standby_settings(&mut self) {
        if !self.is_capture() {
            return;
        }
        let api = ApiProfile {
            id: "sample".into(),
            name: "本机视觉服务".into(),
            model: "Vision".into(),
            endpoint: "http://127.0.0.1:8000/v1".into(),
            concurrency: 1,
            request: bdm_config::AiRequestSettings {
                send_images: true,
                ..Default::default()
            },
            ..Default::default()
        };
        self.api_profiles.standby = Some(Editor {
            profile: Profile {
                id: api.id.clone(),
                no_auth: true,
                ledger_path: "receipts/{request_id}".into(),
                ..Default::default()
            },
            price: "0".into(),
            installed: false,
            invalid: None,
        });
        self.prefs.profiles = vec![api];
    }

    pub(super) fn forget_standby(id: &str) -> Result<(), String> {
        standby::remove_profile(&crate::paths::project_root(), id)
            .map_err(|_| "无法撤销原模型绑定，请检查本机配置目录。".to_string())
    }
    pub(crate) fn edit_standby(&mut self, api: &ApiProfile) {
        if self
            .api_profiles
            .standby
            .as_ref()
            .is_some_and(|e| e.profile.id == api.id)
        {
            self.api_profiles.standby = None;
            return;
        }
        let existing = standby::profiles(&crate::paths::project_root())
            .into_iter()
            .find(|p| p.id == api.id);
        let installed = existing.is_some();
        let mut profile = existing.unwrap_or_else(|| Profile {
            timeout_seconds: (api.request.timeout_seconds as u32).clamp(5, 300),
            registration: crate::model::new_profile_id(),
            ..Default::default()
        });
        profile.id = api.id.clone();
        profile.name = api.name.clone();
        profile.endpoint = url::Url::parse(api.endpoint.trim())
            .map(|u| u.to_string().trim_end_matches('/').to_string())
            .unwrap_or_default();
        profile.model = api.model.trim().to_owned();
        self.api_profiles.standby = Some(Editor {
            price: profile
                .max_cost_microusd
                .map(|v| usd(u64::from(v)))
                .unwrap_or_default(),
            profile,
            installed,
            invalid: None,
        });
    }
    pub(crate) fn standby_settings(&mut self, ui: &mut egui::Ui, api: &ApiProfile) {
        let live = !self.demo && !self.is_capture();
        let Some(editor) = self
            .api_profiles
            .standby
            .as_mut()
            .filter(|e| e.profile.id == api.id)
        else {
            return;
        };
        let p = &mut editor.profile;
        let mut close = false;
        let mut note = None;
        ui.add_space(4.0);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("备用模型").font(medium(15.0)));
            ui.colored_label(MUTED, "只保存模型能力。调用前需在任务中心单独授权本批。");
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("单次费用上限  USD");
            ui.add(
                egui::TextEdit::singleline(&mut editor.price)
                    .margin(egui::vec2(8.0, 6.0))
                    .desired_width(112.0)
                    .hint_text("如 0.025"),
            );
            ui.label("输出上限");
            ui.add(egui::DragValue::new(&mut p.max_tokens).range(128..=65536));
            ui.label("超时");
            ui.add(
                egui::DragValue::new(&mut p.timeout_seconds)
                    .range(5..=300)
                    .suffix(" 秒"),
            );
        });
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(MUTED, "支持联合标注、纠错");
            ui.checkbox(&mut p.review, "图片审核");
            ui.checkbox(&mut p.crop, "智能裁剪");
            ui.checkbox(&mut p.no_auth, "无需密钥");
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("查账路径");
            let w = (ui.available_width() - 10.0).clamp(160.0, 420.0);
            ui.add(
                egui::TextEdit::singleline(&mut p.ledger_path)
                    .margin(egui::vec2(8.0, 6.0))
                    .desired_width(w)
                    .hint_text("可选，例如 receipts/{request_id}"),
            );
        });
        ui.colored_label(
            MUTED,
            "仅向原服务地址查询。未配置查账路径时，费用不明的请求会保留预留金额。",
        );
        if let Some(error) = &editor.invalid {
            ui.colored_label(DANGER, error);
        }
        ui.horizontal_wrapped(|ui|{
            if ui.add_enabled_ui(live&&api.request.send_images,|ui|primary(ui,"保存备用模型")).inner.clicked(){
                let price=editor.price.trim();
                p.max_cost_microusd=amount(price).and_then(|n|u32::try_from(n).ok());
                p.ledger_path=p.ledger_path.trim().to_owned();
                let result=if !price.is_empty()&&p.max_cost_microusd.is_none(){
                    Err("请填写有效的美元金额，最多 6 位小数。")
                }else if !p.no_auth && !self.api_profiles.store.load(&api.id).is_ok_and(|k|k.is_some_and(|k|k.endpoint==p.endpoint)){
                    Err("请先在 API 配置中保存匹配此服务的密钥。")
                }else if p.validate().is_err(){
                    Err("请检查模型名、HTTPS 地址和相对路径。路径需包含 {request_id}，仅本地模型可填零费用。")
                }else{
                    standby::save_profile(&crate::paths::project_root(),p).map_err(|_|"未保存，请检查本机配置目录。")
                };
                match result{
                    Ok(())=>{close=true;note=Some("备用模型已保存，未发起调用。");},
                    Err(e)=>editor.invalid=Some(e.to_owned()),
                }
            }
            if ui.button("收起").clicked(){close=true;}
            if editor.installed&&ui.add_enabled(live,egui::Button::new("取消备用资格")).clicked(){
                match Self::forget_standby(&api.id){
                    Ok(())=>{note=Some("已停止向该模型派发新请求。");close=true;},
                    Err(err)=>editor.invalid=Some(err),
                }
            }
        });
        if close {
            self.api_profiles.standby = None;
        }
        if let Some(msg) = note {
            self.notify(ui.ctx(), msg);
        }
    }
}
