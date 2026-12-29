use super::*;
use bdm_domain::{
    catalog::{CollectionKind, SourceTag},
    editing::CropRect,
    ingest::{SourcePost, StoredMedia},
    sources::SourceProvider,
};
use bdm_infrastructure::{catalog::SqliteCatalog, editing};
use bdm_ports::{CollectionRepository, IngestError, IngestRepository, MediaProvider};
use eframe::egui;
use md5::{Digest, Md5};
use std::{path::Path, sync::atomic::AtomicBool};

struct Provider(Vec<u8>);
impl MediaProvider for Provider {
    fn posts(&self, _: &str, _: Option<i64>) -> Result<Vec<SourcePost>, IngestError> {
        Ok(Vec::new())
    }
    fn download(&self, _: &SourcePost, path: &Path, _: &AtomicBool) -> Result<(), IngestError> {
        std::fs::write(path, &self.0).map_err(|_| IngestError::Storage)
    }
}
struct Fixture {
    app: BdmApp,
    repo: SqliteCatalog,
    media: StoredMedia,
    ctx: egui::Context,
    _directory: tempfile::TempDir,
}
fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("catalog.sqlite3");
    let mut repo = SqliteCatalog::open(&path).unwrap();
    let collection = repo
        .add(
            CollectionKind::Artist,
            &SourceTag {
                provider: SourceProvider::Danbooru,
                id: 1,
                name: "sync_artist".into(),
                category: 1,
                post_count: 1,
            },
        )
        .unwrap()
        .record
        .id;
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(1024, 800, image::Rgb([30, 60, 90]))
        .write_to(&mut bytes, image::ImageFormat::Jpeg)
        .unwrap();
    let provider = Provider(bytes.into_inner());
    let post = SourcePost {
        created_at: None,
        provider: SourceProvider::Danbooru,
        id: 99,
        md5: format!("{:x}", Md5::digest(&provider.0)),
        file_url: Some("https://cdn.danbooru.donmai.us/original/test.jpg".into()),
        file_ext: "jpg".into(),
        file_size: provider.0.len() as u64,
        image_width: 1024,
        image_height: 800,
        tag_string: "sync_artist blue".into(),
        tag_string_artist: "sync_artist".into(),
        tag_string_character: String::new(),
        tag_string_general: "blue".into(),
        tag_string_copyright: String::new(),
        tag_string_meta: String::new(),
        rating: "g".into(),
        is_deleted: false,
    };
    repo.import(
        &post,
        &directory.path().join("library"),
        collection,
        800,
        &AtomicBool::new(false),
        &provider,
    )
    .unwrap();
    let media = repo.list_media().unwrap().remove(0);
    let mut app = BdmApp::from_preferences(crate::model::Preferences::default(), false, None);
    app.catalog.path = Some(path);
    app.reload_media().unwrap();
    app.open_media(media.id as usize);
    let ctx = egui::Context::default();
    app.poll_agent_changes(&ctx);
    Fixture {
        app,
        repo,
        media,
        ctx,
        _directory: directory,
    }
}
fn external_crop(f: &mut Fixture) -> StoredMedia {
    let preview = editing::native_crop_preview(
        &f.media,
        CropRect {
            x: 4,
            y: 4,
            width: 1016,
            height: 792,
        },
        &AtomicBool::new(false),
    )
    .unwrap();
    f.repo.commit_repair(f.media.id, &preview).unwrap()
}
fn loaded_size(f: &mut Fixture) -> [usize; 2] {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(texture) = f.app.review_texture(&f.ctx, f.media.id as usize) {
            return texture.size();
        }
        assert!(
            f.app.ingest.detail_error.is_none(),
            "{:?}",
            f.app.ingest.detail_error
        );
        assert!(Instant::now() < deadline, "Image decode never completed");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn shell_frame(f: &mut Fixture, events: Vec<egui::Event>) -> egui::FullOutput {
    let Fixture { app, ctx, .. } = f;
    ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1050.0, 720.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| app.shell(ctx),
    )
}
fn escape() -> Vec<egui::Event> {
    vec![egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]
}
#[test]
fn closing_the_review_window_frees_its_original_only_after_the_next_frame() {
    let mut f = fixture();
    let id = f.media.id as usize;
    f.app.prefs.auto_load_review_original = true;
    crate::theme::setup(&f.ctx);
    // Opening the review loads the original by itself; the canvas paints it once delivered.
    let deadline = Instant::now() + Duration::from_secs(5);
    let original = loop {
        let _ = shell_frame(&mut f, Vec::new());
        if let Some((current, texture)) = &f.app.ingest.detail_texture {
            assert_eq!(*current, id);
            break texture.id();
        }
        assert!(
            f.app.ingest.detail_error.is_none(),
            "{:?}",
            f.app.ingest.detail_error
        );
        assert!(Instant::now() < deadline, "Image decode never completed");
        std::thread::sleep(Duration::from_millis(5));
    };
    let output = shell_frame(&mut f, Vec::new());
    let painted = crate::textures::painted_textures(&output.shapes);
    assert!(painted.contains(&original));
    assert!(!output.textures_delta.free.contains(&original));

    // Escape closes the window after its canvas already painted the original.
    let output = shell_frame(&mut f, escape());
    assert!(f.app.dialog.is_none());
    assert!(f.app.ingest.detail_texture.is_none());
    let painted = crate::textures::painted_textures(&output.shapes);
    assert!(painted.contains(&original));
    assert!(!output.textures_delta.free.contains(&original));

    // Only the next frame, which paints without it, may hand the texture back.
    let output = shell_frame(&mut f, Vec::new());
    let painted = crate::textures::painted_textures(&output.shapes);
    assert!(!painted.contains(&original));
    assert!(output.textures_delta.free.contains(&original));
}
#[test]
fn oversized_originals_are_uploaded_within_the_texture_limit() {
    let mut f = fixture();
    let id = f.media.id as usize;
    let limit = f.ctx.input(|i| i.max_texture_side);
    let path = f._directory.path().join("tall.png");
    let rgba = image::Rgba([10, 200, 30, 255]);
    image::RgbaImage::from_pixel(96, (limit * 2) as u32, rgba)
        .save(&path)
        .unwrap();
    f.app.ingest.stored.get_mut(&id).unwrap().path = path;
    f.app.load_review_original(&f.ctx, id);
    let size = loaded_size(&mut f);
    assert!(size[0] <= limit && size[1] <= limit, "{size:?}");
    assert_eq!(size[1], limit);
    assert!((size[0] as i64 - 48).abs() <= 1);
}
#[test]
fn native_changes_without_audit_refresh_the_desktop() {
    let mut f = fixture();
    let id = f.media.id as usize;
    let path = f.app.catalog.path.as_deref().unwrap();
    let before = bdm_infrastructure::agent::snapshot(path).unwrap().revision;
    f.repo.set_media_keep(f.media.id, true).unwrap();
    assert_eq!(
        bdm_infrastructure::agent::snapshot(path).unwrap().revision,
        before
    );
    f.app.agent_sync.last_poll = None;
    f.app.poll_agent_changes(&f.ctx);
    assert!(f.app.ingest.stored[&id].keep);
    assert!(
        f.app
            .library
            .media
            .iter()
            .find(|m| m.id == id)
            .unwrap()
            .keep
    );
}

#[test]
fn ai_and_native_annotation_changes_are_visible_without_restarting_clients() {
    use bdm_infrastructure::agent::AgentService;
    use serde_json::json;
    let mut f = fixture();
    let service = AgentService::open(
        f.app.catalog.path.as_deref().unwrap(),
        f._directory.path(),
        &f._directory.path().join("library"),
        true,
    )
    .unwrap();
    let view = service.execute("view", json!({"media_id":f.media.id}));
    assert!(!view.is_error, "{}", view.metadata);
    let saved = service.execute(
        "annotate",
        json!({"media_id":f.media.id,"expected_sha256":f.media.sha256,
                "caption":"A blue rectangle.","reason":"Observed pixels","model":"test"}),
    );
    assert!(!saved.is_error, "{}", saved.metadata);
    f.app.agent_sync.last_poll = None;
    f.app.poll_agent_changes(&f.ctx);
    assert!(
        f.app.workflows.artifacts[&(f.media.id as usize, "caption".into())]
            .content
            .contains("A blue rectangle.")
    );
    f.repo
        .write_artifact(
            &f.media,
            "caption",
            "Locally edited description.",
            "manual",
            "complete",
        )
        .unwrap();
    let latest = service.execute("view", json!({"media_id":f.media.id}));
    assert!(!latest.is_error, "{}", latest.metadata);
    assert!(latest
        .metadata
        .to_string()
        .contains("Locally edited description."));
}

#[test]
fn native_external_crop_refreshes_path_and_failed_texture_without_agent_audit() {
    let mut f = fixture();
    let id = f.media.id as usize;
    f.app.load_review_original(&f.ctx, id);
    assert_eq!(loaded_size(&mut f), [1024, 800]);
    let changed = external_crop(&mut f);
    assert!(!f.media.path.exists());
    assert!(changed.path.is_file());
    f.app.ingest.detail_texture = None;
    f.app.ingest.detail_error = Some((id, "Unable to read old JPEG path".into()));
    f.app.agent_sync.last_poll = None;
    f.app.poll_agent_changes(&f.ctx);
    assert_eq!(f.app.ingest.stored[&id].path, changed.path);
    assert!(f.app.ingest.detail_error.is_none());
    assert_eq!(loaded_size(&mut f), [992, 768]);
    assert!(matches!(f.app.dialog,Some(crate::app::Dialog::Media(current)) if current==id));
    // Reloading is read-only and must not create a stream of new revisions.
    let revision = bdm_infrastructure::agent::snapshot(f.app.catalog.path.as_deref().unwrap())
        .unwrap()
        .revision;
    f.app.agent_sync.last_poll = None;
    f.app.poll_agent_changes(&f.ctx);
    assert_eq!(
        revision,
        bdm_infrastructure::agent::snapshot(f.app.catalog.path.as_deref().unwrap())
            .unwrap()
            .revision
    );
}
#[test]
fn an_external_edit_waits_for_view_new_version_before_accepting_a_verdict() {
    let mut f = fixture();
    let id = f.media.id as usize;
    f.app.load_review_original(&f.ctx, id);
    assert_eq!(loaded_size(&mut f), [1024, 800]);
    f.app.media_review.session.ready = Some(id);
    let changed = external_crop(&mut f);
    f.tick();
    assert_eq!(f.app.media_review.session.newer, Some(id));
    // A zoom request must not implicitly opt into the new version.
    f.app.load_review_original(&f.ctx, id);
    assert_eq!(loaded_size(&mut f), [1024, 800]);
    assert_eq!(f.app.ingest.stored[&id].sha256, f.media.sha256);
    f.app.refresh_single_media(id).unwrap();
    assert!(f.app.media_review.session.newer.is_none());
    assert!(f.app.media_review.session.ready.is_none());
    assert_eq!(f.app.ingest.stored[&id].sha256, changed.sha256);
    assert!(changed.edit.unwrap().protect_framing());
}

#[test]
fn retry_refreshes_stale_jpeg_path_before_decoder_and_local_edit_defers_polling() {
    let mut f = fixture();
    let id = f.media.id as usize;
    let changed = external_crop(&mut f);
    f.app.image_editor.visible = true;
    f.app.agent_sync.last_poll = None;
    f.app.poll_agent_changes(&f.ctx);
    assert_eq!(f.app.ingest.stored[&id].path, f.media.path);
    f.app.image_editor.visible = false;
    // Retry heals the stale path even before the periodic poll runs.
    f.app.load_review_original(&f.ctx, id);
    assert_eq!(f.app.ingest.stored[&id].path, changed.path);
    assert_eq!(loaded_size(&mut f), [992, 768]);
}

impl Fixture {
    fn connection(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.app.catalog.path.as_deref().unwrap()).unwrap()
    }
    fn tick(&mut self) {
        self.app.agent_sync.last_poll = None;
        self.app.poll_agent_changes(&self.ctx);
        assert!(self.app.form_error.is_empty(), "{}", self.app.form_error);
    }
    fn agent(&self) -> bdm_infrastructure::agent::AgentService {
        bdm_infrastructure::agent::AgentService::open(
            self.app.catalog.path.as_deref().unwrap(),
            self._directory.path(),
            &self._directory.path().join("library"),
            true,
        )
        .unwrap()
    }
}

#[test]
fn page_coalesces_edits_and_resumes_after_editor_and_observer_disconnect() {
    use bdm_infrastructure::ai::{AnnotationDetails, TrainingAnnotation};
    let mut f = fixture();
    let id = f.media.id as usize;
    let checks = f.app.agent_sync.checks.dispatched;
    let cursor = f.app.agent_sync.cursor.clone();
    f.app.image_editor.cropping = true;
    f.repo
        .write_artifact(
            &f.media,
            "caption",
            "Current caption.",
            "manual",
            "complete",
        )
        .unwrap();
    f.repo.review_artifact(f.media.id, "caption").unwrap();
    let details = AnnotationDetails {
        training: Some(TrainingAnnotation {
            short_caption: Some("Blue rectangle.".to_owned()),
            ..Default::default()
        }),
        image_sha256: Some(f.media.sha256.clone()),
        ..Default::default()
    };
    f.repo
        .save_annotation_details(f.media.id, &details)
        .unwrap();
    f.connection().execute(
        "INSERT INTO media(id,md5,metadata) SELECT 999,'during-edit',metadata FROM media LIMIT 1",
        [],
    ).unwrap();
    f.tick();
    assert_ne!(cursor, f.app.agent_sync.cursor);
    assert!(f.app.ingest.stored.contains_key(&999));
    assert!(f.app.agent_sync.deferred.contains(&id));
    assert!(!f.app.library.media[0].caption);
    f.app.image_editor.cropping = false;
    f.tick();
    assert!(f.app.agent_sync.deferred.is_empty());
    assert_eq!(f.app.agent_sync.patched, 2);
    assert_eq!(f.app.agent_sync.snapshots, 1);
    assert!(f.app.agent_sync.checks.dispatched <= checks + 1);
    assert!(f.app.library.media[0].caption);
    assert_eq!(f.app.workflows.annotation_details[&id], details);
    assert_eq!(
        f.repo.list_annotation_details().unwrap()[&f.media.id],
        details
    );
    assert!(f.app.workflows.artifacts[&(id, "caption".into())].reviewed);
    f.connection()
        .execute(
            "UPDATE text_artifacts SET is_current=0 WHERE kind='caption'",
            [],
        )
        .unwrap();
    f.app.agent_sync.observer = None;
    f.tick();
    assert!(!f.app.library.media[0].caption);
    assert!(!f
        .app
        .workflows
        .artifacts
        .contains_key(&(id, "caption".into())));
    assert_eq!(f.app.agent_sync.patched, 3);
}

#[test]
fn failed_page_is_retried_and_retention_gap_takes_one_snapshot() {
    let mut f = fixture();
    let conn = f.connection();
    let cursor = f.app.agent_sync.cursor.clone();
    conn.execute("UPDATE media SET metadata='invalid',keep=1", [])
        .unwrap();
    f.app.agent_sync.last_poll = None;
    f.app.poll_agent_changes(&f.ctx);
    assert!(!f.app.form_error.is_empty());
    assert_eq!(cursor, f.app.agent_sync.cursor);
    assert!(!f.app.library.media[0].keep);
    f.app.form_error.clear();
    conn.execute(
        "UPDATE media SET metadata=?1",
        [serde_json::to_string(&f.media).unwrap()],
    )
    .unwrap();
    f.tick();
    assert!(f.app.library.media[0].keep);
    conn.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<8400)
        INSERT INTO bdm_catalog_evt_v1(topic,entity_id,operation) SELECT 'job',i,'update' FROM n;
        UPDATE media SET keep=0;",
    )
    .unwrap();
    f.tick();
    assert!(!f.app.library.media[0].keep);
    assert_eq!(f.app.agent_sync.snapshots, 2);
    f.tick();
    assert_eq!(f.app.agent_sync.snapshots, 2);
}

#[test]
fn membership_and_source_updates_repair_cover_and_recycle_restore_real_bytes() {
    use serde_json::json;
    let mut f = fixture();
    let db = f.connection();
    let id = f.media.id as usize;
    let collection = *f.media.collections.first().unwrap() as usize;
    db.execute_batch("INSERT INTO media(id,md5,metadata) SELECT 999,'other',metadata FROM media LIMIT 1;
        INSERT INTO collection_media SELECT id,999 FROM collections;
        INSERT INTO media_sources(provider,media_id,post_id,metadata) VALUES('gelbooru',999,10,'{}');").unwrap();
    f.tick();
    assert_eq!(
        f.app.ingest.collection_summaries[&collection],
        (2, Some(999))
    );
    assert!(f.app.ingest.source_providers[&999].contains(&SourceProvider::Gelbooru));
    db.execute_batch(
        "DELETE FROM collection_media WHERE media_id=999;
        DELETE FROM media_sources WHERE media_id=999;
        DELETE FROM media WHERE id=999;",
    )
    .unwrap();
    f.tick();
    assert_eq!(
        f.app.ingest.collection_summaries[&collection],
        (1, Some(id))
    );
    assert!(!f.app.ingest.source_providers.contains_key(&999));
    let s = f.agent();
    let ok = |op, args| {
        let reply = s.execute(op, args);
        assert!(!reply.is_error, "{}", reply.metadata);
        reply.metadata
    };
    let recycle = |mut args: serde_json::Value| {
        let preview = ok("recycle", args.clone());
        args["expected_plan_sha256"] = preview["plan_sha256"].clone();
        assert_eq!(ok("recycle", args)["applied"], true);
    };
    let before = std::fs::read(&f.media.path).unwrap();
    ok("view", json!({"media_id":id}));
    ok(
        "assess",
        json!({"media_id":id,"expected_sha256":f.media.sha256,"decision":"reject","stage":"final","style":"illustration","reason":"Fixture","model":"test","retained_elements":[]}),
    );
    f.tick();
    assert!(f.app.pending_deletion.contains(&id));
    f.app.open_deletion_review(Some(id));
    f.app.cancel_deletion(Some(id));
    assert!(f.app.dialog.is_none());
    assert!(f.app.pending_deletion.contains(&id));
    recycle(json!({"action":"stage","media_ids":[id],"actor":"test","policy_version":"test"}));
    f.tick();
    assert!(f.app.library.media.is_empty());
    assert!(f.app.pending_deletion.is_empty());
    assert!(f.app.dialog.is_none());
    assert!(f.app.ingest.collection_summaries.is_empty());
    assert_eq!(f.app.agent_sync.snapshots, 1);
    f.app.reload_media().unwrap();
    assert!(f.app.library.media.is_empty());
    assert_eq!(
        ok("recycle", json!({"action":"list"}))["items"][0]["media_id"],
        id
    );
    recycle(json!({"action":"restore","media_ids":[id],"actor":"test"}));
    f.tick();
    assert_eq!(f.app.agent_sync.snapshots, 2);
    assert_eq!(f.app.ingest.stored[&id], f.media);
    assert_eq!(
        f.app.ingest.collection_summaries[&collection],
        (1, Some(id))
    );
    assert!(f.app.pending_deletion.is_empty());
    assert_eq!(std::fs::read(&f.media.path).unwrap(), before);
}

#[test]
fn switch_catalog_rebuilds_even_with_overlapping_media_ids() {
    let mut f = fixture();
    let mut second = fixture();
    let id = f.media.id as usize;
    second.repo.set_media_keep(second.media.id, true).unwrap();
    f.app.pending_deletion.insert(id);
    f.app.selected_media.insert(id);
    f.app.catalog.path.clone_from(&second.app.catalog.path);
    f.tick();
    assert!(f
        .app
        .agent_sync
        .bound_to(second.app.catalog.path.as_deref().unwrap()));
    assert!(f.app.library.media[0].keep);
    assert_eq!(f.app.ingest.stored[&id].path, second.media.path);
    assert!(f.app.pending_deletion.is_empty() && f.app.selected_media.is_empty());
    assert!(f.app.dialog.is_none());
    second.repo.set_media_keep(second.media.id, false).unwrap();
    f.tick();
    assert!(!f.app.library.media[0].keep);
}

#[test]
fn task_control_and_idle_writes_do_not_read_media_or_probe_paths() {
    use serde_json::json;
    let mut f = fixture();
    let s = f.agent();
    let checks = f.app.agent_sync.checks.dispatched;
    let job = s.execute("job_submit",json!({"mode":"annotate","request_id":"test","media_ids":[f.media.id],"outputs":["caption"]}));
    assert!(!job.is_error, "{}", job.metadata);
    f.tick();
    let id = job.metadata["job_id"].as_i64().unwrap();
    assert_eq!(f.app.workflows.jobs[0].id, id);
    for action in ["pause", "resume"] {
        let reply = s.execute("job_control", json!({"job_id":id, "action":action}));
        assert!(!reply.is_error, "{}", reply.metadata);
        f.tick();
        assert_eq!(f.app.workflows.jobs[0].state == "paused", action == "pause");
    }
    f.connection()
        .execute(
            "INSERT INTO audit_log(action,metadata) VALUES('idle','{}')",
            [],
        )
        .unwrap();
    for _ in 0..3 {
        f.tick();
    }
    assert_eq!(f.app.agent_sync.patched, 0);
    assert_eq!(f.app.agent_sync.snapshots, 1);
    assert_eq!(f.app.agent_sync.checks.dispatched, checks);
}

#[test]
fn browsing_keeps_selection_while_a_thousand_annotations_drain_in_four_pages() {
    let mut f = fixture();
    let db = f.connection();
    let id = f.media.id as usize;
    f.app.dialog = None;
    f.app.gallery = true;
    f.app.selected_media.insert(id);
    crate::theme::setup(&f.ctx);
    let before = f.app.agent_sync.checks.dispatched;
    let tx = db.unchecked_transaction().unwrap();
    for i in 0..1_000 {
        assert_eq!(tx.execute("UPDATE text_artifacts SET content=?1 WHERE media_id=?2 AND kind='tags' AND is_current=1",rusqlite::params![format!("sky, frame_{i}"),id]).unwrap(),1);
    }
    tx.commit().unwrap();
    let mut pages = 0;
    loop {
        let _ = f.ctx.run(egui::RawInput::default(), |ctx| {
            f.app.agent_sync.last_poll = None;
            f.app.poll_agent_changes(ctx);
            egui::CentralPanel::default().show(ctx, |ui| f.app.gallery_page(ui));
        });
        pages += 1;
        assert!(pages <= 4);
        if !f.app.agent_sync.backlog {
            break;
        }
    }
    assert_eq!(pages, 4);
    assert_eq!(
        f.app.workflows.artifacts[&(id, "tags".into())].content,
        "sky, frame_999"
    );
    assert_eq!(f.app.agent_sync.patched, 4);
    assert!(f.app.selected_media.contains(&id));
    assert_eq!(f.app.agent_sync.snapshots, 1);
    assert_eq!(f.app.agent_sync.checks.dispatched, before);
}

#[test]
fn recrop_cancels_manual_rejection_and_bad_switch_never_reuses_previous_ids() {
    let mut f = fixture();
    f.app.reject_media(f.media.id as usize);
    external_crop(&mut f);
    f.tick();
    assert!(f.app.pending_deletion.is_empty());
    let path = f._directory.path().join("invalid.sqlite3");
    std::fs::write(&path, b"invalid").unwrap();
    f.app.open_catalog(&path);
    assert!(f.app.catalog.error.is_some());
    assert!(f.app.ingest.stored.is_empty());
    assert!(f.app.library.media.is_empty());
    assert!(f.app.workflows.artifacts.is_empty());
    assert!(f.app.agent_sync.cursor.is_none());
    assert!(f.app.dialog.is_none());
}

#[test]
fn file_check_is_bounded_and_late_replies_do_not_cross_paths() {
    let mut f = fixture();
    for id in 2..=600 {
        let mut media = f.media.clone();
        media.id = id;
        media.path.set_extension("missing");
        f.app.ingest.stored.insert(id as usize, media);
    }
    f.app.check_originals();
    assert_eq!(f.app.agent_sync.checks.dispatched, 0);
    f.app.agent_sync.checks.poll(&f.ctx, &f.app.ingest.stored);
    assert_eq!(f.app.agent_sync.checks.dispatched, 512);
    f.app
        .ingest
        .stored
        .get_mut(&100)
        .unwrap()
        .path
        .clone_from(&f.media.path);
    f.app.agent_sync.checks.changed(100, true);
    let deadline = Instant::now() + Duration::from_secs(5);
    while f.app.agent_sync.checks.pending() {
        assert!(Instant::now() < deadline);
        f.app.poll_agent_changes(&f.ctx);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(f.app.ingest.missing_originals, 598);
    assert_eq!(f.app.agent_sync.checks.dispatched, 601);
    assert!(!f.app.agent_sync.checks.interrupted);
}

// The template is synthetic metadata pointing to ONE local fixture, not a
// collection of decoded images. Populate only fresh temporary databases.
fn seed_controller(f: &Fixture, db: &rusqlite::Connection, count: usize) {
    assert!(count >= 2);
    let template = serde_json::json!({
        "id": 0, "path": f.media.path, "thumbnail": "fixture-thumb.png", "sha256": "0".repeat(64),
        "collections": [], "keep": false, "post": {
            "id": 1, "file_size": 1024, "image_width": 1024, "image_height": 1024,
            "tag_string": "artist sky", "tag_string_artist": "artist", "tag_string_character": "",
            "rating": "g", "is_deleted": false
        }
    })
    .to_string();
    db.execute(
        "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i+1 FROM n WHERE i<?2)
        INSERT INTO media(id,md5,metadata) SELECT i,printf('%032x',i),?1 FROM n",
        rusqlite::params![template, count],
    )
    .unwrap();
}

// Keep the one-million delta assertions below independent of this optional
// timing probe. Sizes run sequentially; the previous temporary DB is dropped.
#[test]
#[ignore = "V4 controller projection timings; requires >=2 GiB free temporary space"]
fn controller_projection_matrix() {
    for count in [1_000, 10_000, 50_000, 100_000, 500_000, 1_000_000] {
        let mut f = fixture();
        let db = f.connection();
        seed_controller(&f, &db, count);
        f.app.dialog = None;
        f.app.gallery = true;
        f.app.prefs.page_size = 50;
        let pages = count / 50;
        for round in 0..=20 {
            f.app.page_number = 0;
            let before = Instant::now();
            f.app.reload_media().unwrap();
            let projection_us = before.elapsed().as_micros();
            assert_eq!(f.app.ingest.pages.as_ref().unwrap().active.len(), count);
            assert_eq!(f.app.ingest.stored.len(), 50);
            let rank = match round % 4 {
                0 => pages - 1,
                1 => pages / 2,
                2 => pages / 4,
                _ => 1,
            };
            f.app.page_number = rank;
            let before = Instant::now();
            let (scope, total, page, cards) = f.app.database_window(&f.ctx).unwrap().unwrap();
            let page_us = before.elapsed().as_micros();
            assert_eq!((scope, total, page, cards.len()), (count, count, rank, 50));
            assert_eq!(cards[0].id, count - rank * 50);
            assert_eq!(cards[49].id, count - rank * 50 - 49);
            assert!(f.app.ingest.stored.len() <= crate::gallery::paged::LIMIT);
            println!(
                "projection rows={count} round={round} projection_us={projection_us} page={rank} page_us={page_us} cached={}",
                f.app.ingest.stored.len()
            );
        }
    }
}

// Synthetic metadata shares a single real file path; this measures controller
// synchronization only, not decoding/rendering one million images.
#[test]
#[ignore = "1M synthetic rows; needs >=2 GiB free temporary space"]
fn million_row_desktop_delta() {
    #[cfg(target_os = "linux")]
    fn cpu_ns() -> u64 {
        std::fs::read_to_string("/proc/thread-self/schedstat")
            .ok()
            .and_then(|s| s.split_whitespace().next()?.parse().ok())
            .unwrap_or_default()
    }
    #[cfg(not(target_os = "linux"))]
    fn cpu_ns() -> u64 {
        0
    }
    let mut f = fixture();
    let db = f.connection();
    seed_controller(&f, &db, 1_000_000);
    db.execute(
        "INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
        SELECT id,'tags','seed','hash','manual','complete' FROM media WHERE id>999000",
        [],
    )
    .unwrap();
    f.app.dialog = None;
    f.app.gallery = true;
    f.app.prefs.page_size = 50;
    for run in ["initial", "repeat"] {
        let start = Instant::now();
        f.app.reload_media().unwrap();
        let elapsed = start.elapsed();
        assert_eq!(f.app.ingest.pages.as_ref().unwrap().active.len(), 1_000_000);
        assert_eq!(f.app.library.media.len(), 50);
        assert_eq!(f.app.ingest.stored.len(), 50);
        println!("{run} controller projection ms={} (existing migrated DB; no renderer or startup recovery)", elapsed.as_millis());
        for rank in [0, 10_000, 19_999, 83, 0] {
            let before = Instant::now();
            f.app.page_number = rank;
            let (scope, total, page, cards) = f.app.database_window(&f.ctx).unwrap().unwrap();
            assert_eq!(
                (scope, total, page, cards.len()),
                (1_000_000, 1_000_000, rank, 50)
            );
            assert_eq!(cards[0].id, 1_000_000 - rank * 50);
            assert!(f.app.ingest.stored.len() <= crate::gallery::paged::LIMIT);
            println!(
                "{run} rank_page={rank} us={} cached={}",
                before.elapsed().as_micros(),
                f.app.ingest.stored.len()
            );
        }
    }
    let start = Instant::now();
    while f.app.agent_sync.checks.pending() {
        f.app.poll_agent_changes(&f.ctx);
        std::thread::sleep(Duration::from_millis(1));
    }
    f.tick();
    println!(
        "separate presence check ms={} calls={}",
        start.elapsed().as_millis(),
        f.app.agent_sync.checks.dispatched
    );
    let snapshots = f.app.agent_sync.snapshots;
    let probes = f.app.agent_sync.checks.dispatched;
    for count in [1, 1000] {
        let patched = f.app.agent_sync.patched;
        let mut times = Vec::new();
        let mut cpu = Vec::new();
        let mut max_page_us = 0;
        let mut total_pages = 0;
        for i in 0..21 {
            let label = format!("sky, sample_{count}_{i}");
            assert_eq!(db.execute("UPDATE text_artifacts SET content=?1 WHERE media_id>?2 AND is_current=1 AND kind='tags'",
                rusqlite::params![label,1_000_000-count]).unwrap(),count);
            let before = cpu_ns();
            let start = Instant::now();
            loop {
                let page = Instant::now();
                f.tick();
                max_page_us = max_page_us.max(page.elapsed().as_micros());
                total_pages += 1;
                if !f.app.agent_sync.backlog {
                    break;
                }
            }
            times.push(start.elapsed().as_micros());
            cpu.push(cpu_ns().saturating_sub(before) / 1000);
            // Validate every row via the browsing path, including offscreen
            // changes that must not have grown the cache during replay.
            let ids = (1_000_001 - count..=1_000_000).collect::<Vec<_>>();
            for chunk in ids.chunks(100) {
                assert!(f.app.ingest.stored.len() <= crate::gallery::paged::LIMIT);
                f.app.cache_rows(chunk).unwrap();
                for &id in chunk {
                    assert_eq!(
                        f.app.workflows.artifacts[&(id, "tags".into())].content,
                        label
                    );
                }
            }
        }
        assert_eq!(f.app.agent_sync.snapshots, snapshots);
        assert_eq!(f.app.agent_sync.checks.dispatched, probes);
        assert_eq!(f.app.agent_sync.patched - patched, count * 21);
        assert_eq!(total_pages, 21 * count.div_ceil(256));
        let initial = times.remove(0);
        times.sort_unstable();
        cpu.sort_unstable();
        println!("1M count={count} patched={} pages={} list_media=0 path_checks=0 first_us={initial} warm_p50_us={} warm_p95_us={} max_page_us={max_page_us} main_thread_cpu_median_us={} warm_us={times:?}",count*21,total_pages,times[9],times[18],cpu[10]);
    }
    #[cfg(target_os = "linux")]
    for line in std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .filter(|line| {
            line.starts_with("VmRSS")
                || line.starts_with("VmHWM")
                || line.starts_with("Cpus_allowed_list")
        })
    {
        println!("{line}");
    }
}

#[test]
fn replacing_catalog_at_same_path_stops_replay_until_explicit_reopen() {
    let Fixture {
        mut app,
        repo,
        ctx,
        _directory,
        ..
    } = fixture();
    let path = app.catalog.path.clone().unwrap();
    // Not every filesystem exposes file identity / creation time.
    let identity_available = app.agent_sync.file.is_some();
    drop(repo);
    app.agent_sync.observer = None;
    app.pending_deletion.insert(1);
    std::fs::rename(&path, path.with_extension("old")).unwrap();
    let mut replacement = SqliteCatalog::open(&path).unwrap();
    replacement.add_query("replacement").unwrap();
    drop(replacement);
    if identity_available {
        app.agent_sync.last_poll = None;
        app.poll_agent_changes(&ctx);
        assert_eq!(app.catalog.error, Some(bdm_ports::CatalogError::Storage));
        assert!(app.agent_sync.cursor.is_none() && app.pending_deletion.is_empty());
        assert!(app.library.media.is_empty() && app.ingest.stored.is_empty());
    }
    app.open_catalog(&path);
    assert!(app.pending_deletion.is_empty() && app.ingest.stored.is_empty());
    assert!(app.catalog.error.is_none());
    assert_eq!(app.library.queries[0].tag, "replacement");
    assert!(app.agent_sync.cursor.is_some());
}

fn recycle_frame(f: &mut Fixture, events: Vec<egui::Event>, label: &str) -> Option<egui::Pos2> {
    let output = f.ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1050.0, 720.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| f.app.show_dialog(ctx),
    );
    output.shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Text(text) if text.galley.text() == label => {
            Some(text.visual_bounding_rect().center())
        }
        _ => None,
    })
}
fn recycle_click(f: &mut Fixture, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(12);
    let center = loop {
        if recycle_frame(f, vec![], label).is_some() {
            recycle_frame(f, vec![], label);
            if let Some(point) = recycle_frame(f, vec![], label) {
                break point;
            }
        }
        assert!(
            Instant::now() < deadline,
            "Button missing: {label}; {}",
            f.app.form_error
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    for pressed in [true, false] {
        recycle_frame(
            f,
            vec![
                egui::Event::PointerMoved(center),
                egui::Event::PointerButton {
                    pos: center,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            label,
        );
    }
    while f.app.media_review.recycle.busy() {
        assert!(
            Instant::now() < deadline,
            "Background check not completed: {label}"
        );
        recycle_frame(f, vec![], label);
        std::thread::sleep(Duration::from_millis(10));
    }
}
/// Let the dialog finish checking the list it opened with.
fn recycle_settle(f: &mut Fixture) {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        recycle_frame(f, vec![], "");
        let panel = &f.app.media_review.recycle;
        if !panel.checking() && !panel.busy() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "List check not completed: {}",
            f.app.form_error
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
#[test]
fn human_review_opens_a_checked_list_and_moves_or_restores_without_file_deletion() {
    let mut f = fixture();
    crate::theme::setup(&f.ctx);
    f.app.prefs.root = f._directory.path().join("library").display().to_string();
    let id = f.media.id as usize;
    let originals = || {
        [
            f.media.path.clone(),
            f.media.path.with_extension("tags.txt"),
            f.media.path.with_extension("txt"),
        ]
    };
    let paths = originals();
    let contents = || {
        paths
            .iter()
            .map(|p| std::fs::read(p).unwrap())
            .collect::<Vec<_>>()
    };
    let before = contents();
    f.app.reject_media(id);
    f.app.open_deletion_review(Some(id));
    recycle_settle(&mut f);
    // Opening the dialog already checked the list; one click moves it.
    assert_eq!(f.app.ingest.stored[&id], f.media);
    assert!(f.repo.recycled_media_ids().unwrap().is_empty());
    recycle_click(&mut f, "移入回收站 · 1 张");
    assert!(f.app.library.media.is_empty());
    assert!(f.app.dialog.is_none());
    assert_eq!(f.repo.recycled_media_ids().unwrap(), BTreeSet::from([id]));
    assert_eq!(contents(), before);
    f.app.open_recycle(&f.ctx);
    // The background result stays bound to its original gallery until polled.
    assert!(f.app.media_review.recycle.busy());
    let current = f.app.catalog.path.clone();
    let other = f._directory.path().join("other.sqlite");
    f.app.open_catalog(&other);
    assert_eq!(f.app.catalog.path, current);
    assert!(!other.exists());
    assert!(f.app.form_error.contains("切换图库"));
    recycle_click(&mut f, "恢复整批");
    assert_eq!(f.repo.recycled_media_ids().unwrap(), BTreeSet::from([id]));
    recycle_click(&mut f, "确认恢复");
    assert!(f.repo.recycled_media_ids().unwrap().is_empty());
    assert_eq!(f.app.ingest.stored[&id], f.media);
    assert_eq!(f.app.agent_sync.snapshots, 1);
    assert_eq!(contents(), before);
}

#[test]
fn recorded_review_uses_one_text_confirmation_and_cancel_preserves_the_mark() {
    let mut f = fixture();
    crate::theme::setup(&f.ctx);
    f.app.prefs.root = f._directory.path().join("library").display().to_string();
    let id = f.media.id as usize;
    f.repo
        .review_from_desktop(f.media.id, &f.media.sha256, f.media.keep, false, false)
        .unwrap();
    f.tick();
    assert!(f.app.agent_sync.is_agent_rejection(id));
    f.app.selected_media.insert(id);
    f.app.review_gallery_selection();
    recycle_settle(&mut f);
    assert!(f.media.path.exists());
    assert!(recycle_frame(&mut f, vec![], "移入回收站 · 1 张").is_none());
    recycle_click(&mut f, "取消永久删除");
    assert!(f.media.path.exists());
    assert!(f.app.pending_deletion.contains(&id));
    // Outside the current review there is another persisted rejection.
    let other = import_sibling(&mut f, 100, 90);
    f.repo
        .review_from_desktop(other.id, &other.sha256, other.keep, false, false)
        .unwrap();
    f.tick();
    assert!(f.app.pending_deletion.contains(&(other.id as usize)));
    f.app.review_order = vec![id];
    f.app.open_deletion_review(Some(id));
    recycle_settle(&mut f);
    recycle_click(&mut f, "确认永久删除 · 1 张");
    recycle_click(&mut f, "完成");
    assert!(!f.media.path.exists());
    assert!(other.path.exists());
    assert!(f.app.pending_deletion.contains(&(other.id as usize)));
    assert!(f.repo.recycled_media_ids().unwrap().is_empty());
}

#[test]
fn desktop_purge_clicks_cancel_then_delete_from_queue_and_bin() {
    for bin in [false, true] {
        let mut f = fixture();
        crate::theme::setup(&f.ctx);
        f.app.prefs.root = f._directory.path().join("library").display().to_string();
        let id = f.media.id as usize;
        f.app.reject_media(id);
        if bin {
            f.app.open_deletion_review(Some(id));
            recycle_settle(&mut f);
            recycle_click(&mut f, "移入回收站 · 1 张");
            f.app.open_recycle(&f.ctx);
        } else {
            // A different queue entry must not be swept into the selection.
            f.app.pending_deletion.insert(id + 900);
            f.app.selected_media.insert(id);
            f.app.review_gallery_selection();
            recycle_settle(&mut f);
        }
        recycle_click(&mut f, "永久删除…");
        recycle_click(&mut f, "取消永久删除");
        assert!(f.media.path.is_file());
        recycle_click(&mut f, "永久删除…");
        recycle_click(&mut f, "确认永久删除 · 1 张");
        recycle_click(&mut f, "完成");
        assert!(!f.media.path.exists());
        assert!(f.repo.media_by_id(id as i64).unwrap().is_none());
        assert!(!f.app.pending_deletion.contains(&id));
    }
}

/// Another managed image beside the fixture's own.
fn import_sibling(f: &mut Fixture, post_id: i64, shade: u8) -> StoredMedia {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(320, 256, image::Rgb([shade, 60, 30]))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    let provider = Provider(bytes.into_inner());
    let post = SourcePost {
        created_at: None,
        provider: SourceProvider::Danbooru,
        id: post_id,
        md5: format!("{:x}", Md5::digest(&provider.0)),
        file_url: Some("https://cdn.danbooru.donmai.us/original/sibling.png".into()),
        file_ext: "png".into(),
        file_size: provider.0.len() as u64,
        image_width: 320,
        image_height: 256,
        tag_string: "sync_artist blue".into(),
        tag_string_artist: "sync_artist".into(),
        tag_string_character: String::new(),
        tag_string_general: "blue".into(),
        tag_string_copyright: String::new(),
        tag_string_meta: String::new(),
        rating: "g".into(),
        is_deleted: false,
    };
    let collection = *f.media.collections.iter().next().unwrap();
    f.repo
        .import(
            &post,
            &f._directory.path().join("library"),
            collection,
            256,
            &AtomicBool::new(false),
            &provider,
        )
        .unwrap();
    let count = f.repo.list_media().unwrap().len();
    f.repo.list_media().unwrap().remove(count - 1)
}

#[test]
fn approved_images_are_counted_apart_and_never_moved_by_the_batch() {
    let mut f = fixture();
    crate::theme::setup(&f.ctx);
    f.app.prefs.root = f._directory.path().join("library").display().to_string();
    let id = f.media.id as usize;
    let other = import_sibling(&mut f, 100, 90);
    f.repo.set_media_keep(f.media.id, true).unwrap();
    f.tick();
    assert!(f.app.ingest.stored[&id].keep);
    assert!(f.app.ingest.stored.contains_key(&(other.id as usize)));
    // A gallery rejection only proposes. It never overrules an approval.
    f.app.reject_media(id);
    f.app.reject_media(other.id as usize);
    // Both proposals belong to this review. New imports are not automatically
    // added to the frozen review order.
    f.app.review_order = vec![id, other.id as usize];
    f.app.open_deletion_review(Some(id));
    recycle_settle(&mut f);
    assert!(recycle_frame(&mut f, vec![], "另有 1 张已通过，未改动。").is_some());
    recycle_click(&mut f, "移入回收站 · 1 张");
    assert_eq!(
        f.repo.recycled_media_ids().unwrap(),
        BTreeSet::from([other.id as usize])
    );
    assert!(f.app.pending_deletion.is_empty());
    assert!(f.app.ingest.stored[&id].keep);
    assert!(matches!(f.app.dialog, Some(Dialog::Media(open)) if open == id));
    assert!(f.media.path.is_file());
}

#[test]
fn a_list_wider_than_one_batch_moves_with_one_click() {
    let mut f = fixture();
    crate::theme::setup(&f.ctx);
    f.app.prefs.root = f._directory.path().join("library").display().to_string();
    let ids: Vec<i64> = (0..70)
        .map(|index| import_sibling(&mut f, 200 + index, (index % 256) as u8).id)
        .collect();
    loop {
        f.tick();
        if !f.app.agent_sync.backlog {
            break;
        }
    }
    for id in &ids {
        f.app.reject_media(*id as usize);
    }
    assert_eq!(f.app.pending_deletion.len(), 70);
    f.app.open_deletion_review(None);
    recycle_settle(&mut f);
    recycle_click(&mut f, "移入回收站 · 70 张");
    assert_eq!(f.repo.recycled_media_ids().unwrap().len(), 70);
    assert!(f.app.pending_deletion.is_empty());
    assert!(f.media.path.is_file());
}

#[test]
fn paged_gallery_random_jumps_selection_and_filter_replay() {
    let mut f = fixture();
    f.app.dialog = None;
    f.app.gallery = true;
    f.app.prefs.page_size = 50;
    let db = f.connection();
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i+1 FROM n WHERE i<513)
         INSERT INTO media(id,md5,metadata) SELECT i,printf('%032x',i),m.metadata
         FROM n CROSS JOIN media m WHERE m.id=1;",
    )
    .unwrap();
    f.app.reload_media().unwrap();
    assert!(f.app.ingest.collection_summaries.is_empty());
    f.app.collection_window(&[1]).unwrap();
    assert_eq!(f.app.ingest.collection_summaries[&1], (1, Some(1)));
    for page in [10, 3, 5, 4, 7, 6, 9, 2, 1, 0] {
        f.app.page_number = page;
        let (scope, total, actual, cards) = f.app.database_window(&f.ctx).unwrap().unwrap();
        assert_eq!((scope, total, actual), (513, 513, page));
        assert_eq!(cards[0].id, 513 - page * 50);
        assert!(f.app.ingest.stored.len() <= crate::gallery::paged::LIMIT);
        f.app.selected_media.insert(cards[0].id);
    }
    assert_eq!(f.app.selected_media.len(), 10);
    assert_eq!(f.app.ordered_gallery_ids().len(), 513);
    let frozen = f.app.ordered_gallery_ids();
    db.execute_batch(
        "INSERT INTO media(id,md5,metadata) SELECT 514,'extra',metadata FROM media WHERE id=1;
                       UPDATE media SET keep=1 WHERE id IN (1,64,401);",
    )
    .unwrap();
    f.tick();
    assert!(!frozen.contains(&514));
    assert_eq!(f.app.ordered_gallery_ids()[0], 514);
    f.app.review_filter = 1;
    f.app.query = "no_match".into();
    assert!(f.app.database_window(&f.ctx).unwrap().is_none());
    f.app.query = "blue".into();
    f.app.sort = 2;
    assert!(f.app.database_window(&f.ctx).unwrap().is_none());
    db.execute_batch(
        "UPDATE media SET keep=0 WHERE id=401;
        UPDATE media SET metadata=json_set(metadata,'$.post.image_width',3000) WHERE id=1;",
    )
    .unwrap();
    f.tick();
    let deadline = Instant::now() + Duration::from_secs(5);
    while f.app.database_window(&f.ctx).unwrap().is_none() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(f.app.ordered_gallery_ids(), [1, 64]);
    db.execute_batch("UPDATE media SET keep=1, metadata=json_set(metadata,'$.post.image_width',4000) WHERE id=401;
        DELETE FROM media WHERE id=64;").unwrap();
    f.tick();
    assert_eq!(f.app.ordered_gallery_ids(), [401, 1]);
    assert_eq!(f.app.ingest.pages.as_ref().unwrap().active.len(), 513);
    f.app.context = Some(1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while f.app.database_window(&f.ctx).unwrap().is_none() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(f.app.ordered_gallery_ids(), [1]);
    db.execute_batch("INSERT INTO collection_media VALUES(1,401);")
        .unwrap();
    f.tick();
    let (scope, total, _, _) = f.app.database_window(&f.ctx).unwrap().unwrap();
    assert_eq!((scope, total), (2, 2));
    assert_eq!(f.app.ordered_gallery_ids(), [401, 1]);
}

#[test]
fn manual_disk_check_streams_offscreen_files_without_expanding_the_cache() {
    let mut f = fixture();
    let db = f.connection();
    f.app.dialog = None;
    f.app.prefs.page_size = 50;
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i+1 FROM n WHERE i<600)
         INSERT INTO media(id,md5,metadata) SELECT i,printf('%032x',i),m.metadata
         FROM n CROSS JOIN media m WHERE m.id=1;
         UPDATE media SET metadata=json_set(metadata, '$.path', 'missing-v301-file.png') WHERE id=10;"
    ).unwrap();
    f.app.reload_media().unwrap();
    assert!(!f.app.ingest.stored.contains_key(&10));
    f.app.check_originals();
    let deadline = Instant::now() + Duration::from_secs(6);
    while f.app.agent_sync.checks.pending() {
        f.app.poll_agent_changes(&f.ctx);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(3));
    }
    assert_eq!(f.app.ingest.missing_originals, 1);
    assert_eq!(f.app.agent_sync.checks.dispatched, 600);
    assert_eq!(f.app.ingest.stored.len(), 50);
    assert!(!f.app.agent_sync.checks.interrupted);
}

#[test]
fn keyboard_selection_freezes_only_visible_cards_and_preserves_prior_pages() {
    let mut f = fixture();
    f.app.dialog = None;
    f.app.gallery = true;
    f.app.prefs.page_size = 50;
    let db = f.connection();
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i+1 FROM n WHERE i<300)
         INSERT INTO media(id,md5,metadata) SELECT i,printf('%032x',i),m.metadata
         FROM n CROSS JOIN media m WHERE m.id=1;",
    )
    .unwrap();
    f.app.reload_media().unwrap();
    f.app.selected_media.insert(1);
    crate::theme::setup(&f.ctx);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !f.app.ingest.dashboard.index.ready {
        f.app.poll_inventory(&f.ctx);
        assert!(
            std::time::Instant::now() < deadline,
            "gallery index timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    let modifiers = egui::Modifiers::COMMAND | egui::Modifiers::SHIFT;
    for events in [
        vec![],
        vec![egui::Event::Key {
            key: egui::Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }],
    ] {
        let _ = f.ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1080., 720.),
                )),
                events,
                modifiers,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| f.app.gallery_page(ui));
            },
        );
    }
    assert!(f.app.selected_media.contains(&1));
    assert!(f.app.selected_media.contains(&300));
    assert!(!f.app.selected_media.contains(&251));
    assert!((2..51).contains(&f.app.selected_media.len()));
}

#[test]
fn paged_coverage_summary_persists_json_and_tracks_deltas() {
    let mut f = fixture();
    f.app.dialog = None;
    f.app.prefs.page_size = 50;
    let path = f.app.catalog.path.clone().unwrap();
    let stats_path = crate::gallery::paged::stats_cache_path(&path);
    let db = f.connection();
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i+1 FROM n WHERE i<300)
         INSERT INTO media(id,md5,metadata) SELECT i,printf('%032x',i),m.metadata
         FROM n CROSS JOIN media m WHERE m.id=1;
         UPDATE media SET keep=1 WHERE id<=40;
         DELETE FROM text_artifacts;
         INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
         SELECT id,'tags','norm','h','local-normalization-v1','complete'
         FROM media WHERE id<=100;
         UPDATE text_artifacts SET is_current=0 WHERE media_id<=60 AND kind='tags';
         INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
         SELECT id,'tags','opt','h','mcp-test','complete'
         FROM media WHERE id<=60;
         INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
         SELECT id,'caption','cap','h','mcp-test','complete'
         FROM media WHERE id BETWEEN 41 AND 120;",
    )
    .unwrap();
    f.app.reload_media().unwrap();
    assert_eq!(f.app.ingest.stored.len(), 50);
    let pages = f.app.ingest.pages.as_ref().unwrap();
    assert_eq!(pages.coverage(), [300, 60, 80, 20]);
    assert_eq!(pages.pending_count(), 260);

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&stats_path).unwrap()).unwrap();
    assert_eq!(saved["total"], 300);
    assert_eq!(saved["pending"], 260);
    assert_eq!(saved["raw_tags"], 300);
    assert_eq!(saved["optimized_tags"], 60);
    assert_eq!(saved["caption"], 80);
    assert_eq!(saved["complete_all_three"], 20);

    db.execute_batch(
        "INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
         VALUES(5,'caption','cap5','h','mcp-test','complete');
         UPDATE text_artifacts SET is_current=0 WHERE media_id=70 AND kind='tags';
         INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
         VALUES(70,'tags','opt70','h','mcp-test','complete');
         UPDATE media SET keep=1 WHERE id=200;
         DELETE FROM media WHERE id=201;",
    )
    .unwrap();
    f.tick();
    f.app.flush_paged_stats(true);
    let pages = f.app.ingest.pages.as_ref().unwrap();
    assert_eq!(pages.coverage(), [299, 61, 81, 22]);
    assert_eq!(pages.pending_count(), 258);

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&stats_path).unwrap()).unwrap();
    assert_eq!(saved["total"], 299);
    assert_eq!(saved["pending"], 258);
    assert_eq!(saved["optimized_tags"], 61);
    assert_eq!(saved["caption"], 81);
    assert_eq!(saved["complete_all_three"], 22);

    // Offline catch-up when annotations change while the desktop is closed.
    db.execute_batch(
        "INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
         VALUES(10,'caption','cap10','h','mcp-test','complete');",
    )
    .unwrap();
    let mut reopened = BdmApp::from_preferences(crate::model::Preferences::default(), false, None);
    reopened.prefs.page_size = 50;
    reopened.open_catalog(&path);
    let pages = reopened.ingest.pages.as_ref().unwrap();
    assert_eq!(pages.coverage(), [299, 61, 82, 23]);
    assert_eq!(pages.pending_count(), 258);
}

#[test]
fn unloaded_keys_are_dropped_and_s_persists_until_an_explicit_undo() {
    let mut f = fixture();
    crate::theme::setup(&f.ctx);
    let id = f.media.id as usize;
    f.app.media_review.auto_advance = true;
    let press = |f: &mut Fixture, key| {
        for pressed in [true, false] {
            let _ = f.ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1050.0, 720.0),
                    )),
                    events: vec![egui::Event::Key {
                        key,
                        physical_key: Some(key),
                        pressed,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    ..Default::default()
                },
                |ctx| f.app.show_dialog(ctx),
            );
        }
    };
    press(&mut f, egui::Key::S);
    assert!(f.app.pending_deletion.is_empty());
    let deadline = Instant::now() + Duration::from_secs(10);
    while f.app.media_review.session.ready != Some(id) {
        shell_frame(&mut f, vec![]);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        f.app.pending_deletion.is_empty(),
        "an early key must never replay"
    );
    press(&mut f, egui::Key::S);
    assert!(
        matches!(f.app.dialog, Some(Dialog::Media(_))),
        "{}",
        f.app.form_error
    );
    f.app.reload_media().unwrap();
    assert!(f.app.pending_deletion.contains(&id));
    assert!(f.repo.recycled_media_ids().unwrap().is_empty());
    press(&mut f, egui::Key::E);
    assert!(f.app.pending_deletion.contains(&id));
    press(&mut f, egui::Key::Z);
    f.app.reload_media().unwrap();
    assert!(!f.app.pending_deletion.contains(&id));
    assert!(f.media.path.exists());
}
