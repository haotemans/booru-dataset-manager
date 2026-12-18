use super::*;
use bdm_infrastructure::catalog::SqliteCatalog;
use std::time::{Duration, Instant};

fn render(app: &mut BdmApp, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
    ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1050., 720.),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.board_page(ui));
        },
    )
}

fn wait(app: &mut BdmApp, ctx: &egui::Context, ready: impl Fn(&BdmApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready(app) {
        render(app, ctx, vec![]);
        assert!(Instant::now() < deadline, "Agent board did not settle");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn position_of(
    app: &mut BdmApp,
    ctx: &egui::Context,
    predicate: impl Fn(&str) -> bool,
) -> egui::Pos2 {
    let frame = render(app, ctx, vec![]);
    frame
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(t) if predicate(t.galley.text()) => {
                Some(t.pos + t.galley.size() * 0.5)
            }
            _ => None,
        })
        .expect("Expected UI control not visible at 1050×720")
}

fn click(app: &mut BdmApp, ctx: &egui::Context, pos: egui::Pos2) -> egui::FullOutput {
    render(app, ctx, vec![egui::Event::PointerMoved(pos)]);
    let event = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    render(app, ctx, vec![event(true)]);
    render(app, ctx, vec![event(false)])
}

fn button(app: &mut BdmApp, ctx: &egui::Context, label: &str) -> egui::FullOutput {
    let p = position_of(app, ctx, |text| text == label);
    click(app, ctx, p)
}

fn panel(app: &BdmApp) -> &Panel {
    app.board.as_ref().unwrap().recipe.as_ref().unwrap()
}

fn edit(app: &mut BdmApp, ctx: &egui::Context, pasted: &str) {
    let p = position_of(app, ctx, |text| text.starts_with("{\n"));
    click(app, ctx, p);
    render(
        app,
        ctx,
        vec![
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            },
            egui::Event::Paste(pasted.to_string()),
        ],
    );
    assert_eq!(panel(app).text, pasted, "egui did not replace editor text");
}

#[test]
fn workbench_reads_frozen_recipe_and_only_copies_server_validated_json() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("catalog.sqlite3");
    let library = dir.path().join("library");
    std::fs::create_dir(&library).unwrap();
    let repo = SqliteCatalog::open(&db).unwrap();
    let original = json!({"version":1,"minimum_short_side":960,"illustration_minimum":8.5});
    let original_id = {
        let service = AgentService::open(&db, dir.path(), &library, true).unwrap();
        let reply = service.execute(
            "pipeline",
            json!({"action":"submit","query":"cloud","request_id":"fixture-board","recipe":original}),
        );
        assert!(!reply.is_error, "{}", reply.metadata);
        reply.metadata["download_id"].as_i64().unwrap()
    };
    let before = std::fs::read(&db).unwrap();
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
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    wait(&mut app, &ctx, |app| {
        app.board.as_ref().unwrap().data.selected == Some(original_id)
    });
    button(&mut app, &ctx, "筛选配方");
    wait(&mut app, &ctx, |app| panel(app).pending.is_none());
    assert!(panel(&app).validated, "{:?}", panel(&app).error);
    let copy = button(&mut app, &ctx, "复制配方")
        .platform_output
        .copied_text;
    assert_eq!(serde_json::from_str::<Value>(&copy).unwrap(), original);

    let unauthorized =
        json!({"version":1,"minimum_short_side":400,"illustration_minimum":7,"max_uploads":99})
            .to_string();
    edit(&mut app, &ctx, &unauthorized);
    assert!(!panel(&app).validated);
    assert!(button(&mut app, &ctx, "复制配方")
        .platform_output
        .copied_text
        .is_empty());
    button(&mut app, &ctx, "预检配方");
    wait(&mut app, &ctx, |app| panel(app).pending.is_none());
    assert!(panel(&app).error.as_deref().unwrap().contains("不支持"));
    assert!(button(&mut app, &ctx, "复制配方")
        .platform_output
        .copied_text
        .is_empty());

    button(&mut app, &ctx, "读入默认");
    wait(&mut app, &ctx, |app| panel(app).pending.is_none());
    assert_eq!(
        serde_json::from_str::<Value>(&panel(&app).text).unwrap()["minimum_short_side"],
        800
    );
    let custom = json!({"version":1,"minimum_short_side":1100,"illustration_minimum":6.25});
    edit(&mut app, &ctx, &custom.to_string());
    button(&mut app, &ctx, "预检配方");
    wait(&mut app, &ctx, |app| panel(app).pending.is_none());
    let copy = button(&mut app, &ctx, "复制配方")
        .platform_output
        .copied_text;
    assert_eq!(serde_json::from_str::<Value>(&copy).unwrap(), custom);
    button(&mut app, &ctx, &format!("读入批次 #{original_id}"));
    wait(&mut app, &ctx, |app| panel(app).pending.is_none());
    assert_eq!(
        serde_json::from_str::<Value>(&panel(&app).text).unwrap(),
        original
    );

    let service = AgentService::open(&db, dir.path(), &library, false).unwrap();
    let status = service.execute(
        "pipeline",
        json!({"action":"status","download_id":original_id}),
    );
    assert_eq!(status.metadata["recipe"], original);
    assert_eq!(status.metadata["download_state"], "queued");
    assert_eq!(status.metadata["uploads"], 0);
    assert_eq!(
        repo.list_jobs().unwrap().len(),
        1,
        "GUI must not queue any jobs"
    );
    assert_eq!(std::fs::read_dir(library).unwrap().count(), 0);
    assert_eq!(std::fs::read(db).unwrap(), before);
}

#[test]
fn same_path_and_reused_batch_id_cannot_load_or_copy_a_stale_recipe() {
    let dir = tempfile::tempdir().unwrap();
    let active = dir.path().join("catalog.sqlite3");
    let held = dir.path().join("held.sqlite3");
    let replacement = dir.path().join("replacement.sqlite3");
    let library = dir.path().join("library");
    std::fs::create_dir(&library).unwrap();
    let enqueue = |db: &Path, tag: &str, side: u32| {
        drop(SqliteCatalog::open(db).unwrap());
        let service = AgentService::open(db, dir.path(), &library, true).unwrap();
        let reply = service.execute(
            "pipeline",
            json!({
                "action":"submit","query":tag,"request_id":"fixture-replace",
                "recipe":{"version":1,"minimum_short_side":side,"illustration_minimum":7.0}
            }),
        );
        assert!(!reply.is_error, "{}", reply.metadata);
        // Switch fresh fixtures to rollback journals before exchanging only the
        // SQLite files. No WAL from one catalog may ever be attached to another.
        drop(service);
        let db = rusqlite::Connection::open(db).unwrap();
        let mode: String = db
            .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
        reply.metadata["download_id"].as_i64().unwrap()
    };
    let id = enqueue(&active, "catalog_a", 768);
    assert_eq!(enqueue(&replacement, "catalog_b", 1234), id);

    let mut app = BdmApp::from_preferences(
        crate::model::Preferences {
            root: library.display().to_string(),
            ..Default::default()
        },
        false,
        None,
    );
    app.catalog.path = Some(active.clone());
    app.open_board();
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let shows = |app: &BdmApp, tag: &str| {
        app.board
            .as_ref()
            .unwrap()
            .data
            .batches
            .iter()
            .any(|b| b.key == id && b.label == tag)
    };
    wait(&mut app, &ctx, |app| shows(app, "catalog_a"));
    app.board.as_mut().unwrap().last = Some(Instant::now());
    std::fs::rename(&active, &held).unwrap();
    std::fs::rename(&replacement, &active).unwrap();
    let output = button(&mut app, &ctx, "筛选配方");
    assert!(output.platform_output.copied_text.is_empty());
    let board = app.board.as_ref().unwrap();
    assert!(
        board.recipe.is_none(),
        "stale A selection read B at the same path"
    );
    assert_eq!(board.control_error.as_deref(), Some(REFRESH_CATALOG));

    // Refresh loads B's own identity and selection, which the user can now view.
    wait(&mut app, &ctx, |app| shows(app, "catalog_b"));
    button(&mut app, &ctx, "筛选配方");
    wait(&mut app, &ctx, |app| panel(app).pending.is_none());
    assert_eq!(
        serde_json::from_str::<Value>(&panel(&app).text).unwrap()["minimum_short_side"],
        1234,
    );
    std::fs::rename(&active, &replacement).unwrap();
    std::fs::rename(&held, &active).unwrap();

    // Even an already-validated payload cannot be copied after a catalog swap.
    let output = button(&mut app, &ctx, "复制配方");
    assert!(output.platform_output.copied_text.is_empty());
    assert!(!panel(&app).validated);
    assert!(panel(&app).text.is_empty());
    assert_eq!(panel(&app).error.as_deref(), Some(REFRESH_CATALOG));
    assert_eq!(std::fs::read_dir(library).unwrap().count(), 0);
}

#[test]
fn desktop_named_preset_survives_restart_and_explicitly_queues_a_frozen_zero_upload_pipeline() {
    use eframe::App;
    // Use real eframe serialization on disk, without a native desktop or external service.
    struct Store(PathBuf);
    impl eframe::Storage for Store {
        fn get_string(&self, key: &str) -> Option<String> {
            assert_eq!(key, eframe::APP_KEY);
            std::fs::read_to_string(&self.0).ok()
        }
        fn set_string(&mut self, key: &str, value: String) {
            assert_eq!(key, eframe::APP_KEY);
            std::fs::write(&self.0, value).unwrap();
        }
        fn flush(&mut self) {}
    }
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("catalog.sqlite3");
    let lib = dir.path().join("library");
    std::fs::create_dir(&lib).unwrap();
    let repo = SqliteCatalog::open(&db).unwrap();
    let mut store = Store(dir.path().join("settings.ron"));
    let open = |store: &Store| {
        let mut prefs: crate::model::Preferences =
            eframe::get_value(store, eframe::APP_KEY).unwrap_or_default();
        prefs.root = lib.display().to_string();
        let mut app = BdmApp::from_preferences(prefs, false, None);
        app.catalog.path = Some(db.clone());
        app.open_board();
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        button(&mut app, &ctx, "筛选配方");
        wait(&mut app, &ctx, |app| panel(app).pending.is_none());
        (app, ctx)
    };
    let paste_field = |app: &mut BdmApp, ctx: &egui::Context, hint, value: &str| {
        let p = position_of(app, ctx, |s| s == hint);
        click(app, ctx, p);
        render(app, ctx, vec![egui::Event::Text(value.into())]);
    };
    let custom = json!({"version":1, "minimum_short_side":987, "illustration_minimum":8.25});
    let (mut app, ctx) = open(&store);
    edit(&mut app, &ctx, &custom.to_string());
    button(&mut app, &ctx, "预检配方");
    wait(&mut app, &ctx, |app| panel(app).pending.is_none());
    paste_field(&mut app, &ctx, "个人配方名称", "低带宽");
    button(&mut app, &ctx, "另存个人配方");
    assert_eq!(app.prefs.screening_presets.len(), 1);
    app.save(&mut store);
    drop(app);
    assert!(repo.list_jobs().unwrap().is_empty());

    let (mut app, ctx) = open(&store);
    assert_eq!(
        serde_json::from_str::<Value>(&panel(&app).text).unwrap()["minimum_short_side"],
        800
    );
    button(&mut app, &ctx, "读入个人配方");
    button(&mut app, &ctx, "低带宽");
    wait(&mut app, &ctx, |app| panel(app).pending.is_none());
    assert_eq!(
        serde_json::from_str::<Value>(&panel(&app).text).unwrap(),
        custom
    );
    paste_field(&mut app, &ctx, "Safebooru 标签组合", "stone");
    button(&mut app, &ctx, "预览新任务");
    button(&mut app, &ctx, "取消预览");
    assert!(repo.list_jobs().unwrap().is_empty());
    button(&mut app, &ctx, "预览新任务");
    button(&mut app, &ctx, "确认加入下载与筛选队列");
    wait(&mut app, &ctx, |_| !repo.list_jobs().unwrap().is_empty());
    let jobs = repo.list_jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    let reader = AgentService::open(&db, dir.path(), &lib, false).unwrap();
    let receipt = reader.execute("pipeline", json!({"action":"status", "download_id":job.id}));
    assert!(!receipt.is_error, "{}", receipt.metadata);
    assert_eq!(receipt.metadata["recipe"], custom);
    assert_eq!(receipt.metadata["max_uploads"], 0);
    assert_eq!(receipt.metadata["uploads"], 0);
    assert_eq!(receipt.metadata["download_state"], "queued");
    assert_eq!(job.tag, "stone");
    assert_eq!(
        job.source_mode,
        bdm_domain::sources::DownloadSource::Safebooru
    );
    assert_eq!(std::fs::read_dir(lib).unwrap().count(), 0);
}
