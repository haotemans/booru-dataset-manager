//! Exact, independently versioned DDL. Legacy review writers do not know about
//! logical holds. Stop them before deletion intent or review replacement.
use super::{storage, IngestError, Result};
use rusqlite::Transaction;
use sha2::{Digest, Sha256};

const DDL: &str = include_str!("guard.sql");
const SIGNATURE: &str = "9773733cec02ad31ff6fcca12df6cc615f32d09cb71578fa2929849dca32a875";

fn installed(tx: &Transaction<'_>) -> Result<bool> {
    let mut stmt = storage(tx.prepare(
        "SELECT type,name,tbl_name,sql FROM sqlite_schema
         WHERE lower(name) GLOB 'bdm_recycle_guard_*' ORDER BY name",
    ))?;
    let mut rows = storage(stmt.query([]))?;
    let mut hash = Sha256::new();
    let mut found = false;
    while let Some(row) = storage(rows.next())? {
        found = true;
        for index in 0..4 {
            let text: String = storage(row.get(index))?;
            hash.update(text.replace("\r\n", "\n").as_bytes());
            hash.update([0]);
        }
    }
    if found && format!("{:x}", hash.finalize()) != SIGNATURE {
        return Err(IngestError::Integrity);
    }
    Ok(found)
}

/// Caller holds the cross-process media lock and BEGIN IMMEDIATE. Only a
/// verified restore may temporarily remove the demotion guard. SQLite rolls
/// back transactional DDL on any failure; no other writer can observe a gap.
pub(super) fn before(tx: &Transaction<'_>, stage: bool) -> Result<Option<String>> {
    if !installed(tx)? {
        if !stage
            || storage(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_reviews WHERE decision='recycled')",
                [],
                |r| r.get::<_, bool>(0),
            ))?
        {
            return Err(IngestError::Integrity);
        }
        storage(tx.execute_batch(&DDL.replace("\r\n", "\n")))?;
        if !installed(tx)? {
            return Err(IngestError::Integrity);
        }
    }
    if stage {
        return Ok(None);
    }
    let restore_sql: String = storage(tx.query_row(
        "SELECT sql FROM sqlite_schema WHERE name='bdm_recycle_guard_review_update'",
        [],
        |r| r.get(0),
    ))?;
    storage(tx.execute_batch("DROP TRIGGER main.bdm_recycle_guard_review_update"))?;
    Ok(Some(restore_sql))
}

pub(super) fn after(tx: &Transaction<'_>, restore_sql: Option<String>) -> Result<()> {
    if let Some(sql) = restore_sql {
        storage(tx.execute_batch(&sql))?;
    }
    if !installed(tx)? {
        return Err(IngestError::Integrity);
    }
    Ok(())
}
