use super::*;
use bdm_infrastructure::{agent::AgentService, catalog::SqliteCatalog};
use bdm_ports::{IngestError, MediaProvider};
use std::{path::Path, sync::atomic::AtomicBool};

struct Empty;
impl MediaProvider for Empty {
    fn posts(
        &self,
        tag: &str,
        _: Option<i64>,
    ) -> Result<Vec<bdm_domain::ingest::SourcePost>, IngestError> {
        assert_eq!(tag, "cloud sky");
        Ok(vec![])
    }
    fn download(
        &self,
        _: &bdm_domain::ingest::SourcePost,
        _: &Path,
        _: &AtomicBool,
    ) -> Result<(), IngestError> {
        panic!("empty provider has no files")
    }
}

fn render(app: &mut BdmApp, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280., 860.),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.board_page(ui));
        },
    )
}
fn click(app: &mut BdmApp, ctx: &egui::Context, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let pos = loop {
        let frame = render(app, ctx, vec![]);
        let panel = app.board.as_ref().unwrap().subscriptions.as_ref().unwrap();
        assert!(panel.error.is_none(), "{:?}", panel.error);
        let pos = frame.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == label => Some(t.pos + t.galley.size() * 0.5),
            _ => None,
        });
        if let Some(point) = pos.filter(|_| panel.pending.is_none()) {
            break point;
        }
        assert!(Instant::now() < deadline, "button {label} not found");
        std::thread::sleep(Duration::from_millis(15));
    };
    for pressed in [true, false] {
        render(
            app,
            ctx,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ],
        );
    }
    loop {
        render(app, ctx, vec![]);
        let panel = app.board.as_ref().unwrap().subscriptions.as_ref().unwrap();
        assert!(panel.error.is_none(), "{:?}", panel.error);
        if panel.pending.is_none() {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[test]
fn desktop_submits_download_subscribes_and_roundtrips_through_service() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("catalog.sqlite3");
    let library = dir.path().join("library");
    let mut repo = SqliteCatalog::open(&db).unwrap();
    let mut app = BdmApp::from_preferences(
        crate::model::Preferences {
            root: library.display().to_string(),
            ..Default::default()
        },
        false,
        None,
    );
    app.catalog.path = Some(db.clone());
    app.open_board();
    let mut panel = Panel::new(&app);
    panel.query = "cloud sky".into();
    app.board.as_mut().unwrap().subscriptions = Some(panel);
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    assert!(!library.exists());
    click(&mut app, &ctx, "建立图库目录");
    assert!(library.is_dir());
    assert!(repo.list_jobs().unwrap().is_empty());
    click(&mut app, &ctx, "加入下载队列");
    let mut job = repo.list_jobs().unwrap().remove(0);
    assert_eq!(
        job.source_mode,
        bdm_domain::sources::DownloadSource::Safebooru
    );
    assert_eq!(job.state, "queued");
    let outside = AgentService::open(&db, &crate::paths::project_root(), &library, false).unwrap();
    let list = || {
        outside
            .execute("download_subscription", json!({"action":"list"}))
            .metadata["subscriptions"]
            .clone()
    };
    assert_eq!(list(), json!([]));
    // Only the provider and ownership handoff are fixtures; no network calls.
    bdm_application::ingest::run(&Empty, &mut repo, &mut job, &AtomicBool::new(false), |_| {})
        .unwrap();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE agent_downloads SET state='completed' WHERE id=?1",
            [job.id],
        )
        .unwrap();
    click(&mut app, &ctx, "刷新");
    click(&mut app, &ctx, "启用订阅");
    let initial = list();
    assert_eq!(initial[0]["interval_seconds"], 21600);
    assert_eq!(initial[0]["bound_here"], true);
    click(&mut app, &ctx, "修改周期");
    app.board
        .as_mut()
        .unwrap()
        .subscriptions
        .as_mut()
        .unwrap()
        .edit
        .as_mut()
        .unwrap()
        .1 = 120;
    click(&mut app, &ctx, "保存周期");
    assert_eq!(list()[0]["interval_seconds"], 7200);
    click(&mut app, &ctx, "暂停订阅");
    assert_eq!(list()[0]["state"], "paused");
    click(&mut app, &ctx, "恢复订阅");
    assert_eq!(list()[0]["state"], "active");
    click(&mut app, &ctx, "立即更新");
    assert!(
        list()[0]["next_due_unix"].as_i64().unwrap()
            < initial[0]["next_due_unix"].as_i64().unwrap()
    );
    assert_eq!(repo.list_jobs().unwrap().len(), 1);
    click(&mut app, &ctx, "取消订阅…");
    click(&mut app, &ctx, "确认取消订阅");
    assert_eq!(list()[0]["state"], "cancelled");
}

#[test]
fn inactive_catalog_and_missing_worker_permissions_do_not_start_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.sqlite3");
    drop(SqliteCatalog::open(&path).unwrap());
    let scope = Scope {
        project: dir.path().into(),
        library: dir.path().into(),
        identity: CatalogObserver::file_identity(&path).unwrap(),
        catalog: path.clone(),
    };
    std::fs::rename(&path, dir.path().join("b.sqlite3")).unwrap();
    let repo = SqliteCatalog::open(&path).unwrap();
    assert!(scope
        .run(
            Page::default(),
            Action::Call(
                "download_query_submit",
                json!({"request_id":"no","source":"safebooru","query":"sky"})
            )
        )
        .is_err());
    assert!(repo.list_jobs().unwrap().is_empty());
    assert!(run_daemon(&["bdm".into(), "--subscription-worker".into()]).is_err());
}
