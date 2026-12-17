//! Linux opt-in integration checks on *two* writable filesystems.
//! BDM_TEST_INTAKE_SOURCE and BDM_TEST_INTAKE_TARGET must name directories
//! on different devices. Inputs and catalog are always private tempdirs.
//! Supply a temporary writable HOME for the production volume ledger.
#![cfg(target_os = "linux")]
#![forbid(unsafe_code)]

use bdm_infrastructure::{
    catalog::SqliteCatalog,
    datasets::{Command, Metadata, TextKind},
};
use bdm_ports::IngestError;
use md5::{Digest, Md5};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    env, fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const CAPTION: &[u8] = "原始训练文本 A\r\n".as_bytes();
const VARIANT: &[u8] = "同一像素，独立说明 B".as_bytes();

struct Fixture {
    source: tempfile::TempDir,
    target: tempfile::TempDir,
}

fn make_temp(var: &str) -> tempfile::TempDir {
    let root = PathBuf::from(env::var_os(var).unwrap_or_else(|| panic!("set {var}")));
    tempfile::Builder::new()
        .prefix("bdm-intake-test-")
        .tempdir_in(root.canonicalize().unwrap())
        .unwrap()
}

fn writable_home() {
    let home = PathBuf::from(env::var_os("BDM_TEST_INTAKE_HOME").expect("set isolated HOME"));
    assert_eq!(home, PathBuf::from(env::var_os("HOME").expect("set HOME")));
    assert!(home.is_absolute() && home.is_dir());
}

impl Fixture {
    fn new() -> Self {
        writable_home();
        let f = Self {
            source: make_temp("BDM_TEST_INTAKE_SOURCE"),
            target: make_temp("BDM_TEST_INTAKE_TARGET"),
        };
        let src = f.source.path().metadata().unwrap().dev();
        let dst = f.target.path().metadata().unwrap().dev();
        assert_ne!(src, dst, "fixture requires distinct devices");
        let probe = f.source.path().join("probe");
        let dst_probe = f.target.path().join("probe");
        fs::write(&probe, "private EXDEV fixture").unwrap();
        let err = fs::rename(&probe, &dst_probe).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(18), "expected Linux EXDEV");
        assert!(probe.is_file() && !dst_probe.exists());
        println!("source_dev={src}, target_dev={dst}, rename=EXDEV");
        fs::remove_file(probe).unwrap();
        fs::create_dir(f.library()).unwrap();
        f
    }

    fn catalog(&self) -> PathBuf {
        self.target.path().join("catalog.sqlite3")
    }

    fn library(&self) -> PathBuf {
        self.target.path().join("图库")
    }

    fn open(&self) -> SqliteCatalog {
        SqliteCatalog::open(&self.catalog()).unwrap()
    }

    fn reopen(&self) -> SqliteCatalog {
        SqliteCatalog::connect_existing(&self.catalog(), false).unwrap()
    }

    fn db(&self) -> Connection {
        Connection::open_with_flags(self.catalog(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn sql(&self, statement: &str) -> i64 {
        self.db()
            .query_row(statement, [], |row| row.get(0))
            .unwrap()
    }

    /// Fault injection only against own temp database, never necessary for production.
    fn fault(&self, sql: &str) {
        Connection::open(self.catalog())
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    fn check_db(&self) {
        let db = self.db();
        let check: String = db
            .query_row("PRAGMA quick_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(check, "ok");
        assert_eq!(self.sql("SELECT count(*) FROM pragma_foreign_key_check"), 0);
    }

    fn image(&self, file: &str, caption: &[u8]) -> Input {
        let image = self.source.path().join(file);
        image::RgbImage::from_pixel(33, 37, image::Rgb([40, 50, 60]))
            .save(&image)
            .unwrap();
        let txt = image.with_extension("txt");
        fs::write(&txt, caption).unwrap();
        Input { image, txt }
    }
}

struct Input {
    image: PathBuf,
    txt: PathBuf,
}

fn read(path: &Path) -> (u64, Vec<u8>) {
    (path.metadata().unwrap().ino(), fs::read(path).unwrap())
}

impl Input {
    fn snapshot(&self) -> [(u64, Vec<u8>); 2] {
        [read(&self.image), read(&self.txt)]
    }
}

fn replace(path: &Path, bytes: &[u8]) {
    let parent = path.parent().unwrap();
    let replacement = parent.join("replacement.part");
    fs::write(&replacement, bytes).unwrap();
    fs::rename(replacement, path).unwrap();
}

fn create(db: &mut SqliteCatalog, lib: &Path, name: &str) -> i64 {
    db.dataset(
        lib,
        Command::Create {
            metadata: Metadata {
                name: name.into(),
                description: String::new(),
                trigger_word: String::new(),
            },
        },
    )
    .unwrap()["dataset_id"]
        .as_i64()
        .unwrap()
}

fn get_set(db: &mut SqliteCatalog, lib: &Path, dataset_id: i64) -> Value {
    db.dataset(
        lib,
        Command::Get {
            dataset_id,
            after_media_id: 0,
            expected_revision: None,
        },
    )
    .unwrap()
}

fn caption(db: &mut SqliteCatalog, lib: &Path, dataset_id: i64, media_id: i64) -> Value {
    db.dataset(
        lib,
        Command::MemberText {
            dataset_id,
            media_id,
            kind: TextKind::Caption,
        },
    )
    .unwrap()
}

#[test]
#[ignore = "requires named source/target roots on distinct writable Linux devices and isolated HOME"]
fn cross_volume_copy_retains_pairs_rejects_changed_review_and_keeps_captions_independent() {
    let f = Fixture::new();
    let mut db = f.open();
    let lib = f.library();
    let a = create(&mut db, &lib, "角色");
    let b = create(&mut db, &lib, "画师");
    let input = f.image("原 图.png", CAPTION);
    let duplicate = f.image("同样的图.png", VARIANT);

    let before = input.snapshot();
    let preview = db
        .preview_dataset_image(&lib, (a, 1), &input.image, true, 1, false)
        .unwrap();
    assert_eq!(preview.caption(), Some(str::from_utf8(CAPTION).unwrap()));
    drop(preview); // user cancelled the review, not an in-flight write
    assert!(fs::read_dir(&lib).unwrap().next().is_none());
    assert_eq!(f.sql("SELECT count(*) FROM media"), 0);
    assert_eq!(input.snapshot(), before);

    for (path, change) in [(&input.image, &b"invalid-image"[..]), (&input.txt, VARIANT)] {
        let preview = db
            .preview_dataset_image(&lib, (a, 1), &input.image, true, 1, false)
            .unwrap();
        let old = read(path);
        replace(path, change);
        let new = read(path);
        assert_ne!(old.0, new.0, "real inode replacement required");
        assert!(db.import_dataset_image(preview).is_err());
        assert_eq!(read(path), new);
        assert_eq!(get_set(&mut db, &lib, a)["media_ids"], json!([]));
        assert!(fs::read_dir(&lib).unwrap().next().is_none());
        replace(path, &old.1);
    }
    let final_sources = [input.snapshot(), duplicate.snapshot()];
    assert_eq!(final_sources[0][0].1, final_sources[1][0].1);
    assert_ne!(final_sources[0][1].1, final_sources[1][1].1);
    let preview = db
        .preview_dataset_image(&lib, (a, 1), &input.image, true, 1, false)
        .unwrap();
    let id = db.import_dataset_image(preview).unwrap();
    let other = db
        .preview_dataset_image(&lib, (b, 1), &duplicate.image, true, 1, false)
        .unwrap();
    assert_eq!(other.duplicate(), Some(id));
    assert_eq!(db.import_dataset_image(other).unwrap(), id);
    drop(db);

    let mut db = f.reopen();
    let first = caption(&mut db, &lib, a, id);
    let second = caption(&mut db, &lib, b, id);
    assert_eq!(first["effective_text"], str::from_utf8(CAPTION).unwrap());
    assert_eq!(second["effective_text"], str::from_utf8(VARIANT).unwrap());
    let conflict = db
        .preview_dataset_image(
            &lib,
            (a, first["revision"].as_i64().unwrap()),
            &duplicate.image,
            true,
            1,
            false,
        )
        .unwrap();
    assert!(matches!(
        db.import_dataset_image(conflict),
        Err(IngestError::Feedback {
            code: "local_caption_conflict",
            ..
        })
    ));
    assert_eq!(caption(&mut db, &lib, a, id), first);
    assert_eq!(caption(&mut db, &lib, b, id), second);
    assert_eq!([input.snapshot(), duplicate.snapshot()], final_sources);
    let media = db.media_by_id(id).unwrap().unwrap();
    assert_eq!(f.sql("SELECT count(*) FROM media"), 1);
    assert_eq!(f.sql("SELECT count(*) FROM virtual_dataset_members"), 2);
    assert_eq!(fs::read_dir(lib.join("originals")).unwrap().count(), 1);
    assert_eq!(fs::read(&media.path).unwrap(), final_sources[0][0].1);
    assert_eq!(
        media.sha256,
        format!("{:x}", Sha256::digest(&final_sources[0][0].1))
    );
    assert!(
        fs::read(media.path.with_extension("txt"))
            .unwrap()
            .is_empty()
    );
    f.check_db();
}

#[test]
#[ignore = "requires named source/target roots on distinct writable Linux devices and isolated HOME"]
fn two_volume_copy_reopens_between_publication_and_membership_without_losing_sources() {
    let f = Fixture::new();
    let mut db = f.open();
    let lib = f.library();
    let id = create(&mut db, &lib, "可重试集");
    let input = f.image("发布故障.png", CAPTION);
    let before = input.snapshot();
    let stored = lib
        .join("originals")
        .join(format!("{:x}", Md5::digest(&before[0].1)))
        .join("original.png");

    // Deterministic failure after verified publication, before media DB commit.
    f.fault("CREATE TRIGGER qa_block_media BEFORE INSERT ON media BEGIN SELECT RAISE(ABORT,'QA synthetic media commit failure'); END;");
    let preview = db
        .preview_dataset_image(&lib, (id, 1), &input.image, true, 1, false)
        .unwrap();
    assert!(db.import_dataset_image(preview).is_err());
    assert_eq!(fs::read(&stored).unwrap(), before[0].1);
    assert_eq!(f.sql("SELECT count(*) FROM media"), 0);
    assert_eq!(f.sql("SELECT count(*) FROM import_journal"), 1);
    assert_eq!(get_set(&mut db, &lib, id)["media_ids"], json!([]));
    assert_eq!(input.snapshot(), before);

    // Recover the published bytes, then fault only the member + Caption transaction.
    f.fault("DROP TRIGGER qa_block_media; CREATE TRIGGER qa_block_caption BEFORE INSERT ON virtual_dataset_changes WHEN NEW.action='set_member_text' BEGIN SELECT RAISE(ABORT,'QA synthetic membership commit failure'); END;");
    drop(db);
    let mut db = f.reopen();
    db.recover_imports().unwrap();
    assert_eq!(f.sql("SELECT count(*) FROM import_journal"), 0);
    assert_eq!(f.sql("SELECT count(*) FROM media"), 1);
    let media = read(&stored);
    let preview = db
        .preview_dataset_image(&lib, (id, 1), &input.image, true, 1, false)
        .unwrap();
    assert!(db.import_dataset_image(preview).is_err());
    assert_eq!(get_set(&mut db, &lib, id)["media_ids"], json!([]));
    assert_eq!(input.snapshot(), before);
    assert_eq!(read(&stored), media);

    // Reopen and retry. No duplicate image, no invisible partial membership/Caption.
    f.fault("DROP TRIGGER qa_block_caption;");
    drop(db);
    let mut db = f.reopen();
    let preview = db
        .preview_dataset_image(&lib, (id, 1), &input.image, true, 1, false)
        .unwrap();
    let media_id = db.import_dataset_image(preview).unwrap();
    assert_eq!(get_set(&mut db, &lib, id)["media_ids"], json!([media_id]));
    assert_eq!(
        caption(&mut db, &lib, id, media_id)["effective_text"],
        str::from_utf8(CAPTION).unwrap()
    );
    assert_eq!(f.sql("SELECT count(*) FROM media"), 1);
    assert_eq!(f.sql("SELECT count(*) FROM virtual_dataset_members"), 1);
    assert_eq!(read(&stored), media);
    assert_eq!(input.snapshot(), before);
    f.check_db();
}

fn holds(root: &Path) -> usize {
    fs::read_dir(root)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".bdm-intake-")
        })
        .count()
}

fn confirm_hold(
    f: &Fixture,
    input: &Input,
    hold: &Path,
    before: &[(u64, Vec<u8>); 2],
    dataset_id: i64,
    media_id: i64,
) {
    assert_eq!(hold.parent(), Some(f.source.path()));
    assert_eq!(
        hold.metadata().unwrap().dev(),
        f.source.path().metadata().unwrap().dev()
    );
    assert_eq!(hold.metadata().unwrap().mode() & 0o777, 0o700);
    let intent: Value =
        serde_json::from_slice(&fs::read(hold.join("intent.json")).unwrap()).unwrap();
    assert_eq!(intent["version"], 1);
    assert_eq!(intent["dataset_id"], dataset_id);
    assert_eq!(intent["media_id"], media_id);
    let items = intent["inputs"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for ((entry, source), ((inode, bytes), slot)) in items
        .iter()
        .zip([&input.image, &input.txt])
        .zip(before.iter().zip(["source-image", "source-caption"]))
    {
        assert_eq!(entry["name"], source.file_name().unwrap().to_str().unwrap());
        assert_eq!(entry["slot"], slot);
        assert_eq!(entry["id"]["device"], hold.metadata().unwrap().dev());
        assert_eq!(entry["id"]["inode"], *inode);
        assert_eq!(entry["len"], bytes.len());
        assert_eq!(entry["sha256"], format!("{:x}", Sha256::digest(bytes)));
        assert_eq!(read(&hold.join(slot)), (*inode, bytes.clone()));
        assert!(!source.exists());
    }
}

#[test]
#[ignore = "requires named source/target roots on distinct writable Linux devices and isolated HOME"]
fn two_volume_confirmed_handoff_preserves_identity_and_different_caption_provenance() {
    use bdm_infrastructure::datasets::intake::MoveState;
    let f = Fixture::new();
    let lib = f.library();
    let mut db = f.open();
    let a = create(&mut db, &lib, "角色源");
    let b = create(&mut db, &lib, "画师源");
    let input = f.image("确认才移动.png", CAPTION);
    let duplicate = f.image("同图不同文.png", VARIANT);

    let cancelled = db
        .preview_dataset_move(&lib, (a, 1), &input.image, true, 1)
        .unwrap();
    let before = input.snapshot();
    drop(cancelled);
    assert_eq!(input.snapshot(), before);
    assert_eq!(holds(f.source.path()), 0);
    assert_eq!(f.sql("SELECT count(*) FROM media"), 0);
    for path in [&input.image, &input.txt] {
        let review = db
            .preview_dataset_move(&lib, (a, 1), &input.image, true, 1)
            .unwrap();
        let (inode, bytes) = read(path);
        replace(path, &bytes);
        let replacement = read(path);
        assert_eq!(replacement.1, bytes);
        assert_ne!(replacement.0, inode);
        assert!(
            db.move_dataset_image(review).is_err(),
            "equal contents must not authorize a replacement"
        );
        assert_eq!(read(path), replacement);
        assert_eq!(holds(f.source.path()), 0);
        assert_eq!(f.sql("SELECT count(*) FROM media"), 0);
        assert_eq!(get_set(&mut db, &lib, a)["media_ids"], json!([]));
    }

    let before = [input.snapshot(), duplicate.snapshot()];
    let review = db
        .preview_dataset_move(&lib, (a, 1), &input.image, true, 1)
        .unwrap();
    let result_a = db.move_dataset_image(review).unwrap();
    assert_eq!(result_a.state, MoveState::Quarantined);
    let media = result_a.media_id;
    let first = caption(&mut db, &lib, a, media);
    let stale_scope = db
        .preview_dataset_move(
            &lib,
            (a, first["revision"].as_i64().unwrap()),
            &duplicate.image,
            true,
            1,
        )
        .unwrap();
    assert!(matches!(
        db.move_dataset_image(stale_scope),
        Err(IngestError::Feedback {
            code: "local_caption_conflict",
            ..
        })
    ));
    assert_eq!(holds(f.source.path()), 1);
    assert_eq!(duplicate.snapshot(), before[1]);
    let review = db
        .preview_dataset_move(&lib, (b, 1), &duplicate.image, true, 1)
        .unwrap();
    let result_b = db.move_dataset_image(review).unwrap();
    assert_eq!(result_b.state, MoveState::Quarantined);
    assert_eq!(result_b.media_id, media);
    drop(db);

    let mut db = f.reopen();
    assert_eq!(holds(f.source.path()), 2);
    confirm_hold(&f, &input, &result_a.recovery_dir, &before[0], a, media);
    confirm_hold(&f, &duplicate, &result_b.recovery_dir, &before[1], b, media);
    let managed = db.media_by_id(media).unwrap().unwrap();
    assert_eq!(
        managed.path.metadata().unwrap().dev(),
        f.target.path().metadata().unwrap().dev()
    );
    assert_eq!(fs::read(managed.path).unwrap(), before[0][0].1);
    let reloaded = caption(&mut db, &lib, a, media);
    // "seq" is the global change feed head; set B can advance it without
    // altering set A's own revision, caption, or caption revision.
    assert!(reloaded["seq"].as_i64().unwrap() > first["seq"].as_i64().unwrap());
    for field in ["effective_text", "mode", "revision", "text_revision"] {
        assert_eq!(reloaded[field], first[field], "set A changed {field}");
    }
    assert_eq!(first["effective_text"], str::from_utf8(CAPTION).unwrap());
    assert_eq!(
        caption(&mut db, &lib, b, media)["effective_text"],
        str::from_utf8(VARIANT).unwrap()
    );
    assert_eq!(f.sql("SELECT count(*) FROM media"), 1);
    assert_eq!(fs::read_dir(lib.join("originals")).unwrap().count(), 1);
    f.check_db();
}

#[test]
#[ignore = "requires named source/target roots on distinct writable Linux devices and isolated HOME"]
fn two_volume_handoff_does_not_rename_sources_until_both_transactions_commit() {
    use bdm_infrastructure::datasets::intake::MoveState;
    let f = Fixture::new();
    let lib = f.library();
    let mut db = f.open();
    let id = create(&mut db, &lib, "故障注入");
    let input = f.image("等待事务.png", CAPTION);
    let before = input.snapshot();
    f.fault("CREATE TRIGGER qa_block_media BEFORE INSERT ON media BEGIN SELECT RAISE(ABORT,'QA synthetic media commit failure'); END;");
    let preview = db
        .preview_dataset_move(&lib, (id, 1), &input.image, true, 1)
        .unwrap();
    assert!(db.move_dataset_image(preview).is_err());
    assert_eq!(input.snapshot(), before);
    assert_eq!(holds(f.source.path()), 0);
    assert_eq!(f.sql("SELECT count(*) FROM media"), 0);
    assert_eq!(f.sql("SELECT count(*) FROM import_journal"), 1);
    f.fault("DROP TRIGGER qa_block_media; CREATE TRIGGER qa_block_caption BEFORE INSERT ON virtual_dataset_changes WHEN NEW.action='set_member_text' BEGIN SELECT RAISE(ABORT,'QA synthetic membership commit failure'); END;");
    drop(db);

    let mut db = f.reopen();
    db.recover_imports().unwrap();
    assert_eq!(f.sql("SELECT count(*) FROM media"), 1);
    assert_eq!(f.sql("SELECT count(*) FROM import_journal"), 0);
    let preview = db
        .preview_dataset_move(&lib, (id, 1), &input.image, true, 1)
        .unwrap();
    assert!(db.move_dataset_image(preview).is_err());
    assert_eq!(input.snapshot(), before);
    assert_eq!(holds(f.source.path()), 0);
    assert_eq!(get_set(&mut db, &lib, id)["media_ids"], json!([]));
    f.fault("DROP TRIGGER qa_block_caption;");
    drop(db);

    let mut db = f.reopen();
    let preview = db
        .preview_dataset_move(&lib, (id, 1), &input.image, true, 1)
        .unwrap();
    let receipt = db.move_dataset_image(preview).unwrap();
    assert_eq!(receipt.state, MoveState::Quarantined);
    assert_eq!(f.sql("SELECT count(*) FROM media"), 1);
    assert_eq!(f.sql("SELECT count(*) FROM virtual_dataset_members"), 1);
    assert_eq!(
        caption(&mut db, &lib, id, receipt.media_id)["effective_text"],
        str::from_utf8(CAPTION).unwrap()
    );
    confirm_hold(
        &f,
        &input,
        &receipt.recovery_dir,
        &before,
        id,
        receipt.media_id,
    );
    f.check_db();
}
