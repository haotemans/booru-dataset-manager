//! No unlink of external assets: a durable, reversible source handoff.
//! Managed publication precedes every source rename, including across volumes.
use super::*;
use rustix::fs::{mkdirat, openat, renameat_with, Mode, OFlags, RenameFlags, CWD};
use serde::Serialize;
use std::{
    fs::File,
    io::{self, Write},
    os::unix::fs::MetadataExt,
    sync::atomic::{AtomicU64, Ordering},
};

type ResultFd<T> = std::result::Result<T, IngestError>;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
struct Identity {
    device: u64,
    inode: u64,
}

fn identity(f: &File) -> ResultFd<Identity> {
    let m = storage(f.metadata())?;
    Ok(Identity {
        device: m.dev(),
        inode: m.ino(),
    })
}

fn dir(base: impl std::os::fd::AsFd, name: &Path) -> ResultFd<File> {
    storage(
        openat(
            base,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(io::Error::from),
    )
}

fn file(base: &File, name: &Path) -> ResultFd<(Identity, u64, String)> {
    let mut file = storage(
        openat(
            base,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(io::Error::from),
    )?;
    let before = storage(file.metadata())?;
    if !before.is_file() || before.nlink() != 1 || before.len() > 64 << 20 {
        return Err(IngestError::Integrity);
    }
    let mut hash = sha2::Sha256::default();
    let n = storage(io::copy(&mut (&mut file).take((64 << 20) + 1), &mut hash))?;
    let after = storage(file.metadata())?;
    if n != before.len()
        || before.len() != after.len()
        || after.nlink() != 1
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
    {
        return Err(IngestError::Integrity);
    }
    Ok((
        identity(&file)?,
        n,
        format!("{:x}", sha2::Digest::finalize(hash)),
    ))
}

#[derive(Serialize)]
struct Input {
    name: PathBuf,
    slot: &'static str,
    id: Identity,
    len: u64,
    sha256: String,
}

impl Input {
    fn check(&self, dir: &File, name: &Path) -> ResultFd<()> {
        if file(dir, name)? != (self.id, self.len, self.sha256.clone()) {
            return Err(IngestError::Integrity);
        }
        Ok(())
    }
}

pub struct MoveReview {
    copy: Review,
    source_parent: Identity,
    inputs: Vec<Input>,
}

impl MoveReview {
    pub fn copy(&self) -> &Review {
        &self.copy
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum MoveState {
    /// Source names moved into the recovery directory, with all bytes retained.
    Quarantined,
    /// An error after the transfer intent: sources restored or evidence retained.
    RecoveryRequired,
}

#[derive(Debug)]
pub struct MoveReceipt {
    pub media_id: i64,
    pub recovery_dir: PathBuf,
    pub state: MoveState,
}

fn sharing_is_ambiguous(path: &Path) -> ResultFd<bool> {
    let parent = path.parent().ok_or(IngestError::Integrity)?;
    let txt = path.with_extension("txt");
    for (index, entry) in storage(fs::read_dir(parent))?.enumerate() {
        if index >= 8192 {
            return Err(err(
                "move_directory_too_large",
                "Choose a smaller source directory before moving text.",
            ));
        }
        let other = storage(entry)?.path();
        if other != path && other != txt && other.file_stem() == path.file_stem() {
            return Ok(true);
        }
    }
    Ok(false)
}

impl SqliteCatalog {
    /// Only this manually confirmed Linux desktop operation moves sources.
    /// Outside symlinks, hard links, ambiguous TXT and edited media are refused.
    pub fn preview_dataset_move(
        &self,
        library: &Path,
        target: (i64, i64),
        path: &Path,
        read_txt: bool,
        minimum: u32,
    ) -> ResultFd<MoveReview> {
        // Never normalize working pixels during transfer. Older normalized
        // copies also remain in the separate, source-preserving path.
        let copy = self.preview_dataset_image(library, target, path, read_txt, minimum, false)?;
        let source = dir(CWD, copy.path.parent().ok_or(IngestError::Integrity)?)?;
        if !read_txt
            && !matches!(fs::symlink_metadata(copy.path.with_extension("txt")),Err(e) if e.kind()==io::ErrorKind::NotFound)
        {
            return Err(err(
                "move_caption_not_selected",
                "Select and review the neighboring TXT or use copy.",
            ));
        }
        if read_txt && sharing_is_ambiguous(&copy.path)? {
            return Err(err(
                "move_caption_shared",
                "More than one sibling shares this TXT stem. Use copy.",
            ));
        }
        let name = PathBuf::from(copy.path.file_name().ok_or(IngestError::Integrity)?);
        let (id, len, sha256) = file(&source, &name)?;
        if len != copy.bytes || sha256 != copy.sha256 {
            return Err(IngestError::Integrity);
        }
        let mut inputs = vec![Input {
            name,
            slot: "source-image",
            id,
            len,
            sha256,
        }];
        if let Some(caption) = &copy.caption {
            let name = inputs[0].name.with_extension("txt");
            let (id, len, sha256) = file(&source, &name)?;
            if len != caption.len() as u64
                || sha256
                    != format!(
                        "{:x}",
                        <sha2::Sha256 as sha2::Digest>::digest(caption.as_bytes())
                    )
            {
                return Err(IngestError::Integrity);
            }
            inputs.push(Input {
                name,
                slot: "source-caption",
                id,
                len,
                sha256,
            });
        }
        Ok(MoveReview {
            copy,
            source_parent: identity(&source)?,
            inputs,
        })
    }

    pub fn move_dataset_image(&mut self, plan: MoveReview) -> ResultFd<MoveReceipt> {
        self.transfer_dataset_image(plan, |_| Ok(()))
    }

    fn transfer_dataset_image(
        &mut self,
        plan: MoveReview,
        after_rename: impl Fn(usize) -> io::Result<()>,
    ) -> ResultFd<MoveReceipt> {
        let root = &plan.copy.library;
        let path = &plan.copy.path;
        let parent = path.parent().ok_or(IngestError::Integrity)?;
        let source = dir(CWD, parent)?;
        if identity(&source)? != plan.source_parent {
            return Err(IngestError::Integrity);
        }
        plan.check_source(parent, &source)?;
        let media_id = self.copy_dataset_image(&plan.copy)?;

        // Synchronize with media edits as well as independent dataset writers.
        // No filesystem handoff without a committed and currently matching DB.
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        let tx = storage(
            self.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        let media = available_media(&tx, root, media_id)?;
        if media.edit.is_some()
            || media.source_digest() != Some(&plan.copy.sha256)
            || media.sha256 != plan.copy.sha256
            || storage(media.path.canonicalize())?.parent()
                != Some(root.join("originals").join(&media.post.md5).as_path())
        {
            return Err(IngestError::Integrity);
        }
        let image_dir = dir(CWD, media.path.parent().ok_or(IngestError::Integrity)?)?;
        let (_, bytes, digest) = file(
            &image_dir,
            Path::new(media.path.file_name().ok_or(IngestError::Integrity)?),
        )?;
        if bytes != plan.copy.bytes || digest != plan.copy.sha256 {
            return Err(IngestError::Integrity);
        }
        let revision = check(&tx, plan.copy.dataset_id, None)?;
        let text = text::Member::new(plan.copy.dataset_id, media_id, TextKind::Caption, revision)
            .read(&tx, root, head(&tx)?)?;
        if let Some(caption) = &plan.copy.caption {
            if text["mode"] == "inherit"
                || text["effective_text"].as_str() != Some(caption.as_str())
            {
                return Err(err(
                    "local_caption_conflict",
                    "The committed Caption changed. Source was retained.",
                ));
            }
        }
        plan.check_source(parent, &source)?;
        let receipt = plan.quarantine(parent, &source, media_id, after_rename)?;
        // No database writes inside this fence. The media and member were
        // independently committed earlier, before any external source rename.
        drop(tx);
        Ok(receipt)
    }
}

impl MoveReview {
    fn check_source(&self, parent: &Path, source: &File) -> ResultFd<()> {
        if identity(&dir(CWD, parent)?)? != self.source_parent {
            return Err(IngestError::Integrity);
        }
        if self.copy.caption.is_some() {
            if sharing_is_ambiguous(&self.copy.path)? {
                return Err(IngestError::Integrity);
            }
        } else if !matches!(fs::symlink_metadata(self.copy.path.with_extension("txt")),Err(e) if e.kind()==io::ErrorKind::NotFound)
        {
            return Err(err(
                "move_caption_not_selected",
                "A TXT appeared after preview. Source was retained.",
            ));
        }
        for item in &self.inputs {
            item.check(source, &item.name)?;
        }
        Ok(())
    }

    fn quarantine(
        &self,
        parent: &Path,
        source: &File,
        media_id: i64,
        after_rename: impl Fn(usize) -> io::Result<()>,
    ) -> ResultFd<MoveReceipt> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = PathBuf::from(format!(
            ".bdm-intake-{}-{}-{}",
            storage(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH))?.as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        storage(
            mkdirat(source, &name, Mode::RUSR | Mode::WUSR | Mode::XUSR).map_err(io::Error::from),
        )?;
        let holding = dir(source, &name)?;
        let mut journal = storage(
            openat(
                &holding,
                "intent.json",
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map(File::from)
            .map_err(io::Error::from),
        )?;
        storage(serde_json::to_writer(
            &mut journal,
            &json!({"version":1,"source_parent":self.source_parent,"media_id":media_id,"dataset_id":self.copy.dataset_id,"inputs":self.inputs}),
        ))?;
        storage(journal.flush())?;
        storage(journal.sync_all())?;
        storage(holding.sync_all())?;
        storage(source.sync_all())?;
        let mut moved = 0;
        let transfer = (|| -> ResultFd<()> {
            for (index, item) in self.inputs.iter().enumerate() {
                item.check(source, &item.name)?;
                storage(
                    renameat_with(
                        source,
                        &item.name,
                        &holding,
                        item.slot,
                        RenameFlags::NOREPLACE,
                    )
                    .map_err(io::Error::from),
                )?;
                moved += 1;
                item.check(&holding, Path::new(item.slot))?;
                storage(holding.sync_all())?;
                storage(source.sync_all())?;
                storage(after_rename(index))?;
            }
            Ok(())
        })();
        let state = if transfer.is_ok() {
            MoveState::Quarantined
        } else {
            for item in self.inputs[..moved].iter().rev() {
                // This only restores a directory entry that our rename captured.
                // If a replacement occupied the source, neither side is erased.
                let _ = renameat_with(
                    &holding,
                    item.slot,
                    source,
                    &item.name,
                    RenameFlags::NOREPLACE,
                );
            }
            let _ = holding.sync_all();
            let _ = source.sync_all();
            MoveState::RecoveryRequired
        };
        Ok(MoveReceipt {
            media_id,
            recovery_dir: parent.join(name),
            state,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample;
    use super::*;

    #[test]
    fn checked_move_transfers_selected_pair_only_after_membership_and_caption() {
        let (mut f, root, path, id) = sample();
        let txt = path.with_extension("txt");
        let parent = path.parent().unwrap();
        let other = parent.join("不要动.txt");
        fs::write(&txt, "中英\r\n").unwrap();
        fs::write(&other, "无关文件").unwrap();
        let bytes = fs::read(&path).unwrap();
        let before = f.repo.connection.total_changes();
        let plan = f
            .repo
            .preview_dataset_move(&root, (id, 1), &path, true, 1)
            .unwrap();
        assert_eq!(f.repo.connection.total_changes(), before);
        assert!(path.is_file() && txt.is_file());
        let receipt = f.repo.move_dataset_image(plan).unwrap();
        assert_eq!(receipt.state, MoveState::Quarantined);
        assert!(!path.exists());
        assert!(!txt.exists());
        assert_eq!(fs::read_to_string(&other).unwrap(), "无关文件");
        let journal: Value =
            serde_json::from_slice(&fs::read(receipt.recovery_dir.join("intent.json")).unwrap())
                .unwrap();
        assert_eq!(journal["media_id"], receipt.media_id);
        assert_eq!(
            journal["inputs"][0]["name"],
            path.file_name().unwrap().to_str().unwrap()
        );
        assert_eq!(
            fs::read(receipt.recovery_dir.join("source-image")).unwrap(),
            bytes
        );
        assert_eq!(
            fs::read_to_string(receipt.recovery_dir.join("source-caption")).unwrap(),
            "中英\r\n"
        );
        drop(f.repo);
        let mut repo =
            SqliteCatalog::connect_existing(&parent.join("catalog.sqlite3"), true).unwrap();
        let media = repo.media_by_id(receipt.media_id).unwrap().unwrap();
        assert_eq!(fs::read(media.path).unwrap(), bytes);
        let field = repo
            .dataset(
                &root,
                Command::MemberText {
                    dataset_id: id,
                    media_id: receipt.media_id,
                    kind: TextKind::Caption,
                },
            )
            .unwrap();
        assert_eq!(field["effective_text"], "中英\r\n");
    }

    #[test]
    fn changed_inode_and_shared_caption_are_rejected_before_writes() {
        let (mut f, root, path, id) = sample();
        let txt = path.with_extension("txt");
        fs::write(&txt, "归属不明确").unwrap();
        let alias = path.with_extension("jpeg");
        fs::copy(&path, &alias).unwrap();
        assert!(f
            .repo
            .preview_dataset_move(&root, (id, 1), &path, true, 1)
            .is_err());
        fs::remove_file(&alias).unwrap();
        assert!(f
            .repo
            .preview_dataset_move(&root, (id, 1), &path, false, 1)
            .is_err());
        let review = f
            .repo
            .preview_dataset_move(&root, (id, 1), &path, true, 1)
            .unwrap();
        let replaced = path.with_extension("replacement.txt");
        fs::copy(&txt, &replaced).unwrap();
        fs::rename(&replaced, &txt).unwrap();
        assert!(f.repo.move_dataset_image(review).is_err());
        assert!(f.repo.list_media().unwrap().is_empty());
        assert!(path.is_file());
        assert_eq!(fs::read_to_string(txt).unwrap(), "归属不明确");
    }

    #[test]
    fn fault_after_image_rename_does_not_overwrite_new_occupant_and_keeps_journal() {
        let (mut f, root, path, id) = sample();
        let txt = path.with_extension("txt");
        fs::write(&txt, b"caption").unwrap();
        let bytes = fs::read(&path).unwrap();
        let review = f
            .repo
            .preview_dataset_move(&root, (id, 1), &path, true, 1)
            .unwrap();
        let receipt = f
            .repo
            .transfer_dataset_image(review, |index| {
                assert_eq!(index, 0);
                let mut occupant = File::create_new(&path)?;
                occupant.write_all(b"unexpected replacement")?;
                Err(io::Error::other("synthetic failure"))
            })
            .unwrap();
        assert_eq!(receipt.state, MoveState::RecoveryRequired);
        assert!(receipt.recovery_dir.join("intent.json").is_file());
        assert_eq!(
            fs::read(receipt.recovery_dir.join("source-image")).unwrap(),
            bytes
        );
        assert_eq!(fs::read(&path).unwrap(), b"unexpected replacement");
        assert_eq!(fs::read(&txt).unwrap(), b"caption");
        assert_eq!(f.repo.list_media().unwrap().len(), 1);
    }
    #[test]
    fn database_attachment_failure_keeps_source_and_does_not_start_handoff() {
        let (mut f, root, path, id) = sample();
        let txt = path.with_extension("txt");
        fs::write(&txt, "无需迁移").unwrap();
        f.repo.connection.execute_batch("CREATE TEMP TRIGGER interrupt BEFORE INSERT ON virtual_dataset_changes WHEN NEW.action='set_member_text' BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
        let plan = f
            .repo
            .preview_dataset_move(&root, (id, 1), &path, true, 1)
            .unwrap();
        assert!(f.repo.move_dataset_image(plan).is_err());
        assert!(path.is_file() && txt.is_file());
        assert!(fs::read_dir(path.parent().unwrap()).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".bdm-intake-")));
        let data = f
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
        assert_eq!(data["media_ids"], json!([]));
    }
}
