//! Read-only bridge to the frozen recipe exporter. Does not change overlays.
use super::{check, err, initialized, storage, text::Member, Result, TextKind};
use rmcp::schemars;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    /// Dataset ID, shown by dataset get/list.
    pub id: i64,
    /// Exact dataset revision shown by dataset get.
    pub expected_revision: i64,
}

#[derive(Serialize)]
pub(crate) struct Field {
    pub(crate) revision: String,
    /// None inherits, Some("") explicitly suppresses text.
    pub(crate) content: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct MemberText {
    pub(crate) tags: Field,
    pub(crate) caption: Field,
}

impl Scope {
    pub(crate) fn check(self, db: &Connection) -> Result<()> {
        if !initialized(db, false)? {
            return Err(err("dataset_not_found", "Virtual dataset not found."));
        }
        check(db, self.id, Some(self.expected_revision))?;
        Ok(())
    }

    pub(crate) fn selection(self, db: &Connection) -> Result<BTreeMap<i64, String>> {
        let tx = storage(db.unchecked_transaction())?;
        self.check(&tx)?;
        let images = {
            let mut q = storage(tx.prepare(
                "SELECT m.media_id, CASE WHEN i.keep=1 THEN json_extract(i.metadata,'$.sha256') END
                   FROM virtual_dataset_members m LEFT JOIN media i ON i.id=m.media_id
                  WHERE m.dataset_id=?1 ORDER BY m.media_id",
            ))?;
            let rows = storage(q.query_map([self.id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            }))?;
            let mut images = BTreeMap::new();
            for row in rows {
                let (id, sha) = storage(row)?;
                let sha = sha.ok_or_else(|| {
                    err("media_unavailable", "A dataset member is missing or not kept. Review the membership before exporting.")
                })?;
                images.insert(id, sha);
            }
            images
        };
        storage(tx.commit())?;
        if images.is_empty() {
            return Err(err(
                "invalid_arguments",
                "The selected dataset has no members.",
            ));
        }
        Ok(images)
    }

    pub(crate) fn member(
        self,
        db: &Connection,
        root: &Path,
        id: i64,
        sha: &str,
    ) -> Result<MemberText> {
        let tx = storage(db.unchecked_transaction())?;
        // Membership, both fields and the source versions come from one snapshot.
        check(&tx, self.id, Some(self.expected_revision))?;
        super::text::check_lease(&tx, id)?;
        let has_work = storage(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='agent_work' COLLATE NOCASE)",
            [],
            |row| row.get::<_, bool>(0),
        ))?;
        if has_work && storage(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_work WHERE media_id=?1 AND (busy<>0 OR stage='recovery_required'))",
            [id],
            |row| row.get::<_, bool>(0),
        ))? {
            return Err(err("media_recovery_required", "An unfinished Agent write needs recovery before freezing this member."));
        }
        let read =
            |kind| Member::new(self.id, id, kind, self.expected_revision).freeze(&tx, root, sha);
        let result = MemberText {
            tags: read(TextKind::Tags)?,
            caption: read(TextKind::Caption)?,
        };
        storage(tx.commit())?;
        Ok(result)
    }
}
