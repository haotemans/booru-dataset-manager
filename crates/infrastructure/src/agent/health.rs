//! Explicit on-demand scan. Fixed aggregate output: no row hydration, grouping
//! by untrusted metadata, file access, or implicit maintenance.
use super::ServiceReply;
use crate::catalog::SqliteCatalog;
use bdm_ports::IngestError;
use rusqlite::{Connection, Error, ErrorCode};
use serde_json::{json, Map, Value};
use std::time::{Duration, Instant};

const BUDGET: Duration = Duration::from_secs(30);

fn counts(db: &Connection, query: &str, names: &[&str]) -> rusqlite::Result<Value> {
    db.query_row(query, [], |row| {
        let fields = names
            .iter()
            .enumerate()
            .map(|(i, &key)| Ok((key.into(), json!(row.get::<_, u64>(i)?))))
            .collect::<rusqlite::Result<Map<_, _>>>()?;
        Ok(Value::Object(fields))
    })
}

fn scan(db: &Connection) -> rusqlite::Result<Value> {
    // Pin all aggregates to one read transaction. Bare projection CTEs do
    // not buffer the media rows; subsequent joins are indexed by media ID.
    let tx = db.unchecked_transaction()?;
    let media = counts(
        &tx,
        "WITH current AS (
           SELECT id,keep,CASE WHEN json_valid(metadata)
             THEN nullif(json_extract(metadata,'$.sha256'),'') END AS sha
           FROM media
         )
         SELECT count(*),
                count(*) FILTER (WHERE m.keep=1),
                count(*) FILTER (WHERE r.decision='recycled'),
                count(*) FILTER (WHERE d.media_id IS NOT NULL),
                count(*) FILTER (WHERE m.sha IS NULL),
                count(*) FILTER (WHERE r.image_sha256=m.sha),
                count(*) FILTER (WHERE r.media_id IS NOT NULL AND r.image_sha256 IS NOT m.sha),
                count(*) FILTER (WHERE r.decision='keep' AND r.image_sha256=m.sha),
                count(*) FILTER (WHERE r.decision='reject' AND r.image_sha256=m.sha),
                count(*) FILTER (WHERE r.decision='defer' AND r.image_sha256=m.sha),
                count(*) FILTER (WHERE NOT EXISTS(SELECT 1 FROM media_sources s WHERE s.media_id=m.id))
         FROM current m LEFT JOIN agent_reviews r ON r.media_id=m.id
         LEFT JOIN deletion_journal d ON d.media_id=m.id",
        &[
            "total",
            "kept_flag",
            "logical_recycle_held",
            "deletion_journal_held",
            "missing_current_hash",
            "current_review_records",
            "stale_review_records",
            "current_review_keep",
            "current_review_reject",
            "current_review_defer",
            "without_source_links",
        ],
    )?;
    let sources = counts(
        &tx,
        "SELECT count(*),
                count(*) FILTER (WHERE provider='danbooru'),
                count(*) FILTER (WHERE provider='gelbooru'),
                count(*) FILTER (WHERE provider='pixiv'),
                count(*) FILTER (WHERE provider NOT IN ('danbooru','gelbooru','pixiv'))
         FROM media_sources",
        &["total", "danbooru", "gelbooru", "pixiv", "other"],
    )?;
    let text = counts(
        &tx,
        "SELECT count(*) FILTER (WHERE kind='tags'),
                count(*) FILTER (WHERE kind='caption'),
                count(*) FILTER (WHERE kind='tags' AND reviewed=1),
                count(*) FILTER (WHERE kind='caption' AND reviewed=1)
         FROM text_artifacts
         WHERE is_current=1 AND length(trim(content,' '||char(9)||char(10)||char(13)))>0",
        &[
            "tags_current",
            "caption_current",
            "tags_reviewed_flag",
            "caption_reviewed_flag",
        ],
    )?;
    let structured = counts(
        &tx,
        "WITH bound AS (
           SELECT CASE WHEN json_valid(q.provenance) THEN q.provenance ELSE '{}' END AS p,
                  CASE WHEN json_valid(m.metadata)
                    THEN nullif(json_extract(m.metadata,'$.sha256'),'') END AS sha
           FROM media_quality q JOIN media m ON m.id=q.media_id
         ), coverage AS (
           SELECT p,sha=json_extract(p,'$.image_sha256') AS current FROM bound
         )
         SELECT count(*) FILTER (WHERE current AND json_type(p,'$.training')='object'),
                count(*) FILTER (WHERE current IS NOT 1 AND json_type(p,'$.training')='object'),
                count(*) FILTER (WHERE current AND json_type(p,'$.training.short_caption')='text'
                  AND length(trim(json_extract(p,'$.training.short_caption'),' '||char(9)||char(10)||char(13)))>0),
                count(*) FILTER (WHERE current AND json_type(p,'$.training.long_caption')='text'
                  AND length(trim(json_extract(p,'$.training.long_caption'),' '||char(9)||char(10)||char(13)))>0),
                count(*) FILTER (WHERE current AND json_array_length(p,'$.training.instances')>0),
                count(*) FILTER (WHERE current AND (json_array_length(p,'$.text_regions')>0 OR
                   json_array_length(p,'$.visual_regions')>0))
         FROM coverage",
        &[
            "sha_bound_training_present",
            "stale_or_unbound_training_present",
            "sha_bound_short_caption_present",
            "sha_bound_long_caption_present",
            "sha_bound_instances_present",
            "sha_bound_regions_present",
        ],
    )?;
    let analysis = counts(
        &tx,
        "SELECT count(*),count(*) FILTER (WHERE state='pending'),
                count(*) FILTER (WHERE state='needs_model'),count(*) FILTER (WHERE state='failed')
         FROM analysis_jobs",
        &["total", "pending", "needs_model", "failed"],
    )?;
    let downloads = counts(
        &tx,
        "WITH jobs AS (
           SELECT CASE WHEN json_valid(metadata) THEN json_extract(metadata,'$.state') END AS state
           FROM ingest_jobs
         )
         SELECT count(*),count(*) FILTER (WHERE state='queued'),
                count(*) FILTER (WHERE state IN ('running','pausing')),
                count(*) FILTER (WHERE state IN ('interrupted','paused')),
                count(*) FILTER (WHERE state='failed')
         FROM jobs",
        &[
            "total",
            "queued",
            "in_progress",
            "paused_or_interrupted",
            "failed",
        ],
    )?;
    let present: bool = tx.query_row(
        "SELECT count(*)=2 FROM sqlite_schema WHERE type='table' AND name IN ('agent_jobs','agent_work')",
        [],
        |row| row.get(0),
    )?;
    let (agent_jobs, agent_work) = if present {
        (
            counts(
                &tx,
                "SELECT count(*),count(*) FILTER (WHERE state='queued'),
                        count(*) FILTER (WHERE state='running'),
                        count(*) FILTER (WHERE state IN ('paused','pausing')),
                        count(*) FILTER (WHERE state='failed')
                 FROM agent_jobs",
                &["total", "queued", "running", "paused_or_pausing", "failed"],
            )?,
            counts(
                &tx,
                "SELECT count(*),
                        count(*) FILTER (WHERE stage IN ('local','triage','crop','final','annotation') AND lease IS NULL AND busy=0),
                        count(*) FILTER (WHERE stage='failed'),
                        count(*) FILTER (WHERE stage='recovery_required')
                 FROM agent_work",
                &["total", "unleased_pending_stage", "failed", "recovery_required"],
            )?,
        )
    } else {
        (Value::Null, Value::Null)
    };
    tx.commit()?;
    Ok(json!({
        "version":1,
        "scan":"full_local_metadata",
        "sqlite_runtime_budget_seconds":BUDGET.as_secs(),
        "visual_semantics_verified":false,
        "media":media,
        "source_links":sources,
        "annotation_artifacts":text,
        "structured_annotation_presence":structured,
        "jobs":{"analysis":analysis,"downloads":downloads,"agent_jobs":agent_jobs,"agent_work":agent_work}
    }))
}

fn budgeted_scan(db: &Connection, budget: Duration) -> Result<Value, IngestError> {
    let deadline = Instant::now() + budget;
    db.progress_handler(10_000, Some(move || Instant::now() >= deadline));
    let report = scan(db);
    db.progress_handler(0, None::<fn() -> bool>);
    report.map_err(|error| match error {
        Error::SqliteFailure(code, _) if code.code == ErrorCode::OperationInterrupted => {
            IngestError::Feedback {
                code: "catalog_health_timeout",
                message: "The full metadata scan exceeded its SQLite runtime budget; no partial report was returned.",
                next: None,
            }
        }
        _ => IngestError::Storage,
    })
}

pub(super) fn run(repo: &SqliteCatalog) -> Result<ServiceReply, IngestError> {
    budgeted_scan(&repo.connection, BUDGET).map(ServiceReply::success)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{
        tests::{fixture, ok, service},
        AgentServer,
    };
    use rmcp::handler::server::wrapper::Parameters;
    use rusqlite::params;

    #[tokio::test]
    async fn metadata_only_counts_keep_review_recycle_and_annotation_scopes_separately() {
        let (f, _, photo) = fixture();
        let db = &f.repo.connection;
        db.execute_batch(
            r#"INSERT INTO media(id,md5,metadata,keep) VALUES
                  (101,'fixture101','{"sha256":"current-101"}',1),
                  (102,'fixture102','{"sha256":"current-102"}',0),
                  (103,'fixture103','malformed',0);
             INSERT INTO agent_reviews(media_id,image_sha256,decision,report) VALUES
                  (101,'current-101','reject','{}'),
                  (102,'previous-102','recycled','{}');
             INSERT INTO deletion_journal VALUES(103,'{}');
             INSERT INTO analysis_jobs(media_id,state) VALUES
                  (101,'pending'),(102,'needs_model'),(103,'failed');
             INSERT INTO media_quality(media_id,provenance) VALUES
                  (101,'{"image_sha256":"current-101","training":{"short_caption":"Stored caption.","instances":[{}]},"visual_regions":[{}]}'),
                  (102,'{"image_sha256":"previous-102","training":{"long_caption":"Stale caption."}}'),
                  (103,'malformed');
             INSERT INTO ingest_jobs(collection_id,metadata)
                 SELECT id,'{"state":"failed"}' FROM collections LIMIT 1;
             INSERT INTO workflow_jobs(id,kind,metadata) VALUES(101,'agent','{}');
             INSERT INTO agent_jobs VALUES(101,'health-test','test','{}','{}','running');
             INSERT INTO agent_work(job_id,media_id,sha,revision,stage) VALUES
                  (101,101,'current-101','rev','failed'),
                  (101,102,'previous-102','rev','recovery_required'),
                  (101,103,'','rev','annotation');"#,
        )
        .unwrap();
        db.execute(
            "INSERT INTO media_sources(provider,post_id,media_id,metadata) VALUES('pixiv',78001,?1,'{}')",
            [photo.id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state,reviewed,is_current)
             VALUES(101,'caption','Prior','x','manual','complete',1,0),
                   (101,'caption','New','y','agent','needs_review',0,1),
                   (102,'tags','Unbound content','z','manual','complete',1,1),
                   (103,'caption',char(9)||char(10),'w','manual','complete',1,1)",
            [],
        )
        .unwrap();
        // Remove all image/sidecar files. Only the configured root still exists.
        std::fs::remove_dir_all(photo.path.parent().unwrap()).unwrap();
        let s = service(&f, false);
        let report = ok(&s, "catalog_health", json!({}));
        assert_eq!(report["visual_semantics_verified"], false);
        assert_eq!(report["media"]["total"], 4);
        assert_eq!(report["media"]["kept_flag"], 1);
        assert_eq!(report["media"]["logical_recycle_held"], 1);
        assert_eq!(report["media"]["deletion_journal_held"], 1);
        assert_eq!(report["media"]["current_review_reject"], 1);
        assert_eq!(report["media"]["stale_review_records"], 1);
        assert_eq!(report["media"]["missing_current_hash"], 1);
        assert_eq!(report["media"]["without_source_links"], 3);
        assert_eq!(report["source_links"]["total"], 2);
        assert_eq!(report["source_links"]["pixiv"], 1);
        assert_eq!(report["annotation_artifacts"]["caption_current"], 1);
        assert_eq!(report["annotation_artifacts"]["caption_reviewed_flag"], 0);
        assert_eq!(report["annotation_artifacts"]["tags_reviewed_flag"], 1);
        assert_eq!(
            report["structured_annotation_presence"],
            json!({"sha_bound_training_present":1,"stale_or_unbound_training_present":1,
              "sha_bound_short_caption_present":1,"sha_bound_long_caption_present":0,
              "sha_bound_instances_present":1,"sha_bound_regions_present":1})
        );
        assert_eq!(report["jobs"]["analysis"]["needs_model"], 1);
        assert_eq!(report["jobs"]["analysis"]["failed"], 1);
        assert_eq!(report["jobs"]["downloads"]["failed"], 1);
        assert_eq!(report["jobs"]["agent_jobs"]["running"], 1);
        assert_eq!(report["jobs"]["agent_work"]["failed"], 1);
        assert_eq!(report["jobs"]["agent_work"]["recovery_required"], 1);
        assert_eq!(report["jobs"]["agent_work"]["unleased_pending_stage"], 1);
        let bad = s.execute("catalog_health", json!({"unused":true}));
        assert_eq!(bad.metadata["code"], "invalid_arguments");

        let root = f.directory.path();
        let server = AgentServer::open(
            &root.join("catalog.sqlite3"),
            root,
            &root.join("library"),
            false,
        )
        .unwrap();
        let reply = server
            .bdm_catalog_health(Parameters(super::super::control_params::EmptyArgs {}))
            .await;
        assert_ne!(reply.is_error, Some(true));
        assert_eq!(
            report,
            serde_json::from_str::<Value>(&reply.content[0].as_text().unwrap().text).unwrap()
        );
    }

    #[test]
    fn budget_exhaustion_does_not_leave_a_progress_hook_or_partial_read_transaction() {
        let db = SqliteCatalog::in_memory().unwrap();
        db.connection
            .execute(
                "WITH RECURSIVE ids(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM ids WHERE i<20000)
             INSERT INTO media(md5,metadata) SELECT printf('%032x',i),?1 FROM ids",
                params!["{}"],
            )
            .unwrap();
        assert!(matches!(
            budgeted_scan(&db.connection, Duration::ZERO),
            Err(IngestError::Feedback {
                code: "catalog_health_timeout",
                ..
            })
        ));
        assert!(db.connection.is_autocommit());
        let report = budgeted_scan(&db.connection, Duration::from_secs(5)).unwrap();
        assert_eq!(report["media"]["total"], 20000);
    }
}
