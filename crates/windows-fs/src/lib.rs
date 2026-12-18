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

/// Report a fatal desktop error even when neither graphics backend could start.
/// Capture tools and headless entry points must not use this modal dialog.
#[allow(unsafe_code)]
pub fn show_desktop_error(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let text: Vec<_> = message
        .encode_utf16()
        .filter(|&ch| ch != 0)
        .chain([0])
        .collect();
    let title: Vec<_> = "Booru Dataset Manager".encode_utf16().chain([0]).collect();
    // SAFETY: both UTF-16 strings are NUL terminated and live for the entire
    // synchronous call. A null owner is allowed when no window could be made.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

/// Only local fixed drives are supported for reversible file handoff. Never
/// treat a mapped drive-letter path as an ordinary local disk.
#[allow(unsafe_code)]
pub fn local_fixed_drive(path: &Path) -> io::Result<()> {
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let drive = match path.components().next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) if d.is_ascii_alphabetic() => d,
            _ => return Err(ErrorKind::Unsupported.into()),
        },
        _ => return Err(ErrorKind::InvalidInput.into()),
    };
    rooted_input(path)?;
    let name = [u16::from(drive), 58, 92, 0];
    // SAFETY: NUL-terminated drive root is live for this synchronous query.
    if unsafe { GetDriveTypeW(name.as_ptr()) } == 3 {
        Ok(())
    } else {
        Err(ErrorKind::Unsupported.into())
    }
}

/// Move one already-open file into one already-open recovery directory. No
/// replace, no pathname-based fallback, no delete, no cross-volume copy.
/// Only fixed internal slot names; callers cannot supply a path or DOS device.
#[allow(unsafe_code)]
pub fn handoff_to_slot(file: &fs::File, directory: &fs::File, caption: bool) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FileRenameInfo, SetFileInformationByHandle};
    // FILE_RENAME_INFO with an inline WCHAR buffer. The union starts with
    // zero flags (ReplaceIfExists == FALSE); RootDirectory binds the lookup.
    #[repr(C)]
    struct Rename {
        flags: u32,
        root: *mut std::ffi::c_void,
        bytes: u32,
        name: [u16; 16],
    }
    let slot = if caption {
        "source-caption"
    } else {
        "source-image"
    };
    let mut info = Rename {
        flags: 0,
        root: directory.as_raw_handle(),
        bytes: (slot.len() * 2) as u32,
        name: [0; 16],
    };
    for (out, unit) in info.name.iter_mut().zip(slot.encode_utf16()) {
        *out = unit;
    }
    // SAFETY: the repr(C) prefix matches FILE_RENAME_INFO on 32/64-bit
    // Windows. The synchronous call borrows both handles and the initialized,
    // aligned name buffer for the lifetime of this call only.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            std::ptr::from_ref(&info).cast(),
            std::mem::size_of::<Rename>() as u32,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
