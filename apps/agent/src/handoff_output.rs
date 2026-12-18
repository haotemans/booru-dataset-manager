//! Delivery of a derived CLI preview is distinct from the already committed
//! work receipt. Do not publish by renaming or deleting a temporary pathname.
use bdm_infrastructure::agent::isolated_edit_output;
use same_file::Handle;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub(super) struct Destination<'a> {
    library: &'a Path,
    path: PathBuf,
    parent_id: Handle,
}

fn invalid() -> io::Error {
    io::Error::other(
        "Handoff requires a stable, isolated preview directory and a verified new file",
    )
}

// Match the repository's portable Windows device-name rules. In particular,
// a colon is not a normal filename character for a new independent preview.
fn portable_leaf(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "AUX" | "NUL" | "PRN" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|s| {
            matches!(
                s,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

impl<'a> Destination<'a> {
    pub(super) fn prepare(library: &'a Path, path: PathBuf) -> io::Result<Self> {
        let leaf = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(invalid)?;
        if !portable_leaf(leaf) {
            return Err(invalid());
        }
        let parent = path.parent().ok_or_else(invalid)?;
        if !isolated_edit_output(library, parent) {
            return Err(invalid());
        }
        let parent_id = Handle::from_path(parent)?;
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
            Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        }
        // Resolve write access before the finish/claim without publishing a placeholder.
        drop(tempfile::tempfile_in(parent)?);
        let destination = Self {
            library,
            path,
            parent_id,
        };
        destination.check_parent()?;
        Ok(destination)
    }

    fn check_parent(&self) -> io::Result<()> {
        let parent = self.path.parent().ok_or_else(invalid)?;
        if !isolated_edit_output(self.library, parent)
            || self.parent_id != Handle::from_path(parent)?
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn check_file(&self, id: &Handle) -> io::Result<()> {
        self.check_parent()?;
        let entry = fs::symlink_metadata(&self.path)?;
        if !entry.is_file() {
            return Err(invalid());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if entry.file_attributes() & 0x400 != 0 {
                return Err(invalid());
            }
        }
        if *id != Handle::from_path(&self.path)? {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn deliver(self, bytes: &[u8], expected_sha: Option<&str>) -> io::Result<()> {
        let expected_sha = expected_sha.ok_or_else(invalid)?;
        self.check_parent()?;
        let mut options = File::options();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1); // Only concurrent reads; no write or delete sharing.
        }
        let mut file = options.open(&self.path)?;
        let id = Handle::from_file(file.try_clone()?)?;
        self.check_file(&id)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        self.check_file(&id)?;
        // Read the file at the published name, not just the write handle. Retain
        // both handles and check their identities before reading any bytes.
        let delivered = Handle::from_file(File::open(&self.path)?)?;
        if delivered != id {
            return Err(invalid());
        }
        let mut hash = Sha256::new();
        let count = io::copy(
            &mut delivered.as_file().take(bytes.len() as u64 + 1),
            &mut hash,
        )?;
        if count != bytes.len() as u64 || format!("{:x}", hash.finalize()) != expected_sha {
            return Err(invalid());
        }
        self.check_file(&id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_occupant_is_not_replaced_or_truncated() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("library");
        let previews = root.path().join("previews");
        fs::create_dir(&library).unwrap();
        fs::create_dir(&previews).unwrap();
        let path = previews.join("next.jpg");
        let destination = Destination::prepare(&library, path.clone()).unwrap();
        fs::write(&path, b"occupied").unwrap();
        assert_eq!(
            destination
                .deliver(b"expected", Some("unused"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(path).unwrap(), b"occupied");
        assert_eq!(previews.read_dir().unwrap().count(), 1);
    }

    #[test]
    fn mismatched_preview_digest_is_not_reported_as_delivered() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("library");
        let previews = root.path().join("previews");
        fs::create_dir(&library).unwrap();
        fs::create_dir(&previews).unwrap();
        let path = previews.join("next.jpg");
        let destination = Destination::prepare(&library, path.clone()).unwrap();
        assert!(destination
            .deliver(b"fixture preview", Some(&"0".repeat(64)))
            .is_err());
        // Unknown output paths must never be blindly cleaned up.
        assert_eq!(fs::read(path).unwrap(), b"fixture preview");
    }
}
