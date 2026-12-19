//! The local, native consent surface. No JSON tool can create a grant.
use super::{BdmApp, DANGER, MUTED};
use bdm_infrastructure::agent::{AgentService, CatalogObserver, CleanupReview};
use bdm_ports::IngestError;
use eframe::egui;
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{SystemTime, UNIX_EPOCH},
};

type Reply = Result<Event, &'static str>;
enum Event {
    Preview(AgentService, CleanupReview),
    State(Option<Value>),
}
#[derive(Clone)]
struct Scope {
    db: PathBuf,
    library: PathBuf,
    project: PathBuf,
    identity: (u64, u64, SystemTime),
}
impl Scope {
    fn check(&self) -> Result<(), &'static str> {
        if CatalogObserver::file_identity(&self.db) == Some(self.identity) {
            Ok(())
        } else {
            Err("图库已更换，重新打开再检查。")
        }
    }
    fn service(&self, writes: bool) -> Result<AgentService, &'static str> {
        self.check()?;
        let s =
            AgentService::open_for_local_cleanup(&self.db, &self.project, &self.library, writes)
                .map_err(|_| "无法安全打开图库。请先检查未完成的恢复。")?;
        self.check()?;
        Ok(s)
    }
    fn matches(&self, app: &BdmApp) -> bool {
        app.catalog.path.as_ref() == Some(&self.db)
            && self.library.as_path() == std::path::Path::new(&app.prefs.root)
            && app.agent_sync.projection_file(&self.db) == Some(self.identity)
            && !crate::paths::viewing_received_catalog()
    }
}
fn message(e: IngestError) -> &'static str {
    match e {
        IngestError::Feedback {
            code: "cleanup_disabled",
            ..
        } => "当前版本禁止发放或推进这类永久清理授权。",
        IngestError::Feedback {
            code: "cleanup_protected",
            ..
        } => "选中项有受保护内容、引用、链接或未完工作，未授权整批。请核对选中图片。",
        IngestError::Feedback {
            code: "cleanup_scope_changed" | "invalid_cleanup_scope",
            ..
        } => "清理清单或有效期已变，请重新预检；未替你重试。",
        IngestError::Feedback {
            code: "recovery_required",
            ..
        } => "发现已有删除中断记录，必须先复核。没有开始下一项。",
        _ => "无法确认本步结果，请刷新授权状态。不要重复授权或删除。",
    }
}

pub(super) struct Panel {
    scope: Scope,
    exact_ids: Option<Vec<i64>>,
    pending: Option<Receiver<Reply>>,
    reviewed: Option<(AgentService, CleanupReview)>,
    status: Option<Value>,
    capability: Option<String>,
    error: Option<&'static str>,
}
impl Panel {
    pub(super) fn open(app: &BdmApp, ctx: &egui::Context) -> Result<Self, &'static str> {
        let db = app.catalog.path.clone().ok_or("先打开图库。")?;
        let identity = app
            .agent_sync
            .projection_file(&db)
            .ok_or("请刷新图库后再打开清理授权。")?;
        let scope = Scope {
            db,
            identity,
            library: PathBuf::from(&app.prefs.root),
            project: crate::paths::project_root(),
        };
        // Never silently trim the selection or substitute the visible page.
        let exact_ids = (app.dataset_panel.is_none()
            && (1..=64).contains(&app.selected_media.len()))
        .then(|| {
            app.selected_media
                .iter()
                .map(|id| {
                    if app.agent_sync.is_agent_rejection(*id) {
                        i64::try_from(*id).ok()
                    } else {
                        None
                    }
                })
                .collect::<Option<Vec<_>>>()
        })
        .flatten();
        let mut panel = Self {
            scope,
            exact_ids,
            pending: None,
            reviewed: None,
            status: None,
            capability: None,
            error: None,
        };
        panel.reload(ctx);
        Ok(panel)
    }
    fn run(&mut self, ctx: &egui::Context, task: impl FnOnce() -> Reply + Send + 'static) {
        if self.pending.is_some() {
            return;
        }
        let (ctx, (tx, rx)) = (ctx.clone(), mpsc::channel());
        self.error = None;
        if std::thread::Builder::new()
            .name("bdm-local-cleanup".into())
            .spawn(move || {
                let _ = tx.send(task());
                ctx.request_repaint();
            })
            .is_ok()
        {
            self.pending = Some(rx);
        } else {
            self.error = Some("清理线程未启动，未执行操作。");
        }
    }
    fn reload(&mut self, ctx: &egui::Context) {
        let scope = self.scope.clone();
        self.run(ctx, move || {
            scope
                .service(false)?
                .latest_rejected_cleanup()
                .map(Event::State)
                .map_err(message)
        });
    }
    fn poll(&mut self) {
        let Some(rx) = &self.pending else {
            return;
        };
        match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(Ok(Event::Preview(s, review))) => self.reviewed = Some((s, review)),
            Ok(Ok(Event::State(mut state))) => {
                let same = state.as_ref().and_then(|v| v["grant_id"].as_i64())
                    == self.status.as_ref().and_then(|v| v["grant_id"].as_i64());
                if let Some(s) = state.as_mut() {
                    if let Some(token) = s.as_object_mut().and_then(|v| v.remove("capability")) {
                        self.capability = token.as_str().map(str::to_owned);
                    } else if !same || s["state"] != "active" {
                        self.capability = None;
                    }
                } else {
                    self.capability = None;
                }
                self.status = state;
            }
            Ok(Err(message)) => self.error = Some(message),
            Err(TryRecvError::Disconnected) => {
                self.error = Some("处理已中断，先查授权状态，不要直接重试。")
            }
        }
        self.pending = None;
    }
    pub(super) fn show(&mut self, app: &mut BdmApp, ui: &mut egui::Ui) -> bool {
        self.poll();
        if !self.scope.matches(app) {
            return true;
        }
        if ui.button("返回 Agent 工作台").clicked() {
            return true;
        }
        ui.heading("永久清理授权");
        let enabled = AgentService::rejected_cleanup_enabled();
        if !enabled {
            ui.colored_label(
                DANGER,
                "当前版本禁止新授权和执行下一项。已有授权仍可查看或撤销。",
            );
        }
        ui.label("只处理明确选中的已拒绝图片。永久清理不可恢复；回收站是另一项可逆操作。");
        ui.colored_label(
            MUTED,
            "确认只发放最长 15 分钟的本次授权，不立即删除，不自动联网。",
        );
        if let Some(e) = self.error {
            ui.colored_label(DANGER, e);
        }
        if self.pending.is_some() {
            ui.spinner();
        }
        let idle = self.pending.is_none();
        if let Some((_, review)) = &self.reviewed {
            let impact = review.impact();
            let count = impact["item_count"].as_u64().unwrap_or_default();
            ui.label(format!("拟授权 {count} 张 · 封存名单及文件身份"));
            egui::ScrollArea::vertical()
                .id_salt("checked-cleanup-members")
                .max_height(152.0)
                .show(ui, |ui| {
                    if let Some(items) = impact["items"].as_array() {
                        for item in items {
                            let Some(id) = item["media_id"]
                                .as_u64()
                                .and_then(|v| usize::try_from(v).ok())
                            else {
                                continue;
                            };
                            ui.horizontal(|ui| {
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(44., 32.),
                                    egui::Sense::hover(),
                                );
                                app.paint_media(ui, rect, id);
                                ui.label(format!("#{id} · {} 个托管文件", item["file_entries"]));
                            });
                        }
                    }
                });
            let mut confirm = false;
            let mut discard = false;
            ui.horizontal_wrapped(|ui| {
                discard = ui
                    .add_enabled(idle, egui::Button::new("放弃预检"))
                    .clicked();
                confirm = ui
                    .add_enabled(
                        enabled && idle,
                        egui::Button::new("确认发放这批永久清理授权").fill(DANGER),
                    )
                    .clicked();
            });
            if discard {
                self.reviewed = None;
            }
            if confirm {
                if let Some((s, review)) = self.reviewed.take() {
                    let scope = self.scope.clone();
                    self.run(ui.ctx(), move || {
                        scope.check()?;
                        s.approve_rejected_cleanup(review)
                            .map(|status| Event::State(Some(status)))
                            .map_err(message)
                    });
                }
            }
        } else if ui
            .add_enabled(
                enabled && idle && self.exact_ids.is_some(),
                egui::Button::new("预检所选图片"),
            )
            .on_disabled_hover_text(
                "回图库明确选择 1–64 张已被 Agent 最终拒绝的图片；不会自动截取或排除任何选中项。",
            )
            .clicked()
        {
            if let Some(ids) = self.exact_ids.clone() {
                let scope = self.scope.clone();
                self.run(ui.ctx(), move || {
                    let s = scope.service(true)?;
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .ok()
                        .and_then(|v| i64::try_from(v.as_secs()).ok())
                        .ok_or("无法核对有效期。")?;
                    let review = s.review_rejected_cleanup(ids, now + 900).map_err(message)?;
                    Ok(Event::Preview(s, review))
                });
            }
        }

        ui.separator();
        let mut refresh = false;
        let mut command = None;
        ui.horizontal_wrapped(|ui|{
            refresh=ui.add_enabled(idle,egui::Button::new("刷新授权状态")).clicked();
            if let Some(s)=&self.status{
                let id=s["grant_id"].as_i64().unwrap_or_default();
                let state=s["state"].as_str().unwrap_or_default();
                let caption=match state {
                    "active"=>"授权有效","completed"=>"完成","revoked"=>"已撤销","expired"=>"过期",
                    "held"=>"中断待复核；未获证部分不会重放","blocked"=>"已停在冲突项",_=>"状态未知",
                };
                ui.label(format!("#{id} · {caption} · 已完成 {}/{}",s["completed"],s["total"]));
                let not_revoked=s["revoked_at_utc"].is_null();
                if matches!(state,"active"|"held"|"blocked") && not_revoked
                    && ui.add_enabled(idle,egui::Button::new("撤销后续权限")).clicked(){command=Some((id,false));}
                if state=="active" && ui.add_enabled(enabled && idle,egui::Button::new("本机执行下一项")).clicked(){command=Some((id,true));}
                if let Some(token)=&self.capability{
                    if state=="active"&&ui.add_enabled(enabled,egui::Button::new("复制给 Agent")).on_hover_text("仅复制本次能力到剪贴板，不会自动发送。交给可信的本机 Agent。").clicked(){
                        ui.ctx().copy_text(format!("BDM 只继续刚批准的本机清理；先用 bdm_approved_cleanup status，之后逐项 advance；不另建授权、不要重试 held，停止在过期、撤销或异常。capability: {token}"));
                    }
                }
            }
        });
        if refresh {
            self.reload(ui.ctx());
        }
        if let Some((id, advance)) = command {
            let scope = self.scope.clone();
            self.run(ui.ctx(), move || {
                let s = scope.service(true)?;
                let r = if advance {
                    s.advance_rejected_cleanup(id)
                } else {
                    s.revoke_rejected_cleanup(id)
                };
                r.map(|status| Event::State(Some(status))).map_err(message)
            });
        }
        if let Some(state) = &self.status {
            if let Some(items) = state["items"].as_array() {
                egui::ScrollArea::vertical()
                    .id_salt("cleanup-receipts")
                    .max_height(120.0)
                    .show(ui, |ui| {
                        for item in items {
                            let phase = item["phase"].as_str().unwrap_or_default();
                            if phase == "completed" {
                                let receipt = &item["receipt"];
                                ui.label(format!(
                                    "#{} · 实际取消文件项 {} · 逻辑字节 {}",
                                    item["media_id"],
                                    receipt["unlinked_file_entries"],
                                    receipt["unlinked_logical_bytes"]
                                        .as_u64()
                                        .map_or("未测".into(), |v| v.to_string())
                                ));
                            } else if matches!(phase, "held" | "intent") {
                                ui.colored_label(
                                    DANGER,
                                    format!("#{} · 文件清理未获证，不会重试", item["media_id"]),
                                );
                            }
                        }
                    });
            }
            ui.colored_label(MUTED, "逻辑字节不是腾出的磁盘空间；卷空闲变化只是观测。");
        }
        false
    }
}
