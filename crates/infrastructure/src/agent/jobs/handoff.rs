//! Persist the requested owner separately from the current owner. A handoff is
//! complete only after every outstanding write and live bridge call has settled.
use super::{human_turn, now};
use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_ports::IngestError;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::json;

pub(in crate::agent) fn installed(db: &Connection) -> Result<bool, IngestError> {
    storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='agent_handoff_wait' AND type='table')",
        [],
        |r| r.get(0),
    ))
}

pub(in crate::agent) fn target(db: &Connection, id: i64) -> Result<Option<bool>, IngestError> {
    if !installed(db)? {
        return Ok(None);
    }
    storage(
        db.query_row(
            "SELECT human FROM agent_handoff_wait WHERE job_id=?1",
            [id],
            |r| r.get(0),
        )
        .optional(),
    )
}

/// Manual handoff fences automatic writes by default. An explicit opt-in may
/// drain the original reply, including both children of a joint assessment.
pub(super) fn allows_work(
    db: &Connection,
    job: i64,
    work: i64,
    generation: i64,
    action: &str,
    request: Option<&str>,
) -> Result<bool, IngestError> {
    if target(db, job)?.is_none() {
        return Ok(true);
    }
    // For a delegated call the charge may have been settled before the
    // payload is validated. Drain only that exact response on explicit opt-in.
    if let Some(id) = request {
        let standby: bool = storage(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_work w JOIN agent_vision_attempts a
                ON a.work_id=w.id AND a.job_id=w.job_id AND a.generation=w.generation
             JOIN agent_provider_receipts p ON p.request_id=a.request_id
             JOIN agent_handoff_wait h ON h.job_id=w.job_id AND h.finish_inflight=1 AND h.human=1
             WHERE w.job_id=?1 AND w.id=?2 AND w.generation=?3 AND w.owner='bdm-standby'
               AND a.request_id=?4 AND p.status='retrieving' AND a.stage=w.stage
               AND ((p.operation='work_annotate' AND ?5='annotate')
                 OR (p.operation='work_assess' AND ?5='assess')
                 OR (p.operation='work_compare' AND ?5='apply')))",
            params![job, work, generation, id, action],
            |r| r.get(0),
        ))?;
        if standby {
            return Ok(true);
        }
    }
    let sent: Option<(String, String, bool)> = storage(
        db.query_row(
            "SELECT a.request_id,a.stage,EXISTS(SELECT 1 FROM agent_receipts r
               WHERE r.work_id=w.id AND r.request_id=a.request_id AND r.state='bundle')
             FROM agent_work w JOIN agent_vision_attempts a
             ON a.job_id=w.job_id AND a.work_id=w.id AND a.generation=w.generation
             JOIN agent_handoff_wait h ON h.job_id=w.job_id AND h.finish_inflight=1 AND h.human=1
             WHERE w.job_id=?1 AND w.id=?2 AND w.generation=?3
             AND w.owner='bdm-vision-run' AND a.state='sent'",
            params![job, work, generation],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional(),
    )?;
    let Some((id, stage, bundle)) = sent else {
        return Ok(false);
    };
    if action == "release" {
        return Ok(true);
    }
    let phase = match action {
        "assess" if stage != "annotation" => "assessment",
        "annotate" if bundle || stage == "annotation" => "annotation",
        _ => return Ok(false),
    };
    if !bundle {
        return Ok(request == Some(id.as_str()));
    }
    let parent = json!({"work_id":work,"request_id":id});
    let child = super::super::composite::child_id(&parent, phase);
    Ok(request == Some(child.as_str()))
}

fn event(tx: &Transaction<'_>, id: i64, human: bool, action: &str) -> Result<(), IngestError> {
    let entry = json!({"job_id":id,"handoff":if human {"human"} else {"agent"},"at":now()});
    storage(tx.execute(
        "INSERT INTO audit_log(action,metadata) VALUES(?1,?2)",
        params![action, entry.to_string()],
    ))?;
    Ok(())
}

fn clear(tx: &Transaction<'_>, id: i64) -> Result<(), IngestError> {
    storage(tx.execute("DELETE FROM agent_handoff_wait WHERE job_id=?1", [id]))?;
    Ok(())
}

pub(super) fn request(
    tx: &Transaction<'_>,
    id: i64,
    human: bool,
    finish: bool,
) -> Result<(), IngestError> {
    // Desktop controls may open an older catalog without starting the daemon.
    storage(tx.execute_batch(super::SCHEMA))?;
    if human_turn(tx, id)? == human || target(tx, id)?.is_some() {
        return Ok(());
    }
    storage(tx.execute(
        "INSERT INTO agent_handoff_wait(job_id,human,finish_inflight) VALUES(?1,?2,?3)",
        params![id, human, finish],
    ))?;
    event(tx, id, human, "agent_handoff_requested")?;
    settle(tx, id)
}

pub fn cancel(repo: &mut SqliteCatalog, id: i64) -> Result<(), IngestError> {
    let tx = storage(
        repo.connection
            .transaction_with_behavior(TransactionBehavior::Immediate),
    )?;
    if let Some(human) = target(&tx, id)? {
        clear(&tx, id)?;
        event(&tx, id, human, "agent_handoff_cancelled")?;
    }
    storage(tx.commit())
}

pub(in crate::agent) fn settle(tx: &Transaction<'_>, id: i64) -> Result<(), IngestError> {
    let Some(human) = target(tx, id)? else {
        return Ok(());
    };
    let active: bool = storage(tx.query_row(
        "SELECT state='running' AND json_extract(options,'$.mode')='curate' FROM agent_jobs WHERE id=?1",
        [id],
        |r| r.get(0),
    ))?;
    if !active || human_turn(tx, id)? == human {
        clear(tx, id)?;
        return event(tx, id, human, "agent_handoff_cancelled");
    }
    // Revoke idle work immediately. Do not invalidate the generation of a
    // writer or an outstanding paid call: their receipts still belong here.
    storage(tx.execute(
        "UPDATE agent_work SET lease=NULL,owner=NULL,expires=0,generation=generation+1,viewed=NULL,preview=NULL
         WHERE job_id=?1 AND busy=0 AND lease IS NOT NULL AND NOT EXISTS(
            SELECT 1 FROM agent_vision_attempts a LEFT JOIN agent_provider_receipts p ON p.request_id=a.request_id WHERE a.job_id=agent_work.job_id
            AND a.work_id=agent_work.id AND a.generation=agent_work.generation
            AND (a.state IN ('prepared','sent') OR p.status='retrieving') AND agent_work.expires>?2)",
        params![id, now()],
    ))?;
    let waiting: bool = storage(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_work WHERE job_id=?1 AND (busy=1 OR lease IS NOT NULL))",
        [id],
        |r| r.get(0),
    ))?;
    if !waiting {
        storage(tx.execute(
            "INSERT INTO agent_handoffs(job_id,human) VALUES(?1,?2) ON CONFLICT(job_id) DO UPDATE SET human=excluded.human",
            params![id, human],
        ))?;
        clear(tx, id)?;
        event(tx, id, human, "agent_job_handoff")?;
    }
    Ok(())
}

pub(super) fn settle_ready(tx: &Transaction<'_>, target_job: i64) -> Result<(), IngestError> {
    let mut query =
        storage(tx.prepare("SELECT job_id FROM agent_handoff_wait WHERE ?1=0 OR job_id=?1"))?;
    let ids: Vec<i64> = storage(
        query
            .query_map([target_job], |row| row.get(0))
            .and_then(|rows| rows.collect()),
    )?;
    drop(query);
    for id in ids {
        settle(tx, id)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tests::{fixture, ok, start_work};

    #[test]
    fn pending_handoff_survives_refresh_and_excludes_new_leases() {
        let (mut f, _, media) = fixture();
        let (s, item, id) = start_work(&f, media.id, "curate");
        let db = &f.repo.connection;
        db.execute("UPDATE agent_work SET busy=1 WHERE job_id=?1", [id])
            .unwrap();
        let action = json!({"job_id":id,"action":"handoff_human"});
        for _ in 0..2 {
            let result = ok(&s, "job_control", action.clone());
            assert_eq!(result["handoff_pending"], "human");
        }
        let state = ok(&s, "job_status", json!({"job_id":id}));
        assert_eq!(state["handoff"], "agent");
        assert_eq!(state["handoff_pending"], "human");
        let generation: i64 = db
            .query_row(
                "SELECT generation FROM agent_work WHERE job_id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(generation, item["generation"].as_i64().unwrap());
        cancel(&mut f.repo, id).unwrap();
        assert_eq!(target(&f.repo.connection, id).unwrap(), None);
        ok(&s, "job_control", action);
        f.repo
            .connection
            .execute("UPDATE agent_work SET busy=0 WHERE job_id=?1", [id])
            .unwrap();
        let claim = ok(&s, "work_claim", json!({"owner":"original","job_id":id}));
        assert_eq!(claim["items"], json!([]));
        assert!(human_turn(&f.repo.connection, id).unwrap());
        assert_eq!(target(&f.repo.connection, id).unwrap(), None);
    }

    #[test]
    fn pending_handoff_only_accepts_the_dispatched_bridge_request() {
        let (f, _, media) = fixture();
        let (s, item, job) = start_work(&f, media.id, "curate");
        let db = &f.repo.connection;
        let work = item["work_id"].as_i64().unwrap();
        let generation = item["generation"].as_i64().unwrap();
        db.execute("UPDATE agent_work SET owner='bdm-vision-run'", [])
            .unwrap();
        db.execute(
            "INSERT INTO agent_vision_attempts VALUES(
                'original',?1,?2,?3,'triage','host','curate','1',1,1,1,1,'sent',NULL)",
            params![job, work, generation],
        )
        .unwrap();
        let action = json!({"job_id":job,"action":"handoff_human","finish_inflight":true});
        ok(&s, "job_control", action);
        assert_eq!(target(db, job).unwrap(), Some(true));
        let allowed = |action, request| {
            allows_work(db, job, work, generation, action, Some(request)).unwrap()
        };
        assert!(allowed("assess", "original"));
        assert!(!allowed("assess", "other"));
        assert!(!allowed("apply", "original"));
        assert!(!allowed("annotate", "original"));
        assert!(!allowed("heartbeat", "original"));
    }

    #[test]
    fn pause_cancels_a_pending_handoff_and_preserves_the_owner() {
        let (f, _, media) = fixture();
        let (s, _, id) = start_work(&f, media.id, "curate");
        let db = &f.repo.connection;
        db.execute("UPDATE agent_work SET busy=1 WHERE job_id=?1", [id])
            .unwrap();
        for action in ["handoff_human", "pause"] {
            ok(&s, "job_control", json!({"job_id":id,"action":action}));
        }
        assert_eq!(target(db, id).unwrap(), None);
        assert!(!human_turn(db, id).unwrap());
        assert_eq!(
            ok(&s, "job_status", json!({"job_id":id}))["state"],
            "paused"
        );
    }
}
