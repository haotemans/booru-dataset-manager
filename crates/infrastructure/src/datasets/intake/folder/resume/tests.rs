use super::*;
use crate::datasets::intake::tests::sample;
use std::process::{Command as Process, Stdio};

fn setup(source: &Path) -> PathBuf {
    let folder = source.with_file_name("需重启");
    let nested = folder.join("深层");
    fs::create_dir_all(&nested).unwrap();
    fs::copy(source, nested.join("一.png")).unwrap();
    fs::write(nested.join("一.txt"), b"first\r\n").unwrap();
    image::RgbImage::from_pixel(41, 38, image::Rgb([17, 25, 253]))
        .save(nested.join("二.png"))
        .unwrap();
    fs::write(nested.join("二.txt"), b"second\r\n").unwrap();
    folder
}

fn children(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    ["一.png", "一.txt", "二.png", "二.txt"]
        .into_iter()
        .map(|leaf| {
            let path = folder.join("深层").join(leaf);
            let contents = fs::read(&path).unwrap();
            (path, contents)
        })
        .collect()
}

#[test]
#[ignore = "crash child run only by the exact parent fixture"]
fn after_member_commit_crash_child() {
    let path = |key: &str| PathBuf::from(std::env::var_os(key).expect("synthetic child path"));
    let mut repo =
        SqliteCatalog::connect_existing_metadata(&path("BDM_RESUME_TEST_DB"), false).unwrap();
    let root = path("BDM_RESUME_TEST_LIBRARY");
    let folder = path("BDM_RESUME_TEST_SOURCE");
    let dataset = std::env::var("BDM_RESUME_TEST_DATASET")
        .unwrap()
        .parse()
        .unwrap();
    let plan = repo
        .preview_dataset_folder(&root, (dataset, 1), &folder, true, 1, false)
        .unwrap();
    let _ = repo.import_folder_with_hook(plan, || std::process::exit(73));
    panic!("did not reach durable catalog commit");
}

#[test]
fn real_process_exit_before_cursor_resumes_the_same_review_once() {
    let (f, root, source, dataset) = sample();
    let folder = setup(&source);
    let original = children(&folder);
    let db = PathBuf::from(f.repo.connection.path().unwrap());
    let legacy = rusqlite::Connection::open(&db).unwrap();
    let user_version: i64 = legacy
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert!(!receipt_table(&legacy).unwrap());
    let exe = std::env::current_exe().unwrap();
    let result = Process::new(exe)
        .args([
            "--ignored",
            "--exact",
            "datasets::intake::folder::resume::tests::after_member_commit_crash_child",
            "--nocapture",
        ])
        .env("BDM_RESUME_TEST_DB", &db)
        .env("BDM_RESUME_TEST_LIBRARY", &root)
        .env("BDM_RESUME_TEST_SOURCE", &folder)
        .env("BDM_RESUME_TEST_DATASET", dataset.to_string())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        result.status.code(),
        Some(73),
        "{:?}, {:?}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let legacy_version: i64 = legacy
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(legacy_version, user_version);
    let mut reopened = SqliteCatalog::connect_existing_metadata(&db, false).unwrap();
    let tokens = reopened.saved_folder_plans(&root, dataset).unwrap();
    assert_eq!(tokens.len(), 1);
    let token = &tokens[0];
    let detached = Plan::open(&reopened, &root, dataset, token, true).unwrap();
    let cursor: i64 = detached
        .review
        .manifest
        .query_row("SELECT completed FROM progress WHERE slot=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(cursor, 0, "process exited before the private checkpoint");
    drop(detached);
    let expected = reopened
        .inspect_saved_folder(&root, dataset, token)
        .unwrap();
    assert_eq!(
        (expected.recorded, expected.total, expected.terminal),
        (1, 2, false)
    );
    let late = folder.join("未核对.png");
    fs::write(&late, b"not part of the plan").unwrap();
    let result = reopened.resume_saved_folder(&root, dataset, token).unwrap();
    assert!(result.stopped.is_none(), "{:?}", result.stopped);
    assert_eq!(
        (
            result.completed,
            result.inserted,
            result.matching,
            result.replayed
        ),
        (2, 2, 0, 1)
    );
    assert!(
        reopened
            .inspect_saved_folder(&root, dataset, token)
            .unwrap()
            .terminal
    );
    let mut captions = std::collections::BTreeSet::new();
    for item in reopened.list_media().unwrap() {
        let c = reopened
            .dataset(
                &root,
                Command::MemberText {
                    dataset_id: dataset,
                    media_id: item.id,
                    kind: TextKind::Caption,
                },
            )
            .unwrap();
        captions.insert(c["effective_text"].as_str().unwrap().to_owned());
    }
    assert_eq!(
        captions,
        std::collections::BTreeSet::from(["first\r\n".to_owned(), "second\r\n".to_owned()])
    );
    for (path, bytes) in original {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    assert_eq!(fs::read(late).unwrap(), b"not part of the plan");
}

#[test]
fn preview_missing_resume_and_existing_matching_do_not_invent_a_prior_commit() {
    let (mut f, root, source, dataset) = sample();
    let folder = setup(&source);
    let image = folder.join("深层/一.png");
    let existing = f
        .repo
        .preview_dataset_image(&root, (dataset, 1), &image, true, 1, false)
        .unwrap();
    f.repo.import_dataset_image(existing).unwrap();
    let rev = check(&f.repo.connection, dataset, None).unwrap();
    let preview = f
        .repo
        .preview_dataset_folder(&root, (dataset, rev), &folder, true, 1, false)
        .unwrap();
    assert!(!receipt_table(&f.repo.connection).unwrap());
    assert!(f
        .repo
        .inspect_saved_folder(&root, dataset, "bdm-folder-review-missing")
        .is_err());
    assert!(!receipt_table(&f.repo.connection).unwrap());
    let result = f.repo.import_dataset_folder(preview);
    assert!(result.stopped.is_none(), "{:?}", result.stopped);
    assert_eq!(
        (
            result.completed,
            result.inserted,
            result.matching,
            result.replayed
        ),
        (2, 1, 1, 0)
    );
    assert!(image.exists());
    assert_eq!(fs::read(image.with_extension("txt")).unwrap(), b"first\r\n");
}

#[test]
fn external_revision_change_blocks_saved_copy_without_touching_remaining_files() {
    let (mut f, root, source, dataset) = sample();
    let folder = setup(&source);
    let original = children(&folder);
    let plan = f
        .repo
        .preview_dataset_folder(&root, (dataset, 1), &folder, true, 1, false)
        .unwrap();
    let result = f
        .repo
        .import_folder_with_hook(plan, || Err(IngestError::Cancelled));
    let token = result.recovery.unwrap();
    assert!(result.stopped.is_some());
    let first = f.repo.inspect_saved_folder(&root, dataset, &token).unwrap();
    assert_eq!(first.recorded, 1);
    let db = f.repo.connection.path().unwrap();
    let mut legacy = SqliteCatalog::connect_existing_metadata(Path::new(db), false).unwrap();
    let rev = check(&legacy.connection, dataset, None).unwrap();
    let selected = legacy.list_media().unwrap().pop().unwrap();
    let text = legacy
        .dataset(
            &root,
            Command::MemberText {
                dataset_id: dataset,
                media_id: selected.id,
                kind: TextKind::Caption,
            },
        )
        .unwrap();
    legacy
        .dataset(
            &root,
            Command::SetMemberText {
                dataset_id: dataset,
                media_id: selected.id,
                kind: TextKind::Caption,
                expected_revision: rev,
                expected_text_revision: text["text_revision"].as_str().unwrap().into(),
                text: TextOverride::Custom {
                    content: "manual after interruption".into(),
                },
            },
        )
        .unwrap();
    assert!(matches!(
        f.repo.inspect_saved_folder(&root, dataset, &token),
        Err(IngestError::Feedback {
            code: "folder_dataset_changed",
            ..
        })
    ));
    let result = f.repo.resume_saved_folder(&root, dataset, &token).unwrap();
    assert!(matches!(
        result.stopped,
        Some((
            _,
            IngestError::Feedback {
                code: "folder_dataset_changed",
                ..
            }
        ))
    ));
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
    for (path, bytes) in original {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}
