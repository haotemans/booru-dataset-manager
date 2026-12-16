//! Bounded invalidations, not an audit log or an authority for file access.
//! Triggers run in the writer's transaction, including writes by older v7 clients.
//! Each consumer re-reads affected objects and advances only after processing.
use super::SqliteCatalog;
use crate::ingest::storage;
use bdm_ports::{CatalogError, IngestError};
use rusqlite::{params, Connection, Transaction};
use serde::Serialize;
use sha2::{Digest, Sha256};

// Pinned over type, name, table, SQL (each NUL-terminated), ordered by name.
// portable_batch.py pins the same set: never whitelist arbitrary triggers.
const SIGNATURE: &str = "1871b968eec7522ab3711fa1d6e0125d3d7ba1f6e6d7ba541d9a36effd9b4c27";

pub(super) fn installed(db: &Connection) -> Result<bool, CatalogError> {
    let mut stmt = db
        .prepare(
            "SELECT type,name,tbl_name,sql FROM sqlite_schema
             WHERE lower(name) GLOB 'bdm_catalog_evt_*' ORDER BY name",
        )
        .map_err(|_| CatalogError::Schema)?;
    let mut rows = stmt.query([]).map_err(|_| CatalogError::Schema)?;
    let mut hash = Sha256::new();
    let mut found = false;
    while let Some(row) = rows.next().map_err(|_| CatalogError::Schema)? {
        found = true;
        for i in 0..4 {
            let field: String = row.get(i).map_err(|_| CatalogError::Schema)?;
            hash.update(field.replace("\r\n", "\n").as_bytes());
            hash.update([0]);
        }
    }
    if found && format!("{:x}", hash.finalize()) != SIGNATURE {
        return Err(CatalogError::Schema);
    }
    Ok(found)
}

pub(super) fn install(tx: &Transaction<'_>) -> Result<(), CatalogError> {
    tx.execute_batch(&include_str!("changes_v1.sql").replace("\r\n", "\n"))
        .map_err(|_| CatalogError::Schema)?;
    if !installed(tx)? {
        return Err(CatalogError::Schema);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogChange {
    pub id: i64,
    pub topic: String,
    pub entity_id: i64,
    pub operation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogChanges {
    pub head: i64,
    pub next_cursor: i64,
    pub snapshot_required: bool,
    pub events: Vec<CatalogChange>,
}

impl SqliteCatalog {
    /// Replay invalidations after an exclusive per-catalog cursor. A stale
    /// client must take a full state snapshot before adopting next_cursor.
    /// The window and page are from one read transaction, never a write lock.
    pub fn changes_since(&self, after: i64, limit: usize) -> Result<CatalogChanges, IngestError> {
        if after < 0 || !(1..=256).contains(&limit) {
            return Err(IngestError::Feedback {
                code: "invalid_arguments",
                message: "Use a nonnegative cursor and a change page size from 1 to 256.",
                next: None,
            });
        }
        let tx = storage(self.connection.unchecked_transaction())?;
        if !installed(&tx)? {
            return Err(IngestError::Feedback {
                code: "catalog_events_unavailable",
                message:
                    "Initialize the v7 change feed using the desktop or a write-authorized init.",
                next: None,
            });
        }
        // Two index-edge seeks; a combined MIN/MAX aggregate would scan the feed.
        let (first, head): (i64, i64) = storage(tx.query_row(
            "SELECT coalesce((SELECT min(id) FROM bdm_catalog_evt_v1),1),
                    coalesce((SELECT max(id) FROM bdm_catalog_evt_v1),0)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ))?;
        let mut page = CatalogChanges {
            head,
            next_cursor: head,
            snapshot_required: after > head || after < first.saturating_sub(1),
            events: Vec::new(),
        };
        if !page.snapshot_required && after < head {
            let mut query = storage(tx.prepare(
                "SELECT id,topic,entity_id,operation FROM bdm_catalog_evt_v1
                 WHERE id>?1 ORDER BY id LIMIT ?2",
            ))?;
            let rows = storage(query.query_map(params![after, limit], |row| {
                Ok(CatalogChange {
                    id: row.get(0)?,
                    topic: row.get(1)?,
                    entity_id: row.get(2)?,
                    operation: row.get(3)?,
                })
            }))?;
            page.next_cursor = after;
            for row in rows {
                let change = storage(row)?;
                if page.next_cursor.checked_add(1) != Some(change.id) {
                    // A hole is not a successful catch-up.
                    page.events.clear();
                    page.snapshot_required = true;
                    page.next_cursor = head;
                    break;
                }
                page.next_cursor = change.id;
                page.events.push(change);
            }
        }
        storage(tx.commit())?;
        Ok(page)
    }
}

#[cfg(test)]
mod tests;
