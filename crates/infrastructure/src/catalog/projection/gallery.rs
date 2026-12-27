//! A compact rank directory for desktop random jumps. Never transfer original
//! metadata or artifact bodies while building the directory.
use super::{changes, current_media, DesktopMedia, SqliteCatalog};
use crate::ingest::storage;
use bdm_ports::IngestError;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GalleryQuery {
    pub collections: BTreeSet<usize>,
    pub source: Option<&'static str>,
    pub tokens: Vec<String>,
    pub review: usize,
    pub minimum: bool,
    pub area: bool,
    pub rating: bool,
}

// Explicit order chooses the compact covering index; normalize once in memory.
// Reading in rowid order here can force SQLite to walk gigabytes of payload.
const DIRECTORY: &str = "SELECT id FROM media WHERE id NOT IN
     (SELECT media_id FROM agent_reviews WHERE decision='recycled') ORDER BY md5";
const DIM_W: &str = "coalesce(json_extract(m.metadata,'$.edit.dimensions[0]'),json_extract(m.metadata,'$.training_master.master_dimensions[0]'),json_extract(m.metadata,'$.post.image_width'))";
const DIM_H: &str = "coalesce(json_extract(m.metadata,'$.edit.dimensions[1]'),json_extract(m.metadata,'$.training_master.master_dimensions[1]'),json_extract(m.metadata,'$.post.image_height'))";

fn generated(kind: &str) -> String {
    format!(
        "EXISTS(SELECT 1 FROM text_artifacts a WHERE a.media_id=m.id
             AND a.is_current=1 AND a.kind='{kind}'
             AND a.state IN ('complete','needs_review')
             AND a.provenance NOT IN ('','local-normalization-v1')
             AND trim(a.content,char(9,10,11,12,13,32))<>'')"
    )
}

/// Dashboard bootstrap. History remains on disk; do not hydrate the
/// duplicate-review table merely to decide if a review entry is available.
pub struct GalleryActivity {
    pub downloads: Vec<bdm_domain::ingest::IngestJob>,
    pub workflows: Vec<crate::workflows::WorkflowJob>,
    pub older_records: bool,
    pub has_candidates: bool,
}

fn recent<T: serde::de::DeserializeOwned>(
    db: &rusqlite::Connection,
    table: &'static str,
) -> Result<(Vec<T>, bool), IngestError> {
    // Dashboard relevance uses completed workflows to supersede older
    // unfinished ones. Keep the suffix from the oldest actionable job,
    // including completed jobs in that interval, plus at least 64 recent rows.
    let floor: i64 = storage(db.query_row(
        &format!("SELECT coalesce((SELECT id FROM {table} ORDER BY id DESC LIMIT 1 OFFSET 63),0)"),
        [],
        |r| r.get(0),
    ))?;
    let first: Option<i64> = storage(db.query_row(
        &format!(
            "SELECT min(id) FROM {table} WHERE id<?1 AND
        NOT coalesce(json_extract(metadata,'$.dismissed'),0)
        AND json_extract(metadata,'$.state') IS NOT 'completed'"
        ),
        [floor],
        |r| r.get(0),
    ))?;
    let start = first.unwrap_or(floor);
    let older = storage(db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id<?1)"),
        [start],
        |r| r.get(0),
    ))?;
    let mut stmt = storage(db.prepare(&format!(
        "SELECT metadata FROM {table} WHERE id>=?1 ORDER BY id DESC"
    )))?;
    let mut rows = storage(stmt.query([start]))?;
    let mut items = Vec::new();
    while let Some(row) = storage(rows.next())? {
        items.push(storage(serde_json::from_str(&storage(
            row.get::<_, String>(0),
        )?))?);
    }
    Ok((items, older))
}

impl SqliteCatalog {
    pub fn gallery_activity(&self) -> Result<GalleryActivity, IngestError> {
        let tx = storage(self.connection.unchecked_transaction())?;
        let (downloads, older_downloads) = recent(&tx, "ingest_jobs")?;
        let (workflows, older_workflows) = recent(&tx, "workflow_jobs")?;
        let has_candidates = storage(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM duplicate_candidates)",
            [],
            |r| r.get(0),
        ))?;
        storage(tx.commit())?;
        Ok(GalleryActivity {
            downloads,
            workflows,
            older_records: older_downloads || older_workflows,
            has_candidates,
        })
    }

    pub fn gallery_directory(&self) -> Result<Vec<usize>, IngestError> {
        let mut stmt = storage(self.connection.prepare(DIRECTORY))?;
        let mut rows = storage(stmt.query([]))?;
        let mut ids = Vec::new();
        while let Some(row) = storage(rows.next())? {
            ids.push(storage(row.get(0))?);
        }
        ids.sort_unstable();
        Ok(ids)
    }

    pub fn gallery_ids_digest(ids: &[usize]) -> String {
        let mut hasher = Sha256::new();
        for &id in ids {
            hasher.update((id as u64).to_le_bytes());
        }
        format!("{:x}", hasher.finalize())
    }

    /// Bitmask flags aligned 1:1 with `ids` (sorted ascending):
    /// bit 0 (`1`) = `keep`, bit 1 (`2`) = generated `tags`, bit 2 (`4`) = generated `caption`.
    pub fn gallery_coverage_flags(&self, ids: &[usize]) -> Result<Vec<u8>, IngestError> {
        let mut flags = vec![0_u8; ids.len()];
        if ids.is_empty() {
            return Ok(flags);
        }
        let mut stmt = storage(
            self.connection
                .prepare("SELECT id FROM media WHERE keep != 0"),
        )?;
        let mut rows = storage(stmt.query([]))?;
        while let Some(row) = storage(rows.next())? {
            let id: usize = storage(row.get(0))?;
            if let Ok(index) = ids.binary_search(&id) {
                flags[index] |= 1;
            }
        }
        let mut stmt = storage(self.connection.prepare(
            "SELECT media_id, kind FROM text_artifacts
             WHERE is_current = 1
               AND kind IN ('tags', 'caption')
               AND state IN ('complete', 'needs_review')
               AND provenance NOT IN ('', 'local-normalization-v1')
               AND trim(content, char(9, 10, 11, 12, 13, 32)) <> ''",
        ))?;
        let mut rows = storage(stmt.query([]))?;
        while let Some(row) = storage(rows.next())? {
            let id: usize = storage(row.get(0))?;
            if let Ok(index) = ids.binary_search(&id) {
                let kind: String = storage(row.get(1))?;
                flags[index] |= if kind == "tags" { 2 } else { 4 };
            }
        }
        Ok(flags)
    }

    /// Incremental flag updates for active `ids` when `ids_digest` has not changed.
    pub fn gallery_changed_flags_since(
        &self,
        after_event: i64,
        ids: &[usize],
    ) -> Result<Option<Vec<(usize, u8)>>, IngestError> {
        if after_event < 0 {
            return Ok(None);
        }
        let tx = storage(self.connection.unchecked_transaction())?;
        let mut cursor = after_event;
        let mut touched = BTreeSet::new();
        loop {
            let page = changes::read_page(&tx, cursor, 256)?;
            if page.snapshot_required {
                return Ok(None);
            }
            for event in page.events {
                match event.topic.as_str() {
                    "media" | "annotation" | "review" => {
                        if let Ok(id) = usize::try_from(event.entity_id) {
                            let _ = ids.binary_search(&id).map(|_| touched.insert(id));
                        }
                    }
                    "source" | "membership" | "quality" | "collection" | "download" | "job"
                    | "tag_rules" | "handoff" | "work" => {}
                    _ => return Ok(None),
                }
            }
            cursor = page.next_cursor;
            if cursor >= page.head {
                break;
            }
        }
        if touched.is_empty() {
            storage(tx.commit())?;
            return Ok(Some(Vec::new()));
        }
        let sql = format!(
            "SELECT m.id, m.keep, {}, {}
             FROM json_each(?1) ids CROSS JOIN media m ON m.id=ids.value
             WHERE NOT EXISTS(SELECT 1 FROM agent_reviews r
                              WHERE r.media_id=m.id AND r.decision='recycled')",
            generated("tags"),
            generated("caption")
        );
        let mut stmt = storage(tx.prepare(&sql))?;
        let mut updates = Vec::with_capacity(touched.len());
        let list: Vec<_> = touched.into_iter().collect();
        for chunk in list.chunks(256) {
            let json = storage(serde_json::to_string(chunk))?;
            let mut rows = storage(stmt.query([json]))?;
            while let Some(row) = storage(rows.next())? {
                let id: usize = storage(row.get(0))?;
                if let Ok(index) = ids.binary_search(&id) {
                    let keep: bool = storage(row.get(1))?;
                    let opt: bool = storage(row.get(2))?;
                    let cap: bool = storage(row.get(3))?;
                    let flag = u8::from(keep) | (u8::from(opt) * 2) | (u8::from(cap) * 4);
                    updates.push((index, flag));
                }
            }
        }
        drop(stmt);
        storage(tx.commit())?;
        Ok(Some(updates))
    }

    pub fn desktop_rows(
        &self,
        ids: &BTreeSet<usize>,
    ) -> Result<BTreeMap<usize, Option<DesktopMedia>>, IngestError> {
        if ids.len() > 256 {
            return Err(IngestError::InvalidMedia);
        }
        let tx = storage(self.connection.unchecked_transaction())?;
        self.recover_overwrites_on_open(true)?;
        let result = current_media(&tx, ids)?;
        storage(tx.commit())?;
        Ok(result)
    }

    pub fn gallery_members(
        &self,
        collections: &BTreeSet<usize>,
    ) -> Result<Vec<usize>, IngestError> {
        let mut stmt = storage(self.connection.prepare(
            "SELECT DISTINCT cm.media_id FROM json_each(?1) ids
             CROSS JOIN collection_media cm ON cm.collection_id=ids.value
             WHERE NOT EXISTS(SELECT 1 FROM agent_reviews r
                              WHERE r.media_id=cm.media_id AND r.decision='recycled')
             ORDER BY cm.media_id",
        ))?;
        let json = storage(serde_json::to_string(collections))?;
        storage(
            stmt.query_map([json], |r| r.get(0))
                .and_then(|r| r.collect()),
        )
    }

    pub fn gallery_summary(
        &self,
        collection: usize,
    ) -> Result<(usize, Option<usize>), IngestError> {
        storage(self.connection.query_row(
            "SELECT count(*),max(media_id) FROM collection_media cm
             WHERE cm.collection_id=?1 AND NOT EXISTS(SELECT 1 FROM agent_reviews r
             WHERE r.media_id=cm.media_id AND r.decision='recycled')",
            [collection],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ))
    }

    /// Dedicated worker connection only. Cancel superseded filters during
    /// SQLite's scan even if not one row has matched yet.
    pub fn gallery_search(
        &self,
        query: &GalleryQuery,
        cancel: Arc<AtomicBool>,
    ) -> Result<Vec<(i64, usize)>, IngestError> {
        self.connection
            .progress_handler(2048, Some(move || cancel.load(Ordering::Relaxed)));
        let result = self.gallery_search_rows(query, None);
        self.connection.progress_handler(0, None::<fn() -> bool>);
        result
    }

    /// Passing IDs drives at most one current delta page of rowid seeks.
    pub fn gallery_search_rows(
        &self,
        query: &GalleryQuery,
        changed: Option<&BTreeSet<usize>>,
    ) -> Result<Vec<(i64, usize)>, IngestError> {
        if changed.is_some_and(|ids| ids.len() > 256) || query.tokens.len() > 128 {
            return Err(IngestError::InvalidMedia);
        }
        let order = if query.area {
            format!("{DIM_W}*{DIM_H}")
        } else if query.rating {
            "coalesce((SELECT cast(q.aesthetic*1000 AS integer) FROM media_quality q WHERE q.media_id=m.id),-1)".to_owned()
        } else {
            "0".to_owned()
        };
        let mut sql = format!("SELECT {order}, m.id FROM ");
        let mut args: Vec<rusqlite::types::Value> = vec![];
        if let Some(ids) = changed {
            sql.push_str("json_each(?) ids CROSS JOIN media m ON m.id=ids.value ");
            args.push(storage(serde_json::to_string(ids))?.into());
        } else if !query.collections.is_empty() {
            sql.push_str("(SELECT DISTINCT media_id FROM collection_media WHERE collection_id IN (SELECT value FROM json_each(?))) cm CROSS JOIN media m ON m.id=cm.media_id ");
            args.push(storage(serde_json::to_string(&query.collections))?.into());
        } else {
            sql.push_str("media m ");
        }
        sql.push_str("WHERE NOT EXISTS(SELECT 1 FROM agent_reviews r WHERE r.media_id=m.id AND r.decision='recycled')");
        if changed.is_some() && !query.collections.is_empty() {
            sql.push_str(" AND EXISTS(SELECT 1 FROM collection_media cm WHERE cm.media_id=m.id AND cm.collection_id IN (SELECT value FROM json_each(?)))");
            args.push(storage(serde_json::to_string(&query.collections))?.into());
        }
        if let Some(source) = query.source {
            sql.push_str(
                " AND EXISTS(SELECT 1 FROM media_sources s WHERE s.media_id=m.id AND s.provider=?)",
            );
            args.push(source.to_owned().into());
        }
        if query.minimum {
            sql.push_str(&format!(" AND {DIM_W}>=1600 AND {DIM_H}>=1600"));
        }
        for token in &query.tokens {
            sql.push_str(" AND instr(json_extract(m.metadata,'$.post.tag_string'),?)>0");
            args.push(token.clone().into());
        }
        let condition = match query.review {
            0 => "1".to_owned(),
            1 => "m.keep=1".to_owned(),
            2 => "m.keep=0".to_owned(),
            3 => format!("NOT {}", generated("tags")),
            4 => format!("NOT {}", generated("caption")),
            5 => generated("tags"),
            6 => generated("caption"),
            7 => format!("{} AND {}", generated("tags"), generated("caption")),
            _ => return Err(IngestError::InvalidMedia),
        };
        sql.push_str(" AND ");
        sql.push_str(&condition);
        sql.push_str(" ORDER BY 1,2");
        let mut stmt = storage(self.connection.prepare(&sql))?;
        storage(
            stmt.query_map(rusqlite::params_from_iter(args), |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .and_then(|r| r.collect()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn directory_uses_covering_index_not_metadata() {
        let db = SqliteCatalog::in_memory().unwrap();
        let mut q = db
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {DIRECTORY}"))
            .unwrap();
        let rows = q
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(
            rows.iter()
                .any(|s| s.contains("media USING COVERING INDEX")),
            "{rows:?}"
        );
    }
}
