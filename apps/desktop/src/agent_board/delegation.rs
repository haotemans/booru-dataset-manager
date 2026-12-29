use super::{
    detail::{self, Scope, Task},
    limits::{amount, usd},
    panel, AgentService, BdmApp,
};
use crate::{theme::*, widgets::primary};
use bdm_infrastructure::agent::{
    budget::{self, Billing},
    standby::{self, Action, Command, Policy, Profile, Receipt, State},
};
use eframe::egui;
use std::time::{Duration, Instant};

struct Snapshot {
    state: State,
    profiles: Vec<Profile>,
    billing: Billing,
    receipts: Vec<Receipt>,
}
impl Snapshot {
    fn read(scope: Scope) -> Result<Self, String> {
        let db = scope.connect(true)?;
        let state = standby::read(&db, scope.job).map_err(|_| "无法读取本批授权。")?;
        let billing = budget::current(&db, scope.job).map_err(|_| "无法核对任务额度。")?;
        let receipts = standby::receipts(&db, scope.job).map_err(|_| "无法读取本批回执。")?;
        Ok(Self {
            state,
            billing,
            receipts,
            profiles: standby::profiles(&scope.project),
        })
    }
}

#[derive(Default, PartialEq)]
struct Form {
    policy: Policy,
    calls: String,
    dollars: String,
}
impl Form {
    fn load(data: &Snapshot) -> Self {
        let mut policy = data.state.policy.clone().unwrap_or_default();
        if policy.profile.is_empty() {
            if let Some(p) = data.profiles.first() {
                policy.profile = p.id.clone();
                policy.binding = p.binding();
            }
        }
        Self {
            policy,
            calls: data
                .billing
                .limits
                .calls
                .map(|n| n.to_string())
                .unwrap_or_default(),
            dollars: data.billing.limits.microusd.map(usd).unwrap_or_default(),
        }
    }
    fn command(&self, job: i64, data: &Snapshot) -> Result<Command, &'static str> {
        let p = &self.policy;
        let Some(model) = data
            .profiles
            .iter()
            .find(|m| m.id == p.profile && m.binding() == p.binding)
        else {
            return Err("请先选择当前有效的备用模型。");
        };
        let mut c = Command::new(job, Action::Configure, data.state.revision);
        c.budget_revision = Some(data.billing.limits.revision);
        if !self.calls.trim().is_empty() {
            c.calls = Some(
                self.calls
                    .trim()
                    .parse()
                    .map_err(|_| "调用上限需要填写整数。")?,
            );
        }
        if !self.dollars.trim().is_empty() {
            c.microusd = Some(amount(self.dollars.trim()).ok_or("金额最多保留 6 位小数。")?);
            if model.max_cost_microusd.is_none() {
                return Err("请先在 API 配置里设置单次费用上界。");
            }
        }
        if !model.is_local() && c.calls.is_none() && c.microusd.is_none() {
            return Err("请设置调用次数或金额上限。");
        }
        if !(p.annotate || p.correct || p.review || p.crop) {
            return Err("请选择至少一个允许接手的步骤。");
        }
        if !(p.handoff || p.quota || p.disconnect) {
            return Err("请选择至少一个接管条件。");
        }
        c.policy = Some(p.clone());
        Ok(c)
    }

    fn summary(&self, c: &Command, data: &Snapshot) -> String {
        let model = data
            .profiles
            .iter()
            .find(|m| m.binding() == self.policy.binding)
            .map_or("", |m| m.model.as_str());
        let mut caps = Vec::new();
        if let Some(limit) = c.calls {
            caps.push(format!("{limit} 次"));
        }
        if let Some(limit) = c.microusd {
            caps.push(format!("共 ${}", usd(limit)));
        }
        let limits = if caps.is_empty() {
            "本地调用不限额".to_owned()
        } else {
            format!("本批上限 {}", caps.join(" · "))
        };
        format!(
            "仅授权批次 #{} 使用 {model}，{limits}。触发后会发送当前图片和标注所需信息。",
            c.job_id
        )
    }
}

pub(super) struct Pane {
    scope: Scope,
    curate: bool,
    data: Option<Snapshot>,
    form: Form,
    pending: Option<Task<Snapshot>>,
    confirm: Option<(String, Command)>,
    error: Option<String>,
    ledger: bool,
    all: bool,
    page: usize,
    refresh: Instant,
}
impl Pane {
    pub(super) fn capture(ledger: bool) -> detail::Page {
        let data = Snapshot {
            state: State::default(),
            profiles: vec![Profile {
                id: "sample".into(),
                name: "本机视觉服务".into(),
                model: "Vision".into(),
                endpoint: "http://127.0.0.1".into(),
                max_cost_microusd: Some(25000),
                ledger_path: "receipts/{request_id}".into(),
                review: true,
                crop: true,
                ..Default::default()
            }],
            billing: Billing {
                attempts: 12,
                microusd: 168000,
                pending_microusd: 25000,
                limits: budget::Limits {
                    revision: 1,
                    calls: Some(80),
                    microusd: Some(2000000),
                },
                ..Default::default()
            },
            receipts: ["pending", "lost", "retry"]
                .into_iter()
                .enumerate()
                .map(|(i, status)| Receipt {
                    request_id: format!("bdm-example-{i:04}"),
                    media: Some(101 + i as i64),
                    model: "Vision".into(),
                    stage: "annotation".into(),
                    status: status.into(),
                    due: 0,
                    updated: 0,
                    checks: 1,
                    reserved: Some(25000),
                    paid: (i > 0).then_some(if i == 1 { 18000 } else { 0 }),
                })
                .collect(),
        };
        detail::Page::Delegation(Box::new(Self {
            scope: Scope::sample(),
            curate: true,
            form: Form::load(&data),
            data: Some(data),
            pending: None,
            confirm: None,
            error: None,
            ledger,
            all: false,
            page: 0,
            refresh: Instant::now(),
        }))
    }
    pub(super) fn open(
        scope: Scope,
        curate: bool,
        ledger: bool,
        ctx: &egui::Context,
    ) -> detail::Page {
        let pending = Some(Task::new(&scope, ctx, Snapshot::read));
        detail::Page::Delegation(Box::new(Self {
            scope,
            curate,
            data: None,
            form: Form::default(),
            pending,
            confirm: None,
            error: None,
            ledger,
            all: false,
            page: 0,
            refresh: Instant::now(),
        }))
    }
    fn submit(&mut self, ui: &egui::Ui, mut cmd: Command) {
        cmd.confirm = true;
        self.error = None;
        self.confirm = None;
        self.pending = Some(Task::new(&self.scope, ui.ctx(), move |scope| {
            let _guard = scope.connect(true)?;
            let service = AgentService::open(&scope.path, &scope.project, &scope.library, true)
                .map_err(|_| "当前图库无法打开。")?;
            if !scope.binding_current() {
                return Err(super::recipe::REFRESH_CATALOG.into());
            }
            let outcome = service.execute("job_standby", serde_json::json!(cmd));
            if outcome.is_error {
                let code = outcome.metadata["code"].as_str().unwrap_or_default();
                return Err(match code {
                    "lookup_unavailable" => "原服务未配置可用查账路径或凭据。预留金额未释放。",
                    "stale_policy" | "stale_budget" => "其他窗口已更改授权或限额。请刷新再确认。",
                    "invalid_retry" => "原请求或图片版本已变化，未重新调用。",
                    "hand_back_first" => "请先交还原 Agent，再更换模型或权限。",
                    "profile_changed" => "模型已变更，请重新选择后授权。",
                    "not_running" | "invalid_trigger" => "任务状态或授权条件不允许这次交接。",
                    _ => "未能完成操作，请刷新后核对任务状态、授权和预算。",
                }
                .into());
            }
            Snapshot::read(scope)
        }));
    }
    pub(super) fn show(&mut self, app: &mut BdmApp, ui: &mut egui::Ui) -> bool {
        if let Some(result) = Task::take(&mut self.pending, ui) {
            self.refresh = Instant::now();
            match result {
                Err(error) => self.error = Some(error),
                Ok(data) => {
                    self.form = Form::load(&data);
                    self.data = Some(data);
                    self.error = None;
                }
            }
        }
        let job = self.scope.job;
        if detail::header(
            ui,
            if self.ledger {
                "核对请求"
            } else {
                "备用模型接管"
            },
            job,
            self.pending.is_some(),
        ) {
            return true;
        }
        if !self.scope.visible(app) {
            ui.colored_label(DANGER, super::recipe::REFRESH_CATALOG);
            return false;
        }
        let busy = self.pending.is_some();
        let mut send = None;
        ui.add_enabled_ui(!busy,|ui|{
            ui.horizontal_wrapped(|ui|{
                if ui.selectable_label(!self.ledger,"本批授权").clicked(){self.ledger=false;self.confirm=None;}
                if ui.selectable_label(self.ledger,"查账记录").clicked(){self.ledger=true;self.confirm=None;}
                if ui.button("刷新").clicked(){
                    self.pending=Some(Task::new(&self.scope,ui.ctx(),Snapshot::read));self.confirm=None;
                }
            });
            if let Some(error)=&self.error{ui.colored_label(DANGER,error);}
            let Some(data)=&self.data else{return;};
            let enabled=data.state.policy.is_some();
            let active=!matches!(data.state.phase.as_str(),"agent"|"waiting");
            if let Some((msg,cmd))=&self.confirm{
                let mut cancel=false;
                panel().show(ui,|ui|{
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui|{
                        ui.colored_label(AMBER,msg);
                        if primary(ui,"确认").clicked(){send=Some(cmd.clone());}
                        cancel=ui.button("取消").clicked();
                    });
                });
                if cancel{self.confirm=None;}
            }
            egui::ScrollArea::vertical().id_salt(("delegation",self.ledger)).auto_shrink([false,false]).show(ui,|ui|{
                ui.add_enabled_ui(self.confirm.is_none(),|ui|{
                    let s=&data.state;
                    panel().show(ui,|ui|{
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui|{
                            detail::chip(ui,s.label(),if active{StatusTone::Success}else if enabled{StatusTone::Active}else{StatusTone::Quiet});
                            if let Some(p)=s.policy.as_ref(){
                                if let Some(m)=data.profiles.iter().find(|m|m.id==p.profile&&m.binding()==p.binding){
                                    ui.label(egui::RichText::new(&m.model).font(medium(15.0)));
                                }else{ui.colored_label(AMBER,"配置已变更，已停止派发");}
                                let cause=match s.cause.as_str(){
                                    "handoff"=>"主动交接","quota"=>"原 Agent 额度已用完",
                                    "session_closed"|"disconnected"|"lease_expired"=>"连接中断","resumed"=>"恢复执行",
                                    "returned"=>"已交还","cooperate"=>"原 Agent 审核，备用模型标注",_=>"",
                                };
                                if !cause.is_empty(){ui.colored_label(MUTED,cause);}
                                if s.phase=="waiting"{ui.colored_label(AMBER,format!("剩余 {} 秒",s.due.saturating_sub(now()).max(0)));}
                            }
                            if !s.message.is_empty(){ui.colored_label(MUTED,&s.message);}
                        });
                        summary(ui,&data.billing);
                        if enabled&&!self.ledger{
                            ui.horizontal_wrapped(|ui|{
                                let mut button=|ui:&mut egui::Ui,action:Action,label:&str,msg:&str|{
                                    if ui.button(label).clicked(){self.confirm=Some((msg.into(),Command::new(job,action,s.revision)));}
                                };
                                if !active && s.policy.as_ref().is_some_and(|p|p.handoff){
                                    button(ui,Action::Handoff,"立即交接","现在按已保存的授权发送本批剩余图片，可能产生费用。");
                                }
                                if s.phase=="standby"{
                                    button(ui,Action::Cooperate,"开启协同","原 Agent 负责审核与裁剪，备用模型只接手获准的标注。");
                                }
                                if matches!(s.phase.as_str(),"standby"|"cooperate"|"waiting"){
                                    let text=if s.phase=="waiting"{"取消等待"}else{"交还原 Agent"};
                                    if ui.button(text).on_hover_text("停止派新图，核对在途请求后交还。").clicked(){
                                        send=Some(Command::new(job,Action::Return,s.revision));
                                    }
                                }
                                button(ui,Action::Disable,"关闭接管","撤销本批备用授权，已发生的费用和待核对项目会保留。");
                            });
                        }
                    });
                    if self.ledger{
                        if let Some((receipt,action))=ledger(ui,data,&mut self.all,&mut self.page){
                            let mut command=Command::new(job,action,s.revision);
                            command.request_id=Some(receipt);
                            if action==Action::Check{send=Some(command);}
                            else{self.confirm=Some(("服务商已扣费且结果丢失。再次调用会产生新费用，仍受本批预算限制。".into(),command));}
                        }
                    }else if !active{
                        if options(ui,&mut self.form,data,self.curate){
                            match self.form.command(job,data) {
                                Ok(c)=>self.confirm=Some((self.form.summary(&c,data),c)),
                                Err(err)=>self.error=Some(err.into()),
                            }
                        }
                    }else if let Some(p)=&s.policy{
                        panel().show(ui,|ui|{
                            ui.set_width(ui.available_width());ui.label(egui::RichText::new("允许接手").font(medium(15.0)));
                            ui.horizontal_wrapped(|ui|{
                                for (checked,label) in [(p.annotate,"联合标注"),(p.correct,"标注纠错"),(p.review,"图片审核"),(p.crop,"智能裁剪")] {
                                    if checked{detail::chip(ui,label,StatusTone::Active);}
                                }
                            });
                            ui.colored_label(MUTED,"交还后可更改模型和步骤。在任务详情的「费用与限额」中可追加预算。");
                        });
                    }
                });
            });
            if self.ledger || active || data.state.phase=="waiting" {
                ui.ctx().request_repaint_after(Duration::from_secs(1));
                if self.refresh.elapsed()>Duration::from_secs(5) && !busy && self.pending.is_none() && self.confirm.is_none() && self.error.is_none()
                    && (active || self.form==Form::load(data)) && self.scope.live(app){
                    self.pending=Some(Task::new(&self.scope,ui.ctx(),Snapshot::read));
                }
            }
        });
        if let Some(c) = send.filter(|_| self.scope.live(app)) {
            self.submit(ui, c);
        }
        false
    }
}
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn summary(ui: &mut egui::Ui, b: &Billing) {
    ui.horizontal_wrapped(|ui| {
        let calls = b
            .limits
            .calls
            .map(|n| format!(" / {n}"))
            .unwrap_or_default();
        ui.label(format!("调用  {}{calls}", b.attempts));
        let limit = b
            .limits
            .microusd
            .map(|v| format!(" / ${}", usd(v)))
            .unwrap_or_default();
        ui.label(format!("已用  ${}{limit}", usd(b.microusd)));
        if b.reserved_microusd > 0 {
            ui.colored_label(MUTED, format!("处理中  ${}", usd(b.reserved_microusd)));
        }
        if b.pending_microusd > 0 {
            ui.colored_label(AMBER, format!("待核对  ${}", usd(b.pending_microusd)));
        }
        if b.exceeded_quote || b.missing_bounds > 0 {
            ui.colored_label(AMBER, "费用无法核实");
        } else if let Some(left) = b.remaining() {
            ui.colored_label(ACCENT, format!("可用  ${}", usd(left)));
        }
    });
}

fn option_heading(ui: &mut egui::Ui, title: &str) {
    let layout = egui::Layout::left_to_right(egui::Align::Center);
    ui.allocate_ui_with_layout(egui::vec2(106.0, 34.0), layout, |ui| {
        ui.set_min_width(106.0);
        ui.label(egui::RichText::new(title).font(medium(15.0)));
    });
}

fn options(ui: &mut egui::Ui, f: &mut Form, data: &Snapshot, curate: bool) -> bool {
    let mut clicked = false;
    panel().show(ui, |ui| {
        ui.set_width(ui.available_width());
        if data.profiles.is_empty() {
            ui.label("尚未配置备用模型");
            ui.colored_label(
                MUTED,
                "在「API 配置」中选择支持图片的服务，点击「备用模型」保存。",
            );
            return;
        }
        let p = &mut f.policy;
        let selected = ui.horizontal_wrapped(|ui| {
            option_heading(ui, "备用模型");
            let name = data
                .profiles
                .iter()
                .find(|m| m.id == p.profile && m.binding() == p.binding)
                .map(|m| m.name.as_str())
                .unwrap_or("重新选择模型");
            egui::ComboBox::from_id_salt("fallback_model")
                .width(200.)
                .selected_text(name)
                .show_ui(ui, |ui| {
                    for m in &data.profiles {
                        if ui
                            .selectable_label(
                                m.id == p.profile,
                                format!("{}  ·  {}", m.name, m.model),
                            )
                            .clicked()
                        {
                            p.profile = m.id.clone();
                            p.binding = m.binding();
                            p.review = false;
                            p.crop = false;
                        }
                    }
                });
            let selected = data
                .profiles
                .iter()
                .find(|m| m.id == p.profile && m.binding() == p.binding);
            if let Some(m) = selected {
                let support = if m.ledger_path.is_empty() {
                    "未配置查账"
                } else {
                    "支持按请求查账"
                };
                ui.colored_label(MUTED, format!("{}  ·  {support}", m.model));
            }
            selected
        });
        let Some(model) = selected.inner else {
            return;
        };
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            option_heading(ui, "允许接手");
            ui.checkbox(&mut p.annotate, "联合标注");
            ui.checkbox(&mut p.correct, "标注纠错");
            ui.add_enabled(
                curate && model.review,
                egui::Checkbox::new(&mut p.review, "图片审核"),
            );
            ui.add_enabled(
                curate && model.crop,
                egui::Checkbox::new(&mut p.crop, "智能裁剪"),
            );
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            option_heading(ui, "触发条件");
            ui.checkbox(&mut p.handoff, "主动交接");
            ui.checkbox(&mut p.quota, "明确报告额度用完");
            ui.checkbox(&mut p.disconnect, "确认断线后等待");
            ui.add_enabled(
                p.disconnect,
                egui::DragValue::new(&mut p.delay_seconds)
                    .range(0..=86400)
                    .suffix(" 秒"),
            );
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            option_heading(ui, "本批共享上限");
            ui.label("调用次数");
            ui.add(
                egui::TextEdit::singleline(&mut f.calls)
                    .margin(egui::vec2(8.0, 6.0))
                    .desired_width(84.0)
                    .hint_text("不限"),
            );
            ui.label("金额  USD");
            ui.add(
                egui::TextEdit::singleline(&mut f.dollars)
                    .margin(egui::vec2(8.0, 6.0))
                    .desired_width(110.0)
                    .hint_text("不限"),
            );
            if let Some(n) = model.max_cost_microusd {
                ui.colored_label(MUTED, format!("每次最多  ${}", usd(u64::from(n))));
            }
        });
        if p.crop {
            ui.colored_label(
                MUTED,
                "裁剪提案和双图复核分别计入调用次数，复核通过后才会应用。",
            );
        }
        ui.add_space(8.0);
        clicked = primary(
            ui,
            if data.state.policy.is_some() {
                "保存本批授权"
            } else {
                "为本批开启接管"
            },
        )
        .clicked();
    });
    clicked
}

fn ledger(
    ui: &mut egui::Ui,
    data: &Snapshot,
    all: &mut bool,
    page: &mut usize,
) -> Option<(String, Action)> {
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        let changed = ui.selectable_value(all, false, "待处理").clicked();
        if ui.selectable_value(all, true, "全部回执").clicked() || changed {
            *page = 0;
        }
    });
    let list: Vec<_> = data
        .receipts
        .iter()
        .filter(|r| {
            *all || matches!(
                r.status.as_str(),
                "pending"
                    | "checking"
                    | "lost"
                    | "stale"
                    | "invalid"
                    | "stopped"
                    | "declined"
                    | "partial"
            )
        })
        .collect();
    if list.is_empty() {
        ui.colored_label(
            MUTED,
            if data.billing.uncertain.is_empty() {
                "没有符合条件的请求。"
            } else {
                "早期请求没有绑定可验证的服务商接口，请在原服务核对。BDM 不会借查账重发图片。"
            },
        );
    }
    super::history::pagination(ui, page, list.len());
    for r in list.iter().skip(*page * 20).take(20) {
        ui.push_id(&r.request_id, |ui| {
            panel().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    detail::chip(
                        ui,
                        r.label(),
                        match r.status.as_str() {
                            "saved" | "released" => StatusTone::Success,
                            "sent" | "checking" | "proposed" | "retrieving" | "reapproved" => {
                                StatusTone::Active
                            }
                            _ => StatusTone::Attention,
                        },
                    );
                    if let Some(id) = r.media {
                        ui.label(format!("图片 #{id}"));
                    }
                    ui.label(&r.model);
                    if let Some(n) = r.paid {
                        ui.label(format!("已用  ${}", usd(n)));
                    } else if let Some(n) = r.reserved {
                        ui.label(format!("预留  ${}", usd(n)));
                    }
                    let button = match r.status.as_str() {
                        "pending" => Some(("向服务商查账", Action::Check)),
                        "lost" => Some(("再次调用…", Action::RetryLost)),
                        _ => None,
                    };
                    if let Some((label, op)) = button {
                        let hint = if op == Action::Check {
                            "仅按原请求编号查账，不重新发送图片。"
                        } else {
                            "原结果已丢失。再次调用需要确认，可能产生新费用。"
                        };
                        if ui.button(label).on_hover_text(hint).clicked() {
                            action = Some((r.request_id.clone(), op));
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    let mut id = r.request_id.chars().take(16).collect::<String>();
                    if id.len() < r.request_id.len() {
                        id.push('…');
                    }
                    if ui.link(id).on_hover_text("复制完整请求编号").clicked() {
                        ui.ctx().copy_text(r.request_id.clone());
                    }
                    ui.colored_label(
                        MUTED,
                        format!("{}  ·  已查 {} 次", super::label(&r.stage), r.checks),
                    );
                    if r.status == "pending" && r.due > now() {
                        let seconds = r.due.saturating_sub(now()).max(1);
                        ui.colored_label(MUTED, format!("{seconds} 秒后自动核对"));
                    }
                });
            });
        });
    }
    action
}
