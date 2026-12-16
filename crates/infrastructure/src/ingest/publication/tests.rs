use super::*;
use crate::{
    ingest::LocalImportSpec,
    workflow_tests::{fixture, Fixture},
};
use bdm_ports::{CollectionRepository, IngestRepository};
use std::{cell::Cell, path::PathBuf, sync::atomic::AtomicBool};

thread_local! {
    static EXIT_AT: Cell<&'static str> = const { Cell::new("") };
}

pub(super) fn interrupt_at(step: &str) {
    if EXIT_AT.get() == step {
        // Child process only; skip all destructors including the open SQL
        // transaction. Its parent owns and removes the isolated fixture.
        std::process::exit(91);
    }
}

fn pending(repo: &SqliteCatalog) -> String {
    repo.connection
        .query_row("SELECT metadata FROM import_journal", [], |r| r.get(0))
        .unwrap()
}

fn staged(root: &Path, token: &str) -> PathBuf {
    let Journal::PublishV1 { staging, .. } = serde_json::from_str(token).unwrap();
    root.join(staging)
}

#[test]
fn process_exit_at_each_publication_boundary_recovers_exactly_once() {
    const CHILD: &str = "BDM_TEST_PUBLICATION_BOUNDARY";
    if let Ok(step) = std::env::var(CHILD) {
        let root = std::env::current_dir().unwrap();
        let source = root.join("输入.png");
        let mut catalog =
            SqliteCatalog::connect_existing(&root.join("catalog.sqlite3"), false).unwrap();
        EXIT_AT.set(match step.as_str() {
            "claimed" => "claimed",
            "promoted" => "promoted",
            _ => panic!("unexpected step"),
        });
        let spec = LocalImportSpec {
            path: source,
            collection_id: 1,
            minimum_short_side: 1,
            flatten_transparency: false,
            keep: true,
            artist: "illustrator".into(),
            character: "character".into(),
            general_tags: "test".into(),
            rating: "g".into(),
        };
        catalog
            .import_local_file(&root.join("图库"), &spec)
            .unwrap();
        panic!("missed fault point");
    }
    for step in ["claimed", "promoted"] {
        let f = fixture();
        let directory = f.directory.path();
        let root = directory.join("图库");
        let source = directory.join("输入.png");
        fs::write(&source, &f.provider.bytes).unwrap();
        drop(f.repo);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ingest::publication::tests::process_exit_at_each_publication_boundary_recovers_exactly_once"])
            .current_dir(directory)
            .env(CHILD, step)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(91));
        let mut repo = SqliteCatalog::open(&directory.join("catalog.sqlite3")).unwrap();
        assert!(repo.list_media().unwrap().is_empty());
        let stage = staged(&root, &pending(&repo));
        assert_eq!(stage.exists(), step == "claimed");
        let target = root.join("originals").join(&f.post.md5);
        assert_eq!(target.exists(), step == "promoted");
        for _ in 0..2 {
            repo.recover_imports().unwrap();
            repo.recover_import_tags().unwrap();
        }
        assert!(!stage.exists());
        assert_eq!(repo.list_media().unwrap().len(), 1);
        let media = repo.list_media().unwrap().remove(0);
        assert_eq!(fs::read(&media.path).unwrap(), f.provider.bytes);
        assert_eq!(fs::read(source).unwrap(), f.provider.bytes);
        let collections = repo.list().unwrap();
        assert_eq!(collections.len(), 2);
        let artist = collections
            .iter()
            .find(|c| c.name == "illustrator")
            .unwrap();
        assert_eq!(media.collections, [f.collection, artist.id].into());
        assert_eq!(repo.list_artifacts().unwrap().len(), 1);
        assert_eq!(
            repo.connection
                .query_row("SELECT count(*) FROM import_journal", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            repo.connection
                .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }
}

fn blocked_import(after_rename: bool) -> (Fixture, PathBuf, PathBuf) {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let reject = if after_rename {
        "INSERT ON media"
    } else {
        "DELETE ON import_journal"
    };
    f.repo.connection.execute_batch(&format!(
        "CREATE TEMP TRIGGER fail_once BEFORE {reject} BEGIN SELECT RAISE(ABORT,'test interruption'); END;"
    )).unwrap();
    assert!(f
        .repo
        .import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider
        )
        .is_err());
    f.repo
        .connection
        .execute_batch("DROP TRIGGER fail_once")
        .unwrap();
    let stage = staged(&root, &pending(&f.repo));
    let target = root.join("originals").join(&f.post.md5);
    assert_eq!(stage.exists(), !after_rename);
    assert_eq!(target.exists(), after_rename);
    (f, stage, target)
}

#[test]
fn database_error_after_rename_preserves_the_complete_download_and_source() {
    let (mut f, _, target) = blocked_import(true);
    assert!(f.repo.list_media().unwrap().is_empty());
    for _ in 0..2 {
        f.repo.recover_imports().unwrap();
        assert!(f.repo.has_source(&f.post, f.collection).unwrap());
    }
    assert_eq!(f.provider.calls.get(), 1);
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
    assert_eq!(
        fs::read(target.join("original.png")).unwrap(),
        f.provider.bytes
    );
}

#[test]
fn stale_receipt_cannot_publish_or_retire_another_intent() {
    let (mut f, stage, target) = blocked_import(false);
    let old = pending(&f.repo);
    f.repo
        .connection
        .execute("UPDATE import_journal SET metadata=metadata || ' '", [])
        .unwrap();
    assert_eq!(
        f.repo.replay_import(&f.post.md5, &old),
        Err(IngestError::Integrity)
    );
    assert_eq!(pending(&f.repo), old + " ");
    assert!(!target.exists() && stage.exists());
    assert!(f.repo.list_media().unwrap().is_empty());
    f.repo.recover_imports().unwrap();
    assert!(target.exists() && !stage.exists());
}

#[test]
fn existing_destination_including_empty_directory_is_never_replaced() {
    let (mut f, stage, target) = blocked_import(false);
    fs::create_dir(&target).unwrap();
    assert!(promote(&stage, &target).is_err());
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    fs::write(target.join("original.txt"), "manual edit").unwrap();
    assert_eq!(f.repo.recover_imports(), Err(IngestError::Integrity));
    assert_eq!(
        fs::read_to_string(target.join("original.txt")).unwrap(),
        "manual edit"
    );
    assert_eq!(
        fs::read(stage.join("original.png")).unwrap(),
        f.provider.bytes
    );
    assert!(f.repo.list_media().unwrap().is_empty());
}

#[test]
fn changed_package_and_offline_volume_are_held_without_overwriting() {
    for after_rename in [false, true] {
        let (mut f, stage, target) = blocked_import(after_rename);
        let token = pending(&f.repo);
        let path = if after_rename { target } else { stage };
        for name in [
            "original.png",
            "original.raw_tags.txt",
            "preview.png",
            "original.tags.txt",
            "original.txt",
        ] {
            let file = path.join(name);
            let before = fs::read(&file).unwrap();
            fs::write(&file, b"manual edit").unwrap();
            assert_eq!(f.repo.recover_imports(), Err(IngestError::Integrity));
            assert_eq!(pending(&f.repo), token);
            assert!(f.repo.list_media().unwrap().is_empty());
            assert_eq!(fs::read(&file).unwrap(), b"manual edit");
            fs::write(file, before).unwrap();
        }
        let root = f.directory.path().join("library");
        let offline = f.directory.path().join("offline");
        fs::rename(&root, &offline).unwrap();
        assert_eq!(f.repo.recover_imports(), Err(IngestError::Integrity));
        assert_eq!(pending(&f.repo), token);
        fs::rename(offline, root).unwrap();
        f.repo.recover_imports().unwrap();
        assert_eq!(f.repo.list_media().unwrap().len(), 1);
    }
}

#[cfg(unix)]
#[test]
fn replaced_stage_or_hardlinked_sidecar_is_not_promoted() {
    let (mut f, stage, target) = blocked_import(false);
    let saved = f.directory.path().join("saved");
    fs::rename(&stage, &saved).unwrap();
    std::os::unix::fs::symlink(&saved, &stage).unwrap();
    assert_eq!(f.repo.recover_imports(), Err(IngestError::Integrity));
    fs::remove_file(&stage).unwrap();
    fs::rename(&saved, &stage).unwrap();
    let linked = f.directory.path().join("user-file");
    fs::hard_link(stage.join("original.txt"), &linked).unwrap();
    assert_eq!(f.repo.recover_imports(), Err(IngestError::Integrity));
    assert!(!target.exists());
    assert_eq!(fs::read(linked).unwrap(), b"");
}
