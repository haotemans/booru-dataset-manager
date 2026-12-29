//! Read-only projection for the desktop. Never expose lease tokens, credentials or raw requests.
use super::budget::{read as billing, Billing};
use super::jobs;
use crate::ingest::storage;
use bdm_ports::IngestError;
use rusqlite::{params, Connection, OpenFlags};
use std::{path::Path, time::Duration};

#[derive(Default)]
pub struct Snapshot {
    pub batches: Vec<Batch>,
    pub selected: Option<i64>,
    pub items: Vec<Item>,
    pub daemon: bool,
    pub human_turn: bool,
}

#[derive(Clone, Default)]
pub struct Batch {
    /// Positive for a pipeline download, negative for an independent work job.
    pub key: i64,
    pub label: String,
    pub phase: String,
    pub job: Option<i64>,
    pub state: String,
    pub imported: usize,
    pub examined: usize,
    pub uploads: usize,
    pub budget: usize,
    pub unconfirmed: Option<i64>,
    pub minimum: Option<f64>,
    pub problem: Option<String>,
    pub billing: Billing,
    pub standby: super::standby::State,
    pub handoff_pending: Option<bool>,
    pub collection: Option<String>,
}

#[derive(Clone, Default)]
pub struct TaskSummary {
    pub batch: Batch,
    pub total: usize,
    pub completed: usize,
    pub active: usize,
    pub review: usize,
    pub human: bool,
    pub uncertain: usize,
    pub questions: usize,
}

/// Non-secret marker for the latest successfully recorded step, not a lease,
/// a new authorization, or a claim that the entire job is finished.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkCheckpoint {
    pub work_id: i64,
    pub generation: i64,
    pub actor: String,
    pub stage: String,
}

#[derive(Default)]
pub struct Item {
    pub id: usize,
    pub stage: String,
    pub reason: Option<String>,
    pub review_reason: Option<String>,
    pub score: Option<f64>,
    pub cached: bool,
    pub active: bool,
    pub writing: bool,
    pub changed: bool,
    pub work_id: Option<i64>,
    pub generation: Option<i64>,
    pub checkpoint: Option<WorkCheckpoint>,
}

impl Item {
    pub fn review(&self) -> bool {
        self.changed
            || matches!(
                self.stage.as_str(),
                "held" | "deferred" | "review" | "failed" | "recovery_required"
            )
    }
}

impl Batch {
    pub fn live(&self) -> bool {
        super::contract::TaskState::from_stored(&self.state).live()
    }
}

/// Open visual questions are separate from screening exclusions, stale files,
/// failed jobs, model annotation holds and the pending-deletion queue. Keep
/// immutable work receipts intact so undo can reopen the original question.
pub(super) fn pending_reviews(
    db: &Connection,
    job: i64,
) -> Result<std::collections::BTreeMap<usize, String>, IngestError> {
    let mut stmt = storage(db.prepare(
        "SELECT w.media_id,coalesce(
            nullif(trim(json_extract(w.result,'$.review_reason')),''),
            CASE WHEN r.decision='defer'
                AND json_extract(r.report,'$.stage')='final'
                AND json_extract(r.report,'$.decision')='defer'
                AND json_extract(w.result,'$.checkpoint.stage') IN ('triage','crop','final')
              THEN nullif(trim(json_extract(r.report,'$.reason')),'') END,
            CASE WHEN json_extract(w.result,'$.screening_reason') IN ('内容待复核','评分待复核')
                 THEN json_extract(w.result,'$.screening_reason') END
         ) AS reason
         FROM agent_work w JOIN agent_jobs j ON j.id=w.job_id
         JOIN media m ON m.id=w.media_id AND json_extract(m.metadata,'$.sha256')=w.sha
         LEFT JOIN agent_reviews r ON r.media_id=m.id AND r.image_sha256=w.sha
         WHERE w.job_id=?1 AND json_extract(j.options,'$.mode')='curate'
           AND w.stage='deferred' AND w.busy=0 AND w.lease IS NULL AND m.keep=0
           AND coalesce(r.decision,'defer')='defer'
           AND json_extract(r.report,'$.human_override') IS NULL
           AND json_extract(r.report,'$.annotation_hold') IS NULL
           AND json_extract(w.result,'$.handoff_actor') IS NOT 'human'
           AND reason IS NOT NULL ORDER BY w.id",
    ))?;
    let rows = storage(stmt.query_map([job], |row| Ok((row.get(0)?, row.get(1)?))))?;
    storage(rows.collect())
}

fn open(path: &Path) -> Result<Connection, IngestError> {
    let db = storage(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    ))?;
    storage(db.busy_timeout(Duration::from_millis(150)))?;
    Ok(db)
}

fn installed(tx: &Connection) -> Result<bool, IngestError> {
    storage(tx.query_row(
        "SELECT count(*)=3 FROM sqlite_master WHERE type='table' AND name IN ('agent_jobs','agent_pipelines','agent_upload_intent')",
        [], |r|r.get(0),
    ))
}

fn batches(tx: &Connection, selected: Option<i64>, limit: i64) -> Result<Vec<Batch>, IngestError> {
    let mut pending = std::collections::BTreeMap::<i64, bool>::new();
    if jobs::handoff::installed(tx)? {
        let mut waiting = storage(tx.prepare("SELECT job_id,human FROM agent_handoff_wait"))?;
        let rows = storage(waiting.query_map([], |row| Ok((row.get(0)?, row.get(1)?))))?;
        for row in rows {
            let (job, human) = storage(row)?;
            pending.insert(job, human);
        }
    }
    let mut stmt=storage(tx.prepare(
        "SELECT * FROM (
         SELECT p.download_id AS k, json_extract(i.metadata,'$.tag') AS label,p.stage AS phase,p.job_id,
         CASE WHEN j.id IS NOT NULL THEN j.state
              WHEN a.state!='completed' THEN a.state
              WHEN p.stage='download' THEN 'prepare' ELSE p.stage END AS state,
         coalesce(json_extract(i.metadata,'$.progress.imported'),0), coalesce(json_extract(i.metadata,'$.progress.examined'),0),
         p.uploads,coalesce(json_extract(p.options,'$.max_uploads'),0),u.media,json_extract(p.options,'$.illustration_minimum'),p.error,NULL
         FROM agent_pipelines p JOIN agent_downloads a ON a.id=p.download_id
         JOIN ingest_jobs i ON i.id=a.id LEFT JOIN agent_jobs j ON j.id=p.job_id
         LEFT JOIN agent_upload_intent u ON u.run=p.download_id
         UNION ALL
         SELECT -j.id,coalesce(json_extract(j.options,'$.mode'),'curate'),'curate',j.id,j.state,0,0,0,0,NULL,json_extract(j.options,'$.illustration_minimum'),NULL,c.tag
         FROM agent_jobs j LEFT JOIN collections c ON c.id=json_extract(j.options,'$.collection_id')
         WHERE NOT EXISTS(SELECT 1 FROM agent_pipelines p WHERE p.job_id=j.id)
        )
        ORDER BY k IS ?1 DESC, state IN ('running','queued','prepare','screen','pausing') DESC, abs(k) DESC LIMIT ?2"
    ))?;
    storage(
        stmt.query_map(params![selected, limit], |r| {
            Ok(Batch {
                key: r.get(0)?,
                label: r.get(1)?,
                phase: r.get(2)?,
                job: r.get(3)?,
                state: r.get(4)?,
                imported: r.get(5)?,
                examined: r.get(6)?,
                uploads: r.get(7)?,
                budget: r.get(8)?,
                unconfirmed: r.get(9)?,
                minimum: r.get(10)?,
                problem: r.get(11)?,
                collection: r.get(12)?,
                billing: Billing::default(),
                standby: Default::default(),
                handoff_pending: r
                    .get::<_, Option<i64>>(3)?
                    .and_then(|id| pending.get(&id).copied()),
            })
        })
        .and_then(|rows| rows.collect()),
    )
}

/// A catalog snapshot for the home and task lists. No media, payloads or leases
/// leave the database. Opening an older row pins it ahead of the selector limit.
pub fn task_index(path: &Path, history: bool) -> Result<Vec<TaskSummary>, IngestError> {
    let mut db = open(path)?;
    let tx = storage(db.transaction())?;
    if !installed(&tx)? {
        return Ok(Vec::new());
    }
    let mut uncertain = std::collections::BTreeMap::<i64, usize>::new();
    let journal: bool = storage(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='agent_vision_attempts')",
        [],
        |row| row.get(0),
    ))?;
    let at = jobs::now();
    if journal {
        let mut query = storage(tx.prepare(
            "SELECT a.job_id,count(DISTINCT a.work_id)
             FROM agent_vision_attempts a JOIN agent_work w ON w.job_id=a.job_id AND w.id=a.work_id
             WHERE (a.state IN ('unconfirmed','host_timeout','charged_lost') OR
               (a.state IN ('sent','prepared') AND (w.lease IS NULL OR w.expires<=?1 OR w.generation!=a.generation)))
             AND NOT EXISTS(SELECT 1 FROM agent_vision_attempts b
                 WHERE b.job_id=a.job_id AND b.work_id=a.work_id AND b.stage=a.stage AND b.generation>a.generation)
             GROUP BY a.job_id",
        ))?;
        let rows = storage(query.query_map([at], |r| Ok((r.get(0)?, r.get(1)?))))?;
        for row in rows {
            let (job, n) = storage(row)?;
            uncertain.insert(job, n);
        }
    }
    let mut counts = storage(tx.prepare(
        "SELECT count(*),count(*) FILTER (WHERE stage='completed'),
                count(*) FILTER (WHERE busy=1 OR (lease IS NOT NULL AND expires>?2)),
                count(*) FILTER (WHERE stage IN ('held','review','deferred','failed','recovery_required'))
         FROM agent_work WHERE job_id=?1",
    ))?;
    let mut result = Vec::new();
    for mut batch in batches(&tx, None, -1)? {
        let closed = matches!(batch.state.as_str(), "completed" | "cancelled" | "empty");
        let mut questions = 0;
        let mut unresolved = 0;
        if let Some(job) = batch.job {
            batch.standby = super::standby::state(&tx, job)?;
            unresolved = uncertain.get(&job).copied().unwrap_or_default();
            if batch.state != "cancelled"
                && storage(tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM agent_work WHERE job_id=?1 AND stage='deferred')",
                    [job],
                    |row| row.get::<_, bool>(0),
                ))?
            {
                questions = pending_reviews(&tx, job)?.len();
            }
        }
        if !history && closed && questions == 0 && unresolved == 0 && batch.unconfirmed.is_none() {
            continue;
        }
        let mut summary = TaskSummary {
            batch,
            questions,
            uncertain: unresolved,
            ..Default::default()
        };
        if let Some(job) = summary.batch.job {
            storage(counts.query_row(params![job, at], |r| {
                summary.total = r.get(0)?;
                summary.completed = r.get(1)?;
                summary.active = r.get(2)?;
                summary.review = r.get(3)?;
                Ok(())
            }))?;
            summary.human = jobs::human_turn(&tx, job)?;
        }
        result.push(summary);
    }
    Ok(result)
}

pub fn read(path: &Path, selected: Option<i64>) -> Result<Snapshot, IngestError> {
    let mut db = open(path)?;
    let tx = storage(db.transaction())?;
    if !installed(&tx)? {
        return Ok(Snapshot::default());
    }
    let daemon = jobs::daemon_status(&tx, path)?.is_some_and(|status| status.alive);
    let mut batches = batches(&tx, selected, 40)?;
    let Some(index) = batches
        .iter()
        .position(|b| Some(b.key) == selected)
        .or_else(|| (selected.is_none() && !batches.is_empty()).then_some(0))
    else {
        return Ok(Snapshot {
            daemon,
            batches,
            ..Default::default()
        });
    };
    let b = &mut batches[index];
    let key = b.key;
    if let Some(job) = b.job {
        b.billing = billing(&tx, job)?;
        b.standby = super::standby::state(&tx, job)?;
    }
    let mut questions = pending_reviews(&tx, b.job.unwrap_or(0))?;
    let mut q = storage(tx.prepare(
        "WITH scope(media,sha,screen) AS (
          SELECT media,sha,result FROM agent_pipeline_items WHERE run=?1
          UNION ALL SELECT media_id,sha,NULL FROM agent_work WHERE job_id=?2 AND ?1<0
        )
        SELECT s.media,coalesce(w.stage, CASE WHEN s.screen IS NULL THEN 'waiting'
            WHEN json_extract(s.screen,'$.pass')=1 THEN 'passed' ELSE 'held' END),
            coalesce(json_extract(w.result,'$.screening_reason'),json_extract(s.screen,'$.reason')),
            coalesce(json_extract(w.result,'$.aesthetic'),json_extract(s.screen,'$.score')),
            coalesce(json_extract(s.screen,'$.cached'),0),
            coalesce(w.lease IS NOT NULL AND w.expires>?3,0),
            m.id IS NULL OR json_extract(m.metadata,'$.sha256') IS NOT coalesce(w.sha,s.sha),
            w.id,w.generation,json_extract(w.result,'$.checkpoint'),coalesce(w.busy,0)
        FROM scope s LEFT JOIN agent_work w ON w.job_id=?2 AND w.media_id=s.media
        LEFT JOIN media m ON m.id=s.media ORDER BY s.media",
    ))?;
    let items: Vec<Item> = storage(
        q.query_map(params![key, b.job, jobs::now()], |r| {
            Ok(Item {
                id: r.get(0)?,
                review_reason: questions.remove(&r.get::<_, usize>(0)?),
                stage: r.get(1)?,
                reason: r.get(2)?,
                score: r.get(3)?,
                cached: r.get(4)?,
                active: r.get(5)?,
                writing: r.get(10)?,
                changed: r.get(6)?,
                work_id: r.get(7)?,
                generation: r.get(8)?,
                checkpoint: r
                    .get::<_, Option<String>>(9)?
                    .as_deref()
                    .and_then(|raw| serde_json::from_str(raw).ok()),
            })
        })
        .and_then(|rows| rows.collect()),
    )?;
    let human_turn = if let Some(job) = b.job {
        jobs::human_turn(&tx, job)?
    } else {
        false
    };
    Ok(Snapshot {
        batches,
        selected: Some(key),
        items,
        daemon,
        human_turn,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tests::{fixture, ok, service};
    use serde_json::json;

    #[test]
    fn desktop_monitor_tracks_scoped_work_without_claiming_or_changing_it() {
        let (f, _, m) = fixture();
        let s = service(&f, true);
        let path = &s.catalog;
        assert!(read(path, None).unwrap().batches.is_empty());
        let submit = ok(
            &s,
            "pipeline",
            json!({"action":"submit","query":"blue_archive","request_id":"desk"}),
        );
        let run = submit["download_id"].as_i64().unwrap();
        let view = read(path, None).unwrap();
        assert_eq!(view.selected, Some(run));
        assert_eq!(view.batches[0].label, "blue_archive");
        assert_eq!(view.batches[0].state, "queued");
        assert_eq!(task_index(path, false).unwrap()[0].batch.key, run);
        assert_eq!(read(path, Some(-9999)).unwrap().selected, None);
        let job = ok(
            &s,
            "job_submit",
            json!({"mode":"curate","request_id":"desk-job","media_ids":[m.id]}),
        )["job_id"]
            .as_i64()
            .unwrap();
        ok(&s, "jobs_tick", json!({}));
        let view = read(path, Some(-job)).unwrap();
        assert!(!view.items[0].active);
        ok(
            &s,
            "work_claim",
            json!({"owner":"desktop-test","job_id":job,"limit":1}),
        );
        let view = read(path, Some(-job)).unwrap();
        assert_eq!(view.items[0].id, m.id as usize);
        assert!(view.items[0].active);
        let rows = task_index(path, false).unwrap();
        let row = rows.iter().find(|row| row.batch.key == -job).unwrap();
        assert_eq!((row.total, row.completed, row.active), (1, 0, 1));
        assert!(!row.human);
        assert_eq!(rows.len(), 2);
        let db = &f.repo.connection;
        let item = &view.items[0];
        db.execute(
            "INSERT INTO agent_vision_attempts VALUES('abc',?1,?2,?3,'triage','host','curate','1',1,1,1,1,'sent',NULL)",
            params![job, item.work_id, item.generation],
        ).unwrap();
        let bill = billing(db, job).unwrap();
        assert_eq!(bill.in_flight, 1);
        assert!(bill.uncertain.is_empty());
        db.execute(
            "UPDATE agent_vision_attempts SET state='host_timeout' WHERE request_id='abc'",
            [],
        )
        .unwrap();
        let bill = billing(db, job).unwrap();
        assert!(bill.uncertain.contains(&item.id));
        assert_eq!(
            task_index(path, false)
                .unwrap()
                .iter()
                .find(|r| r.batch.job == Some(job))
                .unwrap()
                .uncertain,
            1
        );
        assert_eq!((bill.reported, bill.in_flight), (0, 0));
        db.execute(
            "UPDATE agent_vision_attempts SET state='accepted',outcome=?1 WHERE request_id='abc'",
            [json!({"usage":{"cost_microusd":12345}}).to_string()],
        )
        .unwrap();
        let bill = &read(path, Some(-job)).unwrap().batches[0].billing;
        assert_eq!((bill.reported, bill.attempts, bill.microusd), (1, 1, 12345));
        assert!(bill.uncertain.is_empty());
        assert!(read(path, Some(run)).unwrap().items.is_empty());
        f.repo
            .connection
            .execute(
                "INSERT INTO agent_pipeline_items VALUES(?1,?2,?3,?4)",
                params![
                    run,
                    m.id,
                    m.sha256,
                    json!({"reason":"low_contrast","cached":true,"score":4.5}).to_string()
                ],
            )
            .unwrap();
        let view = read(path, Some(run)).unwrap();
        assert!(view.items[0].review());
        assert!(view.items[0].cached);
        assert_eq!(view.items[0].score, Some(4.5));
        assert!(!view.items[0].changed);
    }
}
