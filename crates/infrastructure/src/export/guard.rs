//! Byte equality is not output isolation. Refuse links rather than attempting
//! to "repair" an existing user-visible path. All checks are local and read-only.
use super::*;

fn conflict() -> IngestError {
    IngestError::StorageDetails(
        "导出路径包含链接、共享文件或非普通文件。请改用独立的实际目录，保留原件。".into(),
    )
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>, IngestError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return storage(Err::<Option<fs::Metadata>, _>(e)),
    };
    if meta.file_type().is_symlink() {
        return Err(conflict());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Reject all reparse points, including directory junctions.
        if meta.file_attributes() & 0x400 != 0 {
            return Err(conflict());
        }
    }
    Ok(Some(meta))
}

/// Check before directory creation too; create_dir_all follows links.
pub(super) fn directory(path: &Path) -> Result<(), IngestError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(conflict());
    }
    for dir in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if metadata(dir)?.is_some_and(|m| !m.is_dir()) {
            return Err(conflict());
        }
    }
    Ok(())
}

/// Check both the directory entry and the opened object. An unreadable or
/// unidentifiable target cannot be reused as a training output.
pub(super) fn open(path: &Path) -> Result<Option<fs::File>, IngestError> {
    directory(path.parent().ok_or(IngestError::Integrity)?)?;
    open_entry(path)
}

fn open_entry(path: &Path) -> Result<Option<fs::File>, IngestError> {
    let Some(entry) = metadata(path)? else {
        return Ok(None);
    };
    if !entry.is_file() {
        return Err(conflict());
    }
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = storage(options.open(path))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let current = storage(file.metadata())?;
        if entry.nlink() != 1
            || current.nlink() != 1
            || (entry.dev(), entry.ino()) != (current.dev(), current.ino())
        {
            return Err(conflict());
        }
    }
    #[cfg(windows)]
    {
        let current = storage(winapi_util::file::information(&file))?;
        if current.number_of_links() != 1 || current.file_attributes() & 0x400 != 0 {
            return Err(conflict());
        }
    }
    #[cfg(not(any(unix, windows)))]
    return Err(conflict());
    Ok(Some(file))
}

/// Cover all historical image extensions, the protected text and both kinds
/// of receipt before a previous operation is recovered or a new one starts.
pub(super) fn pair(root: &Path, base: &str, manifest: &Path) -> Result<(), IngestError> {
    let metadata_dir = root.join(".bdm-manifests");
    directory(&metadata_dir.join("replaced-images"))?;
    for ext in ["png", "jpg", "jpeg", "webp", "txt"] {
        open_entry(&root.join(format!("{base}.{ext}")))?;
    }
    open_entry(manifest)?;
    open_entry(&metadata_dir.join(format!("{base}.image-update.json")))?;
    Ok(())
}
