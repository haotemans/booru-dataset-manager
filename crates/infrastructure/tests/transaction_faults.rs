//! Process-level file safety checks. Only the provider is synthetic; all
//! imports, text mutations, recovery and exports go through public BDM APIs.
#![forbid(unsafe_code)]

use bdm_domain::{
    ingest::{SourcePost, StoredMedia},
    sources::SourceProvider,
};
use bdm_infrastructure::{catalog::SqliteCatalog, export, ingest::LocalImportSpec};
use bdm_ports::{CollectionRepository, IngestError, IngestRepository, MediaProvider};
use md5::{Digest, Md5};
use rusqlite::Connection;
use sha2::Sha256;
use std::{
    cell::Cell,
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};

const CATALOG: &str = "catalog.sqlite3";
const WORKER: &str = "BDM_FAULT_TEST_WORKER";
const READY: &str = "checkpoint";
const CAPTION: &str = "Over the lake in autumn.";
const REPLACEMENT: &str = "After the storm in spring.";

fn sandbox() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut db = SqliteCatalog::open(&dir.path().join(CATALOG)).unwrap();
    db.add_query("landscape").unwrap();
    dir
}

fn connect(dir: &Path) -> SqliteCatalog {
    SqliteCatalog::connect_existing(&dir.join(CATALOG), false).unwrap()
}

fn check_catalog(dir: &Path) {
    let conn = Connection::open(dir.join(CATALOG)).unwrap();
    let result: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(result, "ok");
    let refs: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(refs, 0);
    let pending: i64 = conn
        .query_row("SELECT count(*) FROM import_journal", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pending, 0);
}

fn source(dir: &Path, color: u8) -> LocalImportSpec {
    let path = dir.join(format!("合成 样本-{color}.png"));
    image::RgbImage::from_pixel(96, 96, image::Rgb([color, 20, 70]))
        .save(&path)
        .unwrap();
    let collection_id = connect(dir).list().unwrap()[0].id;
    LocalImportSpec {
        path,
        collection_id,
        minimum_short_side: 96,
        flatten_transparency: false,
        keep: true,
        artist: String::new(),
        character: String::new(),
        general_tags: "landscape".into(),
        rating: "g".into(),
    }
}

fn import(dir: &Path, color: u8) -> StoredMedia {
    let spec = source(dir, color);
    let bytes = fs::read(&spec.path).unwrap();
    let mut db = connect(dir);
    let result = db.import_local_file(&dir.join("图库"), &spec).unwrap();
    assert!(result.imported);
    assert_eq!(result.media.sha256, format!("{:x}", Sha256::digest(&bytes)));
    db.write_artifact(&result.media, "caption", CAPTION, "manual", "complete")
        .unwrap();
    assert_eq!(
        fs::read_to_string(result.media.path.with_extension("txt")).unwrap(),
        CAPTION
    );
    result.media
}

// No test-only hook in the production crate. The child runs only this exact
// test in the parent's private directory. A dead parent closes stdin as well.
fn child_root(test: &str) -> Option<PathBuf> {
    if env::var(WORKER).as_deref() != Ok(test) {
        return None;
    }
    let dir = env::current_dir().unwrap();
    assert_eq!(fs::read_to_string(dir.join("worker-name")).unwrap(), test);
    Some(dir)
}

fn checkpoint() -> ! {
    fs::File::create_new(READY).unwrap();
    let mut byte = [0];
    let _ = std::io::stdin().read_exact(&mut byte);
    panic!("worker unexpectedly resumed");
}

fn kill_at(dir: &Path, test: &str, reached: impl Fn() -> bool) {
    fs::write(dir.join("worker-name"), test).unwrap();
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(WORKER, test)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let limit = Instant::now() + Duration::from_secs(20);
    while !reached() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("{test}: worker exited before checkpoint ({status})");
        }
        if Instant::now() > limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{test}: checkpoint not reached");
        }
        thread::sleep(Duration::from_millis(5));
    }
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
}

struct SimulatedDownload {
    bytes: Vec<u8>,
    partial: bool,
    calls: Cell<usize>,
}
impl MediaProvider for SimulatedDownload {
    fn posts(&self, _: &str, _: Option<i64>) -> Result<Vec<SourcePost>, IngestError> {
        unreachable!("single item fixture never requests metadata")
    }
    fn download(&self, _: &SourcePost, path: &Path, _: &AtomicBool) -> Result<(), IngestError> {
        self.calls.set(self.calls.get() + 1);
        let mut file = fs::File::create_new(path).unwrap();
        if self.partial {
            file.write_all(&self.bytes[..self.bytes.len() / 2]).unwrap();
            file.sync_all().unwrap();
            checkpoint();
        }
        file.write_all(&self.bytes).unwrap();
        file.sync_all().unwrap();
        Ok(())
    }
}
fn download(dir: &Path, provider: &SimulatedDownload) -> bool {
    let mut db = connect(dir);
    let collection = db.list().unwrap()[0].id;
    let post = SourcePost {
        created_at: None,
        provider: SourceProvider::Danbooru,
        id: 52,
        md5: format!("{:x}", Md5::digest(&provider.bytes)),
        file_url: Some("https://example.invalid/synthetic.png".into()),
        file_ext: "png".into(),
        file_size: provider.bytes.len() as u64,
        image_width: 96,
        image_height: 96,
        tag_string: "landscape".into(),
        tag_string_general: "landscape".into(),
        tag_string_artist: String::new(),
        tag_string_character: String::new(),
        tag_string_copyright: String::new(),
        tag_string_meta: String::new(),
        rating: "g".into(),
        is_deleted: false,
    };
    db.import(
        &post,
        &dir.join("download"),
        collection,
        96,
        &AtomicBool::new(false),
        provider,
    )
    .unwrap()
}

#[test]
fn killed_download_never_adopts_partial_bytes() {
    const NAME: &str = "killed_download_never_adopts_partial_bytes";
    if let Some(dir) = child_root(NAME) {
        download(
            &dir,
            &SimulatedDownload {
                bytes: fs::read(dir.join("input.png")).unwrap(),
                partial: true,
                calls: Cell::new(0),
            },
        );
        panic!("partial download returned");
    }
    let temp = sandbox();
    let dir = temp.path();
    let spec = source(dir, 9);
    let bytes = fs::read(&spec.path).unwrap();
    fs::write(dir.join("input.png"), &bytes).unwrap();
    kill_at(dir, NAME, || dir.join(READY).exists());
    let staged = fs::read_dir(dir.join("download"))
        .unwrap()
        .map(|it| it.unwrap().path().join("original.png"))
        .find(|file| file.is_file())
        .expect("staged partial image");
    assert_eq!(fs::read(&staged).unwrap(), &bytes[..bytes.len() / 2]);
    let user_file = staged.with_extension("unrelated.txt");
    fs::write(&user_file, "unclaimed user material").unwrap();
    let mut db = SqliteCatalog::open(&dir.join(CATALOG)).unwrap();
    db.recover_imports().unwrap();
    assert!(db.list_media().unwrap().is_empty());
    assert_eq!(
        fs::read_dir(dir.join("download/originals"))
            .unwrap()
            .count(),
        0
    );
    let provider = SimulatedDownload {
        bytes,
        partial: false,
        calls: Cell::new(0),
    };
    assert!(download(dir, &provider));
    assert!(!download(dir, &provider));
    assert_eq!(provider.calls.get(), 1);
    let rows = db.list_media().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(fs::read(&rows[0].path).unwrap(), provider.bytes);
    assert_eq!(
        fs::read_to_string(user_file).unwrap(),
        "unclaimed user material"
    );
    check_catalog(dir);
}

#[test]
fn killed_caption_writer_preserves_previous_text_and_releases_lock() {
    const NAME: &str = "killed_caption_writer_preserves_previous_text_and_releases_lock";
    if let Some(dir) = child_root(NAME) {
        let mut db = connect(&dir);
        let media = db.list_media().unwrap().remove(0);
        let result = db.write_artifact(&media, "caption", REPLACEMENT, "manual", "complete");
        panic!("commit not interrupted: {result:?}");
    }
    let temp = sandbox();
    let dir = temp.path();
    let media = import(dir, 12);
    let folder = media.path.parent().unwrap();
    // Force rollback-journal mode for this private fixture only. An active
    // reader lets BEGIN IMMEDIATE stage the new TXT, but blocks COMMIT.
    let reader = Connection::open(dir.join(CATALOG)).unwrap();
    let mode: String = reader
        .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "delete");
    reader
        .execute_batch("BEGIN; SELECT * FROM text_artifacts;")
        .unwrap();
    kill_at(dir, NAME, || {
        fs::read_dir(folder)
            .unwrap()
            .flatten()
            .any(|item| fs::read(item.path()).is_ok_and(|data| data == REPLACEMENT.as_bytes()))
    });
    drop(reader);
    let mut db = SqliteCatalog::open(&dir.join(CATALOG)).unwrap();
    let file = media.path.with_extension("txt");
    assert_eq!(fs::read_to_string(&file).unwrap(), CAPTION);
    let saved = db
        .list_artifacts()
        .unwrap()
        .into_iter()
        .filter(|a| a.media_id == media.id && a.kind == "caption")
        .map(|a| a.content)
        .collect::<Vec<_>>();
    assert_eq!(saved, [CAPTION]);
    db.materialize_artifacts().unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), CAPTION);
    db.write_artifact(&media, "caption", REPLACEMENT, "manual", "complete")
        .unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), REPLACEMENT);
    assert_eq!(
        format!("{:x}", Sha256::digest(fs::read(&media.path).unwrap())),
        media.sha256
    );
    check_catalog(dir);
}

#[test]
fn killed_export_resumes_from_durable_pair_and_keeps_originals_independent() {
    const NAME: &str = "killed_export_resumes_from_durable_pair_and_keeps_originals_independent";
    if let Some(dir) = child_root(NAME) {
        let mut db = connect(&dir);
        let mut task = db.list_workflows().unwrap().remove(0);
        export::run(
            &mut db,
            &mut task,
            &dir.join("out"),
            &AtomicBool::new(false),
            |progress| {
                if progress.cursor == 1 && progress.accepted.len() == 1 {
                    checkpoint()
                }
            },
        )
        .unwrap();
        panic!("missed first-pair checkpoint");
    }
    let temp = sandbox();
    let dir = temp.path();
    let out = dir.join("out");
    let a = import(dir, 20);
    let b = import(dir, 40);
    let mut db = connect(dir);
    let mut task = db.new_workflow("export", vec![a.id, b.id]).unwrap();
    task.mode = "caption".into();
    task.export_layout = "flat".into();
    task.destination = out.to_str().unwrap().to_owned();
    db.save_workflow(&task).unwrap();
    drop(db);
    kill_at(dir, NAME, || dir.join(READY).exists());
    let mut db = SqliteCatalog::open(&dir.join(CATALOG)).unwrap();
    db.recover_workflows().unwrap();
    let mut resumed = db.list_workflows().unwrap().remove(0);
    assert_eq!(resumed.id, task.id);
    assert_eq!(resumed.state, "interrupted");
    assert_eq!(resumed.cursor, 1);
    assert_eq!(resumed.accepted.iter().copied().collect::<Vec<_>>(), [a.id]);
    let report = out.join(format!("bdm-export-{}.json", task.id));
    assert!(!report.exists());
    assert_eq!(
        fs::read(out.join(format!("media_{}.png", a.id))).unwrap(),
        fs::read(&a.path).unwrap()
    );
    assert!(!out.join(format!("media_{}.png", b.id)).exists());
    export::run(&mut db, &mut resumed, &out, &AtomicBool::new(false), |_| {}).unwrap();
    assert_eq!(resumed.state, "completed");
    assert_eq!(resumed.cursor, 2);
    assert_eq!(resumed.accepted.len(), 2);
    let report: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
    assert_eq!(report["items"].as_array().unwrap().len(), 2);
    for item in [&a, &b] {
        let image = out.join(format!("media_{}.png", item.id));
        let text = image.with_extension("txt");
        assert_eq!(fs::read(&image).unwrap(), fs::read(&item.path).unwrap());
        assert_eq!(fs::read_to_string(&text).unwrap(), CAPTION);
        fs::write(image, b"training copy edited").unwrap();
        fs::write(text, b"training caption edited").unwrap();
        assert_eq!(
            format!("{:x}", Sha256::digest(fs::read(&item.path).unwrap())),
            item.sha256
        );
        assert_eq!(
            fs::read_to_string(item.path.with_extension("txt")).unwrap(),
            CAPTION
        );
    }
    check_catalog(dir);
}

#[test]
fn occupied_import_destination_cannot_overwrite_existing_hard_link() {
    let temp = sandbox();
    let dir = temp.path();
    let spec = source(dir, 73);
    let original = fs::read(&spec.path).unwrap();
    let md5 = format!("{:x}", Md5::digest(&original));
    let target = dir.join("图库/originals").join(md5);
    fs::create_dir_all(&target).unwrap();
    let owner = dir.join("other.png");
    fs::write(&owner, b"separate original").unwrap();
    fs::hard_link(&owner, target.join("original.png")).unwrap();
    fs::write(target.join("original.txt"), b"independent caption").unwrap();
    let mut db = connect(dir);
    assert!(db.import_local_file(&dir.join("图库"), &spec).is_err());
    db.recover_imports().unwrap();
    assert!(db.list_media().unwrap().is_empty());
    assert_eq!(fs::read(owner).unwrap(), b"separate original");
    assert_eq!(
        fs::read(target.join("original.png")).unwrap(),
        b"separate original"
    );
    assert_eq!(
        fs::read(target.join("original.txt")).unwrap(),
        b"independent caption"
    );
    assert_eq!(fs::read(spec.path).unwrap(), original);
    check_catalog(dir);
}
