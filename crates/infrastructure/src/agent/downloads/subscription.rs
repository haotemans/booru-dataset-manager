//! Explicit, host-bound Booru refresh schedules. No timer thread or catch-up queue.
use super::{refresh, run_claimed, AgentService, ServiceReply, SqliteCatalog};
use crate::{
    agent::control_params::{DownloadSubscriptionArgs as Args, RefreshSource, SubscriptionAction},
    ingest::storage,
};
use bdm_domain::ingest::IngestJob;
use bdm_ports::IngestError;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io, path::Path};

const LIMIT: u32 = 64;
const INTERNAL_PREFIX: &str = "bdm-internal-refresh:";
const MIN_INTERVAL: i64 = 30 * 60;
const MAX_INTERVAL: i64 = 30 * 24 * 60 * 60;

pub(super) fn reserved_request_id(id: &str) -> bool {
    id.starts_with(INTERNAL_PREFIX)
}

fn error(message: &'static str) -> IngestError {
    super::super::contract::feedback("invalid_subscription", message, None)
}

#[cfg(unix)]
pub(in crate::agent) fn file_id(path: &Path) -> io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    // Do not open and close a raw SQLite file descriptor on Unix. Closing
    // any descriptor for the inode can release SQLite's process-wide locks.
    let meta = std::fs::metadata(path)?;
    Ok((meta.dev(), meta.ino(), meta.created()?))
}

#[cfg(windows)]
pub(in crate::agent) fn file_id(path: &Path) -> io::Result<FileIdentity> {
    let file = std::fs::File::open(path)?;
    let info = winapi_util::file::information(&file)?;
    Ok((
        info.volume_serial_number(),
        info.file_index(),
        file.metadata()?.created()?,
    ))
}

type FileIdentity = (u64, u64, std::time::SystemTime);

pub(in crate::agent) struct Binding {
    id: FileIdentity,
    digest: String,
}

impl Binding {
    pub(in crate::agent) fn open(service: &AgentService) -> io::Result<Self> {
        let id = file_id(&service.catalog)?;
        if id.1 == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Catalog file identity unavailable",
            ));
        }
        let mut hash = Sha256::new();
        hash.update(b"bdm-refresh-host-v1\0");
        hash.update(id.0.to_le_bytes());
        hash.update(id.1.to_le_bytes());
        let created =
            id.2.duration_since(std::time::UNIX_EPOCH)
                .map_err(io::Error::other)?;
        hash.update(created.as_secs().to_le_bytes());
        hash.update(created.subsec_nanos().to_le_bytes());
        for path in [
            &service.catalog,
            &service.settings.project_root,
            &service.settings.library_root,
        ] {
            let bytes = path.as_os_str().as_encoded_bytes();
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
        let digest = format!("{:x}", hash.finalize());
        Ok(Self { id, digest })
    }
    pub(in crate::agent) fn matches_file(&self, service: &AgentService) -> bool {
        file_id(&service.catalog).is_ok_and(|id| id == self.id)
    }
}

pub(super) fn check_manual_refresh(
    service: &AgentService,
    tx: &Transaction<'_>,
    download_id: i64,
) -> Result<(), IngestError> {
    let Ok(binding) = Binding::open(service) else {
        return Ok(());
    };
    if storage(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_refresh_subscriptions
                       WHERE binding=?1 AND head_download_id=?2 AND state!='cancelled')",
        params![binding.digest, download_id],
        |r| r.get::<_, bool>(0),
    ))? {
        return Err(error(
            "Use this chain's subscription, or cancel it before a manual refresh",
        ));
    }
    Ok(())
}

pub(super) fn dispatch(
    service: &AgentService,
    repo: &mut SqliteCatalog,
    input: Value,
) -> Result<ServiceReply, IngestError> {
    let args: Args =
        serde_json::from_value(input).map_err(|_| error("Check download_subscription schema"))?;
    let at = super::now();
    if let Args::List { after_id } | Args::Dashboard { after_id, .. } = args {
        let after = after_id.unwrap_or(0);
        if after < 0 {
            return Err(error("after_id must be nonnegative"));
        }
        let present: bool = storage(repo.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='agent_refresh_subscriptions')",
            [], |r| r.get(0)
        ))?;
        if !present {
            return Ok(ServiceReply::success(
                json!({"subscriptions":[], "next_after_id":null}),
            ));
        }
        let binding = Binding::open(service).ok();
        let tx = storage(repo.connection.transaction())?;
        let mut query =
            storage(tx.prepare(&format!("{SUMMARY} WHERE s.id>?1 ORDER BY s.id LIMIT 65")))?;
        let mut rows = storage(query.query([after]))?;
        let mut items = Vec::new();
        while items.len() < LIMIT as usize {
            let Some(row) = storage(rows.next())? else {
                break;
            };
            items.push(storage(describe(row, binding.as_ref()))?);
        }
        let next = if storage(rows.next())?.is_some() {
            items.last().map(|item| item["subscription_id"].clone())
        } else {
            None
        };
        let mut page = json!({"subscriptions":items, "next_after_id":next});
        if let Args::Dashboard {
            before_download_id, ..
        } = args
        {
            dashboard(
                service,
                &tx,
                binding.as_ref(),
                before_download_id,
                &mut page,
            )?;
        }
        return Ok(ServiceReply::success(page));
    }
    if !service.settings.writes {
        return Err(error("Restart with --allow-writes"));
    }
    let binding = Binding::open(service).map_err(|_| error("Catalog file identity unavailable"))?;
    let tx = storage(
        repo.connection
            .transaction_with_behavior(TransactionBehavior::Immediate),
    )?;
    let id = match args {
        Args::Create {
            request_id,
            download_id,
            collection_id,
            source,
            interval_seconds,
        } => {
            if download_id <= 0
                || collection_id <= 0
                || !(MIN_INTERVAL..=MAX_INTERVAL).contains(&interval_seconds)
                || request_id.trim().is_empty()
                || request_id.len() > 128
                || request_id.chars().any(char::is_control)
            {
                return Err(error(
                    "Positive IDs, request ID and a 30-minute to 30-day interval are required",
                ));
            }
            let source_code = source_code(source);
            if let Some((id, matches)) = storage(tx.query_row(
                "SELECT id,first_download_id=?2 AND collection_id=?3 AND source=?4 AND interval_seconds=?5 AND binding=?6 FROM agent_refresh_subscriptions WHERE request_id=?1",
                params![request_id,download_id,collection_id,source_code,interval_seconds,binding.digest],
                |r| Ok((r.get::<_,i64>(0)?,r.get::<_,bool>(1)?)),
            ).optional())? {
                if !matches { return Err(error("request_id reused with changed subscription parameters")); }
                return Ok(ServiceReply::success(read_one(&tx, id, &binding)?));
            }
            refresh::eligible(service, &tx, download_id, collection_id, source)?;
            check_manual_refresh(service, &tx, download_id)?;
            let count: u32 = storage(tx.query_row(
                "SELECT count(*) FROM agent_refresh_subscriptions WHERE binding=?1 AND state!='cancelled'",
                [&binding.digest], |r| r.get(0)
            ))?;
            if count >= LIMIT {
                return Err(error(
                    "Cancel an unused subscription before creating another",
                ));
            }
            storage(tx.execute(
                "INSERT INTO agent_refresh_subscriptions(request_id,first_download_id,head_download_id,collection_id,source,binding,interval_seconds,next_due,state)
                 VALUES(?1,?2,?2,?3,?4,?5,?6,?7,'active')",
                params![request_id,download_id,collection_id,source_code,binding.digest,interval_seconds,at.saturating_add(interval_seconds)]
            ))?;
            let id = tx.last_insert_rowid();
            audit(&tx, id, download_id, "active")?;
            id
        }
        Args::Control {
            subscription_id: id,
            command,
            expected_version,
        } => {
            if let Some(version) = expected_version {
                check_version(&tx, id, &binding, &version)?;
            }
            let (head, collection, source, current, bound_here, interval): (i64, i64, String, String, bool, i64) = storage(tx.query_row(
                "SELECT head_download_id,collection_id,source,state,binding=?2,interval_seconds FROM agent_refresh_subscriptions WHERE id=?1",
                params![id,binding.digest], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)),
            ).optional())?.ok_or_else(|| error("Unknown subscription"))?;
            let state = match command {
                SubscriptionAction::Cancel => "cancelled",
                _ if current == "cancelled" => {
                    return Err(error(
                        "Cancelled subscriptions cannot be re-enabled; create a new one",
                    ))
                }
                SubscriptionAction::Pause => "paused",
                SubscriptionAction::Resume if !bound_here => {
                    return Err(error(
                        "Copied or replaced catalogs require a new local subscription",
                    ))
                }
                SubscriptionAction::Resume => "active",
            };
            if current != state {
                if state == "active" {
                    refresh::eligible(service, &tx, head, collection, decode_source(&source)?)?;
                }
                storage(tx.execute(
                    "UPDATE agent_refresh_subscriptions SET state=?2,reason=NULL,next_due=?3 WHERE id=?1",
                    params![id,state,at.saturating_add(interval)]
                ))?;
                audit(&tx, id, head, state)?;
            }
            id
        }
        Args::Reschedule {
            subscription_id: id,
            expected_version,
            interval_seconds,
        } => {
            if !(MIN_INTERVAL..=MAX_INTERVAL).contains(&interval_seconds) {
                return Err(error("Choose an interval between 30 minutes and 30 days"));
            }
            let row = check_version(&tx, id, &binding, &expected_version)?;
            if row["interval_seconds"] != interval_seconds {
                storage(tx.execute(
                    "UPDATE agent_refresh_subscriptions SET interval_seconds=?2,next_due=?3 WHERE id=?1",
                    params![id,interval_seconds,at.saturating_add(interval_seconds)]
                ))?;
                audit(
                    &tx,
                    id,
                    row["head_download_id"]
                        .as_i64()
                        .ok_or(IngestError::Integrity)?,
                    "rescheduled",
                )?;
            }
            id
        }
        Args::Expedite { items } => {
            if items.is_empty() || items.len() > LIMIT as usize {
                return Err(error("Select 1 to 64 active subscriptions"));
            }
            let mut ids = std::collections::BTreeSet::new();
            for item in items {
                let id = item.subscription_id;
                let row = check_version(&tx, id, &binding, &item.expected_version)?;
                if !ids.insert(id) || row["state"] != "active" || row["head_state"] != "completed" {
                    return Err(error(
                        "Select distinct active subscriptions with completed heads",
                    ));
                }
                if storage(tx.execute(
                    "UPDATE agent_refresh_subscriptions SET next_due=?2 WHERE id=?1 AND next_due>?2",
                    params![id,at],
                ))? != 0 {
                    audit(&tx,id,row["head_download_id"].as_i64().ok_or(IngestError::Integrity)?,"due")?;
                }
            }
            storage(tx.commit())?;
            return Ok(ServiceReply::success(
                json!({"due":ids,"started":false,"requires_opted_in_daemon":true}),
            ));
        }
        Args::List { .. } | Args::Dashboard { .. } => unreachable!(),
    };
    let reply = read_one(&tx, id, &binding)?;
    storage(tx.commit())?;
    Ok(ServiceReply::success(reply))
}

const SUMMARY: &str = "SELECT s.id,s.first_download_id,s.head_download_id,s.collection_id,s.source,
        s.binding,s.interval_seconds,s.next_due,s.state,s.reason,a.state,
        json_extract(i.metadata,'$.tag'),json_extract(i.metadata,'$.progress')
        FROM agent_refresh_subscriptions s JOIN agent_downloads a ON a.id=s.head_download_id
        JOIN ingest_jobs i ON i.id=a.id";

fn check_version(
    tx: &Transaction<'_>,
    id: i64,
    binding: &Binding,
    version: &str,
) -> Result<Value, IngestError> {
    let row = read_one(tx, id, binding)?;
    if row["bound_here"] != true || row["state"] == "cancelled" || row["version"] != version {
        return Err(error(
            "Subscription changed or belongs to another catalog. Reload before editing.",
        ));
    }
    Ok(row)
}

fn read_one(db: &Connection, id: i64, binding: &Binding) -> Result<Value, IngestError> {
    storage(
        db.query_row(&format!("{SUMMARY} WHERE s.id=?1"), [id], |row| {
            describe(row, Some(binding))
        }),
    )
}

fn describe(row: &rusqlite::Row<'_>, binding: Option<&Binding>) -> rusqlite::Result<Value> {
    let stored: String = row.get(5)?;
    let mut value = json!({
        "subscription_id":row.get::<_,i64>(0)?, "first_download_id":row.get::<_,i64>(1)?,
        "head_download_id":row.get::<_,i64>(2)?, "collection_id":row.get::<_,i64>(3)?,
        "source":row.get::<_,String>(4)?, "bound_here":binding.is_some_and(|b| b.digest == stored),
        "interval_seconds":row.get::<_,i64>(6)?, "next_due_unix":row.get::<_,i64>(7)?,
        "state":row.get::<_,String>(8)?, "reason":row.get::<_,Option<String>>(9)?,
        "head_state":row.get::<_,String>(10)?,
        "tag":row.get::<_,String>(11)?,
    });
    // Include the current chain head, state and due time in edits. Progress
    // counters alone are not a new authorization or an edit conflict.
    value["version"] = json!(super::super::jobs::digest(&json!([stored, value])));
    let progress: bdm_domain::ingest::IngestProgress =
        serde_json::from_str(&row.get::<_, String>(12)?)
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
    value["progress"] = json!(progress);
    Ok(value)
}

mod dashboard;
use dashboard::dashboard;

fn source_code(source: RefreshSource) -> &'static str {
    match source {
        RefreshSource::Danbooru => "danbooru",
        RefreshSource::Safebooru => "safebooru",
        RefreshSource::Gelbooru => "gelbooru",
    }
}
fn decode_source(source: &str) -> Result<RefreshSource, IngestError> {
    match source {
        "danbooru" => Ok(RefreshSource::Danbooru),
        "safebooru" => Ok(RefreshSource::Safebooru),
        "gelbooru" => Ok(RefreshSource::Gelbooru),
        _ => Err(IngestError::Integrity),
    }
}

fn audit(tx: &Transaction<'_>, id: i64, download: i64, state: &str) -> Result<(), IngestError> {
    let event = json!({"subscription_id":id,"download_id":download,"state":state});
    storage(tx.execute(
        "INSERT INTO audit_log(action,metadata) VALUES('agent_subscription_event',?1)",
        [event.to_string()],
    ))?;
    Ok(())
}

/// Atomically fence and claim one due refresh. Scheduled jobs enter running
/// directly, so ordinary jobs_tick never picks up an unattended queued refresh.
fn claim(
    service: &AgentService,
    repo: &mut SqliteCatalog,
    binding: &Binding,
    at: i64,
) -> Result<Option<IngestJob>, IngestError> {
    if !binding.matches_file(service) {
        return Err(error(
            "Catalog file was replaced; restart and opt in on the current catalog",
        ));
    }
    let tx = storage(
        repo.connection
            .transaction_with_behavior(TransactionBehavior::Immediate),
    )?;
    // A broken chain must not consume the entire 15-second poll. Each
    // skipped row leaves the active set under the same write lock. Bound
    // the scan by the per-catalog cap and still start at most one transfer.
    for _ in 0..LIMIT {
        let candidate: Option<(i64, i64, i64, String, i64)> = storage(tx.query_row(
            "SELECT id,head_download_id,collection_id,source,interval_seconds
             FROM agent_refresh_subscriptions
             WHERE binding=?1 AND state='active' AND next_due<=?2
               AND NOT EXISTS(SELECT 1 FROM agent_downloads WHERE state IN ('queued','running','pausing'))
               AND NOT EXISTS(SELECT 1 FROM agent_daemon WHERE stop=1 AND heartbeat>0)
             ORDER BY next_due,id LIMIT 1",
            params![binding.digest, at], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)),
        ).optional())?;
        let Some((id, head, collection, source, interval)) = candidate else {
            break;
        };
        let eligible = decode_source(&source)
            .and_then(|source| refresh::eligible(service, &tx, head, collection, source));
        let (prior, floor) = match eligible {
            Ok(value) => value,
            Err(IngestError::Feedback { .. } | IngestError::Integrity) => {
                storage(tx.execute(
                    "UPDATE agent_refresh_subscriptions SET state='blocked',reason='Head download must complete in the original scope' WHERE id=?1",
                    [id],
                ))?;
                audit(&tx, id, head, "blocked")?;
                continue;
            }
            Err(error) => return Err(error),
        };
        let request = format!("{INTERNAL_PREFIX}{id}:{head}");
        let job = refresh::successor(&tx, prior, floor, &request, &request, true)?;
        storage(tx.execute(
            "UPDATE agent_refresh_subscriptions SET head_download_id=?2,next_due=?3 WHERE id=?1",
            params![id, job.id, at.saturating_add(interval)],
        ))?;
        audit(&tx, id, job.id, "running")?;
        if !binding.matches_file(service) {
            return Err(error("Catalog file was replaced before dispatch"));
        }
        storage(tx.commit())?;
        return Ok(Some(job));
    }
    // Persist any blocked heads even when no healthy schedule was due.
    storage(tx.commit())?;
    Ok(None)
}

pub(in crate::agent) fn tick(
    service: &AgentService,
    repo: &mut SqliteCatalog,
    binding: &Binding,
) -> Result<(), IngestError> {
    if let Some(job) = claim(service, repo, binding, super::now())? {
        if !binding.matches_file(service) {
            return Err(error("Catalog file was replaced before download"));
        }
        run_claimed(service, repo, job)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
