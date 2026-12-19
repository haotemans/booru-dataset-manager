//! The index + 1 is the immutable schema version. Only append scripts; changing
//! or reordering a released script must invalidate the corresponding checksum.
use bdm_ports::CatalogError;
use rusqlite::{params, Connection, DatabaseName, OpenFlags, Transaction};
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path, sync::LazyLock};

pub(super) const SCRIPTS: &[&str] = &[
    include_str!("../migrations/001_collections.sql"),
    include_str!("../migrations/002_media.sql"),
    include_str!("../migrations/003_workflows.sql"),
    include_str!("../migrations/004_discovered_artists.sql"),
    include_str!("../migrations/005_download_queries.sql"),
    include_str!("../migrations/006_source_providers.sql"),
    include_str!("../migrations/007_pixiv.sql"),
];

pub(super) const SCHEMA_VERSION: i64 = SCRIPTS.len() as i64;

struct Migration {
    sql: &'static str,
    checksum: String,
}

impl Migration {
    fn new(sql: &'static str) -> Self {
        Self {
            sql,
            checksum: format!("{:x}", Sha256::digest(sql.replace("\r\n", "\n").as_bytes())),
        }
    }
}

// Fast Agent connections verify the small history, not the entire catalog.
static PLAN: LazyLock<Vec<Migration>> =
    LazyLock::new(|| SCRIPTS.iter().copied().map(Migration::new).collect());

// Preserve transient contention separately from an unsupported or damaged schema.
fn schema_read_error(error: rusqlite::Error) -> CatalogError {
    #[cfg(test)]
    crate::datasets::update_trace::sqlite(&error);
    match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
            CatalogError::DatabaseBusy
        }
        _ => CatalogError::Schema,
    }
}

fn version(db: &Connection) -> Result<i64, CatalogError> {
    db.pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(schema_read_error)
}

// Refuse even to acquire a write reservation on an unknown schema. The plan
// checks again under the transaction, as another process may upgrade meanwhile.
pub(super) fn preflight(db: &Connection) -> Result<(), CatalogError> {
    if !(0..=SCHEMA_VERSION).contains(&version(db)?) {
        return Err(CatalogError::Schema);
    }
    Ok(())
}

fn verify(db: &Connection, applied: &[Migration]) -> Result<(), CatalogError> {
    let mut stmt = db
        .prepare("SELECT version, checksum FROM schema_migrations ORDER BY version")
        .map_err(schema_read_error)?;
    let mut rows = stmt.query([]).map_err(schema_read_error)?;
    for (index, step) in applied.iter().enumerate() {
        let row = rows
            .next()
            .map_err(schema_read_error)?
            .ok_or(CatalogError::Schema)?;
        if row.get::<_, i64>(0).map_err(schema_read_error)? != index as i64 + 1
            || row.get::<_, String>(1).map_err(schema_read_error)? != step.checksum
        {
            return Err(CatalogError::Schema);
        }
    }
    if rows.next().map_err(schema_read_error)?.is_some() {
        return Err(CatalogError::Schema);
    }
    Ok(())
}

pub(super) fn require_current(db: &Connection) -> Result<(), CatalogError> {
    if version(db)? != SCHEMA_VERSION {
        return Err(CatalogError::Schema);
    }
    verify(db, &PLAN)
}

/// The independent change feed preserves v7 interoperability. New catalogs
/// have no prior data, and v1–v6 upgrades already take a rollback snapshot.
pub(super) fn apply(tx: &Transaction<'_>) -> Result<bool, CatalogError> {
    let before = version(tx)?;
    apply_plan(tx, &PLAN)?;
    let install = !super::changes::installed(tx)?;
    if install && before == SCHEMA_VERSION {
        snapshot(tx, &PLAN, "pre-events-v1")?;
    }
    Ok(install)
}

fn apply_plan(tx: &Transaction<'_>, plan: &[Migration]) -> Result<(), CatalogError> {
    let current = usize::try_from(version(tx)?).map_err(|_| CatalogError::Schema)?;
    let applied = plan.get(..current).ok_or(CatalogError::Schema)?;
    if current == 0 {
        let occupied: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE lower(substr(name, 1, 7)) <> 'sqlite_')",
                [],
                |row| row.get(0),
            )
            .map_err(|_| CatalogError::Schema)?;
        if occupied {
            return Err(CatalogError::Schema);
        }
    } else {
        verify(tx, applied)?;
        if current < plan.len() {
            snapshot(tx, applied, &format!("pre-v{current}"))?;
        }
    }
    for (index, step) in plan.iter().enumerate().skip(current) {
        let expected = index as i64 + 1;
        tx.execute_batch(step.sql)
            .map_err(|_| CatalogError::Schema)?;
        if version(tx)? != expected {
            return Err(CatalogError::Schema);
        }
        tx.execute(
            "INSERT INTO schema_migrations(version,checksum) VALUES(?1,?2)",
            params![expected, step.checksum],
        )
        .map_err(|_| CatalogError::Schema)?;
    }
    if current < plan.len() {
        verify(tx, plan)?;
    }
    Ok(())
}

// The main file length can omit committed WAL pages. Query SQLite while the
// caller's BEGIN IMMEDIATE transaction pins the committed version to back up.
fn rollback_image_bytes(source: &Connection) -> Result<u64, CatalogError> {
    let pages: u64 = source
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .map_err(|_| CatalogError::Storage)?;
    let page_size: u64 = source
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .map_err(|_| CatalogError::Storage)?;
    pages.checked_mul(page_size).ok_or(CatalogError::Storage)
}

// BEGIN IMMEDIATE blocks other writers from advancing the source between the
// snapshot and the migration. Backup must read from a *separate* connection:
// sqlite3_backup_step cannot use a source holding its own write transaction.
fn snapshot(tx: &Transaction<'_>, applied: &[Migration], label: &str) -> Result<(), CatalogError> {
    let path = Path::new(tx.path().ok_or(CatalogError::Storage)?);
    let parent = path.parent().ok_or(CatalogError::Storage)?;
    let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| CatalogError::Storage)?;
    // The new staging database is empty, so no superseded data image is
    // needed. Add room for one maximal page and a small journal/header;
    // the normal recovery floor still applies. This is cooperative credit,
    // not a guarantee against unrelated writes or an actual I/O failure.
    const STAGING_OVERHEAD: u64 = 128 * 1024;
    let lease = crate::volume_budget::reserve_files(
        parent,
        parent,
        &[rollback_image_bytes(&source)?, STAGING_OVERHEAD],
    )
    .map_err(|_| CatalogError::Storage)?;
    let tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| CatalogError::Storage)?;
    source
        .backup(DatabaseName::Main, tmp.path(), None)
        .map_err(|_| CatalogError::Storage)?;
    let copy = Connection::open_with_flags(tmp.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|_| CatalogError::Storage)?;
    // Keep the rollback point self-contained even if the live DB uses WAL.
    let mode: String = copy
        .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
        .map_err(|_| CatalogError::Storage)?;
    let check: String = copy
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .map_err(|_| CatalogError::Storage)?;
    if mode != "delete" || check != "ok" || version(&copy)? != applied.len() as i64 {
        return Err(CatalogError::Storage);
    }
    verify(&copy, applied)?;
    copy.close().map_err(|_| CatalogError::Storage)?;
    tmp.as_file()
        .sync_all()
        .map_err(|_| CatalogError::Storage)?;
    let destination = path.with_extension(format!("{label}.sqlite3"));
    lease.check(parent).map_err(|_| CatalogError::Storage)?;
    publish(tmp, &destination).map_err(|_| CatalogError::Storage)?;
    #[cfg(unix)]
    fs::File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| CatalogError::Storage)?;
    Ok(())
}

fn digest(path: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

// A DB basename with pending SQLite sidecars is not a safe snapshot slot,
// even if its main file has vanished or matches our snapshot byte for byte.
fn clear_slot(path: &Path) -> bool {
    ["-wal", "-shm", "-journal"].iter().all(|suffix| {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        matches!(fs::symlink_metadata(sidecar), Err(e) if e.kind() == io::ErrorKind::NotFound)
    })
}

// Never overwrite or silently trust a stale backup. An unchanged retry can
// reuse an exact match; a distinct rollback point gets a content suffix.
fn publish(tmp: tempfile::NamedTempFile, destination: &Path) -> io::Result<()> {
    if !destination.try_exists()? && clear_slot(destination) {
        tmp.persist_noclobber(destination)?;
        return Ok(());
    }
    let checksum = digest(tmp.path())?;
    let alternate = destination.with_extension(format!("{checksum}.sqlite3"));
    for candidate in [destination, &alternate] {
        if !clear_slot(candidate) {
            continue;
        }
        if !candidate.try_exists()? {
            tmp.persist_noclobber(candidate)?;
            return Ok(());
        }
        if candidate.symlink_metadata()?.is_file() && digest(candidate)? == checksum {
            return Ok(());
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests;
