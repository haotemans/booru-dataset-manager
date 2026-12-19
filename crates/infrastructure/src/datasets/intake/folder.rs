//! Source-preserving recursive intake. Scanning freezes a private, disk-backed
//! manifest. Confirmation reads only manifest rows; it never rescans for work.
use super::*;
use sha2::{Digest, Sha256};
use std::{ffi::OsString, io::ErrorKind};

pub const FOLDER_PAGE_SIZE: usize = 32;
const SCAN_WRITE_ROWS: usize = 64;

pub struct FolderReview {
    // Drop SQLite before removing its files (especially on Windows).
    manifest: Connection,
    _scratch: tempfile::TempDir,
    folder: PathBuf,
    library: PathBuf,
    target: (i64, i64),
    catalog: (u64, u64, SystemTime),
    minimum: u32,
    flatten: bool,
    count: usize,
    skipped: usize,
    missing_txt: usize,
    empty_txt: usize,
}

impl FolderReview {
    pub fn folder(&self) -> &Path {
        &self.folder
    }
    pub fn len(&self) -> usize {
        self.count
    }
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
    pub fn skipped(&self) -> usize {
        self.skipped
    }
    pub fn missing_txt(&self) -> usize {
        self.missing_txt
    }
    pub fn empty_txt(&self) -> usize {
        self.empty_txt
    }
    /// Bounded even for a very large manifest. Page indices are UI-only.
    pub fn page(&self, index: usize) -> Result<Vec<Review>> {
        let offset = index.saturating_mul(FOLDER_PAGE_SIZE);
        if offset >= self.count {
            return Ok(vec![]);
        }
        let mut query = storage(self.manifest.prepare_cached(
            "SELECT path,sha256,bytes,width,height,duplicate,caption FROM reviewed
             WHERE seq>?1 ORDER BY seq LIMIT ?2",
        ))?;
        let rows = storage(query.query_map(
            params![offset as i64, FOLDER_PAGE_SIZE as i64],
            |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    [r.get(3)?, r.get(4)?],
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        ))?;
        rows.map(|row| {
            let (native, sha256, bytes, dimensions, duplicate, caption) = storage(row)?;
            Ok(Review {
                catalog: self.catalog,
                library: self.library.clone(),
                dataset_id: self.target.0,
                revision: self.target.1,
                path: PathBuf::from(decode_path(native)?),
                sha256,
                bytes,
                dimensions,
                duplicate,
                caption,
                minimum: self.minimum,
                flatten: self.flatten,
            })
        })
        .collect()
    }
}

/// Previously committed members remain attached when a later item fails.
pub struct FolderReceipt {
    pub completed: usize,
    pub total: usize,
    pub stopped: Option<(PathBuf, IngestError)>,
}

#[cfg(unix)]
fn encode_path(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(unix)]
fn decode_path(path: Vec<u8>) -> Result<OsString> {
    use std::os::unix::ffi::OsStringExt;
    Ok(OsString::from_vec(path))
}

#[cfg(windows)]
fn encode_path(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(windows)]
fn decode_path(path: Vec<u8>) -> Result<OsString> {
    use std::os::windows::ffi::OsStringExt;
    let (words, tail) = path.as_chunks::<2>();
    if !tail.is_empty() {
        return Err(IngestError::Integrity);
    }
    Ok(OsString::from_wide(
        &words
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect::<Vec<_>>(),
    ))
}

#[cfg(not(any(unix, windows)))]
fn encode_path(path: &Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

#[cfg(not(any(unix, windows)))]
fn decode_path(path: Vec<u8>) -> Result<OsString> {
    String::from_utf8(path)
        .map(OsString::from)
        .map_err(|_| IngestError::Integrity)
}

fn check_dir(path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(IngestError::InvalidMedia);
    }
    for parent in path.ancestors() {
        if !crate::ingest::publication::present(parent, true)? {
            return Err(IngestError::Integrity);
        }
    }
    Ok(())
}

fn reviewed_caption_key(content: Option<&str>) -> String {
    // A missing or empty TXT never requests a Caption override in folder mode.
    content
        .filter(|text| !text.is_empty())
        .map(|text| format!("{:x}", Sha256::digest(text.as_bytes())))
        .unwrap_or_default()
}

fn reparse(entry: &fs::DirEntry) -> Result<bool> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Ok(storage(entry.metadata())?.file_attributes() & 0x400 != 0)
    }
    #[cfg(not(windows))]
    {
        Ok(storage(entry.file_type())?.is_symlink())
    }
}

impl SqliteCatalog {
    pub fn preview_dataset_folder(
        &self,
        library: &Path,
        target: (i64, i64),
        folder: &Path,
        read_txt: bool,
        minimum: u32,
        flatten: bool,
    ) -> Result<FolderReview> {
        check_dir(folder)?;
        let folder = storage(folder.canonicalize())?;
        let library = storage(library.canonicalize())?;
        if folder.starts_with(&library) {
            return Err(IngestError::InvalidMedia);
        }
        if !initialized(&self.connection, false)? {
            return Err(incompatible());
        }
        check(&self.connection, target.0, Some(target.1))?;
        let catalog = self
            .connection
            .path()
            .and_then(|p| CatalogObserver::file_identity(Path::new(p)))
            .ok_or(IngestError::Integrity)?;
        let mut scratch_builder = tempfile::Builder::new();
        scratch_builder.prefix("bdm-folder-review-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            scratch_builder.permissions(fs::Permissions::from_mode(0o700));
        }
        // On Windows inherit the current user's LocalAppData ACL rather
        // than putting private Caption text in an arbitrary TMP override.
        #[cfg(all(windows, not(test)))]
        let scratch = {
            let state = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .ok_or(IngestError::Integrity)?;
            check_dir(&state)?;
            storage(scratch_builder.tempdir_in(state))?
        };
        #[cfg(not(all(windows, not(test))))]
        let scratch = storage(scratch_builder.tempdir())?;
        let mut db = storage(Connection::open(scratch.path().join("review.sqlite3")))?;
        storage(db.execute_batch(
            "PRAGMA journal_mode=DELETE;
             PRAGMA synchronous=FULL;
             PRAGMA temp_store=FILE;
             PRAGMA cache_size=-1024;
             CREATE TABLE pending_dirs (path BLOB PRIMARY KEY) WITHOUT ROWID;
             CREATE TABLE reviewed (
                seq INTEGER PRIMARY KEY, path BLOB NOT NULL, sha256 TEXT NOT NULL,
                bytes INTEGER NOT NULL, width INTEGER NOT NULL, height INTEGER NOT NULL,
                duplicate INTEGER, caption TEXT);
             CREATE TABLE stems (path BLOB PRIMARY KEY) WITHOUT ROWID;
             CREATE TABLE seen (sha256 TEXT PRIMARY KEY, caption_digest TEXT NOT NULL) WITHOUT ROWID;
             CREATE TABLE applied (sha256 TEXT PRIMARY KEY, media_id INTEGER NOT NULL) WITHOUT ROWID;",
        ))?;
        storage(db.execute(
            "INSERT INTO pending_dirs VALUES(?1)",
            [encode_path(&folder)],
        ))?;
        let mut count = 0;
        let mut skipped = 0;
        let mut missing_txt = 0;
        let mut empty_txt = 0;
        // Charge manifest and local rollback journal growth in increments. No
        // arbitrary number-of-files or cumulative-source-byte ceiling.
        let budget = 16 << 20;
        let mut tx = storage(db.transaction())?;
        let mut lease = storage(crate::volume_budget::reserve_existing(
            scratch.path(),
            budget,
        ))?;
        let mut writes = 0;
        loop {
            // A tree can contain any number of empty directories too.
            if writes >= SCAN_WRITE_ROWS {
                storage(lease.check(scratch.path()))?;
                storage(tx.commit())?;
                drop(lease);
                lease = storage(crate::volume_budget::reserve_existing(
                    scratch.path(),
                    budget,
                ))?;
                tx = storage(db.transaction())?;
                writes = 0;
            }
            let pending: Option<Vec<u8>> = storage(
                tx.query_row(
                    "SELECT path FROM pending_dirs ORDER BY path LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .optional(),
            )?;
            let Some(key) = pending else { break };
            let dir = PathBuf::from(decode_path(key.clone())?);
            check_dir(&dir)?;
            if !dir.starts_with(&folder) || dir.starts_with(&library) {
                return Err(IngestError::Integrity);
            }
            storage(tx.execute("DELETE FROM pending_dirs WHERE path=?1", [key]))?;
            writes += 1;
            for entry in storage(fs::read_dir(&dir))? {
                let entry = storage(entry)?;
                let path = entry.path();
                let kind = storage(entry.file_type())?;
                if reparse(&entry)? || path.starts_with(&library) {
                    skipped += 1;
                    continue;
                }
                if kind.is_dir() {
                    storage(
                        tx.execute("INSERT INTO pending_dirs VALUES(?1)", [encode_path(&path)]),
                    )?;
                } else if !kind.is_file()
                    || !path
                        .extension()
                        .and_then(|p| p.to_str())
                        .is_some_and(|ext| {
                            ["png", "jpg", "jpeg", "webp"]
                                .iter()
                                .any(|suffix| ext.eq_ignore_ascii_case(suffix))
                        })
                {
                    skipped += 1;
                    continue;
                } else {
                    let paired = read_txt
                        && match fs::symlink_metadata(path.with_extension("txt")) {
                            Err(e) if e.kind() == ErrorKind::NotFound => false,
                            metadata => {
                                storage(metadata)?;
                                true
                            }
                        };
                    if read_txt && !paired {
                        missing_txt += 1;
                    }
                    if paired {
                        let canonical = storage(path.with_extension("txt").canonicalize())?;
                        if !canonical.starts_with(&folder)
                            || storage(tx.execute(
                                "INSERT OR IGNORE INTO stems VALUES(?1)",
                                [encode_path(&canonical)],
                            ))? == 0
                        {
                            return Err(err("move_caption_shared", "More than one image shares a TXT, or the TXT is outside the selected tree."));
                        }
                    }
                    check_dir(&dir)?;
                    let item = self
                        .preview_dataset_image(&library, target, &path, paired, minimum, flatten)?;
                    if item.path != path || item.catalog != catalog {
                        return Err(IngestError::Integrity);
                    }
                    if item.caption.as_deref() == Some("") {
                        empty_txt += 1;
                    }
                    let digest = reviewed_caption_key(item.caption.as_deref());
                    storage(tx.execute(
                        "INSERT OR IGNORE INTO seen VALUES(?1,?2)",
                        params![item.sha256, digest],
                    ))?;
                    let saved: String = storage(tx.query_row(
                        "SELECT caption_digest FROM seen WHERE sha256=?1",
                        [&item.sha256],
                        |r| r.get(0),
                    ))?;
                    if saved != digest {
                        return Err(err(
                            "local_caption_conflict",
                            "Identical images have different captions.",
                        ));
                    }
                    let [width, height] = item.dimensions;
                    // Freeze discovery order. Preview and execution use the
                    // same row sequence even if enumeration order changes.
                    storage(tx.execute(
                        "INSERT INTO reviewed(path,sha256,bytes,width,height,duplicate,caption) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                        params![encode_path(&item.path),item.sha256,item.bytes,width,height,item.duplicate,item.caption],
                    ))?;
                    count += 1;
                }
                writes += 1;
                if writes >= SCAN_WRITE_ROWS {
                    storage(lease.check(scratch.path()))?;
                    storage(tx.commit())?;
                    drop(lease);
                    lease = storage(crate::volume_budget::reserve_existing(
                        scratch.path(),
                        budget,
                    ))?;
                    tx = storage(db.transaction())?;
                    writes = 0;
                }
            }
        }
        storage(tx.commit())?;
        if count == 0 {
            return Err(IngestError::InvalidMedia);
        }
        check(&self.connection, target.0, Some(target.1))?;
        Ok(FolderReview {
            manifest: db,
            _scratch: scratch,
            folder,
            library,
            target,
            catalog,
            minimum,
            flatten,
            count,
            skipped,
            missing_txt,
            empty_txt,
        })
    }

    pub fn import_dataset_folder(&mut self, plan: FolderReview) -> FolderReceipt {
        let total = plan.len();
        let mut completed = 0;
        let mut revision = plan.target.1;
        let mut path = plan.folder.clone();
        let result = (|| -> Result<()> {
            for page in 0..total.div_ceil(FOLDER_PAGE_SIZE) {
                for mut item in plan.page(page)? {
                    path = item.path.clone();
                    if !path.starts_with(&plan.folder) || path.starts_with(&plan.library) {
                        return Err(IngestError::Integrity);
                    }
                    check_dir(path.parent().ok_or(IngestError::Integrity)?)?;
                    // Advance only to the revision returned from OUR own
                    // transaction; never silently rebase another writer's edits.
                    item.revision = revision;
                    if item.duplicate.is_none() {
                        item.duplicate = storage(
                            plan.manifest
                                .query_row(
                                    "SELECT media_id FROM applied WHERE sha256=?1",
                                    [&item.sha256],
                                    |r| r.get(0),
                                )
                                .optional(),
                        )?;
                    }
                    let (id, next_revision) =
                        self.copy_dataset_image_revision_with_blank_policy(&item, false)?;
                    completed += 1;
                    revision = next_revision;
                    storage(plan.manifest.execute(
                        "INSERT OR IGNORE INTO applied VALUES(?1,?2)",
                        params![item.sha256, id],
                    ))?;
                }
            }
            Ok(())
        })();
        FolderReceipt {
            completed,
            total,
            stopped: result.err().map(|e| (path, e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample;
    use super::*;

    fn fixture_folder(source: &Path) -> PathBuf {
        let folder = source.with_file_name("图文");
        fs::create_dir(&folder).unwrap();
        fs::copy(source, folder.join("a.png")).unwrap();
        fs::write(folder.join("a.txt"), "画面 A\r\n").unwrap();
        folder
    }
    fn read_caption(
        repo: &mut SqliteCatalog,
        root: &Path,
        dataset_id: i64,
        media_id: i64,
    ) -> serde_json::Value {
        repo.dataset(
            root,
            Command::MemberText {
                dataset_id,
                media_id,
                kind: TextKind::Caption,
            },
        )
        .unwrap()
    }

    #[test]
    fn recursive_folder_imports_1024_pairs_and_persists_after_catalog_reopen() {
        let (mut f, root, source, dataset) = sample();
        let folder = source.with_file_name("导入");
        for group in 0..16 {
            let child = folder.join(format!("第 {group} 组")).join("图文");
            fs::create_dir_all(&child).unwrap();
            for i in 0..64 {
                let path = child.join(format!("图片 {i}.png"));
                image::RgbImage::from_pixel(12, 10, image::Rgb([group, i, 31]))
                    .save(&path)
                    .unwrap();
                fs::write(
                    path.with_extension("txt"),
                    format!("Caption {group}/{i}\r\n"),
                )
                .unwrap();
            }
        }
        let no_txt = folder.join("缺词.png");
        fs::copy(&source, &no_txt).unwrap();
        let empty_txt = folder.join("第一组").join("空词.png");
        fs::create_dir(empty_txt.parent().unwrap()).unwrap();
        image::RgbImage::from_pixel(12, 10, image::Rgb([200, 100, 31]))
            .save(&empty_txt)
            .unwrap();
        fs::write(empty_txt.with_extension("txt"), b"").unwrap();
        let before = f.repo.connection.total_changes();
        let plan = f
            .repo
            .preview_dataset_folder(&root, (dataset, 1), &folder, true, 1, false)
            .unwrap();
        assert_eq!(plan.len(), 1026);
        assert_eq!((plan.missing_txt(), plan.empty_txt()), (1, 1));
        assert_eq!(plan.page(0).unwrap().len(), FOLDER_PAGE_SIZE);
        assert_eq!(plan.page(32).unwrap().len(), 2);
        assert!(plan.page(33).unwrap().is_empty());
        assert_eq!(f.repo.connection.total_changes(), before);
        assert!(f.repo.list_media().unwrap().is_empty());
        let late = folder.join("后来.webp");
        fs::write(&late, b"not reviewed or imported").unwrap();
        let receipt = f.repo.import_dataset_folder(plan);
        assert_eq!(receipt.completed, 1026, "{:?}", receipt.stopped);
        assert!(receipt.stopped.is_none());
        let db_path = PathBuf::from(f.repo.connection.path().unwrap());
        drop(f.repo);
        let mut reopened = SqliteCatalog::connect_existing_metadata(&db_path, true).unwrap();
        let all = reopened.list_media().unwrap();
        assert_eq!(all.len(), 1026);
        let mut actual = std::collections::BTreeSet::new();
        let mut inherited = 0;
        for image in all {
            let caption = read_caption(&mut reopened, &root, dataset, image.id);
            if caption["mode"] == "inherit" {
                inherited += 1;
            } else {
                actual.insert(caption["effective_text"].as_str().unwrap().to_owned());
            }
        }
        assert_eq!(inherited, 2);
        assert_eq!(actual.len(), 1024);
        for group in 0..16 {
            for i in 0..64 {
                let caption = format!("Caption {group}/{i}\r\n");
                assert!(actual.contains(&caption));
                let path = folder
                    .join(format!("第 {group} 组"))
                    .join("图文")
                    .join(format!("图片 {i}.png"));
                assert!(path.is_file());
                assert_eq!(
                    fs::read_to_string(path.with_extension("txt")).unwrap(),
                    caption
                );
            }
        }
        assert_eq!(fs::read(&late).unwrap(), b"not reviewed or imported");
        assert_eq!(fs::read(&no_txt).unwrap(), fs::read(&source).unwrap());
        assert!(fs::read(empty_txt.with_extension("txt"))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn preview_and_confirm_reuse_identical_input_and_pause_on_changed_nested_pair() {
        let (mut f, root, source, id) = sample();
        let folder = fixture_folder(&source);
        let nested = folder.join("nested");
        fs::create_dir(&nested).unwrap();
        fs::copy(&source, nested.join("b.png")).unwrap();
        fs::copy(folder.join("a.txt"), nested.join("b.txt")).unwrap();
        let plan = f
            .repo
            .preview_dataset_folder(&root, (id, 1), &folder, true, 1, false)
            .unwrap();
        assert_eq!(plan.len(), 2);
        let reviewed_rows = plan.page(0).unwrap();
        let changed = reviewed_rows[1].path().to_owned();
        fs::write(changed.with_extension("txt"), "changed during review").unwrap();
        let result = f.repo.import_dataset_folder(plan);
        assert_eq!(result.completed, 1);
        assert_eq!(result.stopped.unwrap().0, changed);
        let all = f.repo.list_media().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(
            read_caption(&mut f.repo, &root, id, all[0].id)["effective_text"],
            "画面 A\r\n"
        );
        let revision = check(&f.repo.connection, id, None).unwrap();
        assert!(matches!(
            f.repo
                .preview_dataset_folder(&root, (id, revision), &folder, true, 1, false),
            Err(IngestError::Feedback {
                code: "local_caption_conflict",
                ..
            })
        ));
        fs::write(changed.with_extension("txt"), "画面 A\r\n").unwrap();
        let retry = f
            .repo
            .preview_dataset_folder(&root, (id, revision), &folder, true, 1, false)
            .unwrap();
        assert_eq!(f.repo.import_dataset_folder(retry).completed, 2);
        assert_eq!(f.repo.list_media().unwrap().len(), 1);
    }

    #[test]
    fn empty_txt_in_a_folder_never_clears_existing_member_caption() {
        let (mut f, root, source, dataset) = sample();
        let folder = fixture_folder(&source);
        let plan = f
            .repo
            .preview_dataset_folder(&root, (dataset, 1), &folder, true, 1, false)
            .unwrap();
        assert_eq!(f.repo.import_dataset_folder(plan).completed, 1);
        let media = f.repo.list_media().unwrap().remove(0);
        fs::write(folder.join("a.txt"), b"").unwrap();
        let revision = check(&f.repo.connection, dataset, None).unwrap();
        let plan = f
            .repo
            .preview_dataset_folder(&root, (dataset, revision), &folder, true, 1, false)
            .unwrap();
        assert_eq!(plan.empty_txt(), 1);
        assert_eq!(f.repo.import_dataset_folder(plan).completed, 1);
        assert_eq!(
            read_caption(&mut f.repo, &root, dataset, media.id)["effective_text"],
            "画面 A\r\n"
        );
        assert!(fs::read(folder.join("a.txt")).unwrap().is_empty());
    }

    #[test]
    #[ignore = "large on-disk preview; run explicitly for capacity evidence"]
    fn one_plan_previews_10033_images_without_truncation() {
        let (f, root, source, dataset) = sample();
        let folder = source.with_file_name("large");
        for i in 0..10_033 {
            let dir = folder.join(format!("batch-{:02}", i / 256));
            fs::create_dir_all(&dir).unwrap();
            fs::copy(&source, dir.join(format!("image-{i}.png"))).unwrap();
        }
        let plan = f
            .repo
            .preview_dataset_folder(&root, (dataset, 1), &folder, false, 1, false)
            .unwrap();
        assert_eq!(plan.len(), 10_033);
        assert_eq!(plan.page(313).unwrap().len(), 17);
        assert!(plan.page(314).unwrap().is_empty());
        assert!(f.repo.list_media().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn directory_symlink_is_not_traversed() {
        use std::os::unix::fs::symlink;
        let (f, root, source, id) = sample();
        let folder = fixture_folder(&source);
        let outside = source.with_file_name("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("unreviewed.png"), b"outside").unwrap();
        symlink(&outside, folder.join("other")).unwrap();
        let plan = f
            .repo
            .preview_dataset_folder(&root, (id, 1), &folder, true, 1, false)
            .unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan.skipped(), 2);
    }
}
