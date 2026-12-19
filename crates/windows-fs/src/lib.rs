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

// Volume capabilities must come from the pinned handle, not a drive letter
// that might name the wrong volume or a mounted directory.
#[allow(unsafe_code)]
pub fn require_ntfs(file: &fs::File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;

    let mut name = [0_u16; 261];
    // SAFETY: the caller retains its File, and the only output is this
    // correctly-sized, writable UTF-16 buffer. Other outputs are optional.
    let success = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    check_ntfs_name(&name)
}

fn check_ntfs_name(name: &[u16]) -> io::Result<()> {
    const NTFS: &[u16] = &[b'N' as u16, b'T' as u16, b'F' as u16, b'S' as u16, 0];
    if name.starts_with(NTFS) {
        Ok(())
    } else {
        Err(io::Error::new(
            ErrorKind::Unsupported,
            "Recovery handoff requires a verified NTFS volume",
        ))
    }
}

/// Move one already-open file into one already-open recovery directory. No
/// replace, no pathname-based fallback, no delete, no cross-volume copy.
/// Only fixed internal slot names; callers cannot supply a path or DOS device.
#[allow(unsafe_code)]
pub fn handoff_image_to_slot(file: &fs::File, directory: &fs::File) -> io::Result<()> {
    use std::{ffi::c_void, os::windows::io::AsRawHandle};

    require_ntfs(file)?;
    require_ntfs(directory)?;

    // The hosted Windows runner returned ERROR_INVALID_PARAMETER for the
    // handle-relative Win32 FileRenameInfo request. Do not fall back to an
    // absolute destination, which would lose the verified directory anchor.
    // Use the documented native FileRenameInformation handle operation.
    const FILE_RENAME_INFORMATION: i32 = 10;
    const FILE_MODE_INFORMATION: i32 = 16;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
    const STATUS_PENDING: i32 = 0x103;

    #[repr(C)]
    #[derive(Default)]
    struct IoStatus {
        // The native union contains NTSTATUS or a pointer.
        status_or_pointer: usize,
        information: usize,
    }
    #[repr(C)]
    struct Rename {
        replace: u8,
        root: *mut c_void,
        name_bytes: u32,
        name: [u16; 16],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationFile(
            file: *mut c_void,
            status: *mut IoStatus,
            information: *mut c_void,
            length: u32,
            class: i32,
        ) -> i32;
        fn NtSetInformationFile(
            file: *mut c_void,
            status: *mut IoStatus,
            information: *mut c_void,
            length: u32,
            class: i32,
        ) -> i32;
        fn RtlNtStatusToDosError(status: i32) -> u32;
    }
    fn os_status(status: i32) -> io::Error {
        // SAFETY: status is passed by value; no pointer or borrowed data.
        io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32)
    }

    // FileModeInformation reports the mode on the *open handle*. Check it,
    // rather than trusting future callers not to supply an overlapped handle.
    let mut query_status = Box::new(IoStatus::default());
    let mut mode = Box::new(0_u32);
    // SAFETY: live File and two correctly aligned writable output buffers.
    let queried = unsafe {
        NtQueryInformationFile(
            file.as_raw_handle(),
            &mut *query_status,
            std::ptr::from_mut(&mut *mode).cast(),
            std::mem::size_of::<u32>() as u32,
            FILE_MODE_INFORMATION,
        )
    };
    if queried == STATUS_PENDING {
        // Do not free buffers if an unexpected asynchronous implementation
        // may still reference them. No rename has been scheduled in this case.
        let _ = Box::leak(query_status);
        let _ = Box::leak(mode);
        return Err(ErrorKind::Unsupported.into());
    }
    if queried != 0 {
        return Err(os_status(queried));
    }
    if *mode & FILE_SYNCHRONOUS_IO_NONALERT == 0 {
        return Err(ErrorKind::Unsupported.into());
    }

    let slot = "source-image";
    let mut info = Box::new(Rename {
        replace: 0,
        root: directory.as_raw_handle(),
        name_bytes: (slot.len() * 2) as u32,
        name: [0; 16],
    });
    for (out, unit) in info.name.iter_mut().zip(slot.encode_utf16()) {
        *out = unit;
    }
    let mut io_status = Box::new(IoStatus::default());
    // SAFETY: both handles stay open and the source handle was verified
    // synchronous and non-alertable. The inline UTF-16 filename has an exact
    // length and is relative to the pinned recovery directory handle. A
    // zero ReplaceIfExists preserves a pre-existing destination.
    let status = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut *io_status,
            std::ptr::from_mut(&mut *info).cast(),
            std::mem::size_of::<Rename>() as u32,
            FILE_RENAME_INFORMATION,
        )
    };
    if status == STATUS_PENDING {
        // A non-alertable synchronous file must not return pending. Still
        // fail closed and retain buffers, letting the recovery journal
        // materialize the state rather than claiming a move happened.
        let _ = Box::leak(io_status);
        let _ = Box::leak(info);
        return Err(ErrorKind::Unsupported.into());
    }
    if status == 0 {
        Ok(())
    } else {
        Err(os_status(status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_label_is_exact_not_a_prefix_or_family() {
        for (filesystem, expected) in [
            ("NTFS", true),
            ("NTFSx", false),
            ("FAT32", false),
            ("exFAT", false),
            ("ReFS", false),
            ("", false),
        ] {
            let name: Vec<u16> = filesystem.encode_utf16().chain([0, 0]).collect();
            assert_eq!(check_ntfs_name(&name).is_ok(), expected, "{filesystem}");
        }
        assert!(check_ntfs_name(&[78, 84, 70, 83]).is_err());
    }
}
