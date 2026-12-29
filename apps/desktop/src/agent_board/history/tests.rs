use super::*;
use crate::agent_board::recipe::CatalogBinding;
use bdm_infrastructure::{agent::AgentService, catalog::SqliteCatalog};
use serde_json::json;
use std::time::{Duration, Instant};

struct Screen {
    app: BdmApp,
    ctx: egui::Context,
    pane: Box<Pane>,
}

impl Screen {
    fn draw(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 570.0),
            )),
            events,
            ..Default::default()
        };
        let output = self.ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                assert!(!self.pane.show(&mut self.app, ui));
            });
        });
        assert!(self.pane.error.is_none(), "{:?}", self.pane.error);
        output
    }

    fn settled(&mut self) -> egui::FullOutput {
        let until = Instant::now() + Duration::from_secs(10);
        while self.pane.pending.is_some() {
            self.draw(vec![]);
            assert!(Instant::now() < until, "history operation timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        self.draw(vec![]);
        self.draw(vec![])
    }

    fn click(&mut self, label: &str) {
        let frame = self.settled();
        let pos = frame
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    let center = t.pos + t.galley.size() * 0.5;
                    s.clip_rect.contains(center).then_some(center)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing visible control: {label}"));
        for pressed in [true, false] {
            self.draw(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ]);
        }
        self.settled();
    }
}

#[test]
fn desktop_preview_cancel_confirm_and_undo_restore_only_the_selected_caption() {
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("catalog.sqlite3");
    let library = root.path().join("library");
    std::fs::create_dir(&library).unwrap();
    let mut repo = SqliteCatalog::open(&db).unwrap();
    let service = AgentService::open(&db, root.path(), &library, true).unwrap();
    let call = |op: &str, args| {
        let result = service.execute(op, args);
        assert!(!result.is_error, "{}", result.metadata);
        result.metadata
    };
    let input = root.path().join("square.png");
    image::RgbImage::new(800, 800).save(&input).unwrap();
    let id = call(
        "import_local",
        json!({"paths":[input],"collection":"history","minimum_short_side":1,
        "reason":"synthetic","model":"test"}),
    )["items"][0]["id"]
        .as_i64()
        .unwrap();
    repo.set_media_keep(id, true).unwrap();
    let mut job = 0;
    for i in [1, 2] {
        job = call(
            "job_submit",
            json!({"request_id":format!("batch-{i}"),"mode":"annotate",
            "media_ids":[id],"overwrite":true,"outputs":["caption"]}),
        )["job_id"]
            .as_i64()
            .unwrap();
        call("jobs_tick", json!({}));
        let claim = call("work_claim", json!({"job_id":job,"owner":"fixture"}));
        let mut work = claim["items"][0].clone();
        work["request_id"] = json!(format!("view-{i}"));
        work["payload"] = json!({});
        call("work_view", work.clone());
        work["request_id"] = json!(format!("save-{i}"));
        work["payload"] = json!({"caption":format!("Sample square version {i}."),
        "model":"test","reason":"synthetic"});
        assert_eq!(call("work_annotate", work)["next_stage"], "completed");
    }
    let mut app = BdmApp::from_preferences(
        crate::model::Preferences {
            root: library.display().to_string(),
            ..Default::default()
        },
        false,
        None,
    );
    app.catalog.path = Some(db.clone());
    let binding = CatalogBinding::capture(&db).unwrap();
    let scope = Scope::new(&app, job, &binding).unwrap();
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let selected = Some([id].into());
    let detail::Page::History(pane) = Pane::open(scope.clone(), None, selected, &ctx) else {
        unreachable!()
    };
    let mut ui = Screen { app, ctx, pane };
    let media = repo.media_by_id(id).unwrap().unwrap();
    assert!(media.keep);
    let pixels = std::fs::read(&media.path).unwrap();
    let check = |expected: usize, caption: &str| {
        let t = history::timeline(&repo, id).unwrap();
        let changes = t.changes.iter().filter(|c| c.field == Field::Caption);
        assert_eq!(changes.count(), expected);
        assert_eq!(t.current[&Field::Caption]["content"], caption);
        assert_eq!(repo.media_by_id(id).unwrap().unwrap(), media);
        assert_eq!(std::fs::read(&media.path).unwrap(), pixels);
    };
    ui.click("预览回退");
    assert_eq!(ui.pane.plan.as_ref().unwrap().counts(), (1, 0, 0));
    ui.click("回退已选 1 个字段…");
    assert!(ui.pane.confirm);
    ui.click("取消");
    assert!(!ui.pane.confirm);
    check(2, "Sample square version 2.");
    ui.click("回退已选 1 个字段…");
    ui.click("确认回退");
    check(3, "Sample square version 1.");
    ui.click("预览撤销本次回退");
    ui.click("回退已选 1 个字段…");
    ui.click("确认撤销回退");
    check(4, "Sample square version 2.");

    let detail::Page::History(single) = Pane::open(scope, Some(id), None, &ui.ctx) else {
        unreachable!()
    };
    ui.pane = single;
    ui.click("回到处理前");
    assert_eq!(ui.pane.plan.as_ref().unwrap().counts(), (1, 0, 0));
    check(4, "Sample square version 2.");
}
