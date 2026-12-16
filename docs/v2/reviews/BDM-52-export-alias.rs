// Append to an isolated copy of transaction_faults.rs only. The exporter
// must reject or safely detach an aliased destination, never silently reuse it.
#[test]
fn preexisting_image_link_is_not_a_safe_training_output() {
    verify_export_alias("png");
}

#[test]
fn preexisting_caption_link_is_not_a_safe_training_output() {
    verify_export_alias("txt");
}

fn verify_export_alias(extension: &str) {
    let temp = sandbox();
    let dir = temp.path();
    let out = dir.join("out");
    fs::create_dir(&out).unwrap();
    let media = import(dir, 13);
    let original = media.path.with_extension(extension);
    let dest = out.join(format!("media_{}.{extension}", media.id));
    let before = fs::read(&original).unwrap();
    fs::hard_link(&original, &dest).unwrap();
    let mut db = connect(dir);
    let mut task = db.new_workflow("export", vec![media.id]).unwrap();
    task.mode = "caption".into();
    task.export_layout = "flat".into();
    let result = export::run(&mut db, &mut task, &out, &AtomicBool::new(false), |_| {});
    assert_eq!(fs::read(&original).unwrap(), before);
    if result.is_ok() {
        assert_eq!(task.state, "completed");
        fs::write(&dest, b"synthetic training edit").unwrap();
        assert!(
            fs::read(&original).unwrap() == before,
            "accepted aliased {extension} output mutated managed original"
        );
    } else {
        assert_eq!(task.state, "failed");
        assert!(!out.join(format!("bdm-export-{}.json", task.id)).exists());
    }
    check_catalog(dir);
}

#[test]
fn missing_checkpoint_image_cannot_be_reported_as_complete() {
    verify_resumed_export(false);
}

#[test]
fn replaced_checkpoint_image_cannot_be_reported_as_complete() {
    verify_resumed_export(true);
}

fn verify_resumed_export(replace: bool) {
    let temp = sandbox();
    let dir = temp.path();
    let out = dir.join("out");
    let a = import(dir, 3);
    let b = import(dir, 19);
    let mut db = connect(dir);
    let mut task = db.new_workflow("export", vec![a.id, b.id]).unwrap();
    task.mode = "caption".into();
    task.export_layout = "flat".into();
    task.destination = out.to_str().unwrap().to_owned();
    let cancel = AtomicBool::new(false);
    export::run(&mut db, &mut task, &out, &cancel, |job| {
        if job.cursor == 1 {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    })
    .unwrap();
    assert_eq!(task.state, "paused");
    assert_eq!(task.cursor, 1);
    drop(db);
    let first = out.join(format!("media_{}.png", a.id));
    let other = fs::read(&b.path).unwrap();
    if replace {
        fs::write(&first, &other).unwrap();
    } else {
        fs::remove_file(&first).unwrap();
    }
    let mut db = connect(dir);
    let mut resumed = db.list_workflows().unwrap().remove(0);
    let result = export::run(&mut db, &mut resumed, &out, &AtomicBool::new(false), |_| {});
    if replace {
        assert_eq!(
            fs::read(&first).unwrap(),
            other,
            "foreign image overwritten"
        );
    }
    for item in [&a, &b] {
        assert_eq!(
            format!("{:x}", Sha256::digest(fs::read(&item.path).unwrap())),
            item.sha256
        );
    }
    if result.is_ok() {
        assert_eq!(
            fs::read(&first).ok(),
            Some(fs::read(&a.path).unwrap()),
            "missing/changed first image was accepted as a completed pair"
        );
    } else {
        assert_ne!(resumed.state, "completed");
        assert!(!out.join(format!("bdm-export-{}.json", task.id)).exists());
    }
    check_catalog(dir);
}
