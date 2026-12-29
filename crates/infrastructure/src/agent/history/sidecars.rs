//! Publish TXT changes while the catalog transaction and media lock are both
//! active. A later persist or commit failure restores the already published files.
//! A third party editing a sidecar during the operation always wins.
use super::*;
use crate::datasets::intake::sidecar::optional;
use std::{io::Write, path::PathBuf};
use tempfile::NamedTempFile;

pub(super) struct Change {
    pub temp: NamedTempFile,
    pub path: PathBuf,
    pub expected: Option<String>,
    pub replacement: Option<String>,
}

struct Published {
    path: PathBuf,
    previous: Option<NamedTempFile>,
    replacement: Option<String>,
    committed: bool,
}

impl Change {
    fn publish(self) -> Result<Published> {
        let old = optional(&self.path)?;
        if old.as_deref().unwrap_or_default()
            != self.expected.as_deref().unwrap_or_default().as_bytes()
        {
            return Err(IngestError::Integrity);
        }
        let previous = if let Some(bytes) = old {
            let mut file = storage(NamedTempFile::new_in(
                self.path.parent().ok_or(IngestError::Storage)?,
            ))?;
            storage(file.write_all(&bytes))?;
            storage(file.as_file().sync_all())?;
            Some(file)
        } else {
            None
        };
        if self.replacement.is_some() {
            if previous.is_some() {
                storage(self.temp.persist(&self.path))?;
            } else {
                storage(self.temp.persist_noclobber(&self.path))?;
            }
        } else if previous.is_some() {
            storage(std::fs::remove_file(&self.path))?;
        }
        Ok(Published {
            path: self.path,
            previous,
            replacement: self.replacement,
            committed: false,
        })
    }
}

impl Drop for Published {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let Ok(content) = optional(&self.path) else {
            return;
        };
        if content.as_deref() != self.replacement.as_deref().map(str::as_bytes) {
            return;
        }
        if let Some(backup) = self.previous.take() {
            if let Err(err) = backup.persist(&self.path) {
                // Retain the previous bytes if the directory itself became unwritable.
                let _ = err.file.keep();
            }
        } else if content.is_some() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub(super) fn commit(tx: rusqlite::Transaction<'_>, changes: Vec<Change>) -> Result<()> {
    let mut installed = Vec::with_capacity(changes.len());
    for change in changes {
        installed.push(change.publish()?);
    }
    storage(tx.commit())?;
    for file in &mut installed {
        file.committed = true;
    }
    Ok(())
}

#[test]
fn partial_publish_failure_rolls_back_sql_and_prior_files_without_losing_external_edits() {
    let root = tempfile::tempdir().unwrap();
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE changes(id INTEGER);")
        .unwrap();
    let tx = db.transaction().unwrap();
    tx.execute("INSERT INTO changes VALUES(1)", []).unwrap();
    let file = |name: &str, before: &str| {
        let path = root.path().join(name);
        std::fs::write(&path, before).unwrap();
        let mut temp = NamedTempFile::new_in(root.path()).unwrap();
        temp.write_all(b"new").unwrap();
        Change {
            temp,
            path,
            expected: Some("old".to_owned()),
            replacement: Some("new".to_owned()),
        }
    };
    let result = commit(
        tx,
        vec![file("first.txt", "old"), file("last.txt", "manual")],
    );
    assert!(result.is_err());
    assert_eq!(
        std::fs::read(root.path().join("first.txt")).unwrap(),
        b"old"
    );
    assert_eq!(
        std::fs::read(root.path().join("last.txt")).unwrap(),
        b"manual"
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM changes", [], |r| r.get::<_, i32>(0))
            .unwrap(),
        0
    );
}
