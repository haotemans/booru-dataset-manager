//! Staging is selected by the trusted caller, never by an image or a fallback.
//! File integrity and volume admission are independent of path authorization.
use crate::volume_budget::VolumeLease;
use png::ColorType;
use std::{
    fs::File,
    io::{self, ErrorKind, Write},
    path::{Component, Path, PathBuf},
};

/// An existing private directory the caller has authorized for disposable
/// writes. Selecting this directory does not authorize modifying any sources.
/// Open this handle at selection/approval time, not again from an untrusted path.
pub struct ProjectionStaging {
    path: PathBuf,
    dir: File,
    #[cfg(windows)]
    _parents: Vec<File>,
}

impl ProjectionStaging {
    pub fn open(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
            return Err(ErrorKind::InvalidInput.into());
        }
        #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
        {
            use rustix::fs::{openat, Mode, OFlags};
            let mut dir = File::open("/")?;
            for component in path.components() {
                if let Component::Normal(name) = component {
                    dir = openat(
                        &dir,
                        name,
                        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW,
                        Mode::empty(),
                    )?
                    .into();
                }
            }
            Ok(Self {
                path: path.to_owned(),
                dir,
            })
        }
        #[cfg(windows)]
        {
            use std::{
                fs::OpenOptions,
                os::windows::fs::{MetadataExt, OpenOptionsExt},
            };
            // Do not turn a requested local preview into network/UNC access.
            // The caller must also know a drive letter is really local (mapped
            // drives cannot be identified as local from path syntax alone).
            use std::path::Prefix;
            if !matches!(path.components().next(), Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            {
                return Err(ErrorKind::InvalidInput.into());
            }
            // Pin every directory component against rename/delete, opening
            // reparse points themselves rather than following a junction.
            let mut parents = Vec::new();
            for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
                let f = OpenOptions::new()
                    .access_mode(0)
                    .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE
                    .custom_flags(0x02000000 | 0x00200000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
                    .open(part)?;
                let m = f.metadata()?;
                if !m.is_dir() || m.file_attributes() & 0x400 != 0 {
                    return Err(ErrorKind::InvalidInput.into());
                }
                parents.push(f);
            }
            let dir = parents.pop().ok_or(ErrorKind::InvalidInput)?;
            Ok(Self {
                path: path.to_owned(),
                dir,
                _parents: parents,
            })
        }
        #[cfg(not(any(
            windows,
            target_os = "linux",
            target_os = "android",
            target_vendor = "apple"
        )))]
        {
            Err(ErrorKind::Unsupported.into())
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn create(&self, lease: &VolumeLease) -> io::Result<File> {
        lease.check(self.path())?;
        lease.check_staging(&self.dir, &self.dir)?;
        #[cfg(unix)]
        let file = {
            use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
            // Anchor creation to the approved directory, even if its name is
            // replaced between validation and creation. No path-based fallback.
            #[cfg(any(target_os = "linux", target_os = "android"))]
            let fd_root = "/proc/self/fd";
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            let fd_root = "/dev/fd";
            let f =
                tempfile::tempfile_in(Path::new(fd_root).join(self.dir.as_raw_fd().to_string()))?;
            if f.metadata()?.nlink() != 0 {
                return Err(io::Error::other("staging file was not unlinked"));
            }
            f
        };
        #[cfg(windows)]
        let file = tempfile::tempfile_in(&self.path)?;
        lease.check_staging(&self.dir, &file)?;
        lease.check(self.path())?;
        Ok(file)
    }
}

pub(super) fn reservation([w, h]: [u32; 2], color: ColorType) -> (u64, u64) {
    // Geometry was bounded to 2048² before this point. Budget raw scanlines
    // (one filter byte each), 12.5% encoding headroom and 64 KiB fixed cost.
    // This is a policy cap, not a promise about all future PNG encoders.
    let raw = (u64::from(w) * color.samples() as u64 + 1) * u64::from(h);
    let cap = raw + raw.div_ceil(8) + (64 << 10);
    // Reserve extra filesystem/metadata headroom; reserve_files also rounds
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
