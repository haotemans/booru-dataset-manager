//! Manual Windows handoff: neither a successful copy nor a matching source hash
//! alone authorizes removing an external name. Retain the original NTFS files
//! (including metadata/streams) in source-volume recovery slots. Never unlink.
use super::*;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    fs::File,
    io::{self, Write},
    os::windows::fs::OpenOptionsExt,
};

type Id = (u64, u64);
const SHARE_READ: u32 = 1;
const BACKUP: u32 = 0x0200_0000;
const NOFOLLOW: u32 = 0x0020_0000;
const DELETE: u32 = 0x0001_0000;
const GENERIC_READ: u32 = 0x8000_0000;

fn id(file: &File, directory: bool) -> Result<Id> {
    let m = storage(file.metadata())?;
    let info = storage(winapi_util::file::information(file))?;
    if m.is_dir() != directory
        || info.file_attributes() & 0x400 != 0
        || (!directory && (!m.is_file() || info.number_of_links() != 1))
        || info.file_index() == 0
        || info.volume_serial_number() == 0
    {
        return Err(IngestError::Integrity);
    }
    Ok((info.volume_serial_number(), info.file_index()))
}

// Keep each path component open without delete sharing and inspect the final
// component itself, not its reparse target. Even with these guards all actual
// renames below are by selected file handle and destination directory handle.
fn valid_names(path: &Path) -> Result<()> {
    for component in path.components() {
        match component {
            std::path::Component::Normal(name) => {
                let name = name.to_str().ok_or(IngestError::Integrity)?;
                let base = name
                    .split('.')
                    .next()
                    .unwrap_or_default()
                    .trim_end()
                    .to_ascii_uppercase();
                if name.ends_with(['.', ' '])
                    || name.chars().any(|c| c < ' ' || ":*?\"<>|".contains(c))
                    || matches!(
                        base.as_str(),
                        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                    )
                    || ["COM", "LPT"].iter().any(|prefix| {
                        base.strip_prefix(prefix).is_some_and(|n| {
                            matches!(
                                n,
                                "1" | "2"
                                    | "3"
                                    | "4"
                                    | "5"
                                    | "6"
                                    | "7"
                                    | "8"
                                    | "9"
                                    | "¹"
                                    | "²"
                                    | "³"
                            )
                        })
                    })
                {
                    return Err(IngestError::Integrity);
                }
            }
            std::path::Component::Prefix(_) | std::path::Component::RootDir => (),
            _ => return Err(IngestError::Integrity),
        }
    }
    Ok(())
}
fn dirs(path: &Path) -> Result<Vec<File>> {
    valid_names(path)?;
    storage(bdm_windows_fs::local_fixed_drive(path))?;
    let mut chain = Vec::new();
    for current in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if !current.is_absolute() {
            return Err(IngestError::Integrity);
        }
        let file = storage(
            File::options()
                .access_mode(0x20 | 0x80) // FILE_TRAVERSE | FILE_READ_ATTRIBUTES
                .share_mode(SHARE_READ | 2)
                .custom_flags(BACKUP | NOFOLLOW)
                .open(current),
        )?;
        id(&file, true)?;
        chain.push(file);
    }
    Ok(chain)
}

#[derive(PartialEq, serde::Serialize)]
struct Stamp {
    identity: Id,
    len: u64,
    sha256: String,
}

fn input(path: &Path, moving: bool) -> Result<(File, Stamp)> {
    let mut file = storage(
        File::options()
            .access_mode(GENERIC_READ | if moving { DELETE } else { 0 })
            .share_mode(SHARE_READ)
            .custom_flags(NOFOLLOW)
            .open(path),
    )?;
    let before = id(&file, false)?;
    let len = storage(file.metadata())?.len();
    if len > 64 << 20 {
        return Err(IngestError::Integrity);
    }
    let mut hash = Sha256::new();
    if storage(io::copy(&mut (&mut file).take(len + 1), &mut hash))? != len
        || id(&file, false)? != before
        || storage(file.metadata())?.len() != len
    {
        return Err(IngestError::Integrity);
    }
    Ok((
        file,
        Stamp {
            identity: before,
            len,
            sha256: format!("{:x}", hash.finalize()),
        },
    ))
}

pub struct MoveReview {
    copy: Review,
    parent: Id,
    library: Id,
    image: Stamp,
    txt: Option<Stamp>,
}
impl MoveReview {
    pub fn copy(&self) -> &Review {
        &self.copy
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum MoveState {
    Quarantined,
    RecoveryRequired,
}
#[derive(Debug)]
pub struct MoveReceipt {
    pub media_id: i64,
    pub recovery_dir: PathBuf,
    pub state: MoveState,
}

fn ending(dirs: &[File]) -> Result<Id> {
    id(dirs.last().ok_or(IngestError::Integrity)?, true)
}
// Read metadata only, including when the selected file is already held with
// DELETE access; do not follow links or request access to sibling contents.
fn metadata_file(path: &Path) -> Result<File> {
    storage(
        File::options()
            .access_mode(0x80)
            .share_mode(1 | 2 | 4)
            .custom_flags(NOFOLLOW | BACKUP)
            .open(path),
    )
}

fn checked_txt(image: &Path, caption: Option<&str>, moving: bool) -> Result<Option<(File, Stamp)>> {
    let path = image.with_extension("txt");
    if caption.is_none() {
        return match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            _ => Err(err(
                "move_caption_not_selected",
                "Select the neighboring caption or copy.",
            )),
        };
    }
    let (file, stamp) = input(&path, moving)?;
    let content = caption.unwrap_or_default();
    if stamp.sha256 != format!("{:x}", Sha256::digest(content.as_bytes()))
        || stamp.len != content.len() as u64
    {
        return Err(IngestError::Integrity);
    }
    // Check the proposed sidecar by actual file ID, including Windows
    // case-insensitive names and differently spelled aliases.
    let parent = image.parent().ok_or(IngestError::Integrity)?;
    let image_id = id(&metadata_file(image)?, false)?;
    for (i, entry) in storage(fs::read_dir(parent))?.enumerate() {
        if i >= 2048 {
            return Err(err(
                "move_directory_too_large",
                "Choose a smaller folder or copy.",
            ));
        }
        let other = storage(entry)?.path();
        if other == image || other == path {
            continue;
        }
        let other_txt = other.with_extension("txt");
        match fs::symlink_metadata(&other_txt) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            metadata => {
                storage(metadata)?;
            }
        }
        let probe = metadata_file(&other_txt)?;
        if id(&probe, false)? == stamp.identity {
            // Windows case aliases may spell the selected entry differently.
            let other = metadata_file(&other)?;
            if id(&other, false)
                .is_ok_and(|other_id| other_id == image_id || other_id == stamp.identity)
            {
                continue;
            }
            return Err(err(
                "move_caption_shared",
                "The selected TXT may be shared.",
            ));
        }
    }
    Ok(Some((file, stamp)))
}

impl SqliteCatalog {
    pub fn preview_dataset_move(
        &self,
        library: &Path,
        target: (i64, i64),
        path: &Path,
        read_txt: bool,
        minimum: u32,
    ) -> Result<MoveReview> {
        valid_names(path)?;
        let source_dirs = dirs(path.parent().ok_or(IngestError::Integrity)?)?;
        let library_dirs = dirs(library)?;
        let copy = self.preview_dataset_image(library, target, path, read_txt, minimum, false)?;
        if let Some(duplicate) = copy.duplicate {
            let media = self.media_by_id(duplicate)?.ok_or(IngestError::Integrity)?;
            if media.sha256 != copy.sha256 {
                return Err(err(
                    "move_existing_transformed",
                    "A transformed master is not a byte-identical replacement. Use copy.",
                ));
            }
        }
        let (_, image) = input(&copy.path, false)?;
        if image.sha256 != copy.sha256 || image.len != copy.bytes {
            return Err(IngestError::Integrity);
        }
        let txt = checked_txt(&copy.path, copy.caption.as_deref(), false)?.map(|p| p.1);
        Ok(MoveReview {
            copy,
            parent: ending(&source_dirs)?,
            library: ending(&library_dirs)?,
            image,
            txt,
        })
    }

    pub fn move_dataset_image(&mut self, plan: MoveReview) -> Result<MoveReceipt> {
        let path = &plan.copy.path;
        let parent = path.parent().ok_or(IngestError::Integrity)?;
        let source_dirs = dirs(parent)?;
        let library_dirs = dirs(&plan.copy.library)?;
        if ending(&source_dirs)? != plan.parent || ending(&library_dirs)? != plan.library {
            return Err(IngestError::Integrity);
        }
        // The regular copy reader cannot necessarily share a DELETE handle.
        // Copy first. Any later failure leaves the managed member and source
        // intact unless a journaled, recoverable handoff has already started.
        let (checked_image, reviewed) = input(path, false)?;
        let checked_caption = checked_txt(path, plan.copy.caption.as_deref(), false)?;
        if reviewed != plan.image || checked_caption.as_ref().map(|p| &p.1) != plan.txt.as_ref() {
            return Err(IngestError::Integrity);
        }
        let media_id = self.copy_dataset_image(&plan.copy)?;
        drop((checked_image, checked_caption));
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        let tx = storage(
            self.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        let root = &plan.copy.library;
        let media = available_media(&tx, root, media_id)?;
        if media.edit.is_some()
            || media.source_digest() != Some(&plan.copy.sha256)
            || media.sha256 != plan.copy.sha256
            || storage(media.path.canonicalize())?.parent()
                != Some(root.join("originals").join(&media.post.md5).as_path())
        {
            return Err(err(
                "move_source_retained",
                "Managed bytes differ. Sources retained.",
            ));
        }
        let managed_dirs = dirs(media.path.parent().ok_or(IngestError::Integrity)?)?;
        let (_managed, verified) = input(&media.path, false)?;
        if ending(&managed_dirs)?.0 != plan.library.0
            || verified.sha256 != plan.image.sha256
            || verified.len != plan.image.len
            || verified.identity == plan.image.identity
        {
            return Err(IngestError::Integrity);
        }
        let revision = check(&tx, plan.copy.dataset_id, None)?;
        let text = text::Member::new(plan.copy.dataset_id, media_id, TextKind::Caption, revision)
            .read(&tx, root, head(&tx)?)?;
        if let Some(caption) = &plan.copy.caption {
            if text["mode"] == "inherit"
                || text["effective_text"].as_str() != Some(caption.as_str())
            {
                return Err(IngestError::Integrity);
            }
        }
        let (image, stamp) = input(path, true)?;
        let txt = checked_txt(path, plan.copy.caption.as_deref(), true)?;
        if stamp != plan.image || txt.as_ref().map(|p| &p.1) != plan.txt.as_ref() {
            return Err(IngestError::Integrity);
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = storage(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH))?.as_nanos();
        let recovery_dir = parent.join(format!(
            ".bdm-intake-{nonce}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        storage(fs::create_dir(&recovery_dir))?;
        let holding = dirs(&recovery_dir)?;
        let holding_id = ending(&holding)?;
        if holding_id.0 != plan.parent.0
            || holding.len() < 2
            || id(&holding[holding.len() - 2], true)? != plan.parent
        {
            return Err(IngestError::Integrity);
        }
        let directory = holding.last().ok_or(IngestError::Integrity)?;
        let mut journal = storage(
            File::options()
                .write(true)
                .create_new(true)
                .share_mode(SHARE_READ)
                .custom_flags(NOFOLLOW)
                .open(recovery_dir.join("intent.json")),
        )?;
        let intent = json!({"version":1,"platform":"windows","media_id":media_id,"dataset_id":plan.copy.dataset_id,
            "source_parent":plan.parent,"recovery_directory":holding_id,"image":{"name":path.file_name().and_then(|n|n.to_str()).ok_or(IngestError::Integrity)?,"slot":"source-image","stamp":plan.image},
            "caption":plan.txt.as_ref().map(|stamp|json!({"name":path.with_extension("txt").file_name().and_then(|n|n.to_str()),"slot":"source-caption","stamp":stamp}))});
        storage(serde_json::to_writer(&mut journal, &intent))?;
        storage(journal.flush())?;
        storage(journal.sync_all())?;
        // Never use remove_file, MoveFileEx(copy_allowed), or rename by path as
        // a fallback. A partial pair remains entirely on the source disk.
        let moved_image = bdm_windows_fs::handoff_to_slot(&image, directory, false);
        #[cfg(test)]
        if let Err(error) = &moved_image {
            eprintln!(
                "windows intake: image handoff; OS code {:?}",
                error.raw_os_error()
            );
        }
        let moved = moved_image.and_then(|()| {
            if let Some((file, _)) = &txt {
                let moved_caption = bdm_windows_fs::handoff_to_slot(file, directory, true);
                #[cfg(test)]
                if let Err(error) = &moved_caption {
                    eprintln!(
                        "windows intake: caption handoff; OS code {:?}",
                        error.raw_os_error()
                    );
                }
                moved_caption?;
            }
            Ok(())
        });
        let verified_slots = || -> Result<()> {
            if ending(&dirs(&recovery_dir)?)? != holding_id
                || id(
                    &storage(File::open(recovery_dir.join("source-image")))?,
                    false,
                )? != stamp.identity
            {
                return Err(IngestError::Integrity);
            }
            if let Some((_, txt_stamp)) = &txt {
                if id(
                    &storage(File::open(recovery_dir.join("source-caption")))?,
                    false,
                )? != txt_stamp.identity
                {
                    return Err(IngestError::Integrity);
                }
            }
            Ok(())
        };
        let verified = moved.is_ok() && {
            let check = verified_slots();
            #[cfg(test)]
            if check.is_err() {
                eprintln!(
                    "windows intake: post-handoff slot verification; image={}, caption={}",
                    recovery_dir.join("source-image").is_file(),
                    recovery_dir.join("source-caption").is_file()
                );
            }
            check.is_ok()
        };
        let state = if verified {
            MoveState::Quarantined
        } else {
            MoveState::RecoveryRequired
        };
        drop(tx);
        Ok(MoveReceipt {
            media_id,
            recovery_dir,
            state,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample;
    use super::*;

    #[test]
    fn manual_windows_pair_keeps_recovery_and_committed_caption() {
        let (mut f, root, source, dataset) = sample();
        fs::write(source.with_extension("txt"), "单元测试\r\n").unwrap();
        let bytes = fs::read(&source).unwrap();
        let p = f
            .repo
            .preview_dataset_move(&root, (dataset, 1), &source, true, 1)
            .unwrap();
        assert!(source.is_file());
        let receipt = f.repo.move_dataset_image(p).unwrap();
        assert_eq!(receipt.state, MoveState::Quarantined);
        assert!(!source.exists() && !source.with_extension("txt").exists());
        assert_eq!(
            fs::read(receipt.recovery_dir.join("source-image")).unwrap(),
            bytes
        );
        assert_eq!(
            fs::read_to_string(receipt.recovery_dir.join("source-caption")).unwrap(),
            "单元测试\r\n"
        );
        let intent: Value =
            serde_json::from_slice(&fs::read(receipt.recovery_dir.join("intent.json")).unwrap())
                .unwrap();
        assert_eq!(intent["media_id"], receipt.media_id);
        assert_eq!(
            intent["image"]["stamp"]["sha256"],
            format!("{:x}", Sha256::digest(&bytes))
        );
        assert_eq!(
            fs::read(f.repo.media_by_id(receipt.media_id).unwrap().unwrap().path).unwrap(),
            bytes
        );
        let view = f
            .repo
            .dataset(
                &root,
                Command::MemberText {
                    dataset_id: dataset,
                    media_id: receipt.media_id,
                    kind: TextKind::Caption,
                },
            )
            .unwrap();
        assert_eq!(view["effective_text"], "单元测试\r\n");
    }

    #[test]
    #[ignore = "requires explicit writable scratch roots on distinct local Windows volumes"]
    fn two_windows_volumes_confirmed_pair_reopens_with_one_original_and_same_source_ids() {
        let source_root = PathBuf::from(
            std::env::var_os("BDM_TEST_WINDOWS_SOURCE_ROOT").expect("set an isolated scratch root"),
        );
        let destination_root = PathBuf::from(
            std::env::var_os("BDM_TEST_WINDOWS_TARGET_ROOT")
                .expect("set a second isolated scratch root"),
        );
        let src = tempfile::Builder::new()
            .prefix("bdm-synthetic-input-")
            .tempdir_in(source_root)
            .unwrap();
        let dst = tempfile::Builder::new()
            .prefix("bdm-synthetic-library-")
            .tempdir_in(destination_root)
            .unwrap();
        let s = ending(&dirs(src.path()).unwrap()).unwrap().0;
        let d = ending(&dirs(dst.path()).unwrap()).unwrap().0;
        assert_ne!(
            s, d,
            "different path strings are not proof of different volumes"
        );
        let dbpath = dst.path().join("catalog.sqlite3");
        let root = dst.path().join("library");
        fs::create_dir(&root).unwrap();
        let mut repo = SqliteCatalog::open(&dbpath).unwrap();
        let dataset = repo
            .dataset(
                &root,
                Command::Create {
                    metadata: Metadata {
                        name: "synthetic".into(),
                        description: String::new(),
                        trigger_word: String::new(),
                    },
                },
            )
            .unwrap()["dataset_id"]
            .as_i64()
            .unwrap();
        let picture = src.path().join("合成.png");
        image::RgbImage::from_pixel(48, 40, image::Rgb([12, 29, 55]))
            .save(&picture)
            .unwrap();
        let caption = "synthetic caption\r\n";
        fs::write(picture.with_extension("txt"), caption).unwrap();
        let (_, before) = input(&picture, false).unwrap();
        let (_, before_txt) = input(&picture.with_extension("txt"), false).unwrap();
        let plan = repo
            .preview_dataset_move(&root, (dataset, 1), &picture, true, 1)
            .unwrap();
        let receipt = repo.move_dataset_image(plan).unwrap();
        assert_eq!(receipt.state, MoveState::Quarantined);
        assert!(!picture.exists() && !picture.with_extension("txt").exists());
        assert!(
            input(&receipt.recovery_dir.join("source-image"), false)
                .unwrap()
                .1
                == before
        );
        assert!(
            input(&receipt.recovery_dir.join("source-caption"), false)
                .unwrap()
                .1
                == before_txt
        );
        drop(repo);
        let mut repo = SqliteCatalog::connect_existing(&dbpath, true).unwrap();
        assert_eq!(repo.list_media().unwrap().len(), 1);
        let media = repo.media_by_id(receipt.media_id).unwrap().unwrap();
        let (_, managed) = input(&media.path, false).unwrap();
        assert_eq!(managed.identity.0, d);
        assert_eq!(managed.sha256, before.sha256);
        assert_eq!(
            repo.dataset(
                &root,
                Command::MemberText {
                    dataset_id: dataset,
                    media_id: media.id,
                    kind: TextKind::Caption
                }
            )
            .unwrap()["effective_text"],
            caption
        );
    }

    #[test]
    fn no_clobber_native_slot_and_selected_file_identity() {
        let (_f, _root, source, _id) = sample();
        let holding = source.with_file_name("恢复");
        fs::create_dir(&holding).unwrap();
        let dirs = dirs(&holding).unwrap();
        let dir = dirs.last().unwrap();
        let (file, _stamp) = input(&source, true).unwrap();
        fs::write(holding.join("source-image"), "occupant").unwrap();
        let error = bdm_windows_fs::handoff_to_slot(&file, dir, false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{error:?}");
        assert!(source.is_file());
        assert_eq!(fs::read(holding.join("source-image")).unwrap(), b"occupant");
    }

    #[test]
    fn same_bytes_different_file_is_not_authorized_for_handoff() {
        let (mut f, root, source, id) = sample();
        let p = f
            .repo
            .preview_dataset_move(&root, (id, 1), &source, false, 1)
            .unwrap();
        let saved = source.with_file_name("preserve-before-confirm.png");
        fs::rename(&source, &saved).unwrap();
        fs::copy(&saved, &source).unwrap();
        assert!(f.repo.move_dataset_image(p).is_err());
        assert!(saved.is_file() && source.is_file());
        assert!(f.repo.list_media().unwrap().is_empty());
        assert!(!fs::read_dir(source.parent().unwrap()).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".bdm-intake-")
        }));
    }

    #[test]
    fn ads_devices_and_shared_txt_are_never_move_inputs() {
        let (f, root, source, id) = sample();
        for leaf in [
            "image.png:x.png",
            "NUL.png",
            "COM¹.png",
            "a .",
            "CONIN$.webp",
        ] {
            assert!(valid_names(&source.with_file_name(leaf)).is_err());
        }
        fs::write(source.with_extension("txt"), "caption").unwrap();
        fs::write(
            source.with_extension("psd"),
            b"unrelated layered source that shares this caption",
        )
        .unwrap();
        assert!(f
            .repo
            .preview_dataset_move(&root, (id, 1), &source, true, 1)
            .is_err());
    }
}
