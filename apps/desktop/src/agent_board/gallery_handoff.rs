//! Two explicit approvals: gallery Caption fills or whole-dataset local geometry.
use super::{BdmApp, Board, DANGER, MUTED};
use bdm_infrastructure::agent::jobs::desktop_caption::{CatalogIdentity, Proposal, MAX_SELECTION};
use bdm_ports::IngestError;
use eframe::egui;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
};

#[derive(Clone)]
struct Scope {
    db: PathBuf,
    library: String,
    identity: CatalogIdentity,
    subject: Subject,
}

#[derive(Clone)]
enum Subject {
    Gallery(Vec<i64>),
    Dataset(i64, i64),
}

fn allowed(app: &BdmApp) -> bool {
    app.gallery
        && !app.demo
        && !app.is_capture()
        && !crate::paths::viewing_received_catalog()
        && app.dialog.is_none()
        && app.dataset_panel.is_none()
        && (1..=MAX_SELECTION).contains(&app.selected_media.len())
}

fn valid_ids(app: &BdmApp) -> bool {
    app.selected_media.iter().all(|id| {
        !app.pending_deletion.contains(id)
            && app.ingest.pages.as_ref().map_or_else(
                || app.ingest.stored.contains_key(id),
                |pages| pages.has(*id),
            )
    })
}

impl Scope {
    fn capture(app: &BdmApp) -> Option<Self> {
        if !allowed(app) || !valid_ids(app) {
            return None;
        }
        let db = app.catalog.path.clone()?;
        let identity = app.agent_sync.projection_file(&db)?;
        Some(Self {
            db,
            library: app.prefs.root.clone(),
            identity,
            subject: Subject::Gallery(
                app.selected_media
                    .iter()
                    .copied()
                    .map(i64::try_from)
                    .collect::<Result<Vec<_>, _>>()
                    .ok()?,
            ),
        })
    }
    fn matches(&self, app: &BdmApp) -> bool {
        let base = !app.demo
            && !app.is_capture()
            && !crate::paths::viewing_received_catalog()
            && app.dialog.is_none()
            && app.catalog.path.as_ref() == Some(&self.db)
            && app.agent_sync.projection_file(&self.db) == Some(self.identity)
            && self.library == app.prefs.root;
        base && match &self.subject {
            Subject::Gallery(ids) => {
                allowed(app)
                    && valid_ids(app)
                    && ids
                        .iter()
                        .copied()
                        .eq(app.selected_media.iter().map(|&id| id as i64))
            }
            Subject::Dataset(id, revision) => {
                app.visible_dataset_bucket_target() == Some((*id, *revision))
            }
        }
    }
}

fn friendly(e: IngestError) -> &'static str {
    if let IngestError::Feedback { code, .. } = e {
        match code {
            "plan_changed" | "dataset_conflict" | "dataset_scope_changed" | "dataset_not_found" => {
                "范围、图片或标注已更改。请返回重新预检，不会自动提交。"
            }
            "catalog_changed" => "图库已更换。请重新打开图库并重新选图。",
            "recovery_required" | "invalid_transition" => {
                "所选图片有待处理的恢复或回收记录，未新建任务。"
            }
            _ => "无法确认任务。请查工作台；不要重复建立任务。",
        }
    } else {
        "无法核对当前图库。请检查图库状态和未完成的操作，不会自动重试。"
    }
}

enum Reply {
    Prepared(Proposal),
    Submitted(i64),
}

pub(super) struct Panel {
    scope: Scope,
    pending: Option<Receiver<Result<Reply, &'static str>>>,
    prepared: Option<Proposal>,
    committing: bool,
    error: Option<&'static str>,
}

pub(super) enum Outcome {
    Stay,
    Cancel,
    Submitted(i64),
}

impl Panel {
    fn worker(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce() -> Result<Reply, IngestError> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        self.pending = Some(rx);
        if std::thread::Builder::new()
            .name("gallery-caption-handoff".into())
            .spawn(move || {
                let _ = tx.send(work().map_err(friendly));
                repaint.request_repaint();
            })
            .is_err()
        {
            self.pending = None;
            self.committing = false;
            self.error = Some("工作线程未启动，未执行操作。");
        }
    }
    fn preview(scope: Scope, ctx: &egui::Context) -> Self {
        let copy = scope.clone();
        let mut panel = Self {
            scope,
            pending: None,
            prepared: None,
            committing: false,
            error: None,
        };
        panel.worker(ctx, move || {
            match copy.subject {
                Subject::Gallery(ids) => Proposal::inspect(&copy.db, copy.identity, &ids),
                Subject::Dataset(id, rev) => {
                    Proposal::inspect_dataset(&copy.db, copy.identity, id, rev)
                }
            }
            .map(Reply::Prepared)
        });
        panel
    }
    fn confirm(&mut self, app: &BdmApp, ctx: &egui::Context) {
        if !self.scope.matches(app) || self.pending.is_some() {
            return;
        }
        if let Some(p) = self.prepared.take() {
            self.committing = true;
            self.worker(ctx, move || p.confirm().map(Reply::Submitted));
        }
    }
    fn poll(&mut self) -> Option<i64> {
        match self.pending.as_ref()?.try_recv() {
            Ok(Ok(Reply::Prepared(p))) => self.prepared = Some(p),
            Ok(Ok(Reply::Submitted(job))) => {
                self.pending = None;
                self.committing = false;
                return Some(job);
            }
            Ok(Err(e)) => self.error = Some(e),
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                self.error = Some("工作线程中断。请查看工作台确认结果。")
            }
        }
        self.pending = None;
        self.committing = false;
        None
    }
    pub(super) fn show(&mut self, app: &BdmApp, ui: &mut egui::Ui) -> Outcome {
        let matched = self.scope.matches(app);
        if let Some(id) = self.poll() {
            return if matched
                && bdm_infrastructure::agent::CatalogObserver::file_identity(&self.scope.db)
                    == Some(self.scope.identity)
            {
                Outcome::Submitted(id)
            } else {
                Outcome::Cancel
            };
        }
        let back = match &self.scope.subject {
            Subject::Gallery(ids) => {
                ui.heading("委托补全 Caption");
                ui.label(format!(
                    "仅限所选 {} 张图片，仅补缺失的图库 Caption。",
                    ids.len()
                ));
                ui.colored_label(MUTED, "不改已有文本、标签、框或裁剪，不对虚拟训练集写入。");
                ui.colored_label(
                    MUTED,
                    "确认仅创建本地任务，不启动模型、不发送图片；已连接的工作进程可能接手。",
                );
                "返回图库"
            }
            Subject::Dataset(id, rev) => {
                ui.heading("整集本地分桶");
                ui.label(format!("训练集 #{id} · 修订 {rev} · 不限于当前页"));
                if let Some(proposal) = &self.prepared {
                    ui.label(format!(
                        "已核对整集 {} 张，将创建一项任务。",
                        proposal.count()
                    ));
                }
                ui.colored_label(
                    MUTED,
                    "仅计算分桶和尺寸；不改 Caption、标签或文件，不启动模型、不发送图片。",
                );
                "返回训练集"
            }
        };
        if !matched {
            self.prepared = None;
            self.error = Some("选图或图库已变更，请返回重新预检。");
        }
        if let Some(error) = self.error {
            ui.colored_label(DANGER, error);
        }
        if self.pending.is_some() {
            ui.spinner();
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!self.committing, egui::Button::new(back))
                .clicked()
            {
                return Outcome::Cancel;
            }
            if ui
                .add_enabled(
                    matched && self.prepared.is_some() && self.pending.is_none(),
                    egui::Button::new("确认创建本地任务"),
                )
                .clicked()
            {
                self.confirm(app, ui.ctx());
            }
            Outcome::Stay
        })
        .inner
    }
}

impl BdmApp {
    pub(crate) fn gallery_caption_handoff_button(&mut self, ui: &mut egui::Ui) {
        if self.dataset_panel.is_some()
            || self.demo
            || self.is_capture()
            || crate::paths::viewing_received_catalog()
        {
            return;
        }
        let enabled = allowed(self)
            && self
                .catalog
                .path
                .as_deref()
                .is_some_and(|p| self.agent_sync.projection_file(p).is_some());
        if ui
            .add_enabled(enabled, egui::Button::new("委托补 Caption"))
            .on_disabled_hover_text("请选择 1–10000 张不在回收待办中的本地图库图片。")
            .on_hover_text("先预检所选图片；确认前不创建任务。")
            .clicked()
        {
            self.open_gallery_caption_handoff(ui.ctx());
        }
    }

    pub(crate) fn open_dataset_bucket_handoff(
        &mut self,
        ctx: &egui::Context,
        id: i64,
        revision: i64,
    ) {
        if self.demo
            || self.is_capture()
            || crate::paths::viewing_received_catalog()
            || self.dialog.is_some()
        {
            return;
        }
        let Some(db) = self.catalog.path.clone() else {
            return;
        };
        let Some(identity) = self.agent_sync.projection_file(&db) else {
            return;
        };
        self.board = Some(Board {
            gallery_handoff: Some(Panel::preview(
                Scope {
                    db,
                    identity,
                    library: self.prefs.root.clone(),
                    subject: Subject::Dataset(id, revision),
                },
                ctx,
            )),
            ..Default::default()
        });
    }

    fn open_gallery_caption_handoff(&mut self, ctx: &egui::Context) {
        if let Some(scope) = Scope::capture(self) {
            self.board = Some(Board {
                gallery_handoff: Some(Panel::preview(scope, ctx)),
                ..Default::default()
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdm_infrastructure::{agent::AgentService, catalog::SqliteCatalog};
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn render(app: &mut BdmApp, ctx: &egui::Context) -> Vec<String> {
        ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if app.board.is_some() {
                    app.board_page(ui);
                } else {
                    app.gallery_caption_handoff_button(ui);
                }
            });
        })
        .shapes
        .into_iter()
        .filter_map(|s| match s.shape {
            egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
            _ => None,
        })
        .collect()
    }
    fn wait(app: &mut BdmApp, ctx: &egui::Context, done: impl Fn(&BdmApp) -> bool) -> Vec<String> {
        let started = Instant::now();
        loop {
            let text = render(app, ctx);
            if done(app) {
                return text;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "{text:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn confirm(app: &mut BdmApp, ctx: &egui::Context) {
        let mut board = app.board.take().unwrap();
        board.gallery_handoff.as_mut().unwrap().confirm(app, ctx);
        app.board = Some(board);
    }
    #[test]
    fn selected_gallery_previews_cancels_and_confirms_the_exact_caption_job() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let db = root.join("catalog.sqlite3");
        let library = root.join("library");
        std::fs::create_dir(&library).unwrap();
        drop(SqliteCatalog::open(&db).unwrap());
        let service = AgentService::open(&db, root, &library, true).unwrap();
        let mut ids = Vec::new();
        for shade in [32u8, 102u8] {
            let image = root.join(format!("synthetic-{shade}.png"));
            image::RgbImage::from_pixel(800, 800, image::Rgb([5, 6, shade]))
                .save(&image)
                .unwrap();
            let reply=service.execute("import_local",json!({"paths":[image],"collection":"caption-test","minimum_short_side":1,"reason":"test","model":"offline"}));
            assert!(!reply.is_error, "{}", reply.metadata);
            ids.push(reply.metadata["items"][0]["id"].as_i64().unwrap());
        }
        let mut app = BdmApp::from_preferences(
            crate::model::Preferences {
                root: library.display().to_string(),
                ..Default::default()
            },
            false,
            None,
        );
        app.open_catalog(&db);
        app.navigate(crate::model::Page::Artist);
        app.gallery = true;
        app.selected_media.insert(ids[0] as usize);
        let count = || {
            SqliteCatalog::connect_existing_metadata(&db, true)
                .unwrap()
                .list_workflows()
                .unwrap()
                .len()
        };
        let before = count();
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        assert!(render(&mut app, &ctx).iter().any(|t| t == "委托补 Caption"));
        let ready = |a: &BdmApp| {
            a.board
                .as_ref()
                .and_then(|b| b.gallery_handoff.as_ref())
                .is_some_and(|p| p.prepared.is_some())
        };
        app.open_gallery_caption_handoff(&ctx);
        assert!(wait(&mut app, &ctx, ready)
            .iter()
            .any(|t| t == "确认创建本地任务"));
        assert_eq!(before, count());
        app.selected_media.insert(ids[1] as usize);
        assert!(render(&mut app, &ctx)
            .iter()
            .any(|t| t.contains("选图或图库已变更")));
        confirm(&mut app, &ctx);
        app.board = None; // closing the read-only panel
        assert_eq!(before, count());
        app.selected_media.remove(&(ids[1] as usize));
        app.open_gallery_caption_handoff(&ctx);
        wait(&mut app, &ctx, ready);
        confirm(&mut app, &ctx);
        confirm(&mut app, &ctx);
        wait(&mut app, &ctx, |a| {
            a.board
                .as_ref()
                .is_some_and(|b| b.pinned.is_some() && b.gallery_handoff.is_none())
        });
        let job = -app.board.as_ref().unwrap().pinned.unwrap();
        let observer = AgentService::open(&db, root, &library, false).unwrap();
        let status = observer.execute("job_status", json!({"job_id":job}));
        assert!(!status.is_error, "{}", status.metadata);
        assert_eq!(count(), before + 1);
        assert_eq!(status.metadata["items"].as_array().unwrap().len(), 1);
        assert_eq!(status.metadata["items"][0]["media_id"], ids[0]);
        assert_eq!(status.metadata["items"][0]["stage"], "local");
        assert_eq!(status.metadata["plan"]["outputs"], json!(["caption"]));
    }
}
