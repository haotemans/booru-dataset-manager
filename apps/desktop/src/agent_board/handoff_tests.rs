use super::*;
use serde_json::json;

// Use the same async read and render loop as the desktop; no direct SQL writes.
fn refresh(app: &mut BdmApp, ctx: &egui::Context) -> egui::FullOutput {
    app.board.as_mut().unwrap().last = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let frame = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.board_page(ui));
        });
        let board = app.board.as_ref().unwrap();
        assert!(board.error.is_none(), "{:?}", board.error);
        if board.pending.is_none() {
            return frame;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn during_review(interrupt: bool, replace_before_next_poll: bool) {
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("catalog.sqlite3");
    let library = root.path().join("library");
    std::fs::create_dir(&library).unwrap();
    drop(SqliteCatalog::open(&db).unwrap());
    let service = AgentService::open(&db, root.path(), &library, true).unwrap();
    let call = |name: &str, args| {
        let reply = service.execute(name, args);
        assert!(!reply.is_error, "{}", reply.metadata);
        reply.metadata
    };
    let input = root.path().join("test.png");
    image::RgbImage::new(800, 800).save(&input).unwrap();
    let media = call(
        "import_local",
        json!({"paths":[input],"collection":"board_test",
        "minimum_short_side":1,"reason":"synthetic","model":"test"}),
    )["items"][0]["id"]
        .clone();
    let job = call(
        "job_submit",
        json!({"request_id":"first","mode":"curate",
        "media_ids":[media],"outputs":["caption"]}),
    )["job_id"]
        .as_i64()
        .unwrap();
    call("jobs_tick", json!({}));
    call(
        "job_control",
        json!({"action":"handoff_human","job_id":job}),
    );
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
    refresh(&mut app, &ctx);
    let mut review = open_manual(&app, &ctx, -job, job).unwrap();
    review.style = "水彩".into();
    review.verified = true;
    app.board.as_mut().unwrap().manual = Some(review);
    if interrupt {
        call("job_control", json!({"action":"pause","job_id":job}));
        if replace_before_next_poll {
            // No UI refresh between fence and replacement. Media, stage and
            // human turn look identical to the old editor; only the lease changed.
            call("job_control", json!({"action":"resume","job_id":job}));
            let replacement = open_manual(&app, &ctx, -job, job).unwrap();
            let frame = refresh(&mut app, &ctx);
            let stale = app.board.as_mut().unwrap().manual.take().unwrap();
            assert_eq!(stale.lease["work_id"], replacement.lease["work_id"]);
            assert_ne!(stale.lease["generation"], replacement.lease["generation"]);
            assert!(stale.invalidated);
            assert!(frame.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.text().contains("请归还后重新领取"))));
            assert_eq!(stale.style, "水彩");
            assert!(stale.submit().is_err());
            drop(stale);
            let current = monitor::read(&db, Some(-job)).unwrap();
            assert!(current.items[0].active);
            assert!(current.items[0].checkpoint.is_none());
            assert_eq!(
                current.items[0].generation,
                replacement.lease["generation"].as_i64()
            );
            return;
        }
    } else {
        let other = call(
            "job_submit",
            json!({"request_id":"second","mode":"annotate",
            "media_ids":[media],"outputs":["caption"]}),
        )["job_id"]
            .as_i64()
            .unwrap();
        assert_eq!(monitor::read(&db, None).unwrap().selected, Some(-other));
    }
    let frame = refresh(&mut app, &ctx);
    let board = app.board.as_ref().unwrap();
    assert_eq!(board.data.selected, Some(-job));
    let draft = board
        .manual
        .as_ref()
        .expect("pending human input must survive refresh");
    assert_eq!(draft.style, "水彩");
    if interrupt {
        assert!(frame.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(t) if t.galley.text().contains("请归还后重新领取"))));
        assert!(draft.invalidated);
        assert!(draft.submit().is_err());
        // A freshly claimed work item has the same media ID and stage, but a
        // different lease. Neither submit nor releasing our draft may affect it.
        call("job_control", json!({"action":"resume","job_id":job}));
        let replacement = open_manual(&app, &ctx, -job, job).unwrap();
        refresh(&mut app, &ctx);
        let stale = app.board.as_mut().unwrap().manual.take().unwrap();
        assert!(stale.invalidated);
        assert_ne!(stale.lease["generation"], replacement.lease["generation"]);
        assert!(stale.submit().is_err());
        drop(stale);
        assert!(monitor::read(&db, Some(-job)).unwrap().items[0].active);
        drop(replacement);
        assert!(!monitor::read(&db, Some(-job)).unwrap().items[0].active);
    } else {
        let expected = json!({"work_id":draft.lease["work_id"],
            "generation":draft.lease["generation"], "actor":"human","stage":"triage"});
        draft.submit().unwrap();
        let status = call("job_status", json!({"job_id":job}));
        assert_eq!(status["items"][0]["result"]["checkpoint"], expected);
        assert_eq!(
            monitor::read(&db, Some(-job)).unwrap().items[0].stage,
            "annotation"
        );
        app.board.as_mut().unwrap().manual = None;
        refresh(&mut app, &ctx);
        let board = app.board.as_ref().unwrap();
        assert_eq!(board.pinned, None);
        assert_ne!(board.data.selected, Some(-job));
        assert_eq!(
            board.data.selected,
            monitor::read(&db, None).unwrap().selected
        );
        // A brand new desktop reads the durable checkpoint, not a live lease or
        // the status text left by its predecessor. No work is reclaimed here.
        drop(app);
        let mut reopened = BdmApp::from_preferences(
            crate::model::Preferences {
                root: library.display().to_string(),
                ..Default::default()
            },
            false,
            None,
        );
        reopened.catalog.path = Some(db.clone());
        reopened.open_board();
        reopened.board.as_mut().unwrap().pinned = Some(-job);
        let frame = refresh(&mut reopened, &ctx);
        assert!(frame.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(t) if t.galley.text() == "已登记：人工 · 视觉初审")));
        let item = &reopened.board.as_ref().unwrap().data.items[0];
        assert_eq!(
            serde_json::to_value(item.checkpoint.as_ref().unwrap()).unwrap(),
            expected
        );
        assert!(!item.active);
    }
}

#[test]
fn new_job_cannot_take_focus_from_human_draft() {
    during_review(false, false);
}

#[test]
fn external_pause_invalidates_save_but_preserves_human_draft() {
    during_review(true, false);
}

#[test]
fn replacement_between_board_polls_preserves_input_but_blocks_the_old_editor() {
    during_review(true, true);
}
