//! Account for successful unlinks without attributing volume-wide free-space changes.
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize)]
pub struct PhysicalDeletionReceipt {
    pub deleted_media_count: u64,
    pub unlinked_file_entries: u64,
    /// Measured file lengths immediately before unlinks; not allocated or reclaimed blocks.
    pub unlinked_logical_bytes: Option<u64>,
    pub observed_volumes: Vec<VolumeObservation>,
    pub unmeasured_volume_roots: u64,
}

#[derive(Debug, Serialize)]
pub struct VolumeObservation {
    pub volume_id: u64,
    pub free_bytes_before: u64,
    pub free_bytes_after: u64,
    pub available_bytes_before: u64,
    pub available_bytes_after: u64,
    /// Device-wide signed change; concurrent activity or open handles may affect it.
    pub observed_free_change_bytes: i128,
    pub observed_available_change_bytes: i128,
}

#[cfg(unix)]
fn volume(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path).ok()?;
    meta.is_dir().then(|| meta.dev())
}

#[cfg(windows)]
fn volume(path: &Path) -> Option<u64> {
    use std::os::windows::fs::MetadataExt;
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
        return None;
    }
    let handle = winapi_util::Handle::from_path_any(path).ok()?;
    Some(
        winapi_util::file::information(&handle)
            .ok()?
            .volume_serial_number(),
    )
}

pub(super) struct Recorder {
    receipt: PhysicalDeletionReceipt,
    roots: BTreeMap<PathBuf, Option<u64>>,
    before: BTreeMap<u64, (PathBuf, fs2::FsStats)>,
}

impl Recorder {
    pub(super) fn new() -> Self {
        Self {
            receipt: PhysicalDeletionReceipt {
                deleted_media_count: 0,
                unlinked_file_entries: 0,
                unlinked_logical_bytes: Some(0),
                observed_volumes: Vec::new(),
                unmeasured_volume_roots: 0,
            },
            roots: BTreeMap::new(),
            before: BTreeMap::new(),
        }
    }

    pub(super) fn watch(&mut self, root: &Path) {
        if self.roots.contains_key(root) {
            return;
        }
        let measured = volume(root).and_then(|id| {
            if let std::collections::btree_map::Entry::Vacant(slot) = self.before.entry(id) {
                let stats = fs2::statvfs(root).ok()?;
                if volume(root) != Some(id) {
                    return None;
                }
                slot.insert((root.to_owned(), stats));
            }
            Some(id)
        });
        self.roots.insert(root.to_owned(), measured);
    }

    pub(super) fn unlinked(&mut self, len: Option<u64>) {
        self.receipt.unlinked_file_entries += 1;
        self.receipt.unlinked_logical_bytes = self
            .receipt
            .unlinked_logical_bytes
            .zip(len)
            .and_then(|(a, b)| a.checked_add(b));
    }

    pub(super) fn completed_media(&mut self) {
        self.receipt.deleted_media_count += 1;
    }

    pub(super) fn finish(mut self) -> PhysicalDeletionReceipt {
        for (id, (root, initial)) in self.before {
            let later = (volume(&root) == Some(id))
                .then(|| fs2::statvfs(&root).ok())
                .flatten()
                .filter(|_| volume(&root) == Some(id));
            let Some(later) = later else { continue };
            let (free0, free1) = (initial.free_space(), later.free_space());
            let (available0, available1) = (initial.available_space(), later.available_space());
            self.receipt.observed_volumes.push(VolumeObservation {
                volume_id: id,
                free_bytes_before: free0,
                free_bytes_after: free1,
                available_bytes_before: available0,
                available_bytes_after: available1,
                observed_free_change_bytes: i128::from(free1) - i128::from(free0),
                observed_available_change_bytes: i128::from(available1) - i128::from(available0),
            });
        }
        self.receipt.unmeasured_volume_roots = self
            .roots
            .values()
            .filter(|id| {
                id.is_none_or(|id| {
                    !self
                        .receipt
                        .observed_volumes
                        .iter()
                        .any(|o| o.volume_id == id)
                })
            })
            .count() as u64;
        self.receipt
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::delete_targets;
    use bdm_ports::IngestRepository;
    use std::{collections::BTreeSet, sync::atomic::AtomicBool};

    #[test]
    fn successful_test_cleanup_counts_real_entries_without_claiming_volume_attribution() {
        let mut f = crate::workflow_tests::fixture();
        f.repo
            .import(
                &f.post,
                &f.directory.path().join("library"),
                f.collection,
                800,
                &AtomicBool::new(false),
                &f.provider,
            )
            .unwrap();
        let item = f.repo.list_media().unwrap().remove(0);
        let files = delete_targets(&item).unwrap();
        let logical: u64 = files
            .iter()
            .map(|p| p.symlink_metadata().unwrap().len())
            .sum();
        assert!(
            files.len() > 1,
            "count the actual managed sidecars as well as the image"
        );
        let sentinel = f.directory.path().join("outside-scope.txt");
        fs::write(&sentinel, "do not delete").unwrap();
        let lock = f.repo.media_lock.clone();
        let _guard = lock.lock().unwrap();
        let receipt = f
            .repo
            .delete_media_locked_measured(
                &BTreeSet::from([item.id]),
                None,
                "synthetic accounting fixture",
            )
            .unwrap();
        assert_eq!(receipt.deleted_media_count, 1);
        assert_eq!(receipt.unlinked_file_entries, files.len() as u64);
        assert_eq!(receipt.unlinked_logical_bytes, Some(logical));
        assert!(files.iter().all(|p| !p.exists()));
        assert!(f.repo.media_by_id(item.id).unwrap().is_none());
        assert_eq!(fs::read_to_string(sentinel).unwrap(), "do not delete");
        let legacy: Vec<String> = f
            .repo
            .connection
            .prepare("SELECT metadata FROM audit_log WHERE action='delete' ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            legacy,
            vec![format!(
                "removed={} retained=none reason=synthetic accounting fixture",
                item.path.display()
            )]
        );
        let scoped: i64 = f
            .repo
            .connection
            .query_row(
                "SELECT count(*) FROM audit_log WHERE action='cleanup_catalog_commit'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(scoped, 0);
        assert_eq!(
            receipt.observed_volumes.len() + receipt.unmeasured_volume_roots as usize,
            1
        );
        for observed in receipt.observed_volumes {
            // An observed delta need not be positive or equal to the logical byte count.
            assert_eq!(
                observed.observed_free_change_bytes,
                i128::from(observed.free_bytes_after) - i128::from(observed.free_bytes_before)
            );
            assert_eq!(
                observed.observed_available_change_bytes,
                i128::from(observed.available_bytes_after)
                    - i128::from(observed.available_bytes_before)
            );
        }
    }
}

#[cfg(all(test, feature = "synthetic-cleanup-tests"))]
mod fences {
    use crate::workflows::DeletionCheckPhase;
    use bdm_ports::{IngestError, IngestRepository};
    use std::{cell::Cell, collections::BTreeSet, fs, sync::atomic::AtomicBool};

    #[test]
    fn checked_delete_revalidates_inside_both_transactions_and_refusal_keeps_source() {
        let mut f = crate::workflow_tests::fixture();
        f.repo
            .import(
                &f.post,
                &f.directory.path().join("library"),
                f.collection,
                800,
                &AtomicBool::new(false),
                &f.provider,
            )
            .unwrap();
        let item = f.repo.list_media().unwrap().remove(0);
        let before = fs::read(&item.path).unwrap();
        let lock = f.repo.media_lock.clone();
        let _guard = lock.lock().unwrap();
        let seen = Cell::new(0);
        let outcome = f.repo.delete_media_locked_measured_checked(
            &BTreeSet::from([item.id]),
            None,
            "synthetic scope refusal",
            |catalog, row, phase| {
                assert!(!catalog.connection.is_autocommit());
                assert_eq!(row.id, item.id);
                let held = catalog.held_deletion_ids().unwrap();
                match phase {
                    DeletionCheckPhase::BeforeIntent => {
                        assert!(held.is_empty());
                        assert_eq!(seen.replace(1), 0);
                        Ok(())
                    }
                    DeletionCheckPhase::BeforeCommit => {
                        assert_eq!(held, vec![item.id]);
                        assert_eq!(seen.replace(2), 1);
                        // Actual synthetic revoke check after the intent commits;
                        // no destructive work may start from the older approval.
                        Err(IngestError::Cancelled)
                    }
                }
            },
        );
        assert!(
            matches!(&outcome, Err(IngestError::Cancelled)),
            "unexpected guarded deletion outcome after {} phases: {outcome:?}",
            seen.get(),
        );
        assert_eq!(seen.get(), 2);
        assert!(f.repo.media_by_id(item.id).unwrap().is_some());
        assert_eq!(fs::read(&item.path).unwrap(), before);
        assert_eq!(f.repo.held_deletion_ids().unwrap(), vec![item.id]);
    }
}
