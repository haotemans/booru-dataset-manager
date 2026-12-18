//! The public list page is capped at 24 media. Read just those IDs via indexed
//! seeks in the same SQLite snapshot, then release it before probing paths.
use super::{artifact_from_row, checked_path, summarize_review, Settings};
use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_ports::IngestError;
use serde_json::{json, Value};

const TEXT: &str = "SELECT t.kind,t.content,t.state,t.reviewed,t.provenance,ids.key
     FROM json_each(?1) ids CROSS JOIN text_artifacts t
     ON t.media_id=ids.value AND t.is_current=1";
const REVIEWS: &str = "SELECT ids.key,r.image_sha256,r.decision,r.report
     FROM json_each(?1) ids CROSS JOIN agent_reviews r ON r.media_id=ids.value";

#[derive(Default)]
struct Summary {
    caption_complete: bool,
    tags_generated: bool,
    tags_complete: bool,
    review: Value,
}

pub(super) fn rows(
    repo: &SqliteCatalog,
    settings: &Settings,
    collection: Option<i64>,
    after: i64,
    limit: usize,
) -> Result<Vec<Value>, IngestError> {
    let tx = storage(repo.connection.unchecked_transaction())?;
    let media = repo.media_page(collection, after, limit)?;
    if media.is_empty() {
        storage(tx.commit())?;
        return Ok(Vec::new());
    }
    let ids: Vec<_> = media.iter().map(|m| m.id).collect();
    let keys = storage(serde_json::to_string(&ids))?;
    let mut summaries: Vec<_> = media.iter().map(|_| Summary::default()).collect();
    // json_each.key is the position in the locally constructed array, NOT
    // a media ID. Consume potentially large annotation bodies one at a time.
    {
        let mut stmt = storage(tx.prepare(TEXT))?;
        let mut rows = storage(stmt.query([&keys]))?;
        while let Some(row) = storage(rows.next())? {
            let index: usize = storage(row.get(5))?;
            let a = storage(artifact_from_row(row, ids[index]))?;
            let s = &mut summaries[index];
            if a.kind == "caption" {
                s.caption_complete |= a.state == "complete" && !a.content.is_empty();
            } else if a.kind == "tags" && a.is_generated_output() {
                s.tags_generated = true;
                s.tags_complete |= a.state == "complete";
            }
        }
    }
    {
        let mut stmt = storage(tx.prepare(REVIEWS))?;
        let mut rows = storage(stmt.query([&keys]))?;
        while let Some(row) = storage(rows.next())? {
            let index: usize = storage(row.get(0))?;
            let sha: String = storage(row.get(1))?;
            let decision: String = storage(row.get(2))?;
            let raw: String = storage(row.get(3))?;
            let report = serde_json::from_str(&raw).unwrap_or_default();
            summaries[index].review = summarize_review(
                sha == media[index].sha256,
                &Value::String(decision),
                &report,
            );
        }
    }
    storage(tx.commit())?;
    Ok(media
        .into_iter()
        .zip(summaries)
        .map(|(m, s)| {
            json!({
                "id":m.id,"sha256":m.sha256,"dimensions":m.dimensions(),"keep":m.keep,
                "artist":m.post.tag_string_artist,
                "in_configured_library":checked_path(&m.path,settings).is_ok(),
                "caption_complete":s.caption_complete,"tags_generated":s.tags_generated,
                "tags_complete":s.tags_complete,"agent_review":s.review
            })
        })
        .collect())
}

#[cfg(test)]
#[test]
fn page_summary_queries_seek_both_indexes() {
    let db = SqliteCatalog::in_memory().unwrap();
    for sql in [TEXT, REVIEWS] {
        let mut stmt = db
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let plan = stmt
            .query_map(["[4,61]"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        eprintln!("{plan:?}");
        assert!(
            plan.iter().any(|step| step.starts_with("SEARCH ")),
            "{plan:?}"
        );
        assert!(
            plan.iter()
                .all(|s| !s.starts_with("SCAN ") || s.starts_with("SCAN ids VIRTUAL TABLE")),
            "{plan:?}"
        );
    }
}
