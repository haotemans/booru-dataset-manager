//! Cooperative, per-user admission for short writes on local filesystems.
//! The OS locks are ownership; timestamps and PIDs never authorize a takeover.
use rusqlite::{params, Connection, TransactionBehavior};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Error, ErrorKind},
    path::{Path, PathBuf},
    time::Duration,
};

/// Keep enough space for recovery metadata, not a guarantee against other writers.
pub const RECOVERY_FLOOR: u64 = 64 << 20;
const MAX_SLOTS: u32 = 128;
const LEDGER_ID: u32 = 0x4244_4D56;
const LEDGER_VERSION: i64 = 1;

#[cfg(unix)]
fn directory(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(windows)]
fn directory(path: &Path) -> io::Result<File> {
    winapi_util::Handle::from_path_any(path)?
        .as_file()
        .try_clone()
}

#[cfg(unix)]
fn identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn identity(file: &File) -> io::Result<(u64, u64)> {
    let info = winapi_util::file::information(file)?;
    Ok((info.volume_serial_number(), info.file_index()))
}

fn lock_key(file: &File) -> io::Result<String> {
    let (volume, index) = identity(file)?;
    Ok(format!("{volume}:{index}"))
}

fn invalid() -> Error {
    Error::new(
        ErrorKind::InvalidData,
        "volume reservation identity changed",
    )
}

// Never reserve against a developer's live ledger while running unit tests.
// The process-race fixture explicitly shares one temporary ledger between children.
#[cfg(test)]
fn budget_root() -> io::Result<PathBuf> {
    thread_local! {
        static STATE: tempfile::TempDir = tempfile::tempdir().expect("isolated budget ledger");
    }
    Ok(STATE.with(|state| state.path().join("volume-budget-v1")))
}

#[cfg(not(test))]
fn budget_root() -> io::Result<PathBuf> {
    #[cfg(windows)]
    let state = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(unix)]
    let state = std::env::home_dir().map(|home| home.join(".local/state"));
    let state = state.filter(|p| p.is_absolute()).ok_or_else(invalid)?;
    Ok(state.join("bdm/volume-budget-v1"))
}

fn prepare(root: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(root)?;
    let meta = root.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 {
            return Err(invalid());
        }
    }
    Ok(())
}

// One lock per reusable slot; never unlink a lock file while another process
// may hold the original inode. A missing or replaced recorded lock is a fault.
fn slot_file(root: &Path, slot: u32, create: bool) -> io::Result<File> {
    if !(1..=MAX_SLOTS).contains(&slot) {
        return Err(invalid());
    }
    let path = root.join(format!("{slot}.lock"));
    if path.is_symlink() {
        return Err(invalid());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() != 0 {
        return Err(invalid());
    }
    Ok(file)
}

/// Non-serializable, non-cloneable capability. Dropping or killing the owner
/// releases its OS lock; the next admission reuses the slot without a heartbeat.
#[must_use = "hold the lease through publication"]
#[derive(Debug)]
pub struct VolumeLease {
    target: File,
    lock: File,
    root: PathBuf,
    slot: u32,
    generation: Vec<u8>,
    admitted_bytes: u64,
}

impl VolumeLease {
    pub fn admitted_bytes(&self) -> u64 {
        self.admitted_bytes
    }

    /// Use immediately before promotion. A path is not a stable identity:
    /// re-open it, compare with the pinned directory, and verify the slot generation.
    pub fn check(&self, path: &Path) -> io::Result<()> {
        #[cfg(feature = "freeze-diagnostics")]
        let _phase = crate::freeze_diagnostics::phase("ledger_check_live_lease");
        if identity(&self.target)? != identity(&directory(path)?)?
            || identity(&self.lock)? != identity(&slot_file(&self.root, self.slot, false)?)?
        {
            return Err(invalid());
        }
        let db = Connection::open_with_flags(
            self.root.join("claims.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(Error::other)?;
        let current: bool = db
            .query_row(
                // An upgraded/replaced ledger can retain V1-shaped rows. Check
                // format and ownership in one SQLite read snapshot.
                "SELECT (SELECT application_id FROM pragma_application_id)=?6
                    AND (SELECT user_version FROM pragma_user_version)=?7
                    AND EXISTS(SELECT 1 FROM claims
                      WHERE slot=?1 AND generation=?2 AND bytes=?3 AND volume=?4 AND lock_id=?5)",
                params![
                    self.slot,
                    self.generation,
                    self.admitted_bytes,
                    identity(&self.target)?.0.to_string(),
                    lock_key(&self.lock)?,
                    LEDGER_ID,
                    LEDGER_VERSION
                ],
                |row| row.get(0),
            )
            .map_err(Error::other)?;
        if !current {
            return Err(invalid());
        }
        if fs2::available_space(path)? < RECOVERY_FLOOR {
            return Err(ErrorKind::StorageFull.into());
        }
        Ok(())
    }
}

/// Use the same ledger regardless of catalog path. The caller supplies the
/// additional peak (including staging, receipts etc.), not the total library size.
/// Zero is permitted when recovering an already-allocated staging file.
pub fn reserve_existing(target: &Path, bytes: u64) -> io::Result<VolumeLease> {
    reserve_at(&budget_root()?, target, bytes, || {
        fs2::available_space(target)
    })
}

/// Round each staged file separately to avoid pooling partial filesystem blocks.
pub(crate) fn reserve_files(
    target: &Path,
    metadata: &Path,
    sizes: &[u64],
) -> io::Result<VolumeLease> {
    if identity(&directory(target)?)?.0 != identity(&directory(metadata)?)?.0 {
        return Err(invalid());
    }
    let block = fs2::allocation_granularity(target)?.max(1);
    let bytes = sizes
        .iter()
        .try_fold(0u64, |sum, size| {
            sum.checked_add(size.div_ceil(block).checked_mul(block)?)
        })
        .ok_or(ErrorKind::StorageFull)?;
    reserve_existing(target, bytes)
}

fn reserve_at(
    root: &Path,
    target: &Path,
    bytes: u64,
    observe: impl FnOnce() -> io::Result<u64>,
) -> io::Result<VolumeLease> {
    #[cfg(feature = "freeze-diagnostics")]
    let _reserve = crate::freeze_diagnostics::phase("ledger_reserve_total");
    if bytes > i64::MAX as u64 {
        return Err(ErrorKind::StorageFull.into());
    }
    #[cfg(feature = "freeze-diagnostics")]
    let setup = crate::freeze_diagnostics::phase("ledger_setup_directory");
    let pinned = directory(target)?;
    if !pinned.metadata()?.is_dir() {
        return Err(invalid());
    }
    let volume = identity(&pinned)?.0.to_string();
    prepare(root)?;
    #[cfg(feature = "freeze-diagnostics")]
    drop(setup);
    #[cfg(feature = "freeze-diagnostics")]
    let open = crate::freeze_diagnostics::phase("ledger_open");
    let mut db = Connection::open_with_flags(
        root.join("claims.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
            | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(Error::other)?;
    db.busy_timeout(Duration::from_secs(2))
        .map_err(Error::other)?;
    #[cfg(feature = "freeze-diagnostics")]
    drop(open);
    #[cfg(feature = "freeze-diagnostics")]
    let begin = crate::freeze_diagnostics::phase("ledger_begin_immediate");
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(Error::other)?;
    #[cfg(feature = "freeze-diagnostics")]
    drop(begin);
    #[cfg(feature = "freeze-diagnostics")]
    let _held = crate::freeze_diagnostics::phase("ledger_writer_held");
    // Reject an unknown ledger rather than adopting an unrelated SQLite file.
    let version: i64 = tx
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(Error::other)?;
    let app_id: u32 = tx
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(Error::other)?;
    match (app_id, version) {
        (0, 0) => {
            let occupied: bool = tx
                .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |row| {
                    row.get(0)
                })
                .map_err(Error::other)?;
            if occupied {
                return Err(invalid());
            }
            tx.execute_batch(
                "CREATE TABLE claims (
                     slot INTEGER PRIMARY KEY CHECK(slot BETWEEN 1 AND 128),
                     volume TEXT NOT NULL, bytes INTEGER NOT NULL CHECK(bytes >= 0),
                     lock_id TEXT NOT NULL, generation BLOB NOT NULL
                 ) STRICT;
                 PRAGMA application_id=0x42444D56;
                 PRAGMA user_version=1;",
            )
            .map_err(Error::other)?;
        }
        (LEDGER_ID, LEDGER_VERSION) => (),
        _ => return Err(invalid()),
    }

    #[cfg(feature = "freeze-diagnostics")]
    let scan = crate::freeze_diagnostics::phase("ledger_scan_slots");
    let mut outstanding = 0u64;
    let mut busy = [false; MAX_SLOTS as usize];
    {
        let mut query = tx
            .prepare("SELECT slot,volume,bytes,lock_id FROM claims")
            .map_err(Error::other)?;
        let mut rows = query.query([]).map_err(Error::other)?;
        while let Some(row) = rows.next().map_err(Error::other)? {
            let slot: u32 = row.get(0).map_err(Error::other)?;
            let file = slot_file(root, slot, false)?;
            let stored: String = row.get(3).map_err(Error::other)?;
            if lock_key(&file)? != stored {
                return Err(invalid());
            }
            match fs2::FileExt::try_lock_exclusive(&file) {
                Ok(()) => continue, // dropped, cancelled or killed owner
                Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => (),
                Err(e) => return Err(e),
            }
            busy[slot as usize - 1] = true;
            if row.get::<_, String>(1).map_err(Error::other)? == volume {
                outstanding = outstanding
                    .checked_add(row.get::<_, u64>(2).map_err(Error::other)?)
                    .ok_or_else(invalid)?;
            }
        }
    }

    #[cfg(feature = "freeze-diagnostics")]
    drop(scan);
    #[cfg(feature = "freeze-diagnostics")]
    let space = crate::freeze_diagnostics::phase("ledger_observe_space");
    // Observe after serializing admissions, never use pre-lock free-space samples.
    let free = observe()?;
    #[cfg(feature = "freeze-diagnostics")]
    drop(space);
    if identity(&pinned)? != identity(&directory(target)?)? {
        return Err(invalid());
    }
    if free
        .checked_sub(RECOVERY_FLOOR)
        .and_then(|v| v.checked_sub(outstanding))
        .is_none_or(|available| bytes > available)
    {
        return Err(ErrorKind::StorageFull.into());
    }
    #[cfg(feature = "freeze-diagnostics")]
    let slot_phase = crate::freeze_diagnostics::phase("ledger_slot_lock_and_write");
    let slot = busy
        .iter()
        .position(|used| !used)
        .ok_or(ErrorKind::WouldBlock)? as u32
        + 1;
    let file = slot_file(root, slot, true)?;
    fs2::FileExt::try_lock_exclusive(&file)?;
    let generation: Vec<u8> = tx
        .query_row(
            "INSERT OR REPLACE INTO claims(slot,volume,bytes,lock_id,generation)
         VALUES (?1,?2,?3,?4,randomblob(16)) RETURNING generation",
            params![slot, volume, bytes, lock_key(&file)?],
            |row| row.get(0),
        )
        .map_err(Error::other)?;
    #[cfg(feature = "freeze-diagnostics")]
    drop(slot_phase);
    #[cfg(feature = "freeze-diagnostics")]
    let commit = crate::freeze_diagnostics::phase("ledger_commit");
    tx.commit().map_err(Error::other)?;
    #[cfg(feature = "freeze-diagnostics")]
    drop(commit);
    Ok(VolumeLease {
        target: pinned,
        lock: file,
        root: root.to_owned(),
        slot,
        generation,
        admitted_bytes: bytes,
    })
}

#[cfg(test)]
mod tests;
