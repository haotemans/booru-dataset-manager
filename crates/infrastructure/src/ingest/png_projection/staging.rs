//! Staging is selected by the trusted caller, never by an image or a fallback.
//! File integrity and volume admission are independent of path authorization.
use crate::volume_budget::VolumeLease;
use png::ColorType;
use std::{
    fs::File,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

/// An existing private directory the caller has authorized for disposable writes.
/// Create this capability at selection/approval time. On platforms without an
/// anchored allocator it cannot be constructed; no path-based fallback.
pub struct ProjectionStaging {
    path: PathBuf,
    #[cfg(target_os = "linux")]
    dir: File,
}

impl ProjectionStaging {
    #[cfg(target_os = "linux")]
    pub fn open(path: &Path) -> io::Result<Self> {
        use rustix::fs::{openat, Mode, OFlags};
        use std::path::Component;

        let mut parts = path.components();
        if parts.next() != Some(Component::RootDir) || parts.clone().next().is_none() {
            return Err(ErrorKind::InvalidInput.into());
        }
        if !parts
            .clone()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut dir = File::open("/")?;
        for part in parts {
            dir = openat(
                &dir,
                part.as_os_str(),
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW,
                Mode::empty(),
            )?
            .into();
        }
        Ok(Self {
            path: path.to_owned(),
            dir,
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn open(path: &Path) -> io::Result<Self> {
        reject_unanchored(path)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn reserve(&self, bytes: u64) -> io::Result<VolumeLease> {
        crate::volume_budget::reserve_staging_file(&self.path, &self.dir, bytes)
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn reserve(&self, _bytes: u64) -> io::Result<VolumeLease> {
        reject_unanchored(&self.path)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn check(&self, lease: &VolumeLease) -> io::Result<()> {
        lease.check_staging_capacity(&self.path, &self.dir)
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn check(&self, _lease: &VolumeLease) -> io::Result<()> {
        reject_unanchored(&self.path)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(target_os = "linux")]
    pub(super) fn create(&self, lease: &VolumeLease) -> io::Result<File> {
        self.check(lease)?;
        let file = anonymous_in(&self.dir)?;
        lease.check_staging(&self.dir, &file)?;
        self.check(lease)?;
        Ok(file)
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn create(&self, _lease: &VolumeLease) -> io::Result<File> {
        reject_unanchored(&self.path)
    }
}

#[cfg(any(test, not(target_os = "linux")))]
fn reject_unanchored<T>(_path: &Path) -> io::Result<T> {
    Err(io::Error::new(
        ErrorKind::Unsupported,
        "PNG staging requires an enabled directory-handle-relative allocator (Linux O_TMPFILE)",
    ))
}

#[cfg(target_os = "linux")]
fn anonymous_in(dir: &File) -> io::Result<File> {
    use rustix::fs::{openat, Mode, OFlags};
    use std::os::unix::fs::MetadataExt;

    // Open an unnamed, non-linkable file in the already-approved directory.
    // No child name, no /proc alias, no create-by-path or unlink fallback.
    let file: File = openat(
        dir,
        ".",
        OFlags::TMPFILE | OFlags::EXCL | OFlags::RDWR | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?
    .into();
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 0 {
        return Err(io::Error::other("staging output is not an anonymous file"));
    }
    Ok(file)
}

pub(super) fn reservation([w, h]: [u32; 2], color: ColorType) -> (u64, u64) {
    // Geometry was bounded to 2048² before this point. Budget raw scanlines
    // (one filter byte each), 12.5% encoding headroom and 64 KiB fixed cost.
    // This is a policy cap, not a promise about all future PNG encoders.
    let raw = (u64::from(w) * color.samples() as u64 + 1) * u64::from(h);
    let cap = raw + raw.div_ceil(8) + (64 << 10);
    // Reserve extra filesystem/metadata headroom; admission also rounds
    // this peak up to the selected volume's allocation unit.
    (cap, cap + (64 << 10))
}

pub(super) struct CappedWriter<W> {
    inner: W,
    remaining: u64,
}
impl<W> CappedWriter<W> {
    pub(super) fn new(inner: W, remaining: u64) -> Self {
        Self { inner, remaining }
    }
}
impl<W: Write> Write for CappedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() as u64 > self.remaining {
            return Err(ErrorKind::StorageFull.into());
        }
        let n = self.inner.write(buf)?;
        self.remaining -= n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_allocator_rejects_paths_without_touching_the_filesystem() {
        // On non-Linux build targets this exercises the public constructor.
        // On Linux, exercise exactly the fail-closed branch, with strings only
        // for Windows devices/share names. No real remote path is opened.
        let open: fn(&Path) -> io::Result<ProjectionStaging> = if cfg!(target_os = "linux") {
            reject_unanchored
        } else {
            ProjectionStaging::open
        };
        let tmp = tempfile::tempdir().unwrap();
        for path in [
            tmp.path(),
            Path::new(r"C:\private\tmp"),
            Path::new(r"C:\private\NUL.txt"),
            Path::new(r"C:\private\COM1"),
            Path::new(r"C:\private\CON"),
            Path::new(r"\\.\PRN"),
            Path::new(r"\\example.invalid\share\stage"),
            Path::new(r"Z:\ambiguous"),
        ] {
            assert!(matches!(open(path), Err(e) if e.kind() == ErrorKind::Unsupported));
        }
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn anonymous_allocator_is_anchored_even_after_the_directory_name_disappears() {
        use std::os::unix::fs::MetadataExt;
        let tmp = tempfile::tempdir().unwrap();
        let selected = tmp.path().join("selected");
        let moved = tmp.path().join("moved");
        std::fs::create_dir(&selected).unwrap();
        let stage = ProjectionStaging::open(&selected).unwrap();
        let lease = crate::volume_budget::reserve_files(&selected, &selected, &[65536]).unwrap();
        std::fs::rename(&selected, &moved).unwrap();
        assert!(!selected.exists());
        // The checked operation must refuse a stale path, but the underlying
        // primitive could only create inside the still-open approved directory.
        assert!(stage.create(&lease).is_err());
        let mut anonymous = anonymous_in(&stage.dir).unwrap();
        let meta = anonymous.metadata().unwrap();
        assert_eq!(meta.dev(), stage.dir.metadata().unwrap().dev());
        assert_eq!(meta.nlink(), 0);
        anonymous.write_all(b"synthetic anchored data").unwrap();
        assert!(!selected.exists());
        assert_eq!(std::fs::read_dir(&moved).unwrap().count(), 0);
        drop(anonymous);
        drop(lease);
    }
}
