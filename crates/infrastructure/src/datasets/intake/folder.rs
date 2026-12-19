//! Bounded, source-preserving folder intake. A review authorizes precisely the
//! listed direct children, never a recursive rescan or any source cleanup.
use super::*;
use std::collections::BTreeMap;
use std::io::ErrorKind;

const SOURCE_BYTES_LIMIT: u64 = 512 << 20;

fn charge_bytes(prior: u64, next: u64) -> Result<u64> {
    prior
        .checked_add(next)
        .filter(|&total| total <= SOURCE_BYTES_LIMIT)
        .ok_or_else(limit)
}

pub struct FolderReview {
    items: Vec<Review>,
    skipped: usize,
}
impl FolderReview {
    pub fn items(&self) -> &[Review] {
        &self.items
    }
    pub fn skipped(&self) -> usize {
        self.skipped
    }
}

/// Previously committed members remain attached when a later item fails.
pub struct FolderReceipt {
    pub completed: usize,
    pub total: usize,
    pub stopped: Option<(PathBuf, IngestError)>,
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
        let mut images = Vec::new();
        let mut skipped = 0;
        for (idx, entry) in storage(fs::read_dir(&folder))?.enumerate() {
            if idx >= 2048 {
                return Err(limit());
            }
            let path = storage(entry)?.path();
            if !matches!(
                path.extension()
                    .and_then(|p| p.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("png" | "jpg" | "jpeg" | "webp")
            ) {
                skipped += 1;
                continue;
            }
            if !present_local_input(&path)? {
                return Err(IngestError::Integrity);
            }
            if images.len() >= 32 {
                return Err(limit());
            }
            images.push(path);
        }
        if images.is_empty() {
            return Err(IngestError::InvalidMedia);
        }
        images.sort();
        let mut seen = BTreeMap::new();
        let mut stems = std::collections::BTreeSet::new();
        let mut items = Vec::new();
        let mut bytes: u64 = 0;
        for image in images {
            // Quick refusal before opening an already oversized candidate.
            // This stat is not what authorizes the actual reviewed bytes.
            charge_bytes(bytes, storage(image.metadata())?.len())?;
            let paired = if read_txt {
                match fs::symlink_metadata(image.with_extension("txt")) {
                    Err(e) if e.kind() == ErrorKind::NotFound => false,
                    other => {
                        storage(other)?;
                        true
                    }
                }
            } else {
                false
            };
            if paired
                && !stems.insert(
                    image
                        .with_extension("txt")
                        .canonicalize()
                        .map_err(|_| IngestError::Integrity)?,
                )
            {
                return Err(err(
                    "move_caption_shared",
                    "More than one image shares a TXT.",
                ));
            }
            let review =
                self.preview_dataset_image(&library, target, &image, paired, minimum, flatten)?;
            bytes = charge_bytes(bytes, review.source_bytes())?;
            if review.path != image {
                return Err(IngestError::Integrity);
            }
            if let Some(previous) = seen.insert(review.sha256.clone(), review.caption.clone()) {
                if previous != review.caption {
                    return Err(err(
                        "local_caption_conflict",
                        "Identical images have different captions.",
                    ));
                }
            }
            items.push(review);
        }
        Ok(FolderReview { items, skipped })
    }

    pub fn import_dataset_folder(&mut self, plan: FolderReview) -> FolderReceipt {
        let total = plan.items.len();
        let mut previous_revision = None;
        let mut own_media = BTreeMap::new();
        for (completed, mut item) in plan.items.into_iter().enumerate() {
            // Advance only to the revision returned from OUR own committed
            // transaction; never silently rebase onto another writer's edits.
            if let Some(rev) = previous_revision {
                item.revision = rev;
            }
            if item.duplicate.is_none() {
                item.duplicate = own_media.get(&item.sha256).copied();
            }
            let result = item
                .path
                .parent()
                .ok_or(IngestError::Integrity)
                .and_then(check_dir)
                .and_then(|()| self.copy_dataset_image_revision(&item));
            match result {
                Ok((id, rev)) => {
                    previous_revision = Some(rev);
                    own_media.insert(item.sha256, id);
                }
                Err(error) => {
                    return FolderReceipt {
                        completed,
                        total,
                        stopped: Some((item.path, error)),
                    }
                }
            }
        }
        FolderReceipt {
            completed: total,
            total,
            stopped: None,
        }
    }
}

fn limit() -> IngestError {
    err(
        "local_folder_limit",
        "Choose a folder with at most 2048 direct entries, 32 images and 512 MiB of source images.",
    )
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
    #[test]
    fn actual_review_charge_rejects_a_batch_even_if_initial_stat_fits() {
        let (f, root, source, id) = sample();
        let review = f
            .repo
            .preview_dataset_image(&root, (id, 1), &source, false, 1, false)
            .unwrap();
        let observed = review.source_bytes();
        assert!(observed > 1);
        let accumulated = SOURCE_BYTES_LIMIT - (observed - 1);
        // Model a one-byte grow between the cheap stat and the actual
        // verified read, without allocating a half-GiB fixture.
        assert_eq!(
            charge_bytes(accumulated, observed - 1).unwrap(),
            SOURCE_BYTES_LIMIT
        );
        assert!(matches!(
            charge_bytes(accumulated, observed),
            Err(IngestError::Feedback {
                code: "local_folder_limit",
                ..
            })
        ));
        assert!(matches!(
            charge_bytes(u64::MAX, 1),
            Err(IngestError::Feedback {
                code: "local_folder_limit",
                ..
            })
        ));
        assert!(f.repo.list_media().unwrap().is_empty());
    }

    #[test]
    fn batch_reuses_one_original_and_never_removes_files_or_enters_subdirs() {
        let (mut f, root, path, id) = sample();
        let folder = fixture_folder(&path);
        fs::copy(&path, folder.join("b.png")).unwrap();
        fs::copy(folder.join("a.txt"), folder.join("b.txt")).unwrap();
        let nested = folder.join("子目录");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("坏.png"), b"not an image").unwrap();
        let before = f.repo.connection.total_changes();
        let plan = f
            .repo
            .preview_dataset_folder(&root, (id, 1), &folder, true, 1, false)
            .unwrap();
        assert_eq!(plan.items().len(), 2);
        assert_eq!(plan.skipped(), 3);
        assert_eq!(f.repo.connection.total_changes(), before);
        // A new file after review was never reviewed or authorized.
        fs::write(folder.join("later.webp"), b"untouched").unwrap();
        let receipt = f.repo.import_dataset_folder(plan);
        assert_eq!(receipt.completed, 2, "{:?}", receipt.stopped);
        assert!(receipt.stopped.is_none());
        let all = f.repo.list_media().unwrap();
        assert_eq!(all.len(), 1);
        let txt = f
            .repo
            .dataset(
                &root,
                Command::MemberText {
                    dataset_id: id,
                    media_id: all[0].id,
                    kind: TextKind::Caption,
                },
            )
            .unwrap();
        assert_eq!(txt["effective_text"], "画面 A\r\n");
        for leaf in ["a.png", "b.png"] {
            assert_eq!(
                fs::read(folder.join(leaf)).unwrap(),
                fs::read(&path).unwrap()
            );
        }
        assert_eq!(
            fs::read(folder.join("a.txt")).unwrap(),
            fs::read(folder.join("b.txt")).unwrap()
        );
    }

    #[test]
    fn batch_stops_on_changed_second_pair_and_preserves_unreviewed_text() {
        let (mut f, root, path, id) = sample();
        let folder = fixture_folder(&path);
        image::RgbImage::from_pixel(40, 38, image::Rgb([8, 7, 6]))
            .save(folder.join("b.png"))
            .unwrap();
        fs::write(folder.join("b.txt"), "first").unwrap();
        let plan = f
            .repo
            .preview_dataset_folder(&root, (id, 1), &folder, true, 1, false)
            .unwrap();
        fs::write(folder.join("b.txt"), "Changed during review").unwrap();
        let receipt = f.repo.import_dataset_folder(plan);
        assert_eq!(receipt.completed, 1);
        assert_eq!(receipt.stopped.unwrap().0.file_name().unwrap(), "b.png");
        assert_eq!(f.repo.list_media().unwrap().len(), 1);
        assert_eq!(
            fs::read(folder.join("b.txt")).unwrap(),
            b"Changed during review"
        );
    }

    #[test]
    fn conflicting_duplicate_text_and_oversize_selection_fail_before_publication() {
        let (f, root, path, id) = sample();
        let folder = fixture_folder(&path);
        fs::copy(&path, folder.join("b.png")).unwrap();
        fs::write(folder.join("b.txt"), "different").unwrap();
        assert!(f
            .repo
            .preview_dataset_folder(&root, (id, 1), &folder, true, 1, false)
            .is_err());
        for n in 0..33 {
            fs::copy(&path, folder.join(format!("image-{n}.png"))).unwrap();
        }
        assert!(matches!(
            f.repo
                .preview_dataset_folder(&root, (id, 1), &folder, false, 1, false),
            Err(IngestError::Feedback {
                code: "local_folder_limit",
                ..
            })
        ));
        assert!(f.repo.list_media().unwrap().is_empty());
    }
}
