//! Same bounded, read-only contract for one-shot CLI, watch and MCP.
use super::ServiceReply;
use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_ports::IngestError;
use rmcp::schemars;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ChangesArgs {
    /// Exclusive event ID for this catalog. Start at 0, then use next_cursor.
    #[serde(default)]
    #[schemars(range(min = 0))]
    pub after: i64,
    /// Maximum invalidations in this page, 1..256. Defaults to 64.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 256))]
    pub limit: usize,
}

fn default_limit() -> usize {
    64
}

pub(super) fn read(repo: &SqliteCatalog, args: ChangesArgs) -> Result<ServiceReply, IngestError> {
    let page = repo.changes_since(args.after, args.limit)?;
    Ok(ServiceReply::success(storage(serde_json::to_value(page))?))
}

#[cfg(test)]
mod tests {
    use crate::agent::{tests::fixture, CatalogObserver};
    use rusqlite::Connection;

    #[test]
    fn unchanged_revision_returns_before_rejection_query() {
        // Deliberately omit agent_reviews: a hidden join would return an error.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("observer.sqlite3");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("CREATE TABLE dummy (id INTEGER);")
            .unwrap();
        let observer = CatalogObserver::open(&path).unwrap();
        let before = observer.revision().unwrap();
        assert!(observer.snapshot_if_changed(before).unwrap().is_none());
        writer
            .execute_batch("INSERT INTO dummy VALUES (7);")
            .unwrap();
        assert!(observer.snapshot_if_changed(before).is_err());
    }

    #[test]
    fn observer_keeps_native_changes_and_rollback_fallback() {
        let (mut f, _, m) = fixture();
        let observer = CatalogObserver::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
        let initial = observer.snapshot_if_changed(-1).unwrap().unwrap();
        let tx = f.repo.connection.transaction().unwrap();
        tx.execute("UPDATE media SET keep=1 WHERE id=?1", [m.id])
            .unwrap();
        tx.rollback().unwrap();
        assert!(observer
            .snapshot_if_changed(initial.revision)
            .unwrap()
            .is_none());
        f.repo.set_media_keep(m.id, true).unwrap();
        let next = observer
            .snapshot_if_changed(initial.revision)
            .unwrap()
            .unwrap();
        assert_ne!(next.revision, initial.revision);
        assert!(observer
            .snapshot_if_changed(next.revision)
            .unwrap()
            .is_none());
    }
}
