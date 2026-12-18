use super::*;
use std::{process::Command, thread, time::Instant};

const GIB: u64 = 1 << 30;

fn ten() -> io::Result<u64> {
    Ok(RECOVERY_FLOOR + 10 * GIB)
}

fn wait_for(predicate: impl Fn() -> bool) {
    let start = Instant::now();
    while !predicate() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "test process stalled"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn worker(index: &str) {
    let dir = std::env::current_dir().unwrap();
    let target = dir.join(index);
    let _catalog = crate::catalog::SqliteCatalog::open(&target.join("catalog.sqlite3")).unwrap();
    fs::write(dir.join(format!("ready-{index}")), []).unwrap();
    wait_for(|| dir.join("start").exists());
    match reserve_at(&dir.join("registry"), &target, 6 * GIB, ten) {
        Ok(lease) => {
            assert_eq!(lease.admitted_bytes, 6 * GIB);
            lease.check(&target).unwrap();
            fs::write(dir.join(format!("held-{index}")), []).unwrap();
            wait_for(|| dir.join("release").exists());
            drop(lease);
        }
        Err(e) if e.kind() == ErrorKind::StorageFull => {
            fs::write(dir.join(format!("wait-{index}")), []).unwrap();
        }
        other => panic!("unexpected admission: {other:?}"),
    }
}

#[test]
fn two_catalogs_share_capacity_and_killed_owner_is_reclaimed() {
    // Only the OS free-space *number* is synthetic. Two real test processes,
    // two SQLite catalogs, the actual lock protocol, no allocation of GiBs.
    if let Ok(index) = std::env::var("BDM_TEST_VOLUME_RACE_CHILD") {
        assert!(matches!(index.as_str(), "a" | "b"));
        return worker(&index);
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("a")).unwrap();
    #[cfg(unix)]
    {
        fs::create_dir(root.join("real-b")).unwrap();
        std::os::unix::fs::symlink(root.join("real-b"), root.join("b")).unwrap();
    }
    #[cfg(windows)]
    fs::create_dir(root.join("b")).unwrap();
    let mut children = ["a", "b"].map(|index| {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "volume_budget::tests::two_catalogs_share_capacity_and_killed_owner_is_reclaimed",
            ])
            .current_dir(root)
            .env("BDM_TEST_VOLUME_RACE_CHILD", index)
            .spawn()
            .unwrap()
    });

    wait_for(|| root.join("ready-a").exists() && root.join("ready-b").exists());
    fs::write(root.join("start"), []).unwrap();
    for index in ["a", "b"] {
        wait_for(|| {
            ["held", "wait"]
                .iter()
                .any(|s| root.join(format!("{s}-{index}")).exists())
        });
    }
    let held = ["a", "b"].map(|i| root.join(format!("held-{i}")).exists());
    assert_ne!(held[0], held[1]);
    let winner = usize::from(held[1]);
    assert!(children[1 - winner].wait().unwrap().success());
    let registry = root.join("registry");
    let extra = reserve_at(&registry, root, 4 * GIB, ten).unwrap();
    assert_eq!(
        reserve_at(&registry, root, 1, ten).unwrap_err().kind(),
        ErrorKind::StorageFull
    );
    children[winner].kill().unwrap();
    assert!(!children[winner].wait().unwrap().success());
    let replacement = reserve_at(&registry, root, 6 * GIB, ten).unwrap();
    assert_eq!(
        reserve_at(&registry, root, 1, ten).unwrap_err().kind(),
        ErrorKind::StorageFull
    );
    drop((extra, replacement));
    let all = reserve_at(&registry, root, 10 * GIB, ten).unwrap();
    all.check(root).unwrap();
    assert!(fs::metadata(registry.join("claims.sqlite3")).unwrap().len() < (1 << 20));
    assert!(fs::read_dir(&registry).unwrap().count() <= 3);
}

#[test]
fn stale_generation_or_replaced_directory_blocks_publication() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("registry");
    let target = dir.path().join("target");
    fs::create_dir(&target).unwrap();
    let lease = reserve_at(&registry, &target, 1, ten).unwrap();
    lease.check(&target).unwrap();
    fs::rename(&target, dir.path().join("old")).unwrap();
    fs::create_dir(&target).unwrap();
    assert!(lease.check(&target).is_err());
    let old = dir.path().join("old");
    lease.check(&old).unwrap();
    let db = Connection::open(registry.join("claims.sqlite3")).unwrap();
    db.execute("UPDATE claims SET generation=randomblob(16)", [])
        .unwrap();
    assert!(lease.check(&old).is_err());
}

#[test]
fn already_admitted_lease_rechecks_ledger_format_before_publication() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("registry");
    let lease = reserve_at(&registry, dir.path(), 123, ten).unwrap();
    let db = Connection::open(registry.join("claims.sqlite3")).unwrap();
    lease.check(dir.path()).unwrap();

    // An upgraded ledger may retain an otherwise identical claims table.
    // Neither a retained generation nor the OS lock authorizes an old client.
    db.pragma_update(None, "user_version", 2).unwrap();
    assert_eq!(
        lease.check(dir.path()).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    db.pragma_update(None, "user_version", 1).unwrap();
    db.pragma_update(None, "application_id", 0).unwrap();
    assert_eq!(
        lease.check(dir.path()).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
}

#[test]
fn free_space_floor_checked_without_overflow_or_partial_admission() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path();
    let registry = target.join("registry");
    for (free, request) in [
        (0, 0),
        (RECOVERY_FLOOR - 1, 1),
        (RECOVERY_FLOOR, 1),
        (u64::MAX, u64::MAX),
    ] {
        assert_eq!(
            reserve_at(&registry, target, request, || Ok(free))
                .unwrap_err()
                .kind(),
            ErrorKind::StorageFull
        );
    }
    let a = reserve_at(&registry, target, 6 * GIB, ten).unwrap();
    let b = reserve_at(&registry, target, 4 * GIB, ten).unwrap();
    drop(a);
    assert_eq!(
        reserve_at(&registry, target, 6 * GIB, || Ok(RECOVERY_FLOOR + 8 * GIB))
            .unwrap_err()
            .kind(),
        ErrorKind::StorageFull
    );
    drop(b);
}

#[test]
fn missing_recorded_lock_does_not_silently_reset_reservations() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("registry");
    drop(reserve_at(&registry, dir.path(), 1, ten).unwrap());
    fs::remove_file(registry.join("1.lock")).unwrap();
    assert!(reserve_at(&registry, dir.path(), 1, ten).is_err());
}

#[test]
fn real_export_pauses_before_writing_a_pair_then_resumes() {
    use bdm_ports::IngestRepository;
    use std::sync::atomic::AtomicBool;

    let mut f = crate::workflow_tests::fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    f.repo.set_media_keep(media.id, true).unwrap();
    f.repo
        .write_artifact(&media, "caption", "A landscape.", "test", "complete")
        .unwrap();
    let mut job = f.repo.new_workflow("export", vec![media.id]).unwrap();
    job.mode = "caption".into();
    let destination = f.directory.path().join("导出 目录");
    let pair = destination.join(format!("media_{}", media.id));
    let image = pair.join(format!("media_{}.png", media.id));
    let txt = pair.join(format!("media_{}.txt", media.id));
    let receipt = pair.join("manifest.json");

    // Hold all credit in this test's private registry only. The export takes
    // the normal public path and measures actual free bytes on this volume.
    let held = reserve_at(&budget_root().unwrap(), &root, i64::MAX as u64, || {
        Ok(u64::MAX)
    })
    .unwrap();
    let result = crate::export::run(&mut f.repo, &mut job, &destination, &cancel, |_| {});
    assert!(result.is_err());
    assert_eq!(job.state, "paused");
    assert_eq!(job.cursor, 0);
    assert!(!image.exists() && !txt.exists() && !receipt.exists());
    let mut job = f
        .repo
        .list_workflows()
        .unwrap()
        .into_iter()
        .find(|other| other.id == job.id)
        .unwrap();
    assert_eq!(job.state, "paused");
    assert_eq!(job.cursor, 0);
    drop(held);
    crate::export::run(&mut f.repo, &mut job, &destination, &cancel, |_| {}).unwrap();
    assert_eq!(job.state, "completed");
    assert_eq!(fs::read(&image).unwrap(), fs::read(&media.path).unwrap());
    assert_eq!(fs::read_to_string(&txt).unwrap(), "A landscape.");
    assert!(receipt.is_file());
}

#[test]
fn foreign_database_or_future_ledger_is_left_untouched() {
    for sql in [
        "CREATE TABLE SQLiteData(v TEXT)",
        "PRAGMA user_version=2",
        "PRAGMA application_id=42",
        "PRAGMA user_version=1",
    ] {
        let root = tempfile::tempdir().unwrap();
        let registry = root.path().join("registry");
        prepare(&registry).unwrap();
        let db = registry.join("claims.sqlite3");
        Connection::open(&db).unwrap().execute_batch(sql).unwrap();
        let before = fs::read(&db).unwrap();
        assert!(reserve_at(&registry, root.path(), 1, ten).is_err());
        assert_eq!(before, fs::read(&db).unwrap());
    }
}

#[test]
fn contended_ledger_survives_io_wrapping_as_database_busy() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    let registry = dir.path().join("registry");
    fs::create_dir(&target).unwrap();
    drop(reserve_at(&registry, &target, 1, ten).unwrap());

    let mut locker = Connection::open(registry.join("claims.sqlite3")).unwrap();
    let lock = locker
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let result = crate::ingest::storage(reserve_at(&registry, &target, 1, ten));
    assert!(matches!(result, Err(bdm_ports::IngestError::DatabaseBusy)));

    drop(lock);
    reserve_at(&registry, &target, 1, ten)
        .unwrap()
        .check(&target)
        .unwrap();
}

#[test]
fn wrapped_sqlite_failure_keeps_codes_not_sensitive_error_messages() {
    let unknown = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
        Some("private diagnostic text".to_owned()),
    );
    let outcome = crate::ingest::storage(Err::<(), _>(io::Error::other(unknown)));
    let Err(bdm_ports::IngestError::StorageDetails(details)) = outcome else {
        panic!("expected redacted SQLite detail");
    };
    assert!(details.starts_with("SQLite "));
    assert!(!details.contains("private diagnostic text"));

    let full =
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL), None);
    assert!(matches!(
        crate::ingest::storage(Err::<(), _>(io::Error::other(full))),
        Err(bdm_ports::IngestError::DiskFull)
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn staging_capacity_units_overflow_and_recovery_floor() {
    assert!(checked_capacity(0, 42).is_err());
    assert!(checked_capacity(4096, u64::MAX).is_err());
    assert_eq!(checked_capacity(4096, 0).unwrap(), (4096, 0));
    assert_eq!(checked_capacity(4096, 4).unwrap(), (4096, 16384));
    assert_eq!(rounded_sizes(&[0, 1, 4096, 4097], 4096).unwrap(), 16384);
    assert!(rounded_sizes(&[u64::MAX], 4096).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn handle_charge_uses_existing_slots_and_refuses_a_changed_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let root = budget_root().unwrap();
    let path = tmp.path().join("approved");
    fs::create_dir(&path).unwrap();
    let approved = directory(&path).unwrap();
    let (unit, _) = staging_capacity(&approved).unwrap();
    let peak = unit + 1;

    // Legacy and handle-based callers share one ledger, not two claims.
    let lease = reserve_staging_file(&path, &approved, peak).unwrap();
    assert_eq!(lease.admitted_bytes(), unit * 2);
    lease.check_staging_capacity(&path, &approved).unwrap();
    let budget = RECOVERY_FLOOR + unit * 3;
    let extra = reserve_at(&root, &path, unit, || Ok(budget)).unwrap();
    assert_eq!(
        reserve_at(&root, &path, 1, || Ok(budget))
            .unwrap_err()
            .kind(),
        ErrorKind::StorageFull
    );
    drop((extra, lease));
    let held = reserve_at(&root, &path, i64::MAX as u64, || Ok(u64::MAX)).unwrap();
    assert_eq!(
        reserve_staging_file(&path, &approved, peak)
            .unwrap_err()
            .kind(),
        ErrorKind::StorageFull
    );
    drop(held);

    let lease = reserve_staging_file(&path, &approved, peak).unwrap();
    let moved = tmp.path().join("moved");
    fs::rename(&path, &moved).unwrap();
    // Sampling needs no pathname, yet stale selections may not acquire or use a lease.
    assert_eq!(staging_capacity(&approved).unwrap().0, unit);
    fs::create_dir(&path).unwrap();
    assert!(reserve_staging_file(&path, &approved, peak).is_err());
    assert!(lease.check_staging_capacity(&path, &approved).is_err());
    assert!(lease
        .check_staging_capacity(&moved, &directory(&path).unwrap())
        .is_err());
    lease.check_staging_capacity(&moved, &approved).unwrap();
}
