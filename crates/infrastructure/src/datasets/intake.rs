//! Explicit, source-preserving desktop intake into one virtual training set.
//! A managed image can outlive a failed attachment; retry by previewing it
//! again. Never infer permission to remove a file from a matching hash.
mod folder;
pub use folder::{FolderReceipt, FolderReview, SavedFolderPlan, FOLDER_PAGE_SIZE};
#[cfg(target_os = "linux")]
mod movement;
#[cfg(target_os = "linux")]
pub use movement::{MoveReceipt, MoveReview, MoveState};
#[cfg(windows)]
mod windows_move;
#[cfg(windows)]
pub use windows_move::{MoveReceipt, MoveReview, MoveState};

use super::*;
use crate::{
    agent::CatalogObserver,
    ingest::{present_local_input, LocalDisposition, LocalImportSpec},
};
use bdm_ports::CollectionRepository;
use std::{fs, io::Read, path::PathBuf, time::SystemTime};

/// Opaque, single-use review. No serde or CLI/MCP path to a cleanup operation.
#[derive(PartialEq)]
pub struct Review {
    catalog: (u64, u64, SystemTime),
    library: PathBuf,
    dataset_id: i64,
    revision: i64,
    path: PathBuf,
    sha256: String,
    bytes: u64,
    dimensions: [u32; 2],
    duplicate: Option<i64>,
    caption: Option<String>,
    minimum: u32,
    flatten: bool,
}

impl Review {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn source_bytes(&self) -> u64 {
        self.bytes
    }
    pub fn source_dimensions(&self) -> [u32; 2] {
        self.dimensions
    }
    /// Source + optional normalized working copy + preview/sidecars.
    /// An admission estimate, not allocated bytes or a quota on other writers.
    pub fn reservation_bytes(&self) -> u64 {
        let [w, h] = self.dimensions;
        let working = if self.flatten {
            (u64::from(w) * u64::from(h) * 8).min(crate::ingest::large_png::FULL_DECODE_BUDGET)
        } else {
            0
        };
        self.bytes + working + (2 << 20)
    }
    pub fn duplicate(&self) -> Option<i64> {
        self.duplicate
    }
    pub fn caption(&self) -> Option<&str> {
        self.caption.as_deref()
    }
}

// Read from the checked handle without reopening the pathname.
// This does not authorize moving or removing the source.
#[cfg(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple"
))]
fn open_caption_input(path: &Path) -> Result<fs::File> {
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    let file: fs::File = {
        use rustix::fs::{open, Mode, OFlags};
        storage(
            open(
                path,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(std::io::Error::from),
        )?
        .into()
    };
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        storage(
            fs::File::options()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path),
        )?
    };
    let metadata = storage(file.metadata())?;
    if !metadata.is_file() {
        return Err(IngestError::Integrity);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(IngestError::Integrity);
        }
    }
    #[cfg(windows)]
    {
        const FILE_ATTRIBUTE_REPARSE_POINT: u64 = 0x400;
        let info = storage(winapi_util::file::information(&file))?;
        if info.number_of_links() != 1 || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return Err(IngestError::Integrity);
        }
    }
    Ok(file)
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple"
)))]
fn open_caption_input(_path: &Path) -> Result<fs::File> {
    // These targets lack the platform-specific checked open above.
    Err(IngestError::Integrity)
}

fn caption(path: &Path) -> Result<String> {
    let txt = path.with_extension("txt");
    match fs::symlink_metadata(&txt) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(err(
                "missing_local_caption",
                "No regular sibling .txt file.",
            ));
        }
        other => {
            if !storage(other)?.is_file() {
                return Err(IngestError::Integrity);
            }
        }
    }
    let mut data = Vec::new();
    storage(open_caption_input(&txt)?.take(65537).read_to_end(&mut data))?;
    let invalid_text = || {
        err(
            "invalid_local_caption",
            "Expected a UTF-8 caption up to 64 KiB.",
        )
    };
    let content = String::from_utf8(data).map_err(|_| invalid_text())?;
    if content.len() > 65536
        || content.contains('\0')
        || (!content.is_empty() && content.trim().is_empty())
    {
        return Err(invalid_text());
    }
    Ok(content)
}

impl SqliteCatalog {
    /// Read only the selected image and, if requested, its sibling .txt.
    /// No new collections or database objects are created by preview.
    pub fn preview_dataset_image(
        &self,
        library: &Path,
        target: (i64, i64),
        path: &Path,
        read_txt: bool,
        minimum: u32,
        flatten: bool,
    ) -> Result<Review> {
        let (dataset_id, revision) = target;
        if !initialized(&self.connection, false)? {
            return Err(incompatible());
        }
        check(&self.connection, dataset_id, Some(revision))?;
        let catalog = self
            .connection
            .path()
            .and_then(|p| CatalogObserver::file_identity(Path::new(p)))
            .ok_or(IngestError::Integrity)?;
        if !path.is_absolute() || !present_local_input(path)? {
            return Err(IngestError::InvalidMedia);
        }
        let mut preview =
            self.preview_local_files_with_policy(library, &[path.to_owned()], minimum, flatten)?;
        let item = preview.items.pop().ok_or(IngestError::InvalidMedia)?;
        match item.status {
            LocalDisposition::New | LocalDisposition::ManagedDuplicate => (),
            LocalDisposition::InvalidImage => return Err(IngestError::InvalidMedia),
            _ => return Err(IngestError::Integrity),
        }
        if let Some(media_id) = item.media_id {
            let media = self.media_by_id(media_id)?.ok_or(IngestError::Integrity)?;
            if media.edit.is_some() {
                return Err(IngestError::Integrity);
            }
        }
        let caption = read_txt.then(|| caption(&item.path)).transpose()?;
        Ok(Review {
            catalog,
            library: storage(library.canonicalize())?,
            dataset_id,
            revision,
            path: item.path,
            sha256: item.source_sha256.ok_or(IngestError::Integrity)?,
            bytes: item.source_bytes.ok_or(IngestError::Integrity)?,
            dimensions: item.dimensions.ok_or(IngestError::Integrity)?,
            duplicate: item.media_id,
            caption,
            minimum,
            flatten,
        })
    }

    /// Revalidate the exact preview, publish through the existing file journal,
    /// then attach membership + independent Caption in one IMMEDIATE transaction.
    pub fn import_dataset_image(&mut self, review: Review) -> Result<i64> {
        self.copy_dataset_image(&review)
    }

    fn copy_dataset_image(&mut self, review: &Review) -> Result<i64> {
        self.copy_dataset_image_revision(review).map(|pair| pair.0)
    }

    fn copy_dataset_image_revision(&mut self, review: &Review) -> Result<(i64, i64)> {
        self.copy_dataset_image_revision_with_blank_policy(review, true)
    }

    // A single-image review can explicitly choose a blank override. A folder
    // confirmation never makes that choice for an empty sibling TXT.
    fn copy_dataset_image_revision_with_blank_policy(
        &mut self,
        review: &Review,
        allow_blank: bool,
    ) -> Result<(i64, i64)> {
        self.copy_dataset_image_recorded(review, allow_blank, None)
            .map(|(id, rev, _)| (id, rev))
    }

    fn copy_dataset_image_recorded(
        &mut self,
        review: &Review,
        allow_blank: bool,
        row: Option<&folder::RowIntent<'_>>,
    ) -> Result<(i64, i64, bool)> {
        let root = &review.library;
        let dataset_id = review.dataset_id;
        let expected_revision = review.revision;
        if self.preview_dataset_image(
            root,
            (dataset_id, expected_revision),
            &review.path,
            review.caption.is_some(),
            review.minimum,
            review.flatten,
        )? != *review
        {
            return Err(err(
                "stale_import_plan",
                "Image, caption, library or catalog changed.",
            ));
        }
        if let Some(row) = row {
            row.verify_inputs(review)?;
        }
        let lease = storage(crate::volume_budget::reserve_existing(
            root,
            review.reservation_bytes(),
        ))?;
        storage(lease.check(root))?;
        let collection_id = self
            .add_query("local_import")
            .map_err(|_| IngestError::Storage)?
            .record
            .id;
        let outcome = self.import_local_file_checked(
            root,
            &LocalImportSpec {
                path: review.path.clone(),
                collection_id,
                minimum_short_side: review.minimum,
                flatten_transparency: review.flatten,
                keep: false,
                artist: String::new(),
                character: String::new(),
                general_tags: String::new(),
                rating: "g".into(),
            },
            Some(&review.sha256),
        )?;
        storage(lease.check(root))?;
        let media_id = outcome.media.id;
        if let Some(row) = row {
            row.verify_inputs(review)?;
        }
        let tx = storage(
            self.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        initialized(&tx, true)?;
        let media = available_media(&tx, root, media_id)?;
        if media.source_digest() != Some(review.sha256.as_str())
            || media.edit.is_some()
            || media.sha256 != outcome.media.sha256
        {
            return Err(IngestError::Integrity);
        }
        let receipt = mutate(
            &tx,
            root,
            Command::Members {
                dataset_id,
                expected_revision,
                add: vec![media_id],
                remove: vec![],
            },
        )?;
        if let Some(content) = review
            .caption
            .as_ref()
            .filter(|c| allow_blank || !c.is_empty())
        {
            let revision = receipt["revision"].as_i64().ok_or(IngestError::Integrity)?;
            let current = text::Member::new(dataset_id, media_id, TextKind::Caption, revision)
                .read(&tx, root, head(&tx)?)?;
            if receipt["changed_count"] == 0 {
                // No replace path, even when the existing member is inheriting.
                if current["mode"] == "inherit"
                    || current["effective_text"].as_str() != Some(content.as_str())
                {
                    return Err(err(
                        "local_caption_conflict",
                        "Existing member caption was preserved.",
                    ));
                }
            } else {
                let text = if content.is_empty() {
                    TextOverride::Blank {}
                } else {
                    TextOverride::Custom {
                        content: content.clone(),
                    }
                };
                mutate(
                    &tx,
                    root,
                    Command::SetMemberText {
                        dataset_id,
                        media_id,
                        kind: TextKind::Caption,
                        expected_revision: revision,
                        expected_text_revision: current["text_revision"]
                            .as_str()
                            .ok_or(IngestError::Integrity)?
                            .into(),
                        text,
                    },
                )?;
            }
        }
        let committed_revision = check(&tx, dataset_id, None)?;
        let inserted = receipt["changed_count"]
            .as_i64()
            .ok_or(IngestError::Integrity)?
            != 0;
        if let Some(row) = row {
            folder::record_row(&tx, row, review, &media, committed_revision, inserted)?;
        }
        storage(tx.commit())?;
        Ok((media_id, committed_revision, inserted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow_tests::{fixture, Fixture};

    pub(super) fn sample() -> (Fixture, PathBuf, PathBuf, i64) {
        let mut f = fixture();
        let library = f.directory.path().join("library");
        fs::create_dir(&library).unwrap();
        let image = f.directory.path().join("青色 01.png");
        image::RgbImage::from_pixel(40, 38, image::Rgb([12, 0, 30]))
            .save(&image)
            .unwrap();
        let id = f
            .repo
            .dataset(
                &library,
                Command::Create {
                    metadata: Metadata {
                        name: "trial".into(),
                        description: String::new(),
                        trigger_word: String::new(),
                    },
                },
            )
            .unwrap()["dataset_id"]
            .as_i64()
            .unwrap();
        (f, library, image, id)
    }

    #[test]
    fn preview_and_stale_reviews_leave_files_and_membership_untouched() {
        let (mut f, root, path, id) = sample();
        let txt = path.with_extension("txt");
        fs::write(&txt, "标签").unwrap();
        let before = f.repo.connection.total_changes();
        let plan = f
            .repo
            .preview_dataset_image(&root, (id, 1), &path, true, 1, false)
            .unwrap();
        assert_eq!(plan.caption(), Some("标签"));
        fs::write(&txt, "用户手改").unwrap();
        assert!(f.repo.import_dataset_image(plan).is_err());
        let plan = f
            .repo
            .preview_dataset_image(&root, (id, 1), &path, true, 1, false)
            .unwrap();
        fs::write(&path, b"corrupt").unwrap();
        assert!(f.repo.import_dataset_image(plan).is_err());
        assert_eq!(fs::read_to_string(&txt).unwrap(), "用户手改");
        assert_eq!(fs::read(&path).unwrap(), b"corrupt");
        assert_eq!(f.repo.connection.total_changes(), before);
    }
    #[test]
    fn paired_import_reuses_managed_bytes_and_conflicting_txt_cannot_overwrite() {
        let (mut f, root, path, id) = sample();
        let txt = path.with_extension("txt");
        let original = fs::read(&path).unwrap();
        fs::write(&txt, "原始内容\r\n").unwrap();
        let plan = f
            .repo
            .preview_dataset_image(&root, (id, 1), &path, true, 1, false)
            .unwrap();
        let media_id = f.repo.import_dataset_image(plan).unwrap();
        let field = || Command::MemberText {
            dataset_id: id,
            media_id,
            kind: TextKind::Caption,
        };
        let value = f.repo.dataset(&root, field()).unwrap();
        assert_eq!(value["effective_text"], "原始内容\r\n");
        assert_eq!(value["mode"], "custom");
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read_to_string(&txt).unwrap(), "原始内容\r\n");
        let rev = value["revision"].as_i64().unwrap();
        let review = f
            .repo
            .preview_dataset_image(&root, (id, rev), &path, true, 1, false)
            .unwrap();
        assert_eq!(review.duplicate(), Some(media_id));
        assert_eq!(f.repo.import_dataset_image(review).unwrap(), media_id);
        fs::write(&txt, "另一份").unwrap();
        let review = f
            .repo
            .preview_dataset_image(&root, (id, rev), &path, true, 1, false)
            .unwrap();
        assert!(matches!(
            f.repo.import_dataset_image(review),
            Err(IngestError::Feedback {
                code: "local_caption_conflict",
                ..
            })
        ));
        assert_eq!(f.repo.dataset(&root, field()).unwrap(), value);
        assert_eq!(fs::read_to_string(&txt).unwrap(), "另一份");
        assert_eq!(f.repo.list_media().unwrap().len(), 1);
        assert_eq!(fs::read_dir(root.join("originals")).unwrap().count(), 1);
    }
    #[test]
    fn wrong_catalog_hardlinks_and_unselected_invalid_text_do_not_widen_scope() {
        let (f, root, path, id) = sample();
        let (mut other, _, _, _) = sample();
        let txt = path.with_extension("txt");
        fs::write(&txt, [255]).unwrap();
        let plan = f
            .repo
            .preview_dataset_image(&root, (id, 1), &path, false, 1, false)
            .unwrap();
        assert_eq!(plan.caption(), None);
        assert!(other.repo.import_dataset_image(plan).is_err());
        assert!(other.repo.list_media().unwrap().is_empty());
        let alias = path.with_file_name("alias.png");
        fs::hard_link(&path, &alias).unwrap();
        assert!(f
            .repo
            .preview_dataset_image(&root, (id, 1), &alias, false, 1, false)
            .is_err());
        assert!(f.repo.list_media().unwrap().is_empty());
    }
    #[test]
    fn preview_rejects_real_apng_without_touching_animation_caption_or_catalog() {
        let (f, root, path, id) = sample();
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[11; 16]).unwrap();
        writer.write_image_data(&[223; 16]).unwrap();
        writer.finish().unwrap();
        let decoder = image::codecs::png::PngDecoder::new(std::io::Cursor::new(&bytes)).unwrap();
        assert!(decoder.is_apng().unwrap());
        fs::write(&path, &bytes).unwrap();
        let txt = path.with_extension("txt");
        fs::write(&txt, "保留动画原件").unwrap();

        let changes = f.repo.connection.total_changes();
        let entries = fs::read_dir(&root).unwrap().count();
        assert!(matches!(
            f.repo
                .preview_dataset_image(&root, (id, 1), &path, true, 1, false),
            Err(IngestError::InvalidMedia)
        ));
        assert_eq!(f.repo.connection.total_changes(), changes);
        assert_eq!(fs::read_dir(&root).unwrap().count(), entries);
        assert!(f.repo.list_media().unwrap().is_empty());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read_to_string(txt).unwrap(), "保留动画原件");
    }

    #[test]
    fn caption_open_checks_the_same_handle_and_leaves_linked_input_untouched() {
        let (f, root, path, id) = sample();
        let txt = path.with_extension("txt");
        assert!(matches!(
            f.repo
                .preview_dataset_image(&root, (id, 1), &path, true, 1, false),
            Err(IngestError::Feedback {
                code: "missing_local_caption",
                ..
            })
        ));
        let original = path.with_file_name("existing-caption.txt");
        fs::write(&original, "测试 Caption").unwrap();
        fs::hard_link(&original, &txt).unwrap();
        assert!(matches!(
            open_caption_input(&txt),
            Err(IngestError::Integrity)
        ));
        assert!(f
            .repo
            .preview_dataset_image(&root, (id, 1), &path, true, 1, false)
            .is_err());
        assert_eq!(fs::read_to_string(&original).unwrap(), "测试 Caption");
        assert_eq!(fs::read_to_string(&txt).unwrap(), "测试 Caption");
        assert!(f.repo.list_media().unwrap().is_empty());
    }

    #[test]
    fn empty_caption_is_explicit_and_invalid_bytes_are_never_silently_imported() {
        let (mut f, root, path, id) = sample();
        let txt = path.with_extension("txt");
        for content in [vec![255], vec![0], vec![b'a'; 65537], b"  ".to_vec()] {
            fs::write(&txt, &content).unwrap();
            assert!(f
                .repo
                .preview_dataset_image(&root, (id, 1), &path, true, 1, false)
                .is_err());
            assert_eq!(fs::read(&txt).unwrap(), content);
        }
        fs::write(&txt, []).unwrap();
        let review = f
            .repo
            .preview_dataset_image(&root, (id, 1), &path, true, 1, false)
            .unwrap();
        let media_id = f.repo.import_dataset_image(review).unwrap();
        let value = f
            .repo
            .dataset(
                &root,
                Command::MemberText {
                    dataset_id: id,
                    media_id,
                    kind: TextKind::Caption,
                },
            )
            .unwrap();
        assert_eq!(value["mode"], "blank");
    }
    #[test]
    fn interrupted_caption_write_rolls_back_membership_and_retry_reuses_published_image() {
        let (mut f, root, path, id) = sample();
        fs::write(path.with_extension("txt"), "restore").unwrap();
        f.repo.connection.execute_batch("CREATE TEMP TRIGGER interrupt BEFORE INSERT ON virtual_dataset_changes WHEN NEW.action='set_member_text' BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
        let review = f
            .repo
            .preview_dataset_image(&root, (id, 1), &path, true, 1, false)
            .unwrap();
        assert!(f.repo.import_dataset_image(review).is_err());
        let after = f
            .repo
            .dataset(
                &root,
                Command::Get {
                    dataset_id: id,
                    after_media_id: 0,
                    expected_revision: Some(1),
                },
            )
            .unwrap();
        assert_eq!(after["media_ids"], json!([]));
        assert!(path.is_file());
        assert_eq!(
            fs::read_to_string(path.with_extension("txt")).unwrap(),
            "restore"
        );
        drop(f.repo);
        let mut repo =
            SqliteCatalog::connect_existing(&f.directory.path().join("catalog.sqlite3"), false)
                .unwrap();
        let review = repo
            .preview_dataset_image(&root, (id, 1), &path, true, 1, false)
            .unwrap();
        assert!(review.duplicate().is_some());
        repo.import_dataset_image(review).unwrap();
        assert_eq!(repo.list_media().unwrap().len(), 1);
    }
}
