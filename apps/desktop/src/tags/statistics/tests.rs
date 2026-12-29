use super::*;

#[test]
fn batch_review_and_undo_invalidate_tag_counts_without_reopening_the_catalog() {
    let ctx = egui::Context::default();
    let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
    app.poll_inventory(&ctx);
    assert_eq!(app.load_tag_index(&ctx).unwrap().kept, 18);
    app.selected_media.extend([0, 4]);
    let kept = bdm_infrastructure::catalog::projection::inventory::KEPT;
    app.mark_selected(&ctx, kept);
    assert_eq!(app.load_tag_index(&ctx).unwrap().kept, 20);
    app.undo_selected(&ctx);
    assert_eq!(app.load_tag_index(&ctx).unwrap().kept, 18);
}

#[test]
fn single_tag_destination_switches_between_statistics_saved_queries_and_rules() {
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
    app.navigate(Page::Tags);
    let draw = |app: &mut BdmApp, events| {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(1200., 860.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                app.shell(ctx);
                assert!(ctx
                    .read_response(egui::Id::new(("bdm_navigation", "tag")))
                    .is_some());
                assert!(ctx
                    .read_response(egui::Id::new(("bdm_navigation", "search")))
                    .is_none());
            },
        )
    };
    let click = |app: &mut BdmApp, label: &str| {
        let _ = draw(app, vec![]);
        let output = draw(app, vec![]);
        let pos = output
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => {
                    Some(t.pos + t.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing {label}"));
        for pressed in [true, false] {
            let _ = draw(
                app,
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
    };
    click(&mut app, "scenery");
    assert_eq!(app.tags.stats.detail.as_ref().unwrap().tag, "scenery");
    click(&mut app, "合集");
    assert_eq!(app.prefs.page, Page::Downloads);
    click(&mut app, "词库与规则");
    assert!(app.tags.rules_view);
    assert_eq!(app.prefs.page, Page::Tags);
    click(&mut app, "统计");
    assert!(!app.tags.rules_view);
    click(&mut app, "优化 Tag");
    assert!(app.tags.stats.optimized);
    assert!(app.tags.filtered.is_empty());
    click(&mut app, "原始 Tag");
    assert!(!app.tags.filtered.is_empty());
    click(&mut app, "合集");
    click(&mut app, "添加合集");
    assert_eq!(
        app.catalog.kind,
        Some(bdm_domain::catalog::CollectionKind::Query)
    );
}

#[test]
fn scope_defaults_are_distinct_and_a_late_worker_cannot_replace_a_new_selection() {
    let ctx = egui::Context::default();
    let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
    let (tx, result) = mpsc::channel();
    app.tags.stats.pending = Some(Pending {
        _active: Arc::new(()),
        result,
    });
    app.select_tag_scope(Some((Page::Artist, 1)));
    assert!(tx.send(Ok(TagIndex::default())).is_err());
    assert!(app.tags.stats.optimized);
    let artist = app.load_tag_index(&ctx).unwrap();
    assert_eq!(artist.raw.matches("scenery"), &[1, 7, 13, 19]);
    assert!(artist.optimized.ids.is_empty());
    app.select_tag_scope(Some((Page::Character, 1)));
    assert!(app.tags.stats.optimized);
    assert_eq!(
        app.load_tag_index(&ctx).unwrap().raw.matches("scenery"),
        &[2, 3, 14, 15]
    );
    let mut query = app.library.artists[0].clone();
    query.id = 500;
    query.tag = "scenery ocean".into();
    app.library.queries.push(query);
    app.navigate(Page::Downloads);
    app.query = "ocean".into();
    app.show_query_statistics(500);
    assert_eq!(app.prefs.page, Page::Tags);
    assert!(app.query.is_empty());
    assert!(!app.tags.stats.optimized);
    let query = app.load_tag_index(&ctx).unwrap();
    assert_eq!(query.kept, 12);
    assert_eq!(query.raw.matches("ocean").len(), 12);
    app.select_tag_scope(None);
    assert_eq!(app.load_tag_index(&ctx).unwrap().kept, 18);
}
