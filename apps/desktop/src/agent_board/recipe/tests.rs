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
