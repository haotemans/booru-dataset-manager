//! Cost controls for calls BDM actually dispatches over the vision bridge.
//! A host's per-model upper bound is a contract, not an inferred token price.
//! Unreported usage keeps its reservation, even after owner or process changes.
use super::jobs;
use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_ports::IngestError;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Limits {
    pub revision: u64,
    pub calls: Option<u32>,
    pub microusd: Option<u64>,
}

#[derive(Clone, Default)]
pub struct Billing {
    pub attempts: usize,
    pub reported: usize,
    pub microusd: u64,
    pub in_flight: usize,
    pub uncertain: BTreeSet<usize>,
    pub limits: Limits,
    pub pending_microusd: u64,
    pub reserved_microusd: u64,
    pub missing_bounds: usize,
    pub exceeded_quote: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dispatch {
    Ready,
    NeedsReview,
    CallLimit,
    CostLimit,
    NoQuote,
}

impl Billing {
    pub fn remaining(&self) -> Option<u64> {
        self.limits.microusd.map(|max| {
            max.saturating_sub(self.microusd)
                .saturating_sub(self.reserved_microusd)
                .saturating_sub(self.pending_microusd)
        })
    }

    fn check(&self, quote: Option<u32>) -> Dispatch {
        if self
            .limits
            .calls
            .is_some_and(|n| self.attempts >= n as usize)
        {
            return Dispatch::CallLimit;
        }
        if let Some(available) = self.remaining() {
            let Some(price) = quote else {
                return Dispatch::NoQuote;
            };
            if self.missing_bounds > 0 || self.exceeded_quote {
                return Dispatch::NoQuote;
            }
            if u64::from(price) > available {
                return Dispatch::CostLimit;
            }
        }
        Dispatch::Ready
    }
}

fn limits(db: &Connection, job: i64) -> Result<Limits, IngestError> {
    let row = storage(
        db.query_row(
            "SELECT revision,calls,microusd FROM agent_vision_limits WHERE job_id=?1",
            [job],
            |r| {
                Ok(Limits {
                    revision: r.get(0)?,
                    calls: r.get(1)?,
                    microusd: r.get(2)?,
                })
            },
        )
        .optional(),
    )?;
    Ok(row.unwrap_or_default())
}

/// A stale settings panel cannot raise another client's newly lowered cap.
pub fn save(repo: &mut SqliteCatalog, job: i64, next: Limits) -> Result<bool, IngestError> {
    let tx = storage(
        repo.connection
            .transaction_with_behavior(TransactionBehavior::Immediate),
    )?;
    storage(tx.execute_batch(jobs::SCHEMA))?;
    if !save_in(&tx, job, next)? {
        return Ok(false);
    }
    storage(tx.commit())?;
    Ok(true)
}

pub(super) fn save_in(tx: &Transaction<'_>, job: i64, next: Limits) -> Result<bool, IngestError> {
    let active: bool = storage(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_jobs WHERE id=?1 AND state IN ('queued','running','paused')
            AND json_extract(options,'$.mode') IN ('curate','annotate'))",
        [job],
        |r| r.get(0),
    ))?;
    if !active || limits(tx, job)?.revision != next.revision {
        return Ok(false);
    }
    storage(tx.execute(
        "INSERT INTO agent_vision_limits(job_id,revision,calls,microusd) VALUES(?1,1,?2,?3)
         ON CONFLICT(job_id) DO UPDATE SET revision=revision+1,calls=excluded.calls,microusd=excluded.microusd",
        params![job, next.calls, next.microusd],
    ))?;
    let record = json!({"job_id":job,"calls":next.calls,"microusd":next.microusd,"at":jobs::now()});
    storage(tx.execute(
        "INSERT INTO audit_log(action,metadata) VALUES('agent_vision_limits',?1)",
        [record.to_string()],
    ))?;
    Ok(true)
}

pub(super) fn check(
    tx: &Transaction<'_>,
    job: i64,
    quote: Option<u32>,
) -> Result<Dispatch, IngestError> {
    let caps = limits(tx, job)?;
    if caps.calls.is_none() && caps.microusd.is_none() {
        return Ok(Dispatch::Ready);
    }
    Ok(read(tx, job)?.check(quote))
}

pub fn current(repo: &SqliteCatalog, job: i64) -> Result<Billing, IngestError> {
    read(&repo.connection, job)
}

pub(super) fn read(db: &Connection, job: i64) -> Result<Billing, IngestError> {
    let mut bill = Billing::default();
    let (present, budget): (bool, bool) = storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='agent_vision_attempts'),
                (SELECT count(*)=2 FROM sqlite_schema WHERE type='table'
                    AND name IN ('agent_vision_limits','agent_vision_reservations'))",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ))?;
    if !present {
        return Ok(bill);
    }
    let quote = if budget {
        bill.limits = limits(db, job)?;
        "(SELECT microusd FROM agent_vision_reservations WHERE request_id=a.request_id)"
    } else {
        "NULL"
    };
    let mut stmt = storage(db.prepare(&format!(
        "SELECT w.media_id,a.state,json_extract(a.outcome,'$.usage.cost_microusd'),
                w.lease IS NOT NULL AND w.expires>?2 AND w.generation=a.generation,
                NOT EXISTS(SELECT 1 FROM agent_vision_attempts b WHERE b.job_id=a.job_id
                    AND b.work_id=a.work_id AND b.stage=a.stage AND b.generation>a.generation),
                {quote}
         FROM agent_vision_attempts a LEFT JOIN agent_work w ON w.id=a.work_id AND w.job_id=a.job_id
         WHERE a.job_id=?1 AND a.state <> 'not_executed'"
    )))?;
    let mut rows = storage(stmt.query(params![job, jobs::now()]))?;
    while let Some(row) = storage(rows.next())? {
        bill.attempts += 1;
        let state: String = storage(row.get(1))?;
        let in_flight =
            matches!(state.as_str(), "prepared" | "sent") && storage(row.get::<_, bool>(3))?;
        if in_flight {
            bill.in_flight += 1;
        } else if matches!(
            state.as_str(),
            "prepared" | "sent" | "unconfirmed" | "host_timeout" | "charged_lost"
        ) && storage(row.get::<_, bool>(4))?
        {
            if let Some(media) = storage(row.get(0))? {
                bill.uncertain.insert(media);
            }
        }
        let bound: Option<u64> = storage(row.get(5))?;
        if let Some(cost) = storage(row.get::<_, Option<u64>>(2))? {
            bill.reported += 1;
            bill.microusd = bill.microusd.saturating_add(cost);
            bill.exceeded_quote |= bound.is_some_and(|v| cost > v);
        } else if let Some(amount) = bound {
            if in_flight {
                bill.reserved_microusd = bill.reserved_microusd.saturating_add(amount);
            } else {
                bill.pending_microusd = bill.pending_microusd.saturating_add(amount);
            }
        } else {
            bill.missing_bounds += 1;
        }
    }
    Ok(bill)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{
        tests::{fixture, start_work},
        VisionOutcome, VisionTelemetry,
    };

    #[test]
    fn reserve_before_dispatch_then_settle_once_at_actual_cost() {
        let (mut f, _, m) = fixture();
        let (s, work, job) = start_work(&f, m.id, "curate");
        let caps = Limits {
            calls: Some(2),
            microusd: Some(100),
            ..Limits::default()
        };
        assert!(save(&mut f.repo, job, caps).unwrap());
        assert!(!save(&mut f.repo, job, caps).unwrap());
        let db = &f.repo.connection;
        db.execute(
            "UPDATE agent_work SET viewed=sha,owner='bdm-vision-run' WHERE job_id=?1",
            [job],
        )
        .unwrap();
        let request = "a".repeat(64);
        let mut header = json!({
            "job_id":job,"model":"fixture","request_id":request,"task":"screening",
            "vision_context":{"stage":work["stage"],"routes":{"screening":{"prompt_version":"v1"}}},
            "display_preview":{"byte_length":1}
        });
        let prepare =
            |h: &serde_json::Value| s.prepare_vision_attempt(&work, h, 1, 2, &[]).unwrap();
        assert_eq!(prepare(&header), Dispatch::NoQuote);
        header["max_cost_microusd"] = json!(101);
        assert_eq!(prepare(&header), Dispatch::CostLimit);
        assert_eq!(read(db, job).unwrap().attempts, 0);
        header["max_cost_microusd"] = json!(70);
        assert_eq!(prepare(&header), Dispatch::Ready);
        assert_eq!(prepare(&header), Dispatch::NeedsReview);
        let bill = read(db, job).unwrap();
        assert_eq!(bill.check(Some(31)), Dispatch::CostLimit);
        assert_eq!(bill.check(Some(30)), Dispatch::Ready);
        assert_eq!(bill.reserved_microusd, 70);
        assert_eq!(bill.pending_microusd, 0);
        s.mark_vision_sent(&request).unwrap();
        let usage = VisionTelemetry {
            cost_microusd: Some(20),
            ..Default::default()
        };
        s.record_vision_outcome(&request, VisionOutcome::Accepted, Some(usage), 5, None)
            .unwrap();
        let bill = read(db, job).unwrap();
        assert_eq!(bill.remaining(), Some(80));
        assert_eq!(
            (bill.reported, bill.microusd, bill.reserved_microusd),
            (1, 20, 0)
        );
        assert!(save(
            &mut f.repo,
            job,
            Limits {
                revision: 1,
                calls: Some(1),
                ..caps
            }
        )
        .unwrap());
        assert_eq!(
            read(&f.repo.connection, job).unwrap().check(Some(1)),
            Dispatch::CallLimit
        );
    }

    #[test]
    fn uncertain_charge_stays_reserved_after_handoff_and_reopen() {
        let (mut f, _, m) = fixture();
        let (s, work, job) = start_work(&f, m.id, "curate");
        let caps = Limits {
            microusd: Some(500),
            ..Default::default()
        };
        save(&mut f.repo, job, caps).unwrap();
        f.repo.connection.execute(
            "INSERT INTO agent_vision_attempts VALUES('test',?1,?2,?3,'triage','model','triage','v1',1,1,1,1,'sent',NULL)",
            params![job,work["work_id"].as_i64(),work["generation"].as_i64()],
        ).unwrap();
        f.repo
            .connection
            .execute(
                "INSERT INTO agent_vision_reservations VALUES('test',340)",
                [],
            )
            .unwrap();
        let result = jobs::control_id(&mut f.repo, "handoff_human", job).unwrap();
        assert_eq!(result["handoff_pending"], "human");
        s.record_vision_outcome("test", VisionOutcome::HostTimeout, None, 1, None)
            .unwrap();
        let view = crate::agent::monitor::read(&s.catalog, Some(-job)).unwrap();
        assert!(view.human_turn);
        let bill = &view.batches[0].billing;
        assert_eq!(bill.pending_microusd, 340);
        assert_eq!(bill.reserved_microusd, 0);
        assert_eq!(bill.remaining(), Some(160));
        assert_eq!(bill.uncertain.len(), 1);
        assert_eq!(bill.check(Some(161)), Dispatch::CostLimit);
    }
}
