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
    /// Refuse an output on a different device or a lease for a directory
    /// other than the selected, already-open staging directory.
    #[cfg(target_os = "linux")]
    pub(crate) fn check_staging(&self, approved: &File, file: &File) -> io::Result<()> {
        let expected = identity(&self.target)?;
        if identity(approved)? != expected || identity(file)?.0 != expected.0 {
            return Err(invalid());
        }
        Ok(())
    }

    pub fn admitted_bytes(&self) -> u64 {
        self.admitted_bytes
    }

    /// Use immediately before promotion. A path is not a stable identity:
    /// re-open it, compare with the pinned directory, and verify the slot generation.
    pub fn check(&self, path: &Path) -> io::Result<()> {
        self.check_with(path, || fs2::available_space(path))
    }

    /// PNG previews must sample the same approved directory used for allocation.
    /// The pathname check is only a stale-selection guard, never a space probe.
    #[cfg(target_os = "linux")]
    pub(crate) fn check_staging_capacity(&self, path: &Path, approved: &File) -> io::Result<()> {
        if identity(&self.target)? != identity(approved)? {
            return Err(invalid());
        }
        self.check_with(path, || Ok(staging_capacity(approved)?.1))
    }

    fn check_with(&self, path: &Path, free: impl FnOnce() -> io::Result<u64>) -> io::Result<()> {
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
        if free()? < RECOVERY_FLOOR {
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
    reserve_existing(target, rounded_sizes(sizes, block)?)
}

fn rounded_sizes(sizes: &[u64], block: u64) -> io::Result<u64> {
    sizes
        .iter()
        .try_fold(0u64, |sum, size| {
            sum.checked_add(size.div_ceil(block).checked_mul(block)?)
        })
        .ok_or_else(|| ErrorKind::StorageFull.into())
}

#[cfg(target_os = "linux")]
fn staging_capacity(dir: &File) -> io::Result<(u64, u64)> {
    let stat = rustix::fs::fstatvfs(dir)?;
    // f_frsize is the unit of f_bavail, not f_bsize (preferred I/O size).
    // Do not count blocks reserved for the superuser or invent a unit.
    checked_capacity(stat.f_frsize, stat.f_bavail)
}

#[cfg(target_os = "linux")]
fn checked_capacity(unit: u64, available_blocks: u64) -> io::Result<(u64, u64)> {
    if unit == 0 {
        return Err(invalid());
    }
    let free = unit.checked_mul(available_blocks).ok_or_else(invalid)?;
    Ok((unit, free))
}

#[cfg(target_os = "linux")]
pub(crate) fn reserve_staging_file(
    path: &Path,
    approved: &File,
    bytes: u64,
) -> io::Result<VolumeLease> {
    reserve_measured_at(&budget_root()?, path, approved.try_clone()?, |dir| {
        // Both values from one fstatvfs snapshot inside the shared transaction.
        let (unit, free) = staging_capacity(dir)?;
        Ok((rounded_sizes(&[bytes], unit)?, free))
    })
}

fn reserve_at(
    root: &Path,
    target: &Path,
    bytes: u64,
    observe: impl FnOnce() -> io::Result<u64>,
) -> io::Result<VolumeLease> {
    if bytes > i64::MAX as u64 {
        return Err(ErrorKind::StorageFull.into());
    }
    reserve_measured_at(root, target, directory(target)?, |_| {
        Ok((bytes, observe()?))
    })
}

fn reserve_measured_at(
    root: &Path,
    target: &Path,
    pinned: File,
    measure: impl FnOnce(&File) -> io::Result<(u64, u64)>,
) -> io::Result<VolumeLease> {
    if !pinned.metadata()?.is_dir() {
        return Err(invalid());
    }
    let volume = identity(&pinned)?.0.to_string();
    prepare(root)?;
    let mut db = Connection::open_with_flags(
        root.join("claims.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
            | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(Error::other)?;
    db.busy_timeout(Duration::from_secs(2))
        .map_err(Error::other)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(Error::other)?;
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

    // Observe after serializing admissions, never use pre-lock free-space samples.
    let (bytes, free) = measure(&pinned)?;
    if bytes > i64::MAX as u64 {
        return Err(ErrorKind::StorageFull.into());
    }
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
    tx.commit().map_err(Error::other)?;
    Ok(VolumeLease {
        target: pinned,
        lock: file,
        root: root.to_owned(),
        slot,
        generation,
        admitted_bytes: bytes,
    })
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn reserve_for_test(
    root: &Path,
    target: &Path,
    bytes: u64,
    observed_free: u64,
) -> io::Result<VolumeLease> {
    reserve_at(root, target, bytes, || Ok(observed_free))
}

#[cfg(test)]
mod tests;
