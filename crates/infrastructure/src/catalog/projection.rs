//! Local, read-only projection for a live desktop. This is *not* a wire
//! payload: paths and private text belong only on this machine. Replay the
//! same invalidations as CLI/MCP, then hydrate changed IDs in one snapshot.
use super::{changes, record, SqliteCatalog};
use crate::{
    ai::AnnotationDetails,
    ingest::storage,
    workflows::{TextArtifact, WorkflowJob},
};
use bdm_domain::{
    catalog::CollectionRecord,
    dedup::DuplicateCandidate,
    ingest::{IngestJob, StoredMedia},
    sources::SourceProvider,
    tags::TagRules,
};
use bdm_ports::IngestError;
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, BTreeSet};

mod gallery;
pub mod inventory;
pub mod tag_counts;
pub use gallery::{GalleryActivity, GalleryQuery};
const PAGE: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopCursor {
    pub event: i64,
    audit: i64,
}

pub struct DesktopMedia {
    pub stored: StoredMedia,
    pub providers: BTreeSet<SourceProvider>,
    pub rejected: bool,
    pub artifacts: Vec<TextArtifact>,
    pub details: Option<AnnotationDetails>,
}

pub struct DesktopDelta {
    pub links_changed: bool,
    pub next: DesktopCursor,
    pub more: bool,
    /// Missing IDs are tombstones, including logical quarantine.
    pub media: BTreeMap<usize, Option<DesktopMedia>>,
    pub collections: BTreeMap<usize, Option<CollectionRecord>>,
    pub downloads: BTreeMap<i64, Option<IngestJob>>,
    pub jobs: BTreeMap<i64, Option<WorkflowJob>>,
    pub rules: Option<TagRules>,
    pub candidates: Option<Vec<DuplicateCandidate>>,
}

// Force the <=256 requested IDs to drive rowid seeks, including on catalogs
// with ANALYZE statistics. Each child collection is independent (no fanout).
const MEDIA: &str = "SELECT m.id, m.metadata, m.keep,
     (SELECT json_group_array(collection_id) FROM collection_media WHERE media_id=m.id),
     (SELECT json_group_array(provider) FROM media_sources WHERE media_id=m.id),
     r.decision, r.image_sha256, q.provenance
     FROM json_each(?1) ids CROSS JOIN media m ON m.id=ids.value
     LEFT JOIN agent_reviews r ON r.media_id=m.id
     LEFT JOIN media_quality q ON q.media_id=m.id
     WHERE r.decision IS NOT 'recycled'";
const TEXT: &str = "SELECT t.media_id, t.kind, t.content, t.state, t.reviewed, t.provenance
     FROM json_each(?1) ids CROSS JOIN text_artifacts t
     ON t.media_id=ids.value AND t.is_current=1";
const COLLECTIONS: &str =
    "SELECT c.id,c.source_tag_id,c.category,c.tag,c.remote_post_count,c.provider
     FROM json_each(?1) ids CROSS JOIN collections c ON c.id=ids.value";
const DOWNLOADS: &str =
    "SELECT j.id,j.metadata FROM json_each(?1) ids CROSS JOIN ingest_jobs j ON j.id=ids.value";
const JOBS: &str =
    "SELECT j.id,j.metadata FROM json_each(?1) ids CROSS JOIN workflow_jobs j ON j.id=ids.value";

fn current_media(
    db: &Connection,
    ids: &BTreeSet<usize>,
) -> Result<BTreeMap<usize, Option<DesktopMedia>>, IngestError> {
    let mut out: BTreeMap<_, _> = ids.iter().map(|&id| (id, None)).collect();
    if ids.is_empty() {
        return Ok(out);
    }
    let keys = storage(serde_json::to_string(ids))?;
    let mut stmt = storage(db.prepare(MEDIA))?;
    let mut rows = storage(stmt.query([&keys]))?;
    while let Some(row) = storage(rows.next())? {
        let id: usize = storage(row.get(0))?;
        let mut stored: StoredMedia =
            storage(serde_json::from_str(&storage(row.get::<_, String>(1))?))?;
        stored.id = id as i64;
        stored.keep = storage(row.get(2))?;
        stored.collections = storage(serde_json::from_str(&storage(row.get::<_, String>(3))?))?;
        let providers = storage(serde_json::from_str(&storage(row.get::<_, String>(4))?))?;
        let rejected = storage(row.get::<_, Option<String>>(5))?.as_deref() == Some("reject")
            && storage(row.get::<_, Option<String>>(6))?.as_ref() == Some(&stored.sha256);
        let details =
            storage(row.get::<_, Option<String>>(7))?.and_then(|s| annotation_details(&s));
        out.insert(
            id,
            Some(DesktopMedia {
                stored,
                providers,
                rejected,
                details,
                artifacts: Vec::new(),
            }),
        );
    }
    let mut stmt = storage(db.prepare(TEXT))?;
    let mut rows = storage(stmt.query([&keys]))?;
    while let Some(row) = storage(rows.next())? {
        let id: usize = storage(row.get(0))?;
        if let Some(Some(media)) = out.get_mut(&id) {
            media.artifacts.push(TextArtifact {
                media_id: id as i64,
                kind: storage(row.get(1))?,
                content: storage(row.get(2))?,
                state: storage(row.get(3))?,
                reviewed: storage(row.get(4))?,
                provenance: storage(row.get(5))?,
            });
        }
    }
    Ok(out)
}

pub(crate) fn annotation_details(raw: &str) -> Option<AnnotationDetails> {
    serde_json::from_str::<AnnotationDetails>(raw)
        .ok()
        .filter(|details| {
            !details.text_regions.is_empty()
                || !details.visual_regions.is_empty()
                || !details.review_reasons.is_empty()
                || !details.special_elements.is_empty()
                || details.user_hint.is_some()
                || !details.schema_version.is_empty()
                || details.training.is_some()
                || details.aesthetics.is_some()
        })
}

fn read_jobs<T: serde::de::DeserializeOwned>(
    db: &Connection,
    sql: &str,
    ids: &BTreeSet<i64>,
) -> Result<BTreeMap<i64, Option<T>>, IngestError> {
    let mut out: BTreeMap<_, _> = ids.iter().map(|&id| (id, None)).collect();
    if !ids.is_empty() {
        let mut stmt = storage(db.prepare(sql))?;
        let mut rows = storage(stmt.query([storage(serde_json::to_string(ids))?]))?;
        while let Some(row) = storage(rows.next())? {
            let json: String = storage(row.get(1))?;
            out.insert(
                storage(row.get(0))?,
                Some(storage(serde_json::from_str(&json))?),
            );
        }
    }
    Ok(out)
}

impl SqliteCatalog {
    /// Capture before taking a full snapshot; overlapping commits are replayed.
    /// Never reuse this cursor independently of its in-memory projection.
    pub fn desktop_cursor(&self) -> Result<DesktopCursor, IngestError> {
        let audit = storage(self.connection.query_row(
            "SELECT coalesce(max(id),0) FROM audit_log",
            [],
            |r| r.get(0),
        ))?;
        Ok(DesktopCursor {
            event: self.changes_since(0, 1)?.head,
            audit,
        })
    }

    pub fn recycled_media_ids(&self) -> Result<BTreeSet<usize>, IngestError> {
        let mut stmt = storage(
            self.connection
                .prepare("SELECT media_id FROM agent_reviews WHERE decision='recycled'"),
        )?;
        storage(
            stmt.query_map([], |row| row.get(0))
                .and_then(|rows| rows.collect()),
        )
    }

    /// A retry of one stale path must not consume any unrelated invalidations.
    pub fn desktop_media(&self, id: usize) -> Result<Option<DesktopMedia>, IngestError> {
        let tx = storage(self.connection.unchecked_transaction())?;
        self.recover_overwrites_on_open(true)?;
        let mut rows = current_media(&tx, &BTreeSet::from([id]))?;
        storage(tx.commit())?;
        Ok(rows.remove(&id).flatten())
    }

    /// Fetch a replacement cover only for a collection that lost its highest ID.
    /// Do not recount every member after ordinary add, remove or review changes.
    pub fn desktop_covers(
        &self,
        collections: &BTreeSet<usize>,
    ) -> Result<BTreeMap<usize, Option<usize>>, IngestError> {
        let mut out = BTreeMap::new();
        for ids in collections.iter().copied().collect::<Vec<_>>().chunks(PAGE) {
            let mut stmt = storage(self.connection.prepare(
                "SELECT ids.value,(SELECT cm.media_id FROM collection_media cm
                  WHERE cm.collection_id=ids.value
                  AND NOT EXISTS(SELECT 1 FROM agent_reviews r WHERE r.media_id=cm.media_id AND r.decision='recycled')
                  ORDER BY cm.media_id DESC LIMIT 1)
                 FROM json_each(?1) ids"
            ))?;
            let mut rows = storage(stmt.query([storage(serde_json::to_string(ids))?]))?;
            while let Some(row) = storage(rows.next())? {
                out.insert(storage(row.get(0))?, storage(row.get(1))?);
            }
        }
        Ok(out)
    }

    /// None means a gap/unknown event: the caller MUST rebuild instead of
    /// advancing the cursor. A failed query never returns a partial delta.
    pub fn desktop_delta(
        &self,
        cursor: DesktopCursor,
    ) -> Result<Option<DesktopDelta>, IngestError> {
        let tx = storage(self.connection.unchecked_transaction())?;
        self.recover_overwrites_on_open(true)?;
        let page = changes::read_page(&tx, cursor.event, PAGE)?;
        if page.snapshot_required {
            return Ok(None);
        }
        let mut media = BTreeSet::new();
        let mut collections = BTreeSet::new();
        let mut jobs = BTreeSet::new();
        let mut downloads = BTreeSet::new();
        let mut rules = false;
        let mut links_changed = false;
        for event in page.events {
            let id = event.entity_id;
            links_changed |= event.topic == "membership";
            match event.topic.as_str() {
                "media" | "source" | "membership" | "annotation" | "quality" | "review" => {
                    media.insert(storage(usize::try_from(id))?);
                }
                "collection" => {
                    collections.insert(storage(usize::try_from(id))?);
                }
                "download" => {
                    downloads.insert(id);
                }
                "job" => {
                    jobs.insert(id);
                }
                "tag_rules" => rules = true,
                // The Agent task board owns its own monitor. Work and lease
                // events do not invalidate any desktop media or job payload.
                "handoff" | "work" => {}
                _ => return Ok(None),
            }
        }
        let media = current_media(&tx, &media)?;
        let mut records: BTreeMap<_, _> = collections.iter().map(|&id| (id, None)).collect();
        if !collections.is_empty() {
            let mut stmt = storage(tx.prepare(COLLECTIONS))?;
            let mut rows = storage(stmt.query([storage(serde_json::to_string(&collections))?]))?;
            while let Some(row) = storage(rows.next())? {
                let value = storage(record(row))?;
                records.insert(storage(usize::try_from(value.id))?, Some(value));
            }
        }
        let downloads = read_jobs(&tx, DOWNLOADS, &downloads)?;
        let jobs = read_jobs::<WorkflowJob>(&tx, JOBS, &jobs)?;
        let rules = rules.then(|| self.tag_rules()).transpose()?;

        // v1 has no duplicate-candidate trigger. Keep legacy pair decisions
        // visible via their durable audit markers and dedup completion, not
        // by reloading the candidate table after every unrelated write.
        let mut pairs = jobs.values().flatten().any(|job| {
            job.kind.contains("dedup") && !matches!(job.state.as_str(), "running" | "queued")
        });
        let mut audit = cursor.audit;
        let mut seen = 0;
        {
            let mut stmt = storage(
                tx.prepare("SELECT id,action FROM audit_log WHERE id>?1 ORDER BY id LIMIT ?2"),
            )?;
            let mut rows = storage(stmt.query(params![audit, PAGE]))?;
            while let Some(row) = storage(rows.next())? {
                audit = storage(row.get(0))?;
                seen += 1;
                pairs |= matches!(
                    storage(row.get::<_, String>(1))?.as_str(),
                    "agent_duplicate_scan"
                        | "agent_duplicate_decision"
                        | "review_similarity_keep_both"
                        | "review_similarity_restore"
                );
            }
        }
        let candidates = pairs.then(|| self.list_candidates()).transpose()?;
        storage(tx.commit())?;
        Ok(Some(DesktopDelta {
            links_changed,
            next: DesktopCursor {
                event: page.next_cursor,
                audit,
            },
            more: page.next_cursor < page.head || seen == PAGE,
            media,
            collections: records,
            downloads,
            jobs,
            rules,
            candidates,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        static TRACE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    fn statements(db: &mut SqliteCatalog, cursor: DesktopCursor) -> (DesktopDelta, Vec<String>) {
        db.connection.trace(Some(|sql| {
            TRACE.with(|q| q.borrow_mut().push(sql.to_owned()))
        }));
        let delta = db.desktop_delta(cursor).unwrap().unwrap();
        db.connection.trace(None);
        (delta, TRACE.with(|q| q.take()))
    }

    #[test]
    fn row_queries_are_bounded_by_page_not_event_count() {
        let mut db = SqliteCatalog::in_memory().unwrap();
        let template = serde_json::json!({
            "id": 0, "path": "fixture.png", "thumbnail": "fixture-thumb.png", "sha256": "0".repeat(64),
            "collections": [], "keep": false, "post": {
                "id": 1, "file_size": 1024, "image_width": 1024, "image_height": 1024,
                "tag_string": "artist sky", "tag_string_artist": "artist", "tag_string_character": "",
                "rating": "g", "is_deleted": false
            }
        }).to_string();
        db.connection
            .execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1000)
            INSERT INTO media(id,md5,metadata) SELECT i,printf('%032x',i),?1 FROM n",
                [template],
            )
            .unwrap();
        let before = db.desktop_cursor().unwrap();
        db.connection
            .execute(
                "INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
                VALUES(999,'tags','blue','hash','manual','complete')",
                [],
            )
            .unwrap();
        let (first, single) = statements(&mut db, before);
        assert_eq!(first.media.len(), 1);
        assert_eq!(
            first.media[&999].as_ref().unwrap().artifacts[0].content,
            "blue"
        );
        assert_eq!(
            single
                .iter()
                .filter(|sql| sql.contains("CROSS JOIN media m"))
                .count(),
            1
        );
        assert_eq!(
            single
                .iter()
                .filter(|sql| sql.contains("CROSS JOIN text_artifacts"))
                .count(),
            1
        );
        assert!(!single
            .iter()
            .any(|sql| sql.contains("FROM duplicate_candidates")));
        db.connection
            .execute(
                "INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
            SELECT id,'caption','new','hash','manual','complete' FROM media",
                [],
            )
            .unwrap();
        let mut cursor = first.next;
        let (mut count, mut calls, mut pages) = (0, 0, 0);
        loop {
            let (delta, sql) = statements(&mut db, cursor);
            assert_eq!(single.len(), sql.len());
            assert!(delta.media.len() <= PAGE);
            calls += sql.len();
            pages += 1;
            count += delta.media.len();
            cursor = delta.next;
            if !delta.more {
                break;
            }
        }
        assert_eq!((pages, count), (4, 1000));
        let (_, idle) = statements(&mut db, cursor);
        db.connection
            .execute(
                "INSERT INTO workflow_jobs(id,kind,metadata) VALUES(7,'export','{\"id\":7}')",
                [],
            )
            .unwrap();
        let (delta, jobs) = statements(&mut db, cursor);
        assert_eq!(delta.jobs[&7].as_ref().unwrap().id, 7);
        assert!(idle
            .iter()
            .chain(&jobs)
            .all(|sql| !sql.contains("CROSS JOIN media m") && !sql.contains("text_artifacts")));
        println!("desktop_delta SQL incl BEGIN/COMMIT: one={}, 1000={calls} ({pages} pages), no_event={}, job_only={}",single.len(),idle.len(),jobs.len());
    }

    #[test]
    fn json_keys_drive_indexed_seeks_not_whole_table_scans() {
        let db = SqliteCatalog::in_memory().unwrap();
        for sql in [MEDIA, TEXT, COLLECTIONS, DOWNLOADS, JOBS] {
            let mut stmt = db
                .connection
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let steps = stmt
                .query_map(["[23,82]"], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert!(steps.iter().any(|s| s.starts_with("SEARCH ")), "{steps:?}");
            assert!(
                steps
                    .iter()
                    .all(|s| !s.starts_with("SCAN ") || s.starts_with("SCAN ids VIRTUAL TABLE")),
                "{steps:?}"
            );
        }
    }
}
