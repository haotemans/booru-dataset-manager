//! Source-preserving import planning. A plan is a consistency check, not authority
//! to remove files. Reuse checks also run on ordinary local and provider imports.
use super::*;
use serde::Serialize;

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LocalDisposition {
    New,
    ManagedDuplicate,
    BatchDuplicate,
    InvalidImage,
    UnverifiedOriginal,
}

#[derive(Debug, Serialize)]
pub struct LocalImportCheck {
    pub path: PathBuf,
    pub status: LocalDisposition,
    pub source_sha256: Option<String>,
    pub source_bytes: Option<u64>,
    pub dimensions: Option<[u32; 2]>,
    pub media_id: Option<i64>,
    pub duplicate_of_index: Option<usize>,
    /// Only check for a sibling entry. Never read an unselected text file.
    pub txt_present: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct LocalImportPreview {
    pub items: Vec<LocalImportCheck>,
    pub new_count: usize,
    pub duplicate_count: usize,
    pub blocked_count: usize,
    /// Count each new input only once. Not an estimate of peak filesystem space.
    pub new_source_bytes: u64,
}

fn plain_entry(path: &Path, directory: bool) -> Result<(), IngestError> {
    let m = storage(fs::symlink_metadata(path))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err(IngestError::Integrity);
        }
    }
    #[cfg(unix)]
    if !directory {
        use std::os::unix::fs::MetadataExt;
        if m.nlink() != 1 {
            return Err(IngestError::Integrity);
        }
    }
    if (directory && m.is_dir()) || (!directory && m.is_file()) {
        Ok(())
    } else {
        Err(IngestError::Integrity)
    }
}

fn same_bytes(path: &Path, expected: &[u8]) -> Result<(), IngestError> {
    let mut file = storage(fs::File::open(path))?;
    let mut buffer = [0u8; 16384];
    for chunk in expected.chunks(buffer.len()) {
        storage(file.read_exact(&mut buffer[..chunk.len()]))?;
        if &buffer[..chunk.len()] != chunk {
            return Err(IngestError::Integrity);
        }
    }
    if storage(file.read(&mut buffer[..1]))? != 0 {
        return Err(IngestError::Integrity);
    }
    Ok(())
}

/// The incoming file was already hashed. Do not record a successful attachment
/// merely because a matching checksum is still present in SQLite.
pub(super) fn verify_reuse(
    repo: &SqliteCatalog,
    root: &Path,
    media: &StoredMedia,
    bytes: &[u8],
    source_sha256: &str,
    md5: &str,
) -> Result<(), IngestError> {
    // This checker is also used before considering a separately authorized
    // source move. A historical digest/working JPEG is never a managed source.
    if media.training_master.is_some() {
        return Err(IngestError::Integrity);
    }
    if media.post.file_size != 0 && media.post.file_size != bytes.len() as u64 {
        return Err(IngestError::Integrity);
    }
    let source = managed_source(repo, root, media, source_sha256, md5)?;
    same_bytes(&source, bytes)
}

/// Resolve the source, not just the displayed image. Both new and known
/// providers must check the working copy, archive ownership and pending deletes.
/// The caller must still verify the returned source bytes before attaching it.
pub(super) fn managed_source(
    repo: &SqliteCatalog,
    root: &Path,
    media: &StoredMedia,
    source_sha256: &str,
    md5: &str,
) -> Result<PathBuf, IngestError> {
    if md5.len() != 32
        || !md5.bytes().all(|b| b.is_ascii_hexdigit())
        || media.post.md5 != md5
        || media.source_digest() != Some(source_sha256)
    {
        return Err(IngestError::Integrity);
    }
    let directory = media.path.parent().ok_or(IngestError::Integrity)?;
    let originals = root.join("originals");
    let expected = originals.join(md5);
    plain_entry(&originals, true)?;
    plain_entry(&expected, true)?;
    plain_entry(directory, true)?;
    plain_entry(&media.path, false)?;
    if storage(fs::canonicalize(directory))? != storage(fs::canonicalize(expected))?
        || storage(repo.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=?1)",
            [media.id],
            |row| row.get::<_, bool>(0),
        ))?
    {
        return Err(IngestError::Integrity);
    }
    if media.edit.is_none() && media.sha256 == source_sha256 {
        return Ok(media.path.clone());
    }
    // A crop or flattened image must not stand in for an absent original.
    if media.source_sha256.is_empty()
        || !matches!(
            media.post.file_ext.as_str(),
            "png" | "jpg" | "jpeg" | "webp"
        )
    {
        return Err(IngestError::Integrity);
    }
    let mut digest = Sha256::new();
    storage(std::io::copy(
        &mut storage(fs::File::open(&media.path))?,
        &mut digest,
    ))?;
    if format!("{:x}", digest.finalize()) != media.sha256 {
        return Err(IngestError::Integrity);
    }
    let archive = if let Some(edit) = &media.edit {
        let archive = edit.source_archive.as_ref().ok_or(IngestError::Integrity)?;
        if !archive.downloaded_original
            || archive.sha256 != source_sha256
            || archive.path.parent() != Some(directory)
        {
            return Err(IngestError::Integrity);
        }
        archive.path.clone()
    } else {
        directory.join(format!("downloaded-original.{}", media.post.file_ext))
    };
    plain_entry(&archive, false)?;
    Ok(archive)
}

impl SqliteCatalog {
    /// Probe only the selected files; do not create collections, files or journals.
    pub fn preview_local_files(
        &self,
        root: &Path,
        paths: &[PathBuf],
        minimum_short_side: u32,
    ) -> Result<LocalImportPreview, IngestError> {
        self.preview_local_files_with_policy(
            root,
            paths,
            minimum_short_side,
            bdm_domain::ingest::default_flatten_transparency(),
        )
    }

    pub(crate) fn preview_local_files_with_policy(
        &self,
        root: &Path,
        paths: &[PathBuf],
        minimum_short_side: u32,
        flatten: bool,
    ) -> Result<LocalImportPreview, IngestError> {
        self.preview_local_files_impl(root, paths, minimum_short_side, flatten, false)
    }

    /// Opt-in, source-preserving training master preview. Shares the bounded
    /// pixel decoder with commit; actual encoded byte savings are checked at
    /// publication. This does not authorize a move or a delete.
    pub fn preview_local_training_masters(
        &self,
        root: &Path,
        paths: &[PathBuf],
        minimum_short_side: u32,
    ) -> Result<LocalImportPreview, IngestError> {
        self.preview_local_files_impl(root, paths, minimum_short_side, false, true)
    }

    fn preview_local_files_impl(
        &self,
        root: &Path,
        paths: &[PathBuf],
        minimum_short_side: u32,
        flatten: bool,
        training: bool,
    ) -> Result<LocalImportPreview, IngestError> {
        if !(1..=64).contains(&paths.len()) || !valid_minimum_short_side(minimum_short_side) {
            return Err(IngestError::InvalidMedia);
        }
        let canonical_root = storage(fs::canonicalize(root))?;
        let mut seen = BTreeMap::<String, usize>::new();
        let mut plan = LocalImportPreview {
            items: Vec::with_capacity(paths.len()),
            new_count: 0,
            duplicate_count: 0,
            blocked_count: 0,
            new_source_bytes: 0,
        };
        let mut unique = BTreeSet::new();
        for path in paths {
            if !path.is_absolute() || !path.is_file() || (training && !present_local_input(path)?) {
                return Err(IngestError::InvalidMedia);
            }
            let path = storage(fs::canonicalize(path))?;
            if path.starts_with(&canonical_root)
                || !unique.insert(path.clone())
                || !matches!(
                    path.extension()
                        .and_then(|x| x.to_str())
                        .map(str::to_ascii_lowercase)
                        .as_deref(),
                    Some("png" | "jpg" | "jpeg" | "webp")
                )
            {
                return Err(IngestError::InvalidMedia);
            }
            let mut item = LocalImportCheck {
                txt_present: fs::symlink_metadata(path.with_extension("txt"))
                    .map(|m| m.is_file())
                    .or_else(|e| {
                        if e.kind() == std::io::ErrorKind::NotFound {
                            Ok(false)
                        } else {
                            Err(e)
                        }
                    })
                    .ok(),
                path,
                status: LocalDisposition::InvalidImage,
                source_sha256: None,
                source_bytes: None,
                dimensions: None,
                media_id: None,
                duplicate_of_index: None,
            };
            let _source_slot = training.then(training_master::source_slot).transpose()?;
            let source = read_capped_bytes(&item.path).and_then(|bytes| {
                if let Ok(
                    format @ (image::ImageFormat::Png
                    | image::ImageFormat::Jpeg
                    | image::ImageFormat::WebP),
                ) = image::guess_format(&bytes)
                {
                    let dims = if training {
                        training_master::source_dimensions(&bytes, format)?
                    } else {
                        import_dimensions(&bytes, format)?
                    };
                    let wh = [dims.0, dims.1];
                    if training && bdm_domain::training::master_downscale_projection(wh).is_some() {
                        // A matching ordinary archived original may still be
                        // reused, but an unsupported input cannot be transcoded.
                        let eligible = match training_master::validate_pixels(
                            &bytes,
                            wh,
                            minimum_short_side,
                            format,
                        ) {
                            Ok(eligible) => eligible,
                            Err(IngestError::InvalidMedia) => false,
                            Err(e) => return Err(e),
                        };
                        if dims.0.min(dims.1) < minimum_short_side {
                            return Err(IngestError::InvalidMedia);
                        }
                        return Ok((bytes, wh, eligible));
                    }
                    let reduced = if format == image::ImageFormat::Jpeg {
                        large_jpeg::import_preview(&bytes, dims, minimum_short_side)?
                    } else if format == image::ImageFormat::WebP {
                        large_webp::import_preview(&bytes, dims, minimum_short_side)?
                    } else {
                        large_png::import_preview(&bytes, dims, minimum_short_side, flatten)?
                    };
                    if reduced.is_some() {
                        return Ok((bytes, wh, true));
                    }
                }
                let (_, image) = decode_static_image(&bytes, None, minimum_short_side)?;
                Ok((bytes, [image.width(), image.height()], true))
            });
            match source {
                Err(IngestError::InvalidMedia) => plan.blocked_count += 1,
                Err(e) => return Err(e),
                Ok((bytes, dimensions, eligible)) => {
                    let sha = format!("{:x}", Sha256::digest(&bytes));
                    let md5 = format!("{:x}", Md5::digest(&bytes));
                    item.source_sha256 = Some(sha.clone());
                    item.source_bytes = Some(bytes.len() as u64);
                    item.dimensions = Some(dimensions);
                    let existing: Option<i64> = storage(
                        self.connection
                            .query_row("SELECT id FROM media WHERE md5=?1", [&md5], |row| {
                                row.get(0)
                            })
                            .optional(),
                    )?;
                    if let Some(id) = existing {
                        let media = self.media_by_id(id)?.ok_or(IngestError::Integrity)?;
                        let master = training
                            && eligible
                            && training_master::matches_training_master(
                                &media,
                                &storage(std::path::absolute(root))?,
                                &sha,
                                &md5,
                                dimensions,
                                bytes.len(),
                            )
                            && !storage(self.connection.query_row(
                                "SELECT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=?1)",
                                [id],
                                |row| row.get::<_, bool>(0),
                            ))?;
                        if master || verify_reuse(self, root, &media, &bytes, &sha, &md5).is_ok() {
                            item.status = LocalDisposition::ManagedDuplicate;
                            item.media_id = Some(id);
                            plan.duplicate_count += 1;
                        } else {
                            item.status = LocalDisposition::UnverifiedOriginal;
                            plan.blocked_count += 1;
                        }
                    } else if !eligible {
                        plan.blocked_count += 1;
                    } else if let Some(&i) = seen.get(&md5) {
                        if plan.items[i].source_sha256.as_ref() != Some(&sha)
                            || same_bytes(&plan.items[i].path, &bytes).is_err()
                        {
                            item.status = LocalDisposition::UnverifiedOriginal;
                            plan.blocked_count += 1;
                        } else {
                            item.status = LocalDisposition::BatchDuplicate;
                            item.duplicate_of_index = Some(i);
                            plan.duplicate_count += 1;
                        }
                    } else if !matches!(fs::symlink_metadata(root.join("originals").join(&md5)),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                        || storage(self.connection.query_row(
                            "SELECT EXISTS(SELECT 1 FROM import_journal WHERE md5=?1)",
                            [&md5],
                            |row| row.get::<_, bool>(0),
                        ))?
                    {
                        item.status = LocalDisposition::UnverifiedOriginal;
                        plan.blocked_count += 1;
                    } else {
                        seen.insert(md5, plan.items.len());
                        item.status = LocalDisposition::New;
                        plan.new_count += 1;
                        plan.new_source_bytes += bytes.len() as u64;
                    }
                }
            }
            plan.items.push(item);
        }
        Ok(plan)
    }
}

#[cfg(test)]
mod tests;
