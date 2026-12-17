//! Disposable *display* pixels only. The caller has checked the live media SHA
//! and permissions. Never deserialize an inspection, crop or write receipt here.
use super::{Cached, PreviewFormat, PreviewOptions, ServiceImage, DISK_ENTRIES};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

const CACHE_DIR: &str = ".bdm-preview-v1";
const MAGIC: &[u8] = b"BDM-VIEW-1\0";
const MAX_HEADER: usize = 4096;
const MAX_OBJECT: usize = 20 * 1024 * 1024;
// Local cache contention is an optimization, not authority over a lease.
// Allow a normal target-disk write to finish, and a different process time to
// render an enormous PNG, but never wait forever on an advisory cache lock.
const LRU_WAIT: Duration = Duration::from_millis(250);
const SLOT_WAIT: Duration = Duration::from_secs(30);

pub(super) struct Flight {
    dir: PathBuf,
    budget: usize,
    _slot: File,
}

fn regular(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return false;
        }
    }
    meta.is_file() && !meta.file_type().is_symlink()
}

fn is_entry(name: &str) -> bool {
    name.strip_suffix(".bdmv")
        .is_some_and(|stem| stem.len() == 64 && stem.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// One bounded, best-effort measurement, without creating the cache, taking
/// locks, changing LRU timestamps or following links. Races return unknown.
pub(in crate::agent) fn sizes(project: &Path, library: &Path) -> Option<(u64, u64)> {
    let dir = project.canonicalize().ok()?.join(CACHE_DIR);
    if !dir.try_exists().ok()? {
        return Some((0, 0));
    }
    let library = library.canonicalize().ok()?;
    if dir.starts_with(&library)
        || library.starts_with(&dir)
        || !dir.symlink_metadata().ok()?.is_dir()
        || dir.canonicalize().ok()? != dir
    {
        return None;
    }
    let marker = dir.join("owner.bdm");
    let meta = marker.symlink_metadata().ok()?;
    let mut magic = [0; MAGIC.len()];
    if !regular(&meta) || meta.len() != MAGIC.len() as u64 {
        return None;
    }
    File::open(marker).ok()?.read_exact(&mut magic).ok()?;
    if magic != MAGIC {
        return None;
    }
    let (mut previews, mut pending) = (0_u64, 0);
    for (index, entry) in fs::read_dir(dir).ok()?.enumerate() {
        if index > DISK_ENTRIES + super::SLOTS + 4 {
            return None;
        }
        let entry = entry.ok()?;
        let name = entry.file_name();
        let name = name.to_str()?;
        if !is_entry(name) && name != "pending.bdm-tmp" {
            continue;
        }
        let meta = entry.path().symlink_metadata().ok()?;
        if !regular(&meta) {
            return None;
        }
        if name == "pending.bdm-tmp" {
            pending = meta.len();
        } else {
            previews = previews.checked_add(meta.len())?;
        }
    }
    Some((previews, pending))
}

fn lock(path: &Path, max_wait: Duration) -> io::Result<File> {
    match path.symlink_metadata() {
        Ok(meta) if !regular(&meta) => return Err(io::ErrorKind::InvalidData.into()),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let start = Instant::now();
    let busy = fs2::lock_contended_error();
    loop {
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => return Ok(file),
            Err(error) if error.raw_os_error() == busy.raw_os_error() => {
                let remaining = max_wait.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            Err(error) => return Err(error),
        }
    }
}

fn checksum(key: &str, header: &[u8], pixels: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(key.as_bytes())
        .chain_update((header.len() as u32).to_le_bytes())
        .chain_update(header)
        .chain_update(pixels)
        .finalize()
        .into()
}

impl Flight {
    // The directory lock is only held during cache I/O. Different slots may
    // decode concurrently, but two CLI processes for one key never race.
    pub(super) fn begin(settings: &super::Settings, budget: usize, slot: usize) -> Option<Self> {
        if budget == 0 || !settings.writes {
            return None;
        }
        let dir = settings.project_root.canonicalize().ok()?.join(CACHE_DIR);
        if dir.starts_with(&settings.library_root) || settings.library_root.starts_with(&dir) {
            return None;
        }
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        if let Err(e) = builder.create(&dir) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return None;
            }
        }
        if !dir.symlink_metadata().ok()?.is_dir() || dir.canonicalize().ok()? != dir {
            return None;
        }
        // Only manage files inside a BDM-owned directory. A pre-existing
        // directory containing anything else is not ours to prune.
        let guard = lock(&dir.join("lru.lock"), LRU_WAIT).ok()?;
        let marker = dir.join("owner.bdm");
        if !marker.try_exists().ok()? {
            if fs::read_dir(&dir)
                .ok()?
                .any(|e| !matches!(e,Ok(f) if f.file_name()=="lru.lock"))
            {
                return None;
            }
            File::create_new(&marker).ok()?.write_all(MAGIC).ok()?;
        }
        let metadata = marker.symlink_metadata().ok()?;
        if !regular(&metadata)
            || metadata.len() != MAGIC.len() as u64
            || fs::read(marker).ok()? != MAGIC
        {
            return None;
        }
        drop(guard);
        let slot = lock(&dir.join(format!("slot-{slot}.lock")), SLOT_WAIT).ok()?;
        Some(Self {
            dir,
            budget,
            _slot: slot,
        })
    }

    pub(super) fn read(
        &self,
        key: &str,
        options: &PreviewOptions,
        native: (u32, u32),
    ) -> Option<Cached> {
        let _guard = lock(&self.dir.join("lru.lock"), LRU_WAIT).ok()?;
        let path = self.dir.join(format!("{key}.bdmv"));
        let meta = path.symlink_metadata().ok()?;
        if !regular(&meta) || meta.len() > self.budget.min(MAX_OBJECT) as u64 {
            return None;
        }
        let mut file = File::options().read(true).write(true).open(&path).ok()?;
        #[cfg(windows)]
        if winapi_util::file::information(&file)
            .ok()?
            .number_of_links()
            != 1
        {
            return None;
        }
        let mut magic = [0; MAGIC.len()];
        file.read_exact(&mut magic).ok()?;
        if magic != MAGIC {
            return None;
        }
        let mut digest = [0u8; 32];
        let mut size = [0u8; 4];
        file.read_exact(&mut digest).ok()?;
        file.read_exact(&mut size).ok()?;
        let size = u32::from_le_bytes(size) as usize;
        if size > MAX_HEADER {
            return None;
        }
        let mut header = vec![0; size];
        file.read_exact(&mut header).ok()?;
        let mut pixels = Vec::new();
        (&mut file)
            .take(MAX_OBJECT as u64 + 1)
            .read_to_end(&mut pixels)
            .ok()?;
        if pixels.len() > MAX_OBJECT || checksum(key, &header, &pixels) != digest {
            return None;
        }
        let (display, facts): ((u32, u32), Value) = serde_json::from_slice(&header).ok()?;
        let (format, mime_type) = match options.format {
            PreviewFormat::Png => (image::ImageFormat::Png, "image/png"),
            PreviewFormat::Jpeg => (image::ImageFormat::Jpeg, "image/jpeg"),
        };
        if display.0.min(display.1) == 0
            || display.0.max(display.1) > u32::from(options.max_edge)
            || display.0 > native.0
            || display.1 > native.1
            || image::guess_format(&pixels).ok()? != format
            || image::ImageReader::with_format(io::Cursor::new(&pixels), format)
                .into_dimensions()
                .ok()?
                != display
        {
            return None;
        }
        let _ = file.set_modified(SystemTime::now());
        let (sha256, token) = super::identity(key, &pixels);
        Some(Cached {
            image: ServiceImage {
                bytes: Arc::from(pixels),
                mime_type,
            },
            native,
            display,
            facts,
            sha256,
            token,
        })
    }

    pub(super) fn write(&self, key: &str, value: &Cached) -> io::Result<()> {
        let header = serde_json::to_vec(&(value.display, &value.facts))?;
        let pixels = &value.image.bytes;
        let size = (MAGIC.len() + 32 + 4 + header.len() + pixels.len()) as u64;
        if size > self.budget.min(MAX_OBJECT) as u64 || header.len() > MAX_HEADER {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let checksum = checksum(key, &header, pixels);
        let _guard = lock(&self.dir.join("lru.lock"), LRU_WAIT)?;
        let path = self.dir.join(format!("{key}.bdmv"));
        let mut retained = Vec::new();
        let mut needed = size;
        // No unbounded metadata scans: this private directory is not a
        // catalog. Ignore unrelated entries and decline oversized namespaces.
        for (index, entry) in fs::read_dir(&self.dir)?.enumerate() {
            if index > DISK_ENTRIES + super::SLOTS + 4 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let candidate = entry.path();
            let meta = candidate.symlink_metadata()?;
            if !regular(&meta) {
                continue;
            }
            if name == "pending.bdm-tmp" {
                fs::remove_file(&candidate)?;
                continue;
            }
            if !is_entry(name) {
                continue;
            }
            if candidate == path {
                fs::remove_file(candidate)?;
                continue;
            }
            needed = needed.saturating_add(meta.len());
            retained.push((meta.modified()?, candidate, meta.len()));
        }
        retained.sort_unstable();
        let count = retained.len();
        for (index, (_, file, len)) in retained.into_iter().enumerate() {
            if count - index < DISK_ENTRIES && needed <= self.budget as u64 {
                break;
            }
            fs::remove_file(file)?;
            needed -= len;
        }
        // A killed writer leaves one bounded staging file, not a visible entry.
        let stage = self.dir.join("pending.bdm-tmp");
        let mut file = File::create_new(&stage)?;
        file.write_all(MAGIC)?;
        file.write_all(&checksum)?;
        file.write_all(&(header.len() as u32).to_le_bytes())?;
        file.write_all(&header)?;
        file.write_all(pixels)?;
        file.flush()?;
        drop(file);
        // Never replace a pre-existing link or a concurrently created path.
        fs::hard_link(&stage, path)?;
        fs::remove_file(stage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_cache_lock_times_out_and_can_be_reacquired() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("lru.lock");
        let held = lock(&path, Duration::ZERO).unwrap();
        let result = lock(&path, Duration::from_millis(30)).unwrap_err();
        assert_eq!(result.kind(), io::ErrorKind::TimedOut);
        drop(held);
        assert!(lock(&path, Duration::ZERO).is_ok());
    }
}
