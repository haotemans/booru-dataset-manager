use super::*;
use crate::agent::{
    tests::{fixture, leased_input, ok, start_work},
    AgentService,
};
use bdm_config::AgentResources;
use std::{fs, path::Path, sync::Barrier};

fn client(root: &Path) -> AgentService {
    AgentService::open_with_resources(
        &root.join("catalog.sqlite3"),
        root,
        &root.join("library"),
        true,
        AgentResources::default().with_preview_disk("8").unwrap(),
    )
    .unwrap()
}

#[test]
fn disk_hit_still_sends_pixels_on_new_lease_and_rejects_stale_source() {
    let (f, _, m) = fixture();
    let (_, item, job) = start_work(&f, m.id, "annotate");
    let root = f.directory.path();
    let first = client(root);
    let payload = json!({"preview":{"format":"jpeg","max_edge":768}});
    let view = first.execute("work_view", leased_input(&item, "v", payload.clone()));
    let before = &view.metadata["display_preview"];
    assert_eq!(before["cache_tier"], "render");
    assert_eq!(before["cache_stats"]["disk_writes"], 1);
    ok(
        &first,
        "work_release",
        json!({"work_id":item["work_id"],"lease_token":item["lease_token"],"generation":item["generation"]}),
    );
    drop(first);
    let second = client(root);
    let next = ok(&second, "work_claim", json!({"owner":"other","job_id":job}))["items"][0].clone();
    let payload =
        json!({"preview":{"format":"jpeg","max_edge":768,"known_preview_token":before["token"]}});
    let result = second.execute("work_view", leased_input(&next, "v", payload.clone()));
    assert_eq!(result.metadata["display_preview"]["cache_tier"], "disk");
    assert_eq!(result.metadata["display_preview"]["not_modified"], false);
    assert_eq!(result.image.unwrap().bytes, view.image.unwrap().bytes);
    let repeated = second.execute("work_view", leased_input(&next, "v", payload));
    assert_eq!(repeated.metadata["display_preview"]["cache_tier"], "memory");
    assert!(repeated.image.is_none());
    fs::write(m.path, b"invalid source").unwrap();
    let denied = client(root).execute("work_view", leased_input(&next, "v", json!({})));
    assert_eq!(denied.metadata["code"], "stale_image");
    assert!(denied.image.is_none());
}

#[test]
fn cold_concurrent_clients_coalesce_one_render_and_rebuild_damaged_bytes() {
    let (f, _, m) = fixture();
    let root = f.directory.path();
    let request = json!({"media_id":m.id,"preview":{"format":"jpeg","max_edge":768}});
    let clients: Vec<_> = (0..4).map(|_| client(root)).collect();
    let start = Barrier::new(clients.len());
    let previews = std::thread::scope(|scope| {
        let handles: Vec<_> = clients
            .iter()
            .map(|s| {
                scope.spawn(|| {
                    start.wait();
                    ok(s, "view", request.clone())["display_preview"].clone()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        previews
            .iter()
            .filter(|p| p["cache_tier"] == "render")
            .count(),
        1
    );
    assert_eq!(
        previews
            .iter()
            .filter(|p| p["cache_tier"] == "disk")
            .count(),
        3
    );
    assert!(previews.iter().all(|p| p["token"] == previews[0]["token"]));
    let dir = root.join(".bdm-preview-v1");
    let path = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|s| s == "bdmv"))
        .unwrap();
    let original = fs::read(&path).unwrap();
    let mut damaged = original.clone();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(&path, damaged).unwrap();
    let tmp = dir.join("pending.bdm-tmp");
    fs::write(&tmp, b"incomplete").unwrap();
    let repaired = ok(&client(root), "view", request.clone());
    assert_eq!(repaired["display_preview"]["cache_tier"], "render");
    assert_eq!(fs::read(path).unwrap(), original);
    assert!(!tmp.exists());
    assert_eq!(
        ok(&client(root), "view", request)["display_preview"]["cache_tier"],
        "disk"
    );
    for request in [
        json!({"media_id":m.id,"preview":{"format":"jpeg","max_edge":1024}}),
        json!({"media_id":m.id,"preview":{"format":"png","max_edge":768}}),
        json!({"media_id":m.id,"preview":{"format":"jpeg","max_edge":768},"bbox_1000_xyxy":[0,0,500,500]}),
    ] {
        assert_eq!(
            ok(&client(root), "view", request)["display_preview"]["cache_tier"],
            "render"
        );
    }
}

#[test]
fn held_cache_directory_lock_does_not_block_a_fresh_view() {
    let (f, _, m) = fixture();
    let root = f.directory.path();
    let request = json!({"media_id":m.id,"preview":{"format":"jpeg","max_edge":768}});
    let expected = client(root)
        .execute("view", request.clone())
        .image
        .unwrap()
        .bytes;
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join(".bdm-preview-v1/lru.lock"))
        .unwrap();
    fs2::FileExt::lock_exclusive(&held).unwrap();
    let fresh = client(root).execute("view", request);
    assert_eq!(fresh.metadata["display_preview"]["cache_tier"], "render");
    assert_eq!(
        fresh.metadata["display_preview"]["cache_stats"]["disk_skipped"],
        1
    );
    assert_eq!(fresh.image.unwrap().bytes, expected);
}

#[test]
fn persistent_cache_never_grants_crop_receipt_or_reuses_pre_crop_view() {
    let (f, _, m) = fixture();
    let root = f.directory.path();
    let s = client(root);
    let request = json!({"media_id":m.id});
    let first = ok(&s, "view", request.clone());
    let mut args = json!({"media_id":m.id,"expected_sha256":m.sha256,"bbox_1000_xyxy":[20,20,980,980],"ratio":"1:1","reason":"Test current crop geometry","model":"test"});
    let preview = ok(&s, "crop", args.clone());
    args["apply"] = json!(true);
    args["preview_sha256"] = preview["preview_sha256"].clone();
    let other = client(root);
    assert_eq!(
        ok(&other, "view", request.clone())["display_preview"]["cache_tier"],
        "disk"
    );
    assert_eq!(
        other.execute("crop", args.clone()).metadata["code"],
        "crop_preview_required"
    );
    ok(&s, "crop", args);
    let final_view = ok(&client(root), "view", request.clone());
    assert_eq!(final_view["display_preview"]["cache_tier"], "render");
    assert_ne!(
        first["display_preview"]["token"],
        final_view["display_preview"]["token"]
    );
    assert_eq!(
        ok(&client(root), "view", request)["display_preview"]["cache_tier"],
        "disk"
    );
}

#[test]
fn disk_budget_evicts_the_oldest_object_but_preserves_unrelated_files() {
    let (f, settings, _) = fixture();
    let dir = f.directory.path().join(".bdm-preview-v1");
    let options = PreviewOptions::default();
    let encoded = prepare(&settings, "fake", &options, || {
        Ok((DynamicImage::new_rgb8(64, 64), Value::Null))
    })
    .unwrap()
    .value;
    let first = "1".repeat(64);
    let second = "2".repeat(64);
    let third = "3".repeat(64);
    let file = |key: &str| dir.join(format!("{key}.bdmv"));
    let flight = disk::Flight::begin(&settings, 8 * 1024 * 1024, 0).unwrap();
    flight.write(&first, &encoded).unwrap();
    let object_size = file(&first).metadata().unwrap().len() as usize;
    drop(flight);
    let flight = disk::Flight::begin(&settings, object_size * 2, 0).unwrap();
    flight.write(&second, &encoded).unwrap();
    for key in [&first, &second] {
        fs::File::options()
            .write(true)
            .open(file(key))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
            .unwrap();
    }
    let unrelated = dir.join("notes.txt");
    fs::write(&unrelated, b"unrelated").unwrap();
    assert!(flight.read(&first, &options, (64, 64)).is_some());
    flight.write(&third, &encoded).unwrap();
    assert!(!file(&second).exists());
    assert!(file(&first).exists() && file(&third).exists());
    assert_eq!(fs::read(unrelated).unwrap(), b"unrelated");
}

#[test]
fn pre_existing_directory_is_not_adopted_or_pruned() {
    let (f, _, m) = fixture();
    let dir = f.directory.path().join(".bdm-preview-v1");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("pending.bdm-tmp");
    fs::write(&path, b"unknown").unwrap();
    let view = ok(
        &client(f.directory.path()),
        "view",
        json!({"media_id":m.id}),
    );
    assert_eq!(view["display_preview"]["cache_stats"]["disk_skipped"], 1);
    assert_eq!(fs::read(&path).unwrap(), b"unknown");
}
