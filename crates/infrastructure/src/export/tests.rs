use super::*;

fn pixels(size: u32, color: u8, format: image::ImageFormat) -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        size,
        size,
        image::Rgb([color, 80, 130]),
    ))
    .write_to(&mut bytes, format)
    .unwrap();
    bytes.into_inner()
}

fn receipt(name: &str, bytes: &[u8]) -> serde_json::Value {
    serde_json::json!({
        "schema":"bdm-export-v1", "media_id":1, "image":name,
        "sha256":format!("{:x}",Sha256::digest(bytes)),
        "source":{"provider":"danbooru","id":123,"md5":"source-original"},
        "text_kind":"caption", "text_sha256":"set-on-export"
    })
}

#[test]
fn flat_and_folder_refresh_images_preserve_text_bytes_and_reject_foreign_images() {
    for flat in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let old = pixels(8, 20, image::ImageFormat::Png);
        let new = pixels(16, 40, image::ImageFormat::Png);
        let manifest_path = if flat {
            root.join(".bdm-manifests/media_1.json")
        } else {
            root.join("manifest.json")
        };
        let save = |bytes: &[u8]| {
            let manifest = receipt("media_1.png", bytes);
            if flat {
                write_flat_pair(
                    root,
                    "media_1",
                    "media_1.png",
                    std::io::Cursor::new(bytes),
                    "Generated text",
                    &manifest,
                )
            } else {
                write_managed_pair(
                    root,
                    "media_1",
                    "media_1.png",
                    std::io::Cursor::new(bytes),
                    "Generated text",
                    &manifest,
                    &manifest_path,
                )
            }
        };
        save(&old).unwrap();
        let text = b"\xef\xbb\xbfUser text\r\n\xff";
        fs::write(root.join("media_1.txt"), text).unwrap();
        save(&new).unwrap();
        save(&new).unwrap();
        assert_eq!(fs::read(root.join("media_1.png")).unwrap(), new);
        assert_eq!(fs::read(root.join("media_1.txt")).unwrap(), text);
        let actual: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(actual["text_sha256"], format!("{:x}", Sha256::digest(text)));
        assert_eq!(actual["text_preserved"], true);
        assert!(!root.join(".bdm-manifests/replaced-images").exists());
        assert!(!root
            .join(".bdm-manifests/media_1.image-update.json")
            .exists());
        fs::write(root.join("media_1.png"), b"Manual image").unwrap();
        assert!(matches!(save(&old), Err(IngestError::Integrity)));
        assert_eq!(fs::read(root.join("media_1.png")).unwrap(), b"Manual image");
        assert_eq!(fs::read(root.join("media_1.txt")).unwrap(), text);
    }
}

#[test]
fn jpeg_migration_removes_only_owned_images_and_matching_legacy_backups() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let old = pixels(8, 20, image::ImageFormat::Jpeg);
    let new = pixels(16, 40, image::ImageFormat::Png);
    write_flat_pair(
        root,
        "media_1",
        "media_1.jpg",
        std::io::Cursor::new(&old),
        "Original TXT",
        &receipt("media_1.jpg", &old),
    )
    .unwrap();
    let backups = root.join(".bdm-manifests/replaced-images");
    fs::create_dir_all(&backups).unwrap();
    let backup = backups.join(format!("{:x}-media_1.jpg.bak", Sha256::digest(&old)));
    fs::write(&backup, &old).unwrap();
    let unrelated = backups.join("unrelated.bak");
    fs::write(&unrelated, b"User file").unwrap();
    write_flat_pair(
        root,
        "media_1",
        "media_1.png",
        std::io::Cursor::new(&new),
        "New generated TXT",
        &receipt("media_1.png", &new),
    )
    .unwrap();
    assert!(!root.join("media_1.jpg").exists());
    assert!(!backup.exists());
    assert_eq!(fs::read(root.join("media_1.png")).unwrap(), new);
    assert_eq!(fs::read(root.join("media_1.txt")).unwrap(), b"Original TXT");
    assert_eq!(fs::read(unrelated).unwrap(), b"User file");
}

#[test]
fn interrupted_replacement_resumes_without_old_image_backups_or_text_writes() {
    for (ext, promoted, old_removed) in [
        ("png", false, false),
        ("png", true, false),
        ("jpg", true, true),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let old_name = format!("media_1.{ext}");
        let old = pixels(
            8,
            20,
            if ext == "png" {
                image::ImageFormat::Png
            } else {
                image::ImageFormat::Jpeg
            },
        );
        let new = pixels(16, 40, image::ImageFormat::Png);
        write_flat_pair(
            root,
            "media_1",
            &old_name,
            std::io::Cursor::new(&old),
            "Original TXT",
            &receipt(&old_name, &old),
        )
        .unwrap();
        let manifest_path = root.join(".bdm-manifests/media_1.json");
        let prior: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        let next = receipt("media_1.png", &new);
        let intent = root.join(".bdm-manifests/media_1.image-update.json");
        fs::write(
            &intent,
            serde_json::to_vec(&serde_json::json!({"previous":prior,"next":next})).unwrap(),
        )
        .unwrap();
        if promoted {
            fs::write(root.join("media_1.png"), &new).unwrap();
        }
        if old_removed {
            fs::remove_file(root.join(&old_name)).unwrap();
        }
        let text = b"User changed text during interruption\r\n";
        fs::write(root.join("media_1.txt"), text).unwrap();
        write_flat_pair(
            root,
            "media_1",
            "media_1.png",
            std::io::Cursor::new(&new),
            "New generated TXT",
            &next,
        )
        .unwrap();
        assert_eq!(fs::read(root.join("media_1.png")).unwrap(), new);
        assert_eq!(fs::read(root.join("media_1.txt")).unwrap(), text);
        assert!(!intent.exists());
        assert!(!root.join(".bdm-manifests/replaced-images").exists());
        if ext != "png" {
            assert!(!root.join(old_name).exists());
        }
    }
}

#[test]
fn unowned_png_collision_and_changed_source_do_not_erase_existing_files() {
    for foreign_source in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let old = pixels(8, 20, image::ImageFormat::Jpeg);
        let new = pixels(16, 40, image::ImageFormat::Png);
        write_flat_pair(
            root,
            "media_1",
            "media_1.jpg",
            std::io::Cursor::new(&old),
            "Original TXT",
            &receipt("media_1.jpg", &old),
        )
        .unwrap();
        let mut next = receipt("media_1.png", &new);
        if foreign_source {
            next["source"]["id"] = 999.into();
        } else {
            fs::write(root.join("media_1.png"), b"Manual image").unwrap();
        }
        assert!(matches!(
            write_flat_pair(
                root,
                "media_1",
                "media_1.png",
                std::io::Cursor::new(&new),
                "New TXT",
                &next
            ),
            Err(IngestError::Integrity)
        ));
        assert_eq!(fs::read(root.join("media_1.jpg")).unwrap(), old);
        assert_eq!(fs::read(root.join("media_1.txt")).unwrap(), b"Original TXT");
        if !foreign_source {
            assert_eq!(fs::read(root.join("media_1.png")).unwrap(), b"Manual image");
        }
    }
}

fn export_fixture() -> (
    crate::workflow_tests::Fixture,
    WorkflowJob,
    std::path::PathBuf,
) {
    use bdm_ports::IngestRepository;
    let mut f = crate::workflow_tests::fixture();
    let cancel = AtomicBool::new(false);
    let library = f.directory.path().join("library");
    f.repo
        .import(&f.post, &library, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let m = f.repo.list_media().unwrap().remove(0);
    f.repo.set_media_keep(m.id, true).unwrap();
    f.repo
        .write_artifact(&m, "caption", "A landscape.", "test", "complete")
        .unwrap();
    let root = f.directory.path().join("training");
    let mut job = f.repo.new_workflow("export", vec![m.id]).unwrap();
    job.destination = root.display().to_string();
    job.mode = "caption".into();
    job.export_layout = "flat".into();
    (f, job, root)
}

#[test]
fn full_round_freezes_three_thousand_distinct_ids_and_rechecks_eligibility() {
    let (mut f, mut job, root) = export_fixture();
    // Reuse a small source fixture to exercise the real read-only planner
    // without copying 3000 images. The first artist spans two providers.
    let db = &f.repo.connection;
    db.execute_batch(
        "WITH RECURSIVE seq(n) AS (SELECT 100 UNION ALL SELECT n+1 FROM seq WHERE n<231)
         INSERT INTO collections(id,category,tag) SELECT n,1,'artist_'||n FROM seq;
         INSERT INTO collections(id,provider,category,tag) VALUES(232,'gelbooru',1,'artist_100');
         WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<3000)
         INSERT INTO media(id,md5,metadata,keep)
         SELECT n+1000,printf('%032x',n),(SELECT metadata FROM media LIMIT 1),1 FROM seq;
         INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
         SELECT id,'caption','A landscape.','test','test','complete' FROM media WHERE id>1000;
         INSERT INTO collection_media(collection_id,media_id)
         SELECT CASE WHEN id<=1025 THEN 232 WHEN id<=1600 THEN 100+(id-1001)/50
                     ELSE 112+(id-1601)/20 END,id FROM media WHERE id>1000;
         INSERT INTO collection_media VALUES(100,1001);
         INSERT INTO workflow_jobs(kind,metadata)
         SELECT 'export',json_object('state','completed','accepted',json_group_array(id))
         FROM media WHERE id>1600 AND id%2=0;
         INSERT INTO workflow_jobs(kind,metadata)
         VALUES('export',json_object('state','paused','accepted',json_array(1001)));",
    )
    .unwrap();
    job.ids = (1001..=4000).collect();
    let stock = full::overview(&f.repo, true).unwrap();
    assert_eq!(stock.fifty, 12);
    assert_eq!(stock.ready, [12, 120]);
    let first = stock
        .artists
        .iter()
        .find(|a| a.tag == "artist_100")
        .unwrap();
    assert_eq!((first.total, first.kept, first.eligible), (50, 50, 50));
    assert!(!first.old);
    assert_eq!(full::overview(&f.repo, false).unwrap().ready, [0, 0]);
    db.execute(
        "UPDATE text_artifacts SET provenance='local-normalization-v1' WHERE media_id=1001 AND kind='caption'",
        [],
    )
    .unwrap();
    assert_eq!(full::overview(&f.repo, true).unwrap().ready, [11, 120]);
    db.execute(
        "UPDATE text_artifacts SET provenance='test' WHERE media_id=1001 AND kind='caption'",
        [],
    )
    .unwrap();
    let checked = full::preview(&f.repo, &job).unwrap();
    assert!(checked.summary.contains("新图 1200 张，旧图 1200 张"));
    let selected = checked.full.unwrap();
    assert_eq!(selected.artists.len(), 132);
    assert_eq!(selected.ids.len(), 3000);
    let mut sorted = selected.ids.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, job.ids);
    job.ids = selected.ids;
    job.full_artists = selected.artists;
    job.export_fingerprint = checked.fingerprint;
    full::validate(&f.repo, &job, &root).unwrap();
    assert!(!root.exists());

    db.execute("UPDATE media SET keep=0 WHERE id=1001", [])
        .unwrap();
    let stock = full::overview(&f.repo, true).unwrap();
    assert_eq!(stock.fifty, 11);
    assert_eq!(stock.ready, [11, 120]);
    assert!(full::preview(&f.repo, &job).is_err());
    let cancel = AtomicBool::new(false);
    assert!(run(&mut f.repo, &mut job, &root, &cancel, |_| {}).is_err());
    assert!(!root.exists());
}

#[test]
fn full_history_uses_completed_pinned_members_even_when_media_no_longer_exists() {
    let (f, _, _) = export_fixture();
    let db = &f.repo.connection;
    let artists: Vec<_> = (1..=132).map(|n| format!("booru:creator_{n}")).collect();
    let ids: Vec<usize> = (10000..13000).collect();
    let states = [
        "completed",
        "paused",
        "failed",
        "cancelled",
        "completed",
        "completed",
    ];
    for (index, state) in states.iter().enumerate() {
        let mut metadata = serde_json::json!({
            "state":state,"ids":ids,"accepted":ids,"full_artists":artists,
            "dismissed":true,"mode":"tags","full_versions":{"10000":"frozen"}
        });
        match index {
            4 => metadata["accepted"][0] = serde_json::json!(13001),
            5 => metadata["full_artists"] = serde_json::json!([]),
            _ => {}
        }
        db.execute(
            "INSERT INTO workflow_jobs(kind,metadata) VALUES('export',?1)",
            [metadata.to_string()],
        )
        .unwrap();
    }
    for _ in 0..2 {
        let inv = f.repo.desktop_inventory().unwrap();
        assert_eq!(inv.rounds.len(), 1);
        let r = &inv.rounds[0];
        assert_eq!(r.artists, artists);
        assert_eq!(r.ids, ids);
        assert_eq!(r.versions[&10000], "frozen");
        assert_eq!(inv.used.len(), 3000);
        assert!(inv.get(10000).is_none());
    }
}

#[test]
fn full_preview_never_uses_an_occupied_folder_or_silently_exports_a_short_round() {
    let (f, job, root) = export_fixture();
    let error = full::preview(&f.repo, &job).err().unwrap().to_string();
    assert!(error.contains("0/12") && error.contains("0/120"));
    assert!(!root.exists());
    fs::create_dir(&root).unwrap();
    fs::write(root.join("existing.txt"), "manual").unwrap();
    let error = full::preview(&f.repo, &job).err().unwrap().to_string();
    assert!(error.contains("空目录"));
    assert_eq!(fs::read(root.join("existing.txt")).unwrap(), b"manual");
}

#[test]
fn export_preview_is_read_only_and_rechecks_approval_before_writing() {
    let (mut f, mut job, root) = export_fixture();
    let check = preview(&f.repo, &job).unwrap();
    assert!(check.summary.contains("新增 TXT 1"));
    assert!(!root.exists());
    job.export_fingerprint = check.fingerprint;
    fs::create_dir(&root).unwrap();
    let base = format!("media_{}", job.ids[0]);
    let txt = root.join(format!("{base}.txt"));
    fs::write(&txt, b"Manual\r\n").unwrap();
    let cancel = AtomicBool::new(false);
    assert!(run(&mut f.repo, &mut job, &root, &cancel, |_| {}).is_err());
    assert!(!root.join(format!("{base}.png")).exists());
    assert_eq!(fs::read(&txt).unwrap(), b"Manual\r\n");
    let refreshed = preview(&f.repo, &job).unwrap();
    assert!(refreshed.summary.contains("类型未知 1"));
    job.export_fingerprint = refreshed.fingerprint;
    run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    assert_eq!(fs::read(&txt).unwrap(), b"Manual\r\n");
    assert!(job.export_summary.contains("类型未知 1"));
}

#[test]
fn switching_text_kind_reports_preserved_caption_and_never_replaces_reports() {
    let (mut f, mut job, root) = export_fixture();
    let cancel = AtomicBool::new(false);
    run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    let report = root.join(format!("bdm-export-{}.json", job.id));
    let original = fs::read(&report).unwrap();
    job.mode = "tags".into();
    job.cursor = 0;
    let check = preview(&f.repo, &job).unwrap();
    assert!(check.summary.contains("类型冲突 1"));
    job.export_fingerprint = check.fingerprint;
    run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    assert_eq!(fs::read(&report).unwrap(), original);
    let next = root.join(format!("bdm-export-{}-1.json", job.id));
    let data: serde_json::Value = serde_json::from_slice(&fs::read(next).unwrap()).unwrap();
    assert_eq!(data["requested_kind"], "tags");
    assert_eq!(data["items"][0]["text_kind"], "caption");
    assert_eq!(data["items"][0]["type_conflict"], true);
    assert_eq!(data["items"][0]["action"], "preserved");
    let txt = root.join(format!("media_{}.txt", job.ids[0]));
    assert_eq!(fs::read_to_string(txt).unwrap(), "A landscape.");
}

#[test]
fn partial_multires_reports_skipped_tiers_instead_of_creating_blank_text() {
    let (mut f, mut job, root) = export_fixture();
    let id = job.ids[0];
    job.export_layout = "multi-resolution".into();
    f.repo
        .connection
        .execute("DELETE FROM text_artifacts WHERE media_id=?1", [id])
        .unwrap();
    let dir = root.join("768");
    fs::create_dir_all(&dir).unwrap();
    let name = format!("media_{id}.txt");
    fs::write(dir.join(&name), b"handwritten").unwrap();
    let check = preview(&f.repo, &job).unwrap();
    assert!(check.summary.contains("跳过 3"));
    job.export_fingerprint = check.fingerprint;
    let cancel = AtomicBool::new(false);
    run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    assert!(job.export_summary.contains("沿用 1"));
    assert!(job.export_summary.contains("跳过 3"));
    assert!(!root.join("1024").join(name).exists());
}

#[test]
fn shared_image_or_caption_rejected_before_creating_a_training_pair() {
    for ext in ["png", "txt"] {
        let (mut f, mut job, root) = export_fixture();
        let media = f.repo.list_media().unwrap().remove(0);
        let source = media.path.with_extension(ext);
        let before = fs::read(&source).unwrap();
        fs::create_dir(&root).unwrap();
        let target = root.join(format!("media_{}.{ext}", media.id));
        fs::hard_link(&source, &target).unwrap();
        assert!(preview(&f.repo, &job).is_err());
        assert!(run(
            &mut f.repo,
            &mut job,
            &root,
            &AtomicBool::new(false),
            |_| {}
        )
        .is_err());
        assert_eq!(job.state, "failed");
        assert_eq!(job.cursor, 0);
        assert!(job.accepted.is_empty());
        assert!(!root.join(".bdm-manifests").exists());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert_eq!(fs::read(&target).unwrap(), before);
        assert_eq!(fs::read(&source).unwrap(), before);
    }
}

#[test]
fn completed_prefix_requires_unchanged_image_and_text_on_resume() {
    let cancel = AtomicBool::new(false);
    for (ext, replace) in [("png", false), ("png", true), ("txt", false), ("txt", true)] {
        let (mut f, mut job, root) = export_fixture();
        let id = job.ids[0];
        // A later, non-existent media ID must never be processed if the
        // durable first item can no longer be verified.
        job.ids.push(id + 1);
        run(&mut f.repo, &mut job, &root, &cancel, |j| {
            if j.cursor == 1 {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
        assert_eq!(job.state, "paused");
        let mut job = f.repo.list_workflows().unwrap().remove(0);
        assert_eq!(job.cursor, 1);
        cancel.store(false, Ordering::Relaxed);
        let file = root.join(format!("media_{id}.{ext}"));
        let original = fs::read(&file).unwrap();
        if replace {
            let manual = if ext == "png" {
                pixels(800, 90, image::ImageFormat::Png)
            } else {
                b"New manual caption".to_vec()
            };
            fs::write(&file, manual).unwrap();
        } else {
            fs::remove_file(&file).unwrap();
        }
        let before = fs::read(&file).ok();
        assert!(run(&mut f.repo, &mut job, &root, &cancel, |_| {}).is_err());
        assert_eq!(job.state, "failed");
        assert_eq!(job.cursor, 1);
        assert!(job.export_summary.is_empty());
        assert_eq!(fs::read(&file).ok(), before);
        for name in ["annotations.jsonl", "dataset.toml"] {
            assert!(!root.join(name).exists());
        }
        assert!(!root.join(format!("bdm-export-{}.json", job.id)).exists());
        fs::write(&file, &original).unwrap();
        run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
        assert_eq!(job.state, "completed");
        assert_eq!(fs::read(&file).unwrap(), original);
    }
}

#[test]
fn training_edits_never_modify_the_managed_pair() {
    let (mut f, mut job, root) = export_fixture();
    let m = f.repo.list_media().unwrap().remove(0);
    let before = fs::read(&m.path).unwrap();
    let caption = fs::read(m.path.with_extension("txt")).unwrap();
    let cancel = AtomicBool::new(false);
    run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    job.cursor = 0;
    run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    for ext in ["png", "txt"] {
        fs::write(root.join(format!("media_{}.{ext}", m.id)), b"Training edit").unwrap();
    }
    assert_eq!(fs::read(&m.path).unwrap(), before);
    assert_eq!(fs::read(m.path.with_extension("txt")).unwrap(), caption);
}

#[test]
fn changed_output_before_report_does_not_publish_a_successful_index() {
    let (mut f, mut job, root) = export_fixture();
    let path = root.join(format!("media_{}.png", job.ids[0]));
    let err = run(&mut f.repo, &mut job, &root, &AtomicBool::new(false), |j| {
        if j.cursor == 1 && j.state == "running" {
            fs::write(&path, b"External replacement").unwrap();
        }
    });
    assert!(err.is_err());
    assert_eq!(job.state, "failed");
    assert!(!root.join("annotations.jsonl").exists());
    assert_eq!(fs::read(&path).unwrap(), b"External replacement");
}

#[cfg(unix)]
#[test]
fn preview_and_execution_refuse_redirected_outputs_and_metadata() {
    use std::os::unix::fs::symlink;
    for redirected in [".bdm-manifests", "media_1.txt", "media_1.png", ""] {
        let (mut f, mut job, root) = export_fixture();
        let other = f.directory.path().join("unrelated");
        fs::create_dir(&other).unwrap();
        let link = if redirected.is_empty() {
            root.clone()
        } else {
            fs::create_dir(&root).unwrap();
            root.join(redirected.replace("_1", &format!("_{}", job.ids[0])))
        };
        if redirected.starts_with("media_") {
            symlink(other.join("missing"), &link).unwrap();
        } else {
            symlink(&other, &link).unwrap();
        }
        assert!(preview(&f.repo, &job).is_err());
        assert!(run(
            &mut f.repo,
            &mut job,
            &root,
            &AtomicBool::new(false),
            |_| {}
        )
        .is_err());
        assert!(link.is_symlink());
        assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
    }
}

#[cfg(windows)]
#[test]
fn windows_junction_is_not_an_independent_training_directory() {
    let (mut f, mut job, root) = export_fixture();
    let parent = f.directory.path();
    fs::create_dir(parent.join("unrelated")).unwrap();
    let junction = std::process::Command::new("cmd.exe")
        .current_dir(parent)
        .args(["/D", "/C", "mklink", "/J", "training", "unrelated"])
        .output()
        .unwrap();
    assert!(junction.status.success(), "{junction:?}");
    assert!(preview(&f.repo, &job).is_err());
    assert!(run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {}
    )
    .is_err());
    assert_eq!(fs::read_dir(parent.join("unrelated")).unwrap().count(), 0);
}

#[test]
fn managed_media_directory_is_not_a_training_root() {
    let (mut f, mut job, _) = export_fixture();
    let media = f.repo.list_media().unwrap().remove(0);
    let root = media.path.parent().unwrap();
    job.destination = root.display().to_string();
    let before = fs::read_dir(root).unwrap().count();
    assert!(preview(&f.repo, &job).is_err());
    assert!(run(&mut f.repo, &mut job, root, &AtomicBool::new(false), |_| {}).is_err());
    assert_eq!(fs::read_dir(root).unwrap().count(), before);
    assert!(!root.join("dataset.toml").exists());
}

#[test]
fn resumed_request_cannot_silently_accept_a_changed_caption() {
    let (mut f, mut job, root) = export_fixture();
    let m = f.repo.list_media().unwrap().remove(0);
    let cancel = AtomicBool::new(false);
    run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    let output = root.join(format!("media_{}.txt", m.id));
    let before = fs::read(&output).unwrap();
    f.repo
        .write_artifact(&m, "caption", "New caption.", "manual", "complete")
        .unwrap();
    assert!(run(&mut f.repo, &mut job, &root, &cancel, |_| {}).is_err());
    assert_eq!(job.state, "failed");
    assert_eq!(fs::read(output).unwrap(), before);
    assert!(!root.join(format!("bdm-export-{}-1.json", job.id)).exists());
}

/// One selected, real imported synthetic PNG in a larger metadata-only catalog.
/// This measures export planning, not image throughput or GUI responsiveness.
#[test]
#[ignore = "opt-in synthetic catalog benchmark; allow 3 GiB of temporary space for 1M"]
fn selected_export_preview_scale() {
    let count: i64 = std::env::var("BDM_EXPORT_BENCH_ROWS")
        .unwrap_or_else(|_| "100000".to_owned())
        .parse()
        .unwrap();
    assert!(matches!(count, 10_000 | 100_000 | 1_000_000));
    let (f, job, root) = export_fixture();
    let db = &f.repo.connection;
    let metadata: String = db
        .query_row(
            "SELECT metadata FROM media WHERE id=?1",
            [job.ids[0]],
            |r| r.get(0),
        )
        .unwrap();
    for start in (2..=count).step_by(10_000) {
        db.execute(
            "WITH RECURSIVE ids(n) AS (
                SELECT ?1 UNION ALL SELECT n+1 FROM ids WHERE n<?2
             ) INSERT INTO media(md5,metadata) SELECT printf('%032x',n),?3 FROM ids",
            rusqlite::params![start, (start + 9999).min(count), metadata],
        )
        .unwrap();
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM media", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        count
    );
    for pass in 1..=2 {
        let start = std::time::Instant::now();
        let result = preview(&f.repo, &job).unwrap();
        let elapsed = start.elapsed();
        assert!(result.summary.contains("新增 TXT 1"));
        assert!(!root.exists());
        eprintln!(
            "synthetic rows={count} selected=1 pass={pass} elapsed_ms={}",
            elapsed.as_millis()
        );
    }
}

#[test]
fn stale_or_invalid_regions_and_pending_reviews_never_enter_a_training_pair() {
    let (mut f, mut job, root) = export_fixture();
    let media = f.repo.media_by_id(job.ids[0]).unwrap().unwrap();
    let details = crate::ai::AnnotationDetails {
        schema_version: "test".to_owned(),
        image_sha256: Some(media.sha256.clone()),
        ..Default::default()
    };
    let mut stale = details.clone();
    stale.image_sha256 = Some("0".repeat(64));
    let mut pending = details.clone();
    pending
        .review_reasons
        .push("Human review required".to_owned());
    let mut invalid = details.clone();
    invalid.visual_regions.push(crate::ai::VisualRegion {
        kind: "subject".into(),
        bbox_1000_xyxy: [0, 10, 1001, 80],
        description: "A tree".into(),
        relation: "Foreground".into(),
        ..Default::default()
    });
    for bad in [stale, pending, invalid] {
        f.repo.save_annotation_details(media.id, &bad).unwrap();
        assert!(preview(&f.repo, &job).is_err());
        assert!(run(
            &mut f.repo,
            &mut job,
            &root,
            &AtomicBool::new(false),
            |_| {}
        )
        .is_err());
        assert_eq!(job.state, "failed");
        assert!(!root.exists());
    }
    // A pre-hash legacy record must not be relabelled as a matching result.
    let mut legacy = details;
    legacy.image_sha256 = None;
    f.repo.save_annotation_details(media.id, &legacy).unwrap();
    run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("annotations.jsonl")).unwrap()).unwrap();
    assert!(record["annotation_matches_source_current"].is_null());
}

#[test]
fn changed_region_metadata_invalidates_preview_and_paused_export() {
    let (mut f, mut job, root) = export_fixture();
    let media = f.repo.media_by_id(job.ids[0]).unwrap().unwrap();
    let mut details = crate::ai::AnnotationDetails {
        schema_version: "test".to_owned(),
        image_sha256: Some(media.sha256.clone()),
        user_hint: Some("First review".into()),
        ..Default::default()
    };
    f.repo.save_annotation_details(media.id, &details).unwrap();
    job.export_fingerprint = preview(&f.repo, &job).unwrap().fingerprint;
    details.user_hint = Some("Revised after approval".into());
    f.repo.save_annotation_details(media.id, &details).unwrap();
    let cancel = AtomicBool::new(false);
    assert!(run(&mut f.repo, &mut job, &root, &cancel, |_| {}).is_err());
    assert!(!root.exists());
    job.ids.push(media.id + 1);
    job.export_fingerprint = preview(&f.repo, &job).unwrap().fingerprint;
    run(&mut f.repo, &mut job, &root, &cancel, |j| {
        if j.cursor == 1 {
            cancel.store(true, Ordering::Relaxed);
        }
    })
    .unwrap();
    assert_eq!(job.state, "paused");
    let mut resumed = f.repo.list_workflows().unwrap().remove(0);
    details.user_hint = Some("Edited during pause".into());
    f.repo.save_annotation_details(media.id, &details).unwrap();
    cancel.store(false, Ordering::Relaxed);
    assert!(run(&mut f.repo, &mut resumed, &root, &cancel, |_| {}).is_err());
    assert!(!root.join("annotations.jsonl").exists());
    assert!(!root.join("dataset.toml").exists());
}

#[test]
fn a_catalog_change_after_last_pair_does_not_publish_a_mixed_index() {
    for change in [
        "UPDATE text_artifacts SET content='Changed during export' WHERE kind='caption'",
        "UPDATE media SET keep=0",
        "INSERT INTO media_quality(media_id,provenance)
         SELECT id,'{\"schema_version\":\"changed\"}' FROM media",
    ] {
        let (mut f, mut job, root) = export_fixture();
        let other = rusqlite::Connection::open(f.directory.path().join("catalog.sqlite3")).unwrap();
        let result = run(&mut f.repo, &mut job, &root, &AtomicBool::new(false), |j| {
            if j.cursor == 1 && j.state == "running" {
                assert_eq!(other.execute(change, []).unwrap(), 1);
            }
        });
        assert!(result.is_err(), "{change}");
        assert_eq!(job.state, "failed");
        assert!(!root.join("annotations.jsonl").exists());
        assert!(!root.join("dataset.toml").exists());
        assert_eq!(
            fs::read(root.join(format!("media_{}.txt", job.ids[0]))).unwrap(),
            b"A landscape."
        );
    }
}

#[test]
fn incremental_index_replaces_changed_extensions_and_preserves_other_layouts() {
    let (mut f, mut job, root) = export_fixture();
    let cancel = AtomicBool::new(false);
    run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    let id = job.ids[0];
    let index = root.join("annotations.jsonl");
    let original = fs::read(&index).unwrap();
    let mut old: serde_json::Value = serde_json::from_slice(&original).unwrap();
    let folder = format!("media_{id}");
    let name = format!("{folder}.png");
    fs::create_dir(root.join(&folder)).unwrap();
    fs::copy(root.join(&name), root.join(&folder).join(&name)).unwrap();
    old["image"] = format!("{folder}/{name}").into();
    let mut input = serde_json::to_vec(&old).unwrap();
    input.push(b'\n');
    old["image"] = format!("{folder}.jpg").into();
    input.extend(serde_json::to_vec(&old).unwrap());
    input.push(b'\n');
    fs::write(&index, &input).unwrap();
    let receipt = root.join(".bdm-manifests/annotations-index.json");
    fs::write(
        &receipt,
        serde_json::to_vec(&serde_json::json!({
            "schema":"bdm-annotation-index-receipt-v1",
            "sha256":format!("{:x}", Sha256::digest(&input))
        }))
        .unwrap(),
    )
    .unwrap();
    run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    let contents = fs::read_to_string(&index).unwrap();
    let paths = contents
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["image"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(paths, vec![name.clone(), format!("{folder}/{name}")]);
    let final_marker: serde_json::Value =
        serde_json::from_slice(&fs::read(receipt).unwrap()).unwrap();
    assert_eq!(
        final_marker["sha256"],
        format!("{:x}", Sha256::digest(contents.as_bytes()))
    );
}

#[test]
fn regular_and_full_text_match_for_every_training_mode() {
    use full::Text;
    let (mut f, job, root) = export_fixture();
    let media = f.repo.media_by_id(job.ids[0]).unwrap().unwrap();
    let mut rules = f.repo.tag_rules().unwrap();
    rules.categories.insert("lineart".into(), 0);
    f.repo.save_tag_rules(&rules).unwrap();
    let bundle: crate::ai::TrainingAnnotation = serde_json::from_value(serde_json::json!({
        "core_tags":["scenery"],
        "short_caption":"Short standalone.",
        "long_caption":"A standalone view of a distant valley.",
        "short_complement":"Mist gathers.",
        "long_complement":"Mist gathers low along the far slope.",
        "style_tags":["lineart"],
        "style_caption":"The contours taper.",
        "instances":[{"instance_id":"p1","bbox_1000_xyxy":[12,23,654,987],"caption":"A hiker faces the valley."}]
    })).unwrap();
    let details = crate::ai::AnnotationDetails {
        image_sha256: Some(media.sha256.clone()),
        training: Some(bundle.clone()),
        ..Default::default()
    };
    f.repo.save_annotation_details(media.id, &details).unwrap();
    for (mode, body) in [
        (Text::Short, "Short standalone."),
        (Text::Long, "A standalone view of a distant valley."),
        (Text::Core, "scenery"),
        (Text::MixedShort, "scenery. Mist gathers."),
        (
            Text::MixedLong,
            "scenery. Mist gathers low along the far slope.",
        ),
        (Text::Style, "lineart. The contours taper."),
        (
            Text::Bbox,
            "scenery. Mist gathers.\n<box>12,23,654,987</box> A hiker faces the valley.",
        ),
    ] {
        let txt = training_text(mode, &media, &rules, &bundle).unwrap();
        assert!(available_texts(&f.repo, &media, &rules)[mode as usize]);
        assert_eq!(txt, format!("@artist, character, {body}"));
        assert_eq!(
            full::overview_for(&f.repo, mode).unwrap().artists[0].eligible,
            1
        );
        let mut export = f.repo.new_workflow("export", vec![media.id]).unwrap();
        export.mode = mode.key().into();
        export.export_layout = "flat".into();
        let folder = root.join(mode.key());
        export.destination = folder.display().to_string();
        export.export_fingerprint = preview(&f.repo, &export).unwrap().fingerprint;
        run(
            &mut f.repo,
            &mut export,
            &folder,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        assert_eq!(export.accepted.len(), 1);
        assert_eq!(
            fs::read_to_string(folder.join(format!("media_{}.txt", media.id))).unwrap(),
            txt
        );
    }
}

#[test]
fn missing_training_does_not_substitute_a_caption_or_reuse_an_old_file() {
    let (mut f, mut job, root) = export_fixture();
    let file = root.join(format!("media_{}.txt", job.ids[0]));
    fs::create_dir_all(&root).unwrap();
    fs::write(&file, "Hand edited").unwrap();
    job.mode = "long".into();
    assert!(preview(&f.repo, &job).is_err());
    assert!(run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {}
    )
    .is_err());
    job.mode = "bbox".into();
    job.export_layout = "multi-resolution".into();
    assert!(preview(&f.repo, &job).is_err());
    assert!(run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {}
    )
    .is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "Hand edited");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
}

#[test]
fn audited_style_additions_require_unchanged_source_and_both_current_texts() {
    use serde_json::json;
    let (mut f, mut job, root) = export_fixture();
    let m = f.repo.media_by_id(job.ids[0]).unwrap().unwrap();
    let tags = "scenery, soft_edges";
    let caption = "A landscape. Soft contours dissolve in the mist.";
    f.repo
        .write_artifact(&m, "tags", tags, "local-normalization-v1", "needs_review")
        .unwrap();
    f.repo
        .write_artifact(&m, "caption", caption, "test", "complete")
        .unwrap();
    let session = "style-append-test";
    let path = f.directory.path().join("backups").join(session);
    fs::create_dir_all(&path).unwrap();
    let batch = json!({"session":session,"changes":[{
        "media_id":m.id,"image_sha256":m.sha256,
        "new_sha256":{"tags":report::text_hash(tags),"caption":report::text_hash(caption)},
        "tags_added":["soft_edges"],"caption_added":"Soft contours dissolve in the mist."
    }]})
    .to_string();
    fs::write(path.join("additions.json"), &batch).unwrap();
    let receipt = json!({"session":session,"changes_sha256":report::text_hash(&batch)});
    f.repo
        .connection
        .execute(
            "INSERT INTO audit_log(action,metadata) VALUES('style_annotation_append',?1)",
            [receipt.to_string()],
        )
        .unwrap();
    let notes = f.repo.style_notes().clone();
    assert!(notes.verified(m.id, "old-crop", tags, caption).is_none());
    assert!(notes
        .verified(m.id, &m.sha256, "different", caption)
        .is_none());
    assert!(notes.verified(m.id, &m.sha256, tags, "different").is_none());
    assert_eq!(
        full::overview_for(&f.repo, full::Text::Style)
            .unwrap()
            .artists[0]
            .eligible,
        1
    );
    job.mode = "style".into();
    job.export_fingerprint = preview(&f.repo, &job).unwrap().fingerprint;
    run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let txt = fs::read_to_string(root.join(format!("media_{}.txt", m.id))).unwrap();
    assert_eq!(
        txt,
        "@artist, character, soft edges. Soft contours dissolve in the mist."
    );
    fs::write(path.join("additions.json"), format!("{batch} ")).unwrap();
    let db =
        SqliteCatalog::connect_existing(&f.directory.path().join("catalog.sqlite3"), true).unwrap();
    assert!(db
        .style_notes()
        .verified(m.id, &m.sha256, tags, caption)
        .is_none());
}

#[test]
fn full_descriptions_count_only_current_text_and_preserve_identities_and_whole_boxes() {
    use full::Text;
    let (f, job, _) = export_fixture();
    let media = f.repo.media_by_id(job.ids[0]).unwrap().unwrap();
    let rules = f.repo.tag_rules().unwrap();
    // The importer already associated the source artist with this character import.
    let eligible =
        |repo: &SqliteCatalog, kind| full::overview_for(repo, kind).unwrap().artists[0].eligible;
    let text = |repo: &SqliteCatalog, kind: Text| {
        report::requested_text(repo, &media, kind.key(), &rules)
            .unwrap()
            .0
    };
    assert_eq!(eligible(&f.repo, Text::Caption), 1);
    assert_eq!(eligible(&f.repo, Text::Short), 0);
    assert!(text(&f.repo, Text::Long).is_empty());
    let mut details = crate::ai::AnnotationDetails {
        image_sha256: Some(media.sha256.clone()),
        training: Some(serde_json::from_value(serde_json::json!({
            "short_caption":"At sunset.",
            "long_caption":"A person stands in a field at sunset.",
            "instances":[
                {"instance_id":"left","bbox_1000_xyxy":[0,20,450,950],"caption":"Wearing a coat."}
            ]
        })).unwrap()),
        ..Default::default()
    };
    f.repo.save_annotation_details(media.id, &details).unwrap();
    for kind in [Text::Short, Text::Long, Text::Bbox] {
        assert_eq!(eligible(&f.repo, kind), 1);
    }
    let short = text(&f.repo, Text::Short);
    assert!(short.contains("@artist") && short.contains("character"));
    assert!(short.ends_with("At sunset."));
    assert!(text(&f.repo, Text::Long).ends_with("stands in a field at sunset."));
    assert_eq!(
        text(&f.repo, Text::Bbox),
        format!("{short}\n<box>0,20,450,950</box> Wearing a coat.")
    );
    details.training.as_mut().unwrap().instances.clear();
    f.repo.save_annotation_details(media.id, &details).unwrap();
    assert_eq!(eligible(&f.repo, Text::Bbox), 0);
    assert!(text(&f.repo, Text::Bbox).is_empty());
    details.image_sha256 = Some("0".repeat(64));
    f.repo.save_annotation_details(media.id, &details).unwrap();
    assert_eq!(eligible(&f.repo, Text::Short), 0);
    assert!(report::requested_text(&f.repo, &media, "long", &rules).is_err());
}

#[test]
fn structured_training_export_requires_current_image_and_valid_instances() {
    let (mut f, mut job, root) = export_fixture();
    let media = f.repo.media_by_id(job.ids[0]).unwrap().unwrap();
    let mut details = crate::ai::AnnotationDetails {
        training: Some(serde_json::from_value(serde_json::json!({
            "short_caption":"Two people.",
            "instances":[
                {"instance_id":"left","bbox_1000_xyxy":[0,30,450,1000],"caption":"Wearing a blue coat."},
                {"instance_id":"right","bbox_1000_xyxy":[510,0,990,920],"caption":"Wearing a white dress."}
            ]
        })).unwrap()),
        ..Default::default()
    };
    f.repo.save_annotation_details(media.id, &details).unwrap();
    assert!(preview(&f.repo, &job).is_err());
    details.image_sha256 = Some(media.sha256);
    details.training.as_mut().unwrap().instances[1].instance_id = "left".into();
    f.repo.save_annotation_details(media.id, &details).unwrap();
    assert!(preview(&f.repo, &job).is_err());
    details.training.as_mut().unwrap().instances[1].instance_id = "right".into();
    f.repo.save_annotation_details(media.id, &details).unwrap();
    run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let row: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("annotations.jsonl")).unwrap()).unwrap();
    assert_eq!(
        row["annotation_details"]["training"]["instances"][1]["instance_id"],
        "right"
    );
    assert_eq!(row["inline_bbox_caption"], "<box>0,30,450,1000</box> Wearing a blue coat.\n<box>510,0,990,920</box> Wearing a white dress.");
}

#[test]
fn a_previous_machine_txt_cannot_authorize_pending_text_or_an_unrelated_crop() {
    let (mut f, mut job, root) = export_fixture();
    let cancel = AtomicBool::new(false);
    let media = f.repo.media_by_id(job.ids[0]).unwrap().unwrap();
    run(&mut f.repo, &mut job, &root, &cancel, |_| {}).unwrap();
    let image = root.join(format!("media_{}.png", media.id));
    let original = fs::read(&image).unwrap();
    let first_index = fs::read(root.join("annotations.jsonl")).unwrap();
    job.cursor = 0;
    f.repo
        .connection
        .execute(
            "UPDATE text_artifacts SET state='needs_review' WHERE kind='caption'",
            [],
        )
        .unwrap();
    assert!(preview(&f.repo, &job).is_err());
    assert!(run(&mut f.repo, &mut job, &root, &cancel, |_| {}).is_err());
    let crop = crate::editing::native_crop_preview(
        &media,
        bdm_domain::editing::CropRect {
            x: 16,
            y: 16,
            width: 768,
            height: 768,
        },
        &cancel,
    )
    .unwrap();
    let updated = f.repo.commit_repair(media.id, &crop).unwrap();
    f.repo.set_media_keep(media.id, true).unwrap();
    f.repo
        .write_artifact(&updated, "caption", "After the crop.", "test", "complete")
        .unwrap();
    assert!(preview(&f.repo, &job).is_err());
    assert!(run(&mut f.repo, &mut job, &root, &cancel, |_| {}).is_err());
    assert_eq!(fs::read(&image).unwrap(), original);
    assert_eq!(
        fs::read(image.with_extension("txt")).unwrap(),
        b"A landscape."
    );
    assert_eq!(
        fs::read(root.join("annotations.jsonl")).unwrap(),
        first_index
    );
}

#[test]
fn offline_snapshot_real_export_pins_original_and_rejects_corruption() {
    let (mut f, mut job, root) = export_fixture();
    let id = job.ids[0];
    // A realistic f64 input is bound by the producer's annotation digest,
    // not by reparsing and reserializing annotations in the snapshot consumer.
    let provenance = r#"{"schema_version":"fixture","aesthetics":{"model":"fixture",
        "rating":{"aesthetic_score":0.9278548327875292652,"composition_score":1.7,
        "detail_score":2.6,"completion_score":3.5,"is_sketch":false,
        "is_comic":false,"watermark":false,"reason":"Synthetic test"}}}"#;
    f.repo
        .connection
        .execute(
            "INSERT INTO media_quality(media_id,provenance) VALUES(?1,?2)",
            rusqlite::params![id, provenance],
        )
        .unwrap();
    run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let store = f.directory.path().join("snapshot_store");
    fs::create_dir(&store).unwrap();
    let store_in_export = root.join("wrong_store");
    fs::create_dir(&store_in_export).unwrap();
    assert!(offline_snapshot::create(&root, &store_in_export).is_err());
    assert_eq!(fs::read_dir(&store_in_export).unwrap().count(), 0);

    let before_image = fs::read(root.join(format!("media_{id}.png"))).unwrap();
    let before_index = fs::read(root.join("annotations.jsonl")).unwrap();
    let index_entry: serde_json::Value = serde_json::from_slice(&before_index).unwrap();
    let export_receipt: serde_json::Value = serde_json::from_slice(
        &fs::read(root.join(format!(".bdm-manifests/media_{id}.json"))).unwrap(),
    )
    .unwrap();
    assert!(index_entry["annotation_sha256"].is_string());
    assert_eq!(
        index_entry["annotation_sha256"],
        export_receipt["requested_annotation_sha256"]
    );
    let first = offline_snapshot::create(&root, &store).unwrap();
    assert_eq!(first.asset_count, 1);
    let second = offline_snapshot::create(&root, &store).unwrap();
    assert_eq!(first.snapshot_sha256, second.snapshot_sha256);
    assert_eq!(fs::read_dir(store.join("snapshots")).unwrap().count(), 1);
    assert_eq!(
        fs::read(root.join(format!("media_{id}.png"))).unwrap(),
        before_image
    );
    assert_eq!(
        fs::read(root.join("annotations.jsonl")).unwrap(),
        before_index
    );

    fs::write(
        root.join(format!("media_{id}.png")),
        b"changed training image",
    )
    .unwrap();
    assert!(offline_snapshot::create(&root, &store).is_err());
    assert_eq!(fs::read_dir(store.join("snapshots")).unwrap().count(), 1);
    // Store verification has no dependency on the export, project or catalog.
    fs::remove_dir_all(&root).unwrap();
    let verified = offline_snapshot::verify(&store, first.snapshot_sha256).unwrap();
    assert_eq!(verified.asset_count, 1);

    // Even a semantics-preserving rewrite must fail on manifest bytes.
    let manifest = store
        .join("snapshots")
        .join(format!("{}.jsonl", first.snapshot_sha256));
    let original_manifest = fs::read(&manifest).unwrap();
    let mut nearly_same = original_manifest.clone();
    let boundary = nearly_same.iter().position(|&byte| byte == b'\n').unwrap();
    nearly_same.insert(boundary, b' ');
    fs::write(&manifest, &nearly_same).unwrap();
    assert!(offline_snapshot::verify(&store, first.snapshot_sha256).is_err());
    fs::write(&manifest, &original_manifest).unwrap();
    offline_snapshot::verify(&store, first.snapshot_sha256).unwrap();

    let hash = format!("{:x}", Sha256::digest(&before_image));
    let pinned_image = store.join("blobs").join(&hash[..2]).join(&hash[2..]);
    assert_eq!(fs::read(&pinned_image).unwrap(), before_image);
    fs::write(&pinned_image, b"corrupted snapshot data").unwrap();
    assert!(offline_snapshot::verify(&store, first.snapshot_sha256).is_err());
    fs::remove_file(&pinned_image).unwrap();
    assert!(offline_snapshot::verify(&store, first.snapshot_sha256).is_err());
}

#[test]
fn offline_snapshot_requires_finalized_index_and_approved_text() {
    let (mut f, mut job, root) = export_fixture();
    let id = job.ids[0];
    run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let store = f.directory.path().join("snapshot_store");
    fs::create_dir(&store).unwrap();
    let marker_path = root.join(".bdm-manifests/annotations-index.json");
    let marker = fs::read(&marker_path).unwrap();
    let mut pending: serde_json::Value = serde_json::from_slice(&marker).unwrap();
    pending["pending_sha256"] = pending["sha256"].clone();
    fs::write(&marker_path, serde_json::to_vec(&pending).unwrap()).unwrap();
    assert!(offline_snapshot::create(&root, &store).is_err());
    assert!(!store.join("snapshots").exists());

    fs::write(&marker_path, marker).unwrap();
    let pair_receipt = root.join(format!(".bdm-manifests/media_{id}.json"));
    let actual = fs::read(&pair_receipt).unwrap();
    let mut mismatched: serde_json::Value = serde_json::from_slice(&actual).unwrap();
    mismatched["requested_annotation_sha256"] = "dd".repeat(32).into();
    fs::write(&pair_receipt, serde_json::to_vec(&mismatched).unwrap()).unwrap();
    assert!(offline_snapshot::create(&root, &store).is_err());
    assert_eq!(fs::read_dir(store.join("snapshots")).unwrap().count(), 0);
    fs::write(pair_receipt, actual).unwrap();

    let text = root.join(format!("media_{id}.txt"));
    fs::write(&text, b"outside write").unwrap();
    assert!(offline_snapshot::create(&root, &store).is_err());
    assert_eq!(fs::read_dir(store.join("snapshots")).unwrap().count(), 0);
    assert_eq!(fs::read(text).unwrap(), b"outside write");
}

#[test]
fn offline_snapshot_new_caption_does_not_duplicate_shared_image() {
    let (mut f, mut job, output) = export_fixture();
    let store = f.directory.path().join("snapshot_store");
    fs::create_dir(&store).unwrap();
    let cancel = AtomicBool::new(false);
    run(&mut f.repo, &mut job, &output, &cancel, |_| {}).unwrap();
    let first = offline_snapshot::create(&output, &store).unwrap();
    let image = f.repo.media_by_id(job.ids[0]).unwrap().unwrap();
    let count_objects = || -> usize {
        fs::read_dir(store.join("blobs"))
            .unwrap()
            .map(|shard| fs::read_dir(shard.unwrap().path()).unwrap().count())
            .sum()
    };
    assert_eq!(count_objects(), 5);

    f.repo
        .write_artifact(
            &image,
            "caption",
            "A new landscape description.",
            "test",
            "complete",
        )
        .unwrap();
    // Reusing the export directory preserves existing text by design.
    // A new snapshot must not quietly adopt that older TXT.
    job.cursor = 0;
    run(&mut f.repo, &mut job, &output, &cancel, |_| {}).unwrap();
    assert!(offline_snapshot::create(&output, &store).is_err());
    assert_eq!(fs::read_dir(store.join("snapshots")).unwrap().count(), 1);
    let objects_before_revision = count_objects();
    let revised = f.directory.path().join("revised-training");
    job.destination = revised.display().to_string();
    job.cursor = 0;
    run(&mut f.repo, &mut job, &revised, &cancel, |_| {}).unwrap();
    let second = offline_snapshot::create(&revised, &store).unwrap();
    assert_ne!(first.snapshot_sha256, second.snapshot_sha256);
    // New TXT, receipt, index, and index receipt; unchanged image is reused.
    assert_eq!(count_objects(), objects_before_revision + 4);
    for snapshot in [first, second] {
        assert_eq!(
            offline_snapshot::verify(&store, snapshot.snapshot_sha256)
                .unwrap()
                .asset_count,
            1
        );
    }
}
