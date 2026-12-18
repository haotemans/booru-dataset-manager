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

fn drive_root(letter: u8) -> io::Result<[u16; 4]> {
    if !letter.is_ascii_alphabetic() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok([letter.into(), b':' as u16, b'\\' as u16, 0])
}

/// Classify a DOS drive by its root, without opening any descendant paths.
/// See Win32 GetDriveTypeW for the documented DRIVE_* values.
#[allow(unsafe_code)]
pub fn drive_type(letter: u8) -> io::Result<u32> {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let root = drive_root(letter)?;
    let _quiet = FailCriticalErrors::on_this_thread()?;
    // SAFETY: root is a live, NUL-terminated drive root with a trailing backslash.
    Ok(unsafe { GetDriveTypeW(root.as_ptr()) })
}

/// Resolve an already classified local DOS drive to its persistent volume
/// name. Never pass the mutable drive-letter alias to subsequent operations.
#[allow(unsafe_code)]
pub fn mounted_volume_root(letter: u8) -> io::Result<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetVolumeInformationW, GetVolumeNameForVolumeMountPointW,
    };
    use windows_sys::Win32::System::SystemServices::FILE_READ_ONLY_VOLUME;
    let root = drive_root(letter)?;
    let _quiet = FailCriticalErrors::on_this_thread()?;
    let mut name = [0u16; 64];
    // SAFETY: the root is NUL-terminated; the output buffer has the specified size.
    if unsafe {
        GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let len = name
        .iter()
        .position(|&unit| unit == 0)
        .ok_or(ErrorKind::InvalidData)?;
    let guid = std::ffi::OsString::from_wide(&name[..len]);
    let guid = guid.to_str().ok_or(ErrorKind::InvalidData)?;
    let value = guid
        .strip_prefix(r"\\?\Volume{")
        .and_then(|s| s.strip_suffix(r"}\"))
        .ok_or(ErrorKind::InvalidData)?;
    if value.len() != 36
        || !value.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err(ErrorKind::InvalidData.into());
    }
    // A SUBST drive may denote a directory below the true root. Never
    // reinterpret such a relative suffix as a different directory on the
    // underlying volume. Both names must address the exact same OS device.
    let dos = String::from_utf16(&root[..2]).map_err(|_| ErrorKind::InvalidData)?;
    let volume_name = &guid[4..guid.len() - 1]; // Strip the validated \\?\ and trailing \.
    if device_target(&dos)? != device_target(volume_name)? {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut flags = 0;
    // SAFETY: `name` is a verified volume GUID root with a trailing backslash;
    // optional outputs are null, and the flags pointer is valid for one u32.
    let ready = unsafe {
        GetVolumeInformationW(
            name.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut flags,
            std::ptr::null_mut(),
            0,
        )
    };
    if ready == 0 {
        return Err(io::Error::last_os_error());
    }
    if flags & FILE_READ_ONLY_VOLUME != 0 {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(std::path::PathBuf::from(guid))
}

#[allow(unsafe_code)]
fn device_target(device: &str) -> io::Result<Vec<u16>> {
    use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
    let name = encode_for_win32(OsStr::new(device))?;
    let mut mappings = [0u16; 1024];
    // SAFETY: name is NUL-terminated, mappings is writable for its stated size.
    let n = unsafe { QueryDosDeviceW(name.as_ptr(), mappings.as_mut_ptr(), mappings.len() as u32) }
        as usize;
    if n == 0 {
        return Err(io::Error::last_os_error());
    }
    // Win32 returns the current mapping first, before any prior mappings.
    let current = mappings.get(..n).ok_or(ErrorKind::InvalidData)?;
    let len = current
        .iter()
        .position(|&c| c == 0)
        .filter(|&n| n > 0)
        .ok_or(ErrorKind::InvalidData)?;
    Ok(current[..len].to_vec())
}

// Checking an empty/removable volume must return an error, not display the
// Win32 "insert disk" dialog or change error handling for other threads.
struct FailCriticalErrors(u32, std::marker::PhantomData<*const ()>);

impl FailCriticalErrors {
    #[allow(unsafe_code)]
    fn on_this_thread() -> io::Result<Self> {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            GetThreadErrorMode, SetThreadErrorMode, SEM_FAILCRITICALERRORS,
        };
        // SAFETY: these calls only affect the calling thread. `old` is a
        // live output buffer for a single mode value.
        let mut old = 0;
        let ok =
            unsafe { SetThreadErrorMode(GetThreadErrorMode() | SEM_FAILCRITICALERRORS, &mut old) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(old, std::marker::PhantomData))
    }
}

impl Drop for FailCriticalErrors {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: the original mode was returned by Win32 on this same
        // thread. No old-mode output is needed when restoring.
        unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::SetThreadErrorMode(
                self.0,
                std::ptr::null_mut(),
            );
        }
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
