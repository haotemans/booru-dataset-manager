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
                    bytes,
                    "Generated text",
                    &manifest,
                )
            } else {
                write_managed_pair(
                    root,
                    "media_1",
                    "media_1.png",
                    bytes,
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
        &old,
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
        &new,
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
            &old,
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
            &new,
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
            &old,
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
            write_flat_pair(root, "media_1", "media_1.png", &new, "New TXT", &next),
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
