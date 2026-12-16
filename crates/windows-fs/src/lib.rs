#![cfg(windows)]
#![deny(unsafe_code)]
#![forbid(unsafe_op_in_unsafe_fn)]

//! The Windows operation unavailable in std: a directory rename that must not
//! replace an existing path and must not copy across volumes.

use std::{
    ffi::OsStr,
    fs,
    io::{self, ErrorKind},
    os::windows::ffi::OsStrExt,
    path::Path,
};

fn rooted_input(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || path.as_os_str().encode_wide().any(|unit| unit == 0) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "expected an absolute Windows path with no NUL",
        ));
    }
    Ok(())
}

fn verbatim_parent_and_leaf(path: &Path) -> io::Result<Vec<u16>> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or(ErrorKind::InvalidInput)?;
    let leaf = path.file_name().ok_or(ErrorKind::InvalidInput)?;
    // canonicalize yields a long-path-capable verbatim path on Windows. The
    // leaf must NOT be canonicalized: it may not exist and must not redirect.
    let full = fs::canonicalize(parent)?.join(leaf);
    encode_for_win32(full.as_os_str())
}

fn encode_for_win32(path: &OsStr) -> io::Result<Vec<u16>> {
    let mut units: Vec<_> = path.encode_wide().collect();
    if units.contains(&0) {
        return Err(ErrorKind::InvalidInput.into());
    }
    units.push(0);
    Ok(units)
}

/// Rename a managed directory using Windows' same-volume, no-replace operation.
/// Directory type checking is not a lock on the source identity or its parents.
/// If another process swaps a path, the OS still cannot copy or replace it.
#[allow(unsafe_code)]
pub fn rename_directory_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    rooted_input(from)?;
    rooted_input(to)?;
    if !fs::symlink_metadata(from)?.is_dir() {
        return Err(ErrorKind::NotADirectory.into());
    }
    let source = verbatim_parent_and_leaf(from)?;
    let destination = verbatim_parent_and_leaf(to)?;

    // SAFETY: both slices are owned allocations kept alive for the full call
    // and contain exactly one NUL terminator. MoveFileExW reads these buffers
    // synchronously and does not retain or write the pointers. Flags 0 opt out
    // of replacement, copying across volumes and delayed execution.
    let success = unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0) };
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
