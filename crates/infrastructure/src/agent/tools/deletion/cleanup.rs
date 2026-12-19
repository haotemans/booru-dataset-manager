//! Explicit native approval for a fixed physical-cleanup grant.
//! The existing JSON delete tools remain request-only, even with confirm=true.
mod evidence;

use super::{
    denied, guidance_error, jobs, json, storage, AgentService, SqliteCatalog, Value, Weak,
    APPROVAL_TTL,
};
use crate::agent::CatalogObserver;
use bdm_ports::IngestError;
use evidence::{snapshot, Candidate, MAX_PLAN_BYTES};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::{collections::BTreeSet, sync::Arc, time::Instant};

type Result<T> = std::result::Result<T, IngestError>;
const MAX_ITEMS: usize = 64;
const MAX_LIFETIME_SECONDS: i64 = 3600;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS agent_cleanup_grants(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    binding TEXT NOT NULL,
    capability_sha TEXT NOT NULL UNIQUE,
    scope_sha TEXT NOT NULL,
    issued_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL CHECK(expires_at>issued_at),
    revoked_at INTEGER,
    state TEXT NOT NULL CHECK(state IN ('active','completed','revoked','expired','blocked','held'))
);
CREATE UNIQUE INDEX IF NOT EXISTS agent_cleanup_one_live_grant
    ON agent_cleanup_grants(binding) WHERE state='active';
CREATE TABLE IF NOT EXISTS agent_cleanup_members(
    grant_id INTEGER NOT NULL REFERENCES agent_cleanup_grants(id),
    media_id INTEGER NOT NULL,
    frozen TEXT NOT NULL,
    phase TEXT NOT NULL CHECK(phase IN ('pending','intent','completed','blocked','held')),
    outcome TEXT,
    receipt TEXT,
    PRIMARY KEY(grant_id,media_id)
);
CREATE INDEX IF NOT EXISTS agent_cleanup_uncertain
    ON agent_cleanup_members(media_id) WHERE phase IN ('intent','held');";

/// Local-only immutable preview. There is no serialized form to submit or replay.
pub struct CleanupReview {
    session: Weak<super::Settings>,
    created: Instant,
    binding: String,
    expires_at: i64,
    candidates: Vec<Candidate>,
    impact: Value,
}

impl CleanupReview {
    pub fn impact(&self) -> &Value {
        &self.impact
    }
}

fn protected() -> IngestError {
    guidance_error(
        "cleanup_protected",
        "Cleanup requires a current final rejection with no protected text, edit, link, shared source, dataset, duplicate, or outstanding work.",
        json!({"action":"review_in_local_app"}),
    )
}

fn invalid() -> IngestError {
    guidance_error(
        "invalid_cleanup_scope",
        "Select 1..64 distinct rejected IDs and an absolute expiry within the next hour.",
        json!({"action":"review_in_local_app"}),
    )
}

fn stale() -> IngestError {
    guidance_error(
        "cleanup_scope_changed",
        "The reviewed scope or catalog changed; nothing new was approved.",
        json!({"action":"review_in_local_app"}),
    )
}

fn capability_digest(token: &str) -> Result<String> {
    if token.len() != 64
        || !token
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(denied());
    }
    Ok(jobs::digest(&json!(["bdm-cleanup-capability-v1", token])))
}

fn fresh_capability() -> Result<String> {
    use std::fmt::Write;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| IngestError::Storage)?;
    let mut token = String::with_capacity(64);
    for byte in bytes {
        write!(&mut token, "{byte:02x}").map_err(|_| IngestError::Storage)?;
    }
    Ok(token)
}

fn clock_ok(expires: i64, now: i64) -> bool {
    expires > now && expires.saturating_sub(now) <= MAX_LIFETIME_SECONDS
}

fn catalog_only(service: &AgentService, readonly: bool) -> Result<SqliteCatalog> {
    if !readonly && !service.settings.writes {
        return Err(denied());
    }
    service.scoped_recipe_connection(readonly)
}

fn binding(service: &AgentService) -> Result<String> {
    // Catalog IDs are not transferable to a copied database or another path.
    let file = CatalogObserver::file_identity(&service.catalog).ok_or_else(stale)?;
    let born = file
        .2
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| stale())?;
    let lineage = [
        service.catalog.as_os_str().as_encoded_bytes(),
        service.settings.project_root.as_os_str().as_encoded_bytes(),
        service.settings.library_root.as_os_str().as_encoded_bytes(),
    ];
    Ok(jobs::digest(&json!([
        "bdm-local-cleanup-host-v1",
        file.0,
        file.1,
        born.as_secs(),
        born.subsec_nanos(),
        lineage
    ])))
}

fn journal_empty(conn: &Connection) -> Result<bool> {
    storage(conn.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM deletion_journal)",
        [],
        |r| r.get(0),
    ))
}

fn inventory(service: &AgentService, repo: &SqliteCatalog, ids: &[i64]) -> Result<Vec<Candidate>> {
    if !journal_empty(&repo.connection)? {
        return Err(guidance_error(
            "recovery_required",
            "Resolve the existing deletion hold before approving new cleanup.",
            json!({"action":"review_in_local_app"}),
        ));
    }
    let mut total = 0u64;
    let mut candidates = Vec::with_capacity(ids.len());
    let mut shas = BTreeSet::new();
    for &id in ids {
        let candidate = snapshot(
            repo,
            &service.settings.library_root,
            id,
            MAX_PLAN_BYTES - total,
            false,
        )?;
        total = total
            .checked_add(candidate.inspected_logical_bytes)
            .ok_or_else(invalid)?;
        if total > MAX_PLAN_BYTES || !shas.insert(candidate.image_sha256.clone()) {
            return Err(protected());
        }
        candidates.push(candidate);
    }
    Ok(candidates)
}

fn grant_scope(conn: &Connection, host: &str, id: i64) -> Result<Option<(String, i64, i64)>> {
    let has_schema: bool = storage(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='agent_cleanup_grants')",
        [],|r|r.get(0),
    ))?;
    if !has_schema || id <= 0 {
        return Ok(None);
    }
    storage(conn.query_row(
        "SELECT state,issued_at,expires_at FROM agent_cleanup_grants WHERE id=?1 AND binding=?2",
        params![id,host],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).optional())
}

fn get_status(conn: &Connection, host: &str, id: i64) -> Result<Value> {
    let (state, issued, expires) = grant_scope(conn, host, id)?.ok_or_else(denied)?;
    let revoked: Option<i64> = storage(conn.query_row(
        "SELECT revoked_at FROM agent_cleanup_grants WHERE id=?1",
        [id],
        |r| r.get(0),
    ))?;
    let now = jobs::now();
    let state = if state == "active" && (now < issued || now >= expires) {
        "expired"
    } else {
        state.as_str()
    };
    let mut q = storage(conn.prepare(
        "SELECT media_id,frozen,phase,outcome,receipt FROM agent_cleanup_members
         WHERE grant_id=?1 ORDER BY media_id LIMIT 65",
    ))?;
    let mut items = Vec::new();
    let mut completed = 0usize;
    let mut held = 0usize;
    for row in storage(q.query_map([id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
        ))
    }))? {
        let (media_id, raw, phase, reason, receipt) = storage(row)?;
        let e: Candidate = storage(serde_json::from_str(&raw))?;
        if e.id != media_id || items.len() == MAX_ITEMS {
            return Err(protected());
        }
        completed += usize::from(phase == "completed");
        held += usize::from(matches!(phase.as_str(), "held" | "intent"));
        let receipt = receipt
            .map(|r| storage(serde_json::from_str::<Value>(&r)))
            .transpose()?;
        items.push(json!({"media_id":media_id,"image_sha256":e.image_sha256,"phase":phase,"outcome":reason,"receipt":receipt}));
    }
    Ok(
        json!({"grant_id":id,"state":state,"issued_at_utc":issued,"expires_at_utc":expires,
        "revoked_at_utc":revoked,"total":items.len(),"completed":completed,"held_or_unknown":held,"items":items}),
    )
}

impl AgentService {
    /// Trusted native host only. Does not build an approval from JSON, a filter,
    /// a selected collection, an Agent recommendation or a credential alone.
    pub fn review_rejected_cleanup(
        &self,
        mut ids: Vec<i64>,
        expires_at_utc: i64,
    ) -> Result<CleanupReview> {
        Self::require_rejected_cleanup()?;
        if !self.settings.writes {
            return Err(denied());
        }
        ids.sort_unstable();
        if !(1..=MAX_ITEMS).contains(&ids.len())
            || ids[0] <= 0
            || ids.windows(2).any(|i| i[0] == i[1])
            || !clock_ok(expires_at_utc, jobs::now())
        {
            return Err(invalid());
        }
        let host = binding(self)?;
        let repo = catalog_only(self, true)?;
        let _lock = repo.media_lock.lock().map_err(|_| IngestError::Storage)?;
        let candidates = inventory(self, &repo, &ids)?;
        if binding(self)? != host || !clock_ok(expires_at_utc, jobs::now()) {
            return Err(stale());
        }
        let impact = json!({"kind":"permanent_rejected_cleanup","expires_at_utc":expires_at_utc,
            "items":candidates.iter().map(|c|json!({"media_id":c.id,"image_sha256":c.image_sha256,"file_entries":c.file_entries,
                "inspected_logical_bytes":c.inspected_logical_bytes})).collect::<Vec<_>>(),
            "item_count":candidates.len(),"execute_on_approve":false,"observed_reclaimed_bytes":null});
        Ok(CleanupReview {
            session: Arc::downgrade(&self.settings),
            created: Instant::now(),
            binding: host,
            expires_at: expires_at_utc,
            candidates,
            impact,
        })
    }

    /// Call exactly once, from a native user's separate approve action. May
    /// persist authorization across sessions; approval itself deletes no files.
    pub fn approve_rejected_cleanup(&self, review: CleanupReview) -> Result<Value> {
        Self::require_rejected_cleanup()?;
        if !Weak::ptr_eq(&review.session, &Arc::downgrade(&self.settings))
            || review.created.elapsed() >= APPROVAL_TTL
            || !clock_ok(review.expires_at, jobs::now())
        {
            return Err(denied());
        }
        let repo = catalog_only(self, false)?;
        let lock = repo.media_lock.clone();
        let _lock = lock.lock().map_err(|_| IngestError::Storage)?;
        let host = binding(self)?;
        let ids = review.candidates.iter().map(|c| c.id).collect::<Vec<_>>();
        if host != review.binding {
            return Err(stale());
        }
        let tx = storage(rusqlite::Transaction::new_unchecked(
            &repo.connection,
            TransactionBehavior::Immediate,
        ))?;
        if inventory(self, &repo, &ids)? != review.candidates {
            return Err(stale());
        }
        let now = jobs::now();
        if binding(self)? != host
            || !clock_ok(review.expires_at, now)
            || review.created.elapsed() >= APPROVAL_TTL
        {
            return Err(stale());
        }
        storage(tx.execute_batch(SCHEMA))?;
        // A prior interrupted unlink is never reopened by authorizing the same
        // IDs again. Leave the existing failed evidence and actual files alone.
        let ids = storage(serde_json::to_string(&ids))?;
        let held: bool = storage(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_cleanup_members
               WHERE phase IN ('intent','held') AND media_id IN (SELECT value FROM json_each(?1)))",
            [&ids],
            |r| r.get(0),
        ))?;
        if held || !journal_empty(&tx)? {
            return Err(protected());
        }
        storage(tx.execute("UPDATE agent_cleanup_grants SET state='expired' WHERE binding=?1 AND state='active' AND (issued_at>?2 OR expires_at<=?2)",params![host,now]))?;
        let scope = jobs::digest(&json!([
            "cleanup-grant-v1",
            host,
            review.expires_at,
            review.candidates
        ]));
        let capability = fresh_capability()?;
        storage(tx.execute("INSERT INTO agent_cleanup_grants(binding,capability_sha,scope_sha,issued_at,expires_at,state) VALUES(?1,?2,?3,?4,?5,'active')",
            params![host,capability_digest(&capability)?,scope,now,review.expires_at]))?;
        let id = tx.last_insert_rowid();
        for c in &review.candidates {
            storage(tx.execute("INSERT INTO agent_cleanup_members(grant_id,media_id,frozen,phase) VALUES(?1,?2,?3,'pending')",
                params![id,c.id,storage(serde_json::to_string(c))?]))?;
        }
        storage(tx.execute("INSERT INTO audit_log(action,metadata) VALUES('cleanup_local_grant',?1)",
            [json!({"grant_id":id,"scope_sha256":scope,"expires_at_utc":review.expires_at,"count":review.candidates.len()}).to_string()]))?;
        let mut status = get_status(&tx, &host, id)?;
        storage(tx.commit())?;
        // Delivered once to the trusted native issuer. Never in status/audit.
        status["capability"] = json!(capability);
        Ok(status)
    }

    /// Read the acknowledged state, not a claim about actually reclaimed bytes.
    pub fn rejected_cleanup_status(&self, id: i64) -> Result<Value> {
        let host = binding(self)?;
        let repo = catalog_only(self, true)?;
        if binding(self)? != host {
            return Err(stale());
        }
        let tx = storage(repo.connection.unchecked_transaction())?;
        get_status(&tx, &host, id)
    }

    /// Private local dashboard. This is not registered in any tool router.
    pub fn latest_rejected_cleanup(&self) -> Result<Option<Value>> {
        let host = binding(self)?;
        let repo = catalog_only(self, true)?;
        if binding(self)? != host {
            return Err(stale());
        }
        let tx = storage(repo.connection.unchecked_transaction())?;
        let present: bool=storage(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='agent_cleanup_grants')",
            [],|r|r.get(0),
        ))?;
        if !present {
            return Ok(None);
        }
        let id: Option<i64> = storage(
            tx.query_row(
                "SELECT id FROM agent_cleanup_grants WHERE binding=?1 ORDER BY id DESC LIMIT 1",
                [&host],
                |r| r.get(0),
            )
            .optional(),
        )?;
        id.map(|id| get_status(&tx, &host, id)).transpose()
    }

    /// Native user action. Waits for any already started item; no new item
    /// begins under this authority once revoke has committed.
    pub fn revoke_rejected_cleanup(&self, id: i64) -> Result<Value> {
        let host = binding(self)?;
        let mut repo = catalog_only(self, false)?;
        let lock = repo.media_lock.clone();
        let _lock = lock.lock().map_err(|_| IngestError::Storage)?;
        if binding(self)? != host {
            return Err(stale());
        }
        let tx = storage(
            repo.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        grant_scope(&tx, &host, id)?.ok_or_else(denied)?;
        let changed=storage(tx.execute(
            "UPDATE agent_cleanup_grants SET revoked_at=?3,
                state=CASE WHEN state='active' THEN 'revoked' ELSE state END
             WHERE id=?1 AND binding=?2 AND revoked_at IS NULL AND state IN ('active','held','blocked')",
            params![id,host,jobs::now()],
        ))?;
        if changed != 0 {
            storage(tx.execute(
                "INSERT INTO audit_log(action,metadata) VALUES('cleanup_local_revoke',?1)",
                [json!({"grant_id":id}).to_string()],
            ))?;
        }
        let status = get_status(&tx, &host, id)?;
        storage(tx.commit())?;
        Ok(status)
    }
}

fn assert_active(conn: &Connection, host: &str, grant: i64, at: i64) -> Result<i64> {
    let (state, start, exp) = grant_scope(conn, host, grant)?.ok_or_else(denied)?;
    if state != "active" || at < start || at >= exp {
        return Err(denied());
    }
    Ok(exp)
}

fn attested_scope(
    conn: &Connection,
    host: &str,
    grant: i64,
    expires: i64,
) -> Result<Vec<(Candidate, String)>> {
    let digest: String = storage(conn.query_row(
        "SELECT scope_sha FROM agent_cleanup_grants WHERE id=?1 AND binding=?2",
        params![grant, host],
        |r| r.get(0),
    ))?;
    let mut q = storage(conn.prepare(
        "SELECT media_id,frozen,phase FROM agent_cleanup_members
             WHERE grant_id=?1 ORDER BY media_id LIMIT 65",
    ))?;
    let mut result = Vec::new();
    for row in storage(q.query_map([grant], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    }))? {
        let (id, json, phase) = storage(row)?;
        let c: Candidate = storage(serde_json::from_str(&json))?;
        if id != c.id || result.len() == MAX_ITEMS {
            return Err(protected());
        }
        result.push((c, phase));
    }
    let evidence = result.iter().map(|(c, _)| c).collect::<Vec<_>>();
    if evidence.is_empty()
        || digest != jobs::digest(&json!(["cleanup-grant-v1", host, expires, evidence]))
    {
        return Err(stale());
    }
    Ok(result)
}

fn outcome(
    conn: &Connection,
    grant: i64,
    media: i64,
    phase: &str,
    code: &str,
    receipt: Option<&Value>,
) -> Result<()> {
    if (phase == "completed") != receipt.is_some() {
        return Err(stale());
    }
    let encoded = receipt.map(Value::to_string);
    if storage(conn.execute(
        "UPDATE agent_cleanup_members SET phase=?3,outcome=?4,receipt=?5
          WHERE grant_id=?1 AND media_id=?2 AND phase IN ('pending','intent')",
        params![grant, media, phase, code, encoded],
    ))? != 1
    {
        return Err(stale());
    }
    if matches!(phase, "held" | "blocked") {
        storage(conn.execute(
            "UPDATE agent_cleanup_grants SET state=?2 WHERE id=?1 AND state='active'",
            params![grant, phase],
        ))?;
    } else {
        storage(conn.execute("UPDATE agent_cleanup_grants SET state='completed' WHERE id=?1 AND state='active'
          AND NOT EXISTS(SELECT 1 FROM agent_cleanup_members WHERE grant_id=?1 AND phase<>'completed')",[grant]))?;
    }
    storage(
        conn.execute(
            "INSERT INTO audit_log(action,metadata) VALUES('cleanup_outcome',?1)",
            [json!({
                "grant_id":grant,"media_id":media,"state":phase,"code":code,
                "physical_cleanup":if receipt.is_some(){"verified_unlink"}else{"unconfirmed"},
                "receipt":receipt,
            })
            .to_string()],
        ),
    )?;
    Ok(())
}

impl AgentService {
    /// Execute at most one member of an existing, locally approved scope.
    /// Never mint a new grant, choose another image, or replay an uncertain unlink.
    pub fn advance_rejected_cleanup(&self, id: i64) -> Result<Value> {
        use crate::workflows::DeletionCheckPhase;
        Self::require_rejected_cleanup()?;
        let host = binding(self)?;
        let mut repo = catalog_only(self, false)?;
        let lock = repo.media_lock.clone();
        let _lock = lock.lock().map_err(|_| IngestError::Storage)?;
        if binding(self)? != host {
            return Err(stale());
        }
        let next = {
            let tx = storage(
                repo.connection
                    .transaction_with_behavior(TransactionBehavior::Immediate),
            )?;
            let (state, issued, expires) = grant_scope(&tx, &host, id)?.ok_or_else(denied)?;
            if state != "active" {
                return get_status(&tx, &host, id);
            }
            let scope = attested_scope(&tx, &host, id, expires)?;
            if let Some((candidate, _)) = scope.iter().find(|(_, p)| p == "intent") {
                // The catalog row may already be gone while staged physical
                // entries remain. It is not a receipt and must never be replayed.
                outcome(
                    &tx,
                    id,
                    candidate.id,
                    "held",
                    "uncertain_prior_intent",
                    None,
                )?;
                let state = get_status(&tx, &host, id)?;
                storage(tx.commit())?;
                return Ok(state);
            }
            let at = jobs::now();
            if at < issued || at >= expires {
                storage(tx.execute(
                    "UPDATE agent_cleanup_grants SET state='expired' WHERE id=?1 AND binding=?2",
                    params![id, host],
                ))?;
                let state = get_status(&tx, &host, id)?;
                storage(tx.commit())?;
                return Ok(state);
            }
            if !journal_empty(&tx)? {
                return Err(guidance_error(
                    "recovery_required",
                    "Review the pending deletion first. No new cleanup was started.",
                    json!({"action":"review_in_local_app"}),
                ));
            }
            let (c, _) = scope
                .into_iter()
                .find(|(_, p)| p == "pending")
                .ok_or_else(stale)?;
            if storage(tx.execute(
                "UPDATE agent_cleanup_members SET phase='intent'
                  WHERE grant_id=?1 AND media_id=?2 AND phase='pending'",
                params![id, c.id],
            ))? != 1
            {
                return Err(stale());
            }
            storage(tx.execute(
                "INSERT INTO audit_log(action,metadata) VALUES('cleanup_member_intent',?1)",
                [json!({"grant_id":id,"media_id":c.id,"review_sha256":c.revision}).to_string()],
            ))?;
            storage(tx.commit())?;
            c
        };
        let ids = BTreeSet::from([next.id]);
        let result = repo.delete_media_locked_measured_checked(
            &ids,
            None,
            "local rejection cleanup grant",
            |repo, item, phase| {
                let expires = assert_active(&repo.connection, &host, id, jobs::now())?;
                let authorized = attested_scope(&repo.connection, &host, id, expires)?;
                let own_stage = matches!(phase, DeletionCheckPhase::BeforeCommit);
                if item.id != next.id
                    || binding(self)? != host
                    || !authorized.iter().any(|(c, p)| *c == next && p == "intent")
                    || (!own_stage && !journal_empty(&repo.connection)?)
                    || snapshot(
                        repo,
                        &self.settings.library_root,
                        item.id,
                        next.inspected_logical_bytes,
                        own_stage,
                    )? != next
                {
                    return Err(stale());
                }
                assert_active(&repo.connection, &host, id, jobs::now())?;
                Ok(())
            },
        );
        let tx = storage(
            repo.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        match result {
            Ok(receipt) => match serde_json::to_value(receipt) {
                Ok(receipt) => outcome(
                    &tx,
                    id,
                    next.id,
                    "completed",
                    "confirmed_unlink",
                    Some(&receipt),
                )?,
                Err(_) => outcome(&tx, id, next.id, "held", "receipt_unavailable", None)?,
            },
            Err(_) => outcome(
                &tx,
                id,
                next.id,
                "held",
                "journal_or_scope_reconciliation_only",
                None,
            )?,
        }
        let state = get_status(&tx, &host, id)?;
        storage(tx.commit())?;
        Ok(state)
    }
}

/// The only non-native route. An opaque bearer never selects images, issues,
/// revokes, finds, or extends an approval. No route reveals the bearer again.
pub(in crate::agent) fn dispatch(
    service: &AgentService,
    args: crate::agent::control_params::ApprovedCleanupArgs,
) -> Result<crate::agent::ServiceReply> {
    use crate::agent::control_params::ApprovedCleanupAction::{Advance, Status};
    if matches!(args.action, Advance) {
        AgentService::require_rejected_cleanup()?;
        if !service.settings.writes {
            return Err(guidance_error(
                "read_only",
                "Advancing an existing grant requires normal write permission.",
                json!({"action":"report_read_only"}),
            ));
        }
    }
    let digest = capability_digest(&args.capability)?;
    let host = binding(service)?;
    let repo = catalog_only(service, true)?;
    if binding(service)? != host {
        return Err(denied());
    }
    let present: bool=storage(repo.connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='agent_cleanup_grants')",
        [],|r|r.get(0),
    ))?;
    if !present {
        return Err(denied());
    }
    let id: i64 = storage(
        repo.connection
            .query_row(
                "SELECT id FROM agent_cleanup_grants WHERE binding=?1 AND capability_sha=?2",
                params![host, digest],
                |r| r.get(0),
            )
            .optional(),
    )?
    .ok_or_else(denied)?;
    drop(repo);
    let state = match args.action {
        Status => service.rejected_cleanup_status(id)?,
        Advance => service.advance_rejected_cleanup(id)?,
    };
    Ok(crate::agent::ServiceReply::success(state))
}

#[cfg(all(test, not(feature = "synthetic-cleanup-tests")))]
mod gate_tests;
#[cfg(all(test, feature = "synthetic-cleanup-tests"))]
mod tests;
