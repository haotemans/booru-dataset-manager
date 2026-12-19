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

/// Read the active per-user WinINET proxy server and bypass list when enabled.
#[allow(unsafe_code)]
pub fn system_proxy_settings() -> Option<(String, Option<String>)> {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD,
    };

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings"
        .encode_utf16()
        .chain([0])
        .collect();
    let enable_name: Vec<u16> = "ProxyEnable".encode_utf16().chain([0]).collect();
    let mut enabled: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `subkey` and `enable_name` are NUL-terminated UTF-16 slices that
    // outlive the synchronous call, and `enabled` is a 4-byte stack `u32`.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            enable_name.as_ptr(),
            RRF_RT_REG_DWORD | RRF_RT_REG_BINARY,
            std::ptr::null_mut(),
            (&mut enabled as *mut u32).cast(),
            &mut size,
        )
    };
    if status != 0 || size != 4 || enabled == 0 {
        return None;
    }
    let server = read_registry_string(&subkey, "ProxyServer")?;
    if server.trim().is_empty() {
        return None;
    }
    let bypass = read_registry_string(&subkey, "ProxyOverride");
    let bypass = bypass.filter(|s| !s.trim().is_empty());
    Some((server, bypass))
}

#[allow(unsafe_code)]
fn read_registry_string(subkey: &[u16], value_name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    let name: Vec<u16> = value_name.encode_utf16().chain([0]).collect();
    let mut bytes: u32 = 0;
    // SAFETY: passing a null buffer queries only the required byte length.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if status != 0 || bytes == 0 || bytes > 16 * 1024 {
        return None;
    }
    let mut units = vec![0u16; (bytes as usize).div_ceil(2) + 1];
    let mut cap = (units.len() * 2) as u32;
    // SAFETY: `units` owns `cap` writable bytes for the duration of the call.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            units.as_mut_ptr().cast(),
            &mut cap,
        )
    };
    if status != 0 {
        return None;
    }
    let len = (cap as usize / 2).min(units.len());
    let end = units[..len].iter().position(|&ch| ch == 0).unwrap_or(len);
    Some(String::from_utf16_lossy(&units[..end]))
}
