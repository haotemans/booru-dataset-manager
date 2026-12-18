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
            let (letter, components) = windows_components(path)?;
            let mut path = local_windows_root(bdm_windows_fs::drive_type(letter)?, || {
                bdm_windows_fs::mounted_volume_root(letter)
            })?;
            let open_directory = |path: &Path| -> io::Result<File> {
                // A real read access participates in Windows' sharing checks.
                // No FILE_SHARE_WRITE or FILE_SHARE_DELETE: refuse writable/
                // replaceable ancestors, not just a reparse point at the leaf.
                let file = OpenOptions::new()
                    .read(true)
                    .share_mode(0x1) // FILE_SHARE_READ
                    .custom_flags(0x02000000 | 0x00200000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
                    .open(path)?;
                let meta = file.metadata()?;
                if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
                    return Err(ErrorKind::InvalidInput.into());
                }
                Ok(file)
            };
            let mut parents = vec![open_directory(&path)?];
            for name in components {
                path.push(name);
                parents.push(open_directory(&path)?);
            }
            let dir = parents.pop().ok_or(ErrorKind::InvalidInput)?;
            Ok(Self {
                path,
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

#[cfg(any(windows, test))]
fn local_windows_root<T>(
    kind: u32,
    verified_guid: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    // GetDriveTypeW: DRIVE_REMOVABLE, DRIVE_FIXED, DRIVE_RAMDISK. Drive letters
    // alone are not authoritative. Unknown, no root, remote, optical and any
    // new/unrecognized category must fail before looking up a volume name.
    if matches!(kind, 2 | 3 | 6) {
        verified_guid()
    } else {
        Err(io::Error::new(
            ErrorKind::InvalidInput,
            "local writable staging volume required",
        ))
    }
}

#[cfg(windows)]
fn windows_components(path: &Path) -> io::Result<(u8, Vec<&std::ffi::OsStr>)> {
    use std::{os::windows::ffi::OsStrExt, path::Prefix};

    let mut parts = path.components();
    let letter = match parts.next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(n) | Prefix::VerbatimDisk(n) => n,
            _ => return Err(ErrorKind::InvalidInput.into()),
        },
        _ => return Err(ErrorKind::InvalidInput.into()),
    };
    if parts.next() != Some(Component::RootDir) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let tail = parts
        .map(|part| -> io::Result<_> {
            let Component::Normal(name) = part else {
                return Err(ErrorKind::InvalidInput.into());
            };
            // Rebinding to a verbatim GUID path must not change interpretation
            // (trailing dot/space aliases, alternative separators, ADS, etc.).
            let units = name.encode_wide().collect::<Vec<_>>();
            if units.last().is_none_or(|&c| matches!(c, 0x20 | 0x2e))
                || units
                    .iter()
                    .any(|&c| c <= 31 || b"\\/:*?\"<>|".iter().any(|&b| c == u16::from(b)))
            {
                return Err(ErrorKind::InvalidInput.into());
            }
            Ok(name)
        })
        .collect::<io::Result<Vec<_>>>()?;
    // A volume root is not a private staging directory.
    if tail.is_empty() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok((letter, tail))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_admission_does_not_resolve_remote_unknown_unmounted_or_optical_roots() {
        for kind in [0, 1, 4, 5, 7, u32::MAX] {
            let result: io::Result<()> = local_windows_root(kind, || panic!("denied root queried"));
            assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidInput);
        }
        for kind in [2, 3, 6] {
            assert_eq!(
                local_windows_root(kind, || Ok("guid-volume")).unwrap(),
                "guid-volume"
            );
            let unready: io::Result<()> =
                local_windows_root(kind, || Err(ErrorKind::NotFound.into()));
            assert_eq!(unready.unwrap_err().kind(), ErrorKind::NotFound);
        }
    }

    #[cfg(windows)]
    #[test]
    fn only_absolute_drive_subdirectories_are_rebound_as_components() {
        use std::ffi::OsStr;
        for path in [r"C:\private\stage", r"\\?\D:\private\stage"] {
            let (letter, components) = windows_components(Path::new(path)).unwrap();
            assert!(matches!(letter, b'C' | b'D'));
            assert_eq!(components, [OsStr::new("private"), OsStr::new("stage")]);
        }
        for path in [
            r"C:\",
            r"\\?\D:\",
            r"C:private",
            r"C:\a\..\stage",
            r"C:\tmp.",
            r"C:\private:stream",
            r"\\server\share\tmp",
            r"\\?\UNC\server\share\tmp",
            r"\\.\C:\tmp",
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\tmp",
        ] {
            assert!(windows_components(Path::new(path)).is_err(), "{path}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_stages_on_resolved_volume_guid_and_closes_disposable_file() {
        let dir = tempfile::tempdir().unwrap();
        let staging = ProjectionStaging::open(dir.path()).unwrap();
        assert!(staging.path().to_str().unwrap().starts_with(r"\\?\Volume{"));
        let lease =
            crate::volume_budget::reserve_files(staging.path(), staging.path(), &[128 << 10])
                .unwrap();
        let mut file = staging.create(&lease).unwrap();
        file.write_all(b"synthetic disposable preview evidence")
            .unwrap();
        drop(file);
        drop(lease);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
