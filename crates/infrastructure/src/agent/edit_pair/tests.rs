use super::*;
use crate::agent::{
    tests::{ok, service},
    AgentServer,
};
use image::{Rgb, RgbImage};
use rmcp::handler::server::wrapper::Parameters;

struct Fixture {
    project: crate::workflow_tests::Fixture,
    host: AgentService,
    pair: Value,
    store: PathBuf,
}
fn drawing(x: u32, y: u32) -> Rgb<u8> {
    let color = if (512..608).contains(&x) && (224..304).contains(&y) {
        [0, 35, 120]
    } else {
        [230, 225, 225]
    };
    Rgb(color)
}
fn fixture() -> Fixture {
    let mut project = crate::workflow_tests::fixture();
    let root = project.directory.path();
    fs::create_dir(root.join("library")).unwrap();
    let store = root.join("results");
    fs::create_dir(&store).unwrap();
    let a = root.join("a.png");
    let b = root.join("b.png");
    RgbImage::from_pixel(1536, 768, Rgb([230, 225, 225]))
        .save(&a)
        .unwrap();
    RgbImage::from_fn(1536, 768, drawing).save(&b).unwrap();
    let host = service(&project, true);
    let imported = ok(
        &host,
        "import_local",
        json!({"paths":[a,b],"collection":"pair_fixture","minimum_short_side":1,"reason":"synthetic local pair","model":"test"}),
    );
    let items = imported["items"].as_array().unwrap();
    for item in items {
        project
            .repo
            .set_media_keep(item["id"].as_i64().unwrap(), true)
            .unwrap();
    }
    let pair = json!({"media_ids":[items[0]["id"],items[1]["id"]],"expected_sha256":[items[0]["sha256"],items[1]["sha256"]],"ratio":"1:1"});
    Fixture {
        project,
        host,
        pair,
        store,
    }
}
impl Fixture {
    fn inspect(&self) -> Value {
        let view = service(&self.project, false)
            .execute("edit_pair", json!({"action":"inspect","pair":self.pair}));
        assert!(!view.is_error, "{}", view.metadata);
        let png = view.image.unwrap();
        assert_eq!(view.metadata["preview_sha256"], sha(&png.bytes));
        let image = image::load_from_memory(&png.bytes).unwrap().into_rgb8();
        assert_eq!(image.dimensions(), (768 * 3, 768));
        assert_eq!(*image.get_pixel(136, 240), Rgb([230, 225, 225]));
        assert_eq!(*image.get_pixel(768 + 136, 240), Rgb([0, 35, 120]));
        assert_eq!(*image.get_pixel(1536 + 136, 240), Rgb([230, 190, 105]));
        assert_eq!(
            view.metadata["plan"]["geometry"]["native_crop"],
            json!([384, 0, 768, 768])
        );
        assert_eq!(
            view.metadata["plan"]["difference"]["bbox_pixels_xyxy"],
            json!([128, 224, 224, 304])
        );
        assert_eq!(
            view.metadata["plan"]["difference"]["supported_pixels"],
            96 * 80
        );
        view.metadata
    }
    fn request(&self) -> Value {
        let preview = self.inspect();
        json!({"action":"export","pair":self.pair,"store":self.store,
            "expected_plan_sha256":preview["plan_sha256"],"expected_preview_sha256":preview["preview_sha256"],
            "review":{"model":"unknown","reviewer":"test fixture","inspected_and_aligned":true,
            "edit_types":["object_add"],"instruction_short":"Add a blue block.",
            "instruction_long":"Add a dark blue rectangle on the upper left while leaving the other pixels unchanged.",
            "changed_regions":[{"bbox":preview["plan"]["difference"]["bbox"],"description":"A new dark blue rectangle."}],
            "preserve":["pink background"]}})
    }
}

#[tokio::test]
async fn inspect_then_typed_mcp_export_keeps_native_changed_pixels_and_refuses_replacement() {
    let f = fixture();
    let request = f.request();
    assert_eq!(f.store.read_dir().unwrap().count(), 0);
    let root = f.project.directory.path();
    let server = AgentServer::open(
        &root.join("catalog.sqlite3"),
        root,
        &root.join("library"),
        true,
    )
    .unwrap();
    let result = server
        .bdm_edit_pair(Parameters(serde_json::from_value(request.clone()).unwrap()))
        .await;
    assert_ne!(result.is_error, Some(true), "{result:?}");
    let package = f.store.read_dir().unwrap().next().unwrap().unwrap().path();
    assert!(package
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("edit-"));
    assert_eq!(package.read_dir().unwrap().count(), 3);
    let manifest = fs::read(package.join("edit_pairs.jsonl")).unwrap();
    let row: Value = serde_json::from_slice(&manifest).unwrap();
    assert_eq!(
        row["proof"]["preview_sha256"],
        request["expected_preview_sha256"]
    );
    assert_eq!(row["edit_types"], json!(["object_add"]));
    assert_eq!(row["changed_regions"], request["review"]["changed_regions"]);
    assert_eq!(row["mask"], Value::Null);
    for (index, side) in ["source", "target"].iter().enumerate() {
        let path = package.join(row[side].as_str().unwrap());
        assert_eq!(
            row[format!("{side}_sha256")],
            crate::editing::hash(&path).unwrap()
        );
        let image = image::open(path).unwrap().into_rgb8();
        assert_eq!(image.dimensions(), (768, 768));
        for (x, y, px) in image.enumerate_pixels() {
            let expected = if index == 0 {
                Rgb([230, 225, 225])
            } else {
                drawing(x + 384, y)
            };
            assert_eq!(*px, expected);
        }
        let media = f
            .project
            .repo
            .media_by_id(f.pair["media_ids"][index].as_i64().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(crate::editing::hash(&media.path).unwrap(), media.sha256);
        assert!(media.edit.is_none() && media.keep);
    }
    assert_eq!(
        f.host.execute("edit_pair", request).metadata["code"],
        "idempotency_conflict"
    );
    assert_eq!(
        fs::read(package.join("edit_pairs.jsonl")).unwrap(),
        manifest
    );
    let audit: i64 = f
        .project
        .repo
        .connection
        .query_row(
            "SELECT count(*) FROM audit_log WHERE action='edit_pair_export'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(audit, 1);
}

#[test]
fn guarded_export_does_not_mutate_inputs_on_invalid_output_or_missing_review() {
    let f = fixture();
    let request = f.request();
    let ro = service(&f.project, false);
    assert_eq!(
        ro.execute("edit_pair", request.clone()).metadata["code"],
        "read_only"
    );
    for store in [
        f.project.directory.path().to_owned(),
        f.project.directory.path().join("library"),
        f.store.join("missing"),
    ] {
        let mut bad = request.clone();
        bad["store"] = json!(store);
        assert!(f.host.execute("edit_pair", bad).is_error);
    }
    #[cfg(unix)]
    {
        let link = f.project.directory.path().join("linked");
        std::os::unix::fs::symlink(&f.store, &link).unwrap();
        let mut bad = request.clone();
        bad["store"] = json!(link);
        assert!(f.host.execute("edit_pair", bad).is_error);
    }
    let mut bad = request.clone();
    bad["review"]["inspected_and_aligned"] = json!(false);
    assert!(f.host.execute("edit_pair", bad).is_error);
    let mut bad = request.clone();
    bad["review"]["changed_regions"][0]["bbox"] = json!([200, 250, 350, 450]);
    assert!(f.host.execute("edit_pair", bad).is_error);
    let mut bad = request.clone();
    bad["expected_preview_sha256"] = json!("0".repeat(64));
    assert_eq!(
        f.host.execute("edit_pair", bad).metadata["code"],
        "annotation_conflict"
    );
    let mut bad = request.clone();
    bad["pair"]["expected_sha256"][0] = json!("0".repeat(64));
    assert_eq!(
        f.host.execute("edit_pair", bad).metadata["code"],
        "stale_image"
    );
    let mut bad = request.clone();
    bad["expected_plan_sha256"] = json!("0".repeat(64));
    assert_eq!(
        f.host.execute("edit_pair", bad).metadata["code"],
        "annotation_conflict"
    );
    f.project.repo.connection.execute_batch("CREATE TRIGGER refuse_edit BEFORE INSERT ON audit_log WHEN NEW.action='edit_pair_export' BEGIN SELECT RAISE(ABORT,'no audit'); END;").unwrap();
    assert!(f.host.execute("edit_pair", request).is_error);
    assert_eq!(f.store.read_dir().unwrap().count(), 0);
}

#[test]
fn changing_the_review_or_lease_or_cropping_away_an_edit_blocks_export() {
    let mut f = fixture();
    let request = f.request();
    let mut bad = request.clone();
    bad["pair"]["origin"] = json!([576, 0]);
    assert_eq!(
        f.host.execute("edit_pair", bad).metadata["code"],
        "invalid_edit_pair"
    );
    let id = request["pair"]["media_ids"][0].as_i64().unwrap();
    let m = f.project.repo.media_by_id(id).unwrap().unwrap();
    f.project
        .repo
        .write_artifact(&m, "caption", "Human change", "manual", "complete")
        .unwrap();
    assert_eq!(
        f.host.execute("edit_pair", request.clone()).metadata["code"],
        "annotation_conflict"
    );
    let req = f.request();
    f.project.repo.set_media_keep(id, false).unwrap();
    assert!(f.host.execute("edit_pair", req.clone()).is_error);
    f.project.repo.set_media_keep(id, true).unwrap();
    let target = req["pair"]["media_ids"][1].as_i64().unwrap();
    let (_s, _, _) = crate::agent::tests::start_work(&f.project, target, "annotate");
    assert_eq!(
        f.host.execute("edit_pair", req).metadata["code"],
        "media_leased"
    );
    assert_eq!(f.store.read_dir().unwrap().count(), 0);
}

#[test]
fn malformed_review_metadata_cannot_clear_a_hold() {
    let f = fixture();
    let id = f.pair["media_ids"][0].as_i64().unwrap();
    f.project.repo.connection.execute(
        "INSERT INTO media_quality(media_id,provenance) VALUES(?1,?2) ON CONFLICT(media_id) DO UPDATE SET provenance=excluded.provenance",
        rusqlite::params![id, r#"{"review_reasons":"manual hold"}"#],
    ).unwrap();
    let reply = f
        .host
        .execute("edit_pair", json!({"action":"inspect", "pair":f.pair}));
    assert_eq!(reply.metadata["code"], "annotation_conflict");
    assert!(reply.image.is_none());
}

#[test]
fn process_sample_needs_explicitly_eligible_edit_purpose_without_changing_keep() {
    let mut f = fixture();
    let id = f.pair["media_ids"][0].as_i64().unwrap();
    let sha = f.pair["expected_sha256"][0].as_str().unwrap();
    f.project.repo.set_media_keep(id, false).unwrap();
    crate::agent::state::save_review(&f.project.repo,id,sha,"defer",&json!({
        "stage":"final","media_id":id,"expected_sha256":sha,"crop_candidate":false,
        "decision":"defer","proposed_decision":"keep","curation":{"artwork_type":"sketch"},
        "curation_route":{"policy":"curation_v1","queue":"special_use","eligible_for":["sketch_to_image"]}
    }),None).unwrap();
    let mut request = f.request();
    assert!(f.host.execute("edit_pair", request.clone()).is_error);
    request["review"]["edit_types"] = json!(["sketch_to_finished"]);
    request["review"]["instruction_short"] = json!("Finish the sketch.");
    request["review"]["instruction_long"] =
        json!("Finish the sketch by adding a dark blue rectangle in the upper left.");
    ok(&f.host, "edit_pair", request);
    assert!(!f.project.repo.media_by_id(id).unwrap().unwrap().keep);
}

#[test]
fn discover_needs_visual_or_metadata_evidence_and_supported_pixels() {
    let f = fixture();
    let db = &f.project.repo.connection;
    let ids: [i64; 2] = serde_json::from_value(f.pair["media_ids"].clone()).unwrap();
    let [a, b] = ids;
    let discover = |source| {
        ok(
            &f.host,
            "edit_pair",
            json!({"action":"discover","source":source,"limit":1}),
        )
    };
    assert_eq!(discover("indexed")["scanned"], 0);
    assert_eq!(discover("neighbors")["groups"], json!([]));
    db.execute("INSERT INTO duplicate_candidates VALUES(?1,?2,json_object('first',?1,'second',?2,'state','pending','phash_distance',2))",ids).unwrap();
    let result = discover("indexed");
    assert_eq!(result["groups"][0]["media_ids"], json!([a, b]));
    assert_eq!(
        result["groups"][0]["proposals"][0]["signal"]["difference"]["supported_pixels"],
        96 * 80
    );
    assert_eq!(result["next_after"], Value::Null);
    assert_eq!(result["semantics_verified"], false);
    assert_eq!(result["files_exported"], 0);
    assert_eq!(f.store.read_dir().unwrap().count(), 0);
    db.execute("DELETE FROM duplicate_candidates", []).unwrap();
    db.execute("UPDATE media SET metadata=json_set(metadata,'$.post.tag_string_artist','artist_demo','$.post.tag_string_character','hero')",[]).unwrap();
    assert_eq!(
        discover("neighbors")["groups"][0]["media_ids"],
        json!([a, b])
    );
    db.execute("UPDATE media SET keep=0 WHERE id=?1", [a])
        .unwrap();
    assert_eq!(discover("neighbors")["groups"], json!([]));
    for bad in [
        json!({"limit":0}),
        json!({"limit":9}),
        json!({"limit":2,"after":[1,1]}),
    ] {
        let mut bad = bad;
        bad["action"] = json!("discover");
        assert!(f.host.execute("edit_pair", bad).is_error);
    }
}

#[test]
fn discovery_groups_a_triangle_without_expanding_all_pairs_and_can_resume() {
    let mut f = fixture();
    let c_path = f.project.directory.path().join("c.png");
    RgbImage::from_fn(1536, 768, |x, y| {
        if (800..832).contains(&x) && (320..384).contains(&y) {
            Rgb([65, 5, 25])
        } else {
            drawing(x, y)
        }
    })
    .save(&c_path)
    .unwrap();
    let rows = ok(
        &f.host,
        "import_local",
        json!({"paths":[c_path],"collection":"pair_fixture","minimum_short_side":1,
        "reason":"synthetic local pair","model":"test"}),
    );
    let c = rows["items"][0]["id"].as_i64().unwrap();
    f.project.repo.set_media_keep(c, true).unwrap();
    let [a, b]: [i64; 2] = serde_json::from_value(f.pair["media_ids"].clone()).unwrap();
    let db = &f.project.repo.connection;
    for ids in [[a, b], [a, c], [b, c]] {
        db.execute("INSERT INTO duplicate_candidates VALUES(?1,?2,json_object('first',?1,'second',?2,'state','rejected','phash_distance',1))",ids).unwrap();
    }
    let result = ok(&f.host, "edit_pair", json!({"action":"discover","limit":8}));
    assert_eq!(result["scanned"], 3);
    assert_eq!(result["groups"][0]["media_ids"], json!([a, b, c]));
    assert_eq!(
        result["groups"][0]["proposals"].as_array().unwrap().len(),
        2
    );
    let first = ok(&f.host, "edit_pair", json!({"action":"discover","limit":1}));
    assert_eq!(first["next_after"], json!([a, b]));
    let second = ok(
        &f.host,
        "edit_pair",
        json!({"action":"discover","limit":1,"after":first["next_after"]}),
    );
    assert_eq!(second["next_after"], json!([a, c]));
    assert_eq!(second["groups"][0]["media_ids"], json!([a, c]));
}

#[test]
fn batch_preflights_duplicate_or_incomplete_directions_and_refuses_to_replace_a_damaged_package() {
    let f = fixture();
    let mut item = f.request();
    item.as_object_mut()
        .unwrap()
        .retain(|k, _| k != "store" && k != "action");
    let batch = |items: Vec<Value>| json!({"action":"export_batch","store":f.store,"items":items});
    let mut bad = item.clone();
    bad["review"]["inspected_and_aligned"] = json!(false);
    for invalid in [
        batch(vec![item.clone(), item.clone()]),
        batch(vec![]),
        batch(vec![bad]),
    ] {
        assert!(f.host.execute("edit_pair", invalid).is_error);
    }
    assert_eq!(f.store.read_dir().unwrap().count(), 0);
    let req = batch(vec![item]);
    let published = ok(&f.host, "edit_pair", req.clone());
    assert_eq!(published["published"], 1);
    assert_eq!(published["files_exported"], 3);
    let resumed = ok(&f.host, "edit_pair", req.clone());
    assert_eq!(resumed["published"], 0);
    assert_eq!(resumed["reused"], 1);
    let saved = f
        .store
        .join(
            published["completed"][0]["receipt"]["package"]
                .as_str()
                .unwrap(),
        )
        .join("edit_pairs.jsonl");
    fs::write(&saved, b"tampered").unwrap();
    let refused = f.host.execute("edit_pair", req);
    assert!(refused.is_error);
    assert_eq!(refused.metadata["failed"][0]["index"], 0);
    assert_eq!(fs::read(&saved).unwrap(), b"tampered");
}
