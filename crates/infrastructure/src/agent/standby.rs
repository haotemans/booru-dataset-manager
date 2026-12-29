//! Batch-scoped fallback execution. A configured endpoint never grants permission.
//! The desktop and headless hosts use the same fenced job, work and cost ledgers.
use super::{
    budget, jobs,
    service::{AgentService, ServiceReply},
};
use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_ports::IngestError;
use rmcp::schemars;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

mod crop;
mod ledger;
mod provider;
mod runner;
pub use ledger::{receipts, Receipt};
pub use provider::{profiles, remove_profile, save_profile, Profile};
pub use runner::{run_once, Worker};
#[cfg(test)]
mod tests;

pub(super) const OWNER: &str = "bdm-standby";
type Result<T> = std::result::Result<T, IngestError>;

/// A new MCP connection stays passive. Only an explicit grant or delegation
/// starts polling that batch. Neither a status query nor a reconnect starts work.
pub(super) fn mcp_worker(service: &AgentService) -> Option<std::sync::mpsc::Sender<i64>> {
    use std::sync::mpsc::{channel, RecvTimeoutError};
    if !service.settings.writes {
        return None;
    }
    let (send, jobs) = channel();
    let svc = service.clone();
    std::thread::Builder::new()
        .name("bdm-standby-mcp".into())
        .spawn(move || {
            let mut active = std::collections::BTreeSet::new();
            loop {
                match jobs.recv_timeout(std::time::Duration::from_secs(3)) {
                    Ok(job) => {
                        active.insert(job);
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        for &job in &active {
                            let _ = runner::step(&svc, Some(job));
                        }
                    }
                }
            }
        })
        .ok()?;
    Some(send)
}

fn fail(key: &'static str, msg: &'static str) -> IngestError {
    super::contract::feedback(key, msg, None)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub profile: String,
    /// Local profile revision from show. Changes to endpoint, cost or capabilities require fresh approval.
    pub binding: String,
    pub annotate: bool,
    pub correct: bool,
    pub review: bool,
    pub crop: bool,
    pub handoff: bool,
    pub quota: bool,
    pub disconnect: bool,
    pub delay_seconds: u32,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            profile: String::new(),
            binding: String::new(),
            annotate: true,
            correct: true,
            review: false,
            crop: false,
            handoff: true,
            quota: true,
            disconnect: true,
            delay_seconds: 300,
        }
    }
}
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct State {
    pub revision: u64,
    pub policy: Option<Policy>,
    pub phase: String,
    pub cause: String,
    pub due: i64,
    pub message: String,
    pub updated: i64,
}
impl Default for State {
    fn default() -> Self {
        Self {
            revision: 0,
            policy: None,
            phase: "agent".into(),
            cause: String::new(),
            due: 0,
            message: String::new(),
            updated: 0,
        }
    }
}
impl State {
    pub fn label(&self) -> &'static str {
        if self.policy.is_none() && self.phase == "agent" {
            return "未开启";
        }
        match self.phase.as_str() {
            "waiting" => "等待重连",
            "to_standby" | "to_cooperate" | "to_agent" => "交接检查",
            "standby" => "备用执行",
            "cooperate" => "协同执行",
            _ => "原 Agent 执行",
        }
    }
}

pub fn read(repo: &SqliteCatalog, job: i64) -> Result<State> {
    state(&repo.connection, job)
}
fn installed(db: &Connection) -> Result<bool> {
    storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='agent_standby')",
        [],
        |r| r.get(0),
    ))
}
pub(super) fn state(db: &Connection, job: i64) -> Result<State> {
    if !installed(db)? {
        return Ok(State::default());
    }
    let row=storage(db.query_row("SELECT revision,policy,phase,cause,due,message,updated FROM agent_standby WHERE job_id=?1",[job],|r|Ok((r.get::<_,Option<String>>(1)?,State{revision:r.get(0)?,policy:None,phase:r.get(2)?,cause:r.get(3)?,due:r.get(4)?,message:r.get(5)?,updated:r.get(6)?}))).optional())?;
    let Some((policy, mut s)) = row else {
        return Ok(State::default());
    };
    s.policy = policy
        .map(|p| serde_json::from_str(&p))
        .transpose()
        .map_err(|_| IngestError::Integrity)?;
    Ok(s)
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Show,
    Configure,
    Disable,
    Handoff,
    Quota,
    Disconnected,
    Return,
    Cooperate,
    Check,
    RetryLost,
    Tick,
}

#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub job_id: i64,
    pub action: Action,
    pub revision: Option<u64>,
    pub policy: Option<Policy>,
    pub budget_revision: Option<u64>,
    pub calls: Option<u32>,
    pub microusd: Option<u64>,
    /// Original BDM request id. Check only reads the receipt. RetryLost requires separate confirmation.
    pub request_id: Option<String>,
    /// Required for changing delegation, enabling model calls or authorizing a paid retry.
    #[serde(default)]
    pub confirm: bool,
}

impl Command {
    pub fn new(job_id: i64, action: Action, revision: u64) -> Self {
        Self {
            job_id,
            action,
            revision: Some(revision),
            policy: None,
            budget_revision: None,
            calls: None,
            microusd: None,
            request_id: None,
            confirm: false,
        }
    }
}
pub(super) fn dispatch(service: &AgentService, c: Command) -> Result<ServiceReply> {
    let job = c.job_id;
    if job <= 0 {
        return Err(fail("invalid_job", "A specific batch is required"));
    }
    let root = &service.settings.project_root;
    if c.action != Action::Show {
        if !service.settings.writes {
            return Err(fail("read_only", "Writes disabled"));
        }
        match c.action {
            Action::Check => {
                ledger::check(service, job, c.request_id.as_deref().unwrap_or(""), false)?
            }
            Action::Tick => {
                runner::step(service, Some(job))?;
            }
            _ => change(&mut service.connection(false)?, root, &c)?,
        }
    }
    let repo = service.connection(true)?;
    let exists: bool = storage(repo.connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_jobs WHERE id=?1)",
        [job],
        |r| r.get(0),
    ))?;
    if !exists {
        return Err(fail("invalid_job", "Unknown job"));
    }
    let model_list=profiles(root).into_iter().map(|m|json!({"id":m.id,"model":m.model,"binding":m.binding(),"max_cost_microusd":m.max_cost_microusd,"review":m.review,"crop":m.crop,"lookup":!m.ledger_path.is_empty()})).collect::<Vec<_>>();
    let bill = budget::read(&repo.connection, job)?;
    Ok(ServiceReply::success(
        json!({"job_id":job,"standby":read(&repo,job)?,"profiles":model_list,
        "budget":{"revision":bill.limits.revision,"calls":bill.limits.calls,"microusd":bill.limits.microusd,"attempts":bill.attempts,"settled":bill.microusd,"in_flight":bill.reserved_microusd,"pending":bill.pending_microusd,"remaining":bill.remaining(),"unknown_bounds":bill.missing_bounds},
        "receipts":receipts(&repo,job)?}),
    ))
}

fn event(tx: &Transaction<'_>, job: i64, phase: &str, cause: &str) -> Result<()> {
    let record = json!({"job_id":job,"phase":phase,"cause":cause,"at":jobs::now(),"policy":state(tx,job)?.policy});
    storage(tx.execute(
        "INSERT INTO audit_log(action,metadata) VALUES('agent_standby',?1)",
        [record.to_string()],
    ))?;
    Ok(())
}
fn transition(tx: &Transaction<'_>, job: i64, phase: &str, cause: &str, due: i64) -> Result<()> {
    storage(tx.execute("UPDATE agent_standby SET phase=?2,cause=?3,due=?4,updated=?5,message='',revision=revision+1 WHERE job_id=?1",params![job,phase,cause,due,jobs::now()]))?;
    event(tx, job, phase, cause)
}
pub fn change(repo: &mut SqliteCatalog, root: &Path, c: &Command) -> Result<()> {
    let job = c.job_id;
    let tx = storage(
        repo.connection
            .transaction_with_behavior(TransactionBehavior::Immediate),
    )?;
    storage(tx.execute_batch(jobs::SCHEMA))?;
    storage(tx.execute_batch(super::history::SCHEMA))?;
    let current = state(&tx, job)?;
    if c.revision != Some(current.revision) {
        return Err(fail("stale_policy", "Policy changed. Refresh the batch."));
    }
    if !c.confirm {
        return Err(fail(
            "approval_required",
            "Explicit batch authorization required",
        ));
    }
    let Some((run, mode)) = storage(
        tx.query_row(
            "SELECT state,json_extract(options,'$.mode') FROM agent_jobs WHERE id=?1",
            [job],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional(),
    )?
    else {
        return Err(fail("invalid_job", "Unknown job"));
    };
    if !matches!(mode.as_str(), "curate" | "annotate")
        || !matches!(run.as_str(), "queued" | "paused" | "running")
    {
        return Err(fail(
            "wrong_mode",
            "Only active annotation and curation jobs support fallback",
        ));
    }
    let owned = !jobs::human_turn(&tx, job)? && jobs::handoff::target(&tx, job)?.is_none();
    match c.action {
        Action::Configure => {
            let p = c
                .policy
                .as_ref()
                .ok_or_else(|| fail("invalid_policy", "Include a batch policy"))?;
            let m = provider::resolve(root, &p.profile, &p.binding)?;
            let local = m.is_local();
            if !(p.annotate || p.correct || p.review || p.crop)
                || !(p.handoff || p.quota || p.disconnect)
                || p.delay_seconds > 86400
                || ((p.review || p.crop) && mode != "curate")
                || p.review && !m.review
                || p.crop && !m.crop
                || (!local && c.calls.is_none() && c.microusd.is_none())
                || (c.microusd.is_some() && m.max_cost_microusd.is_none())
                || c.microusd.is_some_and(|v| v > i64::MAX as u64)
            {
                return Err(fail(
                    "invalid_policy",
                    "Verify batch scope, capabilities, price bound and budget",
                ));
            }
            if !matches!(current.phase.as_str(), "agent" | "waiting") || !owned {
                return Err(fail(
                    "hand_back_first",
                    "Return execution before changing the model or its permissions",
                ));
            }
            let revision = c
                .budget_revision
                .ok_or_else(|| fail("stale_budget", "Include the current budget revision"))?;
            if !budget::save_in(
                &tx,
                job,
                budget::Limits {
                    revision,
                    calls: c.calls,
                    microusd: c.microusd,
                },
            )? {
                return Err(fail("stale_budget", "Budget changed. Refresh the batch."));
            }
            storage(tx.execute("INSERT INTO agent_standby(job_id,revision,policy,phase,cause,due,message,updated)
              VALUES(?1,1,?2,'agent','configured',0,'',?3)
              ON CONFLICT(job_id) DO UPDATE SET revision=revision+1,policy=excluded.policy,phase='agent',cause='configured',due=0,message='',updated=excluded.updated",
              params![job,json!(p).to_string(),jobs::now()]))?;
            event(&tx, job, "agent", "configured")?;
        }
        Action::Disable => {
            storage(tx.execute(
                "UPDATE agent_standby SET policy=NULL WHERE job_id=?1",
                [job],
            ))?;
            if current.phase == "agent" || current.phase == "waiting" {
                transition(&tx, job, "agent", "disabled", 0)?;
            } else {
                transition(&tx, job, "to_agent", "disabled", 0)?;
                settle(&tx, job)?;
            }
        }
        Action::RetryLost => {
            let id = c.request_id.as_deref().unwrap_or("");
            if run!="running" || !owned || !matches!(current.phase.as_str(),"standby"|"cooperate") ||
                storage(tx.execute("UPDATE agent_provider_receipts SET status='reapproved',due=0,updated=?3 WHERE request_id=?1 AND status='lost' AND EXISTS(
              SELECT 1 FROM agent_vision_attempts a JOIN agent_work w ON w.id=a.work_id
              WHERE a.request_id=?1 AND a.job_id=?2 AND w.job_id=a.job_id AND w.stage=a.stage
              AND w.sha=agent_provider_receipts.sha AND w.revision=agent_provider_receipts.revision)",
              params![id,job,jobs::now()]))?!=1 {return Err(fail("invalid_retry","Only a confirmed lost result on the unchanged active step can be retried"));}
            event(&tx, job, &current.phase, "retry_lost")?;
        }
        _ => {
            let p = current
                .policy
                .as_ref()
                .ok_or_else(|| fail("disabled", "No standby authorization for this job"))?;
            if !owned || run != "running" {
                return Err(fail("not_running", "Job paused or under human control"));
            }
            let normal = matches!(current.phase.as_str(), "agent" | "waiting");
            let (phase, why, due) = match c.action {
                Action::Handoff if normal && p.handoff => ("to_standby", "handoff", 0),
                Action::Quota if normal && p.quota => ("to_standby", "quota", 0),
                Action::Disconnected if current.phase == "agent" && p.disconnect => (
                    "waiting",
                    "disconnected",
                    jobs::now() + i64::from(p.delay_seconds),
                ),
                Action::Return if current.phase == "waiting" => ("agent", "returned", 0),
                Action::Return
                    if matches!(
                        current.phase.as_str(),
                        "standby" | "cooperate" | "to_standby"
                    ) =>
                {
                    ("to_agent", "returned", 0)
                }
                Action::Cooperate if current.phase == "standby" && (p.annotate || p.correct) => {
                    ("to_cooperate", "cooperate", 0)
                }
                _ => {
                    return Err(fail(
                        "invalid_trigger",
                        "Trigger not authorized or already handled",
                    ))
                }
            };
            transition(&tx, job, phase, why, due)?;
            settle(&tx, job)?;
        }
    }
    storage(tx.commit())
}

pub(super) fn resumed(tx: &Transaction<'_>, job: i64) -> Result<()> {
    if storage(tx.execute("UPDATE agent_standby SET phase='agent',cause='resumed',due=0,message='',updated=?2,revision=revision+1 WHERE job_id=?1 AND phase='waiting'",params![job,jobs::now()]))?==1{
        event(tx,job,"agent","resumed")?;
    }
    Ok(())
}
pub(super) fn interrupt(tx: &Transaction<'_>, job: i64, reset: bool) -> Result<()> {
    if !installed(tx)? {
        return Ok(());
    }
    let s = state(tx, job)?;
    if s.phase != "agent" && (reset || s.phase == "waiting" || s.phase.starts_with("to_")) {
        transition(tx, job, "agent", "interrupted", 0)?;
    }
    Ok(())
}

fn settle(tx: &Transaction<'_>, job: i64) -> Result<()> {
    let s = state(tx, job)?;
    let target = match s.phase.as_str() {
        "waiting" if s.due <= jobs::now() => {
            transition(tx, job, "to_standby", &s.cause, 0)?;
            "standby"
        }
        "to_agent" => "agent",
        "to_standby" => "standby",
        "to_cooperate" => "cooperate",
        _ => return Ok(()),
    };
    // A write already in progress may finish. All idle leases are invalidated
    // in this transaction. Late results cannot cross the generation boundary.
    storage(tx.execute("UPDATE agent_work SET lease=NULL,owner=NULL,expires=0,generation=generation+1,viewed=NULL,preview=NULL
       WHERE job_id=?1 AND busy=0 AND lease IS NOT NULL AND NOT EXISTS(
         SELECT 1 FROM agent_vision_attempts a LEFT JOIN agent_provider_receipts p ON p.request_id=a.request_id WHERE a.job_id=agent_work.job_id
         AND a.work_id=agent_work.id AND a.generation=agent_work.generation
         AND (a.state IN ('prepared','sent') OR p.status='retrieving') AND agent_work.expires>?2)",params![job,jobs::now()]))?;
    let drained:bool=storage(tx.query_row("SELECT NOT EXISTS(SELECT 1 FROM agent_work WHERE job_id=?1 AND (busy=1 OR lease IS NOT NULL))",[job],|r|r.get(0)))?;
    if drained {
        transition(tx, job, target, &s.cause, 0)?;
    }
    Ok(())
}

fn disconnected(tx: &Transaction<'_>, job: i64, cause: &str) -> Result<()> {
    let s = state(tx, job)?;
    if s.phase == "agent" {
        if let Some(p) = s.policy.filter(|p| p.disconnect) {
            let active: bool = storage(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_jobs WHERE id=?1 AND state='running')",
                [job],
                |r| r.get(0),
            ))?;
            if active && !jobs::human_turn(tx, job)? && jobs::handoff::target(tx, job)?.is_none() {
                transition(
                    tx,
                    job,
                    "waiting",
                    cause,
                    jobs::now() + i64::from(p.delay_seconds),
                )?;
            }
        }
    }
    Ok(())
}
pub(super) fn expired(tx: &Transaction<'_>, job: i64) -> Result<()> {
    let mut q=storage(tx.prepare("SELECT DISTINCT w.job_id FROM agent_work w INDEXED BY agent_expiry
      JOIN agent_standby s ON s.job_id=w.job_id
      WHERE w.lease IS NOT NULL AND w.expires<=?1 AND w.busy=0 AND w.owner NOT IN ('bdm-standby','bdm-vision-run')
        AND (?2=0 OR w.job_id=?2) AND s.policy IS NOT NULL AND s.phase='agent'
        AND NOT EXISTS(SELECT 1 FROM agent_work x WHERE x.job_id=w.job_id AND x.lease IS NOT NULL AND (x.expires>?1 OR x.busy=1))"))?;
    let ids: Vec<i64> = storage(
        q.query_map(params![jobs::now(), job], |r| r.get(0))
            .and_then(|r| r.collect()),
    )?;
    drop(q);
    for id in ids {
        disconnected(tx, id, "lease_expired")?;
    }
    Ok(())
}

/// Remember only work and generation numbers delivered to this MCP connection.
/// Closing a status-only client cannot detach a separate active worker.
#[derive(Default, Clone)]
pub(super) struct Session(
    std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<i64, (i64, i64)>>>,
);
impl Session {
    pub(super) fn observe(&self, v: &Value) {
        for items in [
            &v["items"],
            &v["claim"]["items"],
            &v["next_item"]["claim"]["items"],
        ] {
            for item in items.as_array().into_iter().flatten() {
                if !item["lease_token"].is_string() {
                    continue;
                }
                if let (Some(job), Some(work), Some(generation)) = (
                    item["job_id"].as_i64(),
                    item["work_id"].as_i64(),
                    item["generation"].as_i64(),
                ) {
                    if let Ok(mut records) = self.0.lock() {
                        records.insert(work, (job, generation));
                    }
                }
            }
        }
    }
    pub(super) fn disconnect(&self, service: &AgentService) -> Result<()> {
        let records = self.0.lock().map_err(|_| IngestError::Storage)?;
        if !service.settings.writes || records.is_empty() {
            return Ok(());
        }
        let mut repo = service.scoped_recipe_connection(false)?;
        let tx = storage(
            repo.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        let mut q=storage(tx.prepare("SELECT w.id,w.job_id,w.generation FROM agent_work w INDEXED BY agent_expiry JOIN agent_standby s ON s.job_id=w.job_id
             WHERE w.lease IS NOT NULL AND w.expires>unixepoch() AND s.policy IS NOT NULL AND s.phase='agent'"))?;
        let mut eligible = std::collections::BTreeMap::new();
        let mut rows = storage(q.query([]))?;
        while let Some(r) = storage(rows.next())? {
            let (id, job, generation): (i64, i64, i64) =
                (storage(r.get(0))?, storage(r.get(1))?, storage(r.get(2))?);
            *eligible.entry(job).or_insert(true) &= records.get(&id) == Some(&(job, generation));
        }
        drop(rows);
        drop(q);
        for (job, only_here) in eligible {
            if only_here {
                disconnected(&tx, job, "session_closed")?;
            }
        }
        storage(tx.commit())
    }
}
