//! Durable local control plane. SQLite transactions fence Agent leases; the
//! daemon prepares work. Google screening is opt-in and budgeted per pipeline.
use super::{
    collection_scope,
    contract::{JobAction, JobProgress, TaskState},
    params::*,
    service::{AgentService, ServiceReply},
    tools, Settings,
};
use crate::aesthetic_screen::preferences::{local_reason, tag_hits, ALL, RULES};
use crate::{catalog::SqliteCatalog, ingest::storage, workflows::WorkflowJob};
use bdm_ports::IngestError;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::atomic::AtomicBool,
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
mod assessment_contention_tests;
mod crop_pair;
mod dataset_bucket;
pub mod desktop_caption;
pub mod handoff;

pub(crate) const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS agent_jobs(id INTEGER PRIMARY KEY REFERENCES workflow_jobs(id),request_id TEXT UNIQUE NOT NULL,fingerprint TEXT NOT NULL,plan TEXT NOT NULL,options TEXT NOT NULL,state TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS agent_work(id INTEGER PRIMARY KEY,job_id INTEGER NOT NULL REFERENCES agent_jobs(id),media_id INTEGER NOT NULL REFERENCES media(id),sha TEXT NOT NULL,revision TEXT NOT NULL,stage TEXT NOT NULL,lease TEXT,owner TEXT,expires INTEGER NOT NULL DEFAULT 0,generation INTEGER NOT NULL DEFAULT 0,busy INTEGER NOT NULL DEFAULT 0,viewed TEXT,preview TEXT,last_error TEXT,result TEXT);
CREATE UNIQUE INDEX IF NOT EXISTS agent_work_live_media ON agent_work(media_id) WHERE lease IS NOT NULL;
CREATE INDEX IF NOT EXISTS agent_claimable ON agent_work(job_id,id) WHERE lease IS NULL AND stage IN ('triage','crop','final','annotation');
CREATE INDEX IF NOT EXISTS agent_expiry ON agent_work(expires) WHERE lease IS NOT NULL;
CREATE INDEX IF NOT EXISTS agent_recovery ON agent_work(job_id) WHERE stage='recovery_required';
CREATE INDEX IF NOT EXISTS agent_busy_deadline ON agent_work(expires) WHERE busy=1;
CREATE INDEX IF NOT EXISTS agent_work_ready ON agent_work(job_id,stage,id);
CREATE TABLE IF NOT EXISTS agent_receipts(work_id INTEGER NOT NULL,request_id TEXT NOT NULL,fingerprint TEXT NOT NULL,response TEXT,state TEXT NOT NULL,lease_proof TEXT NOT NULL,PRIMARY KEY(work_id,request_id));
CREATE TABLE IF NOT EXISTS agent_vision_attempts(
 request_id TEXT PRIMARY KEY NOT NULL, job_id INTEGER NOT NULL REFERENCES agent_jobs(id),
 work_id INTEGER NOT NULL, generation INTEGER NOT NULL, stage TEXT NOT NULL,
 requested_model TEXT NOT NULL, task TEXT NOT NULL, prompt_version TEXT NOT NULL,
 preview_bytes INTEGER NOT NULL, preparation_ms INTEGER NOT NULL, ready_wait_ms INTEGER NOT NULL,
 started_at INTEGER NOT NULL, state TEXT NOT NULL, outcome TEXT,
 UNIQUE(job_id,work_id,stage,generation));
CREATE TABLE IF NOT EXISTS agent_vision_limits(
 job_id INTEGER PRIMARY KEY REFERENCES agent_jobs(id), revision INTEGER NOT NULL,
 calls INTEGER CHECK(calls>=0), microusd INTEGER CHECK(microusd>=0));
CREATE TABLE IF NOT EXISTS agent_vision_reservations(
 request_id TEXT PRIMARY KEY REFERENCES agent_vision_attempts(request_id), microusd INTEGER NOT NULL CHECK(microusd>=0));
CREATE TABLE IF NOT EXISTS agent_standby(
 job_id INTEGER PRIMARY KEY REFERENCES agent_jobs(id), revision INTEGER NOT NULL, policy TEXT,
 phase TEXT NOT NULL, cause TEXT NOT NULL, due INTEGER NOT NULL, message TEXT NOT NULL,
 updated INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS agent_provider_receipts(
 request_id TEXT PRIMARY KEY REFERENCES agent_vision_attempts(request_id), profile TEXT NOT NULL,
 binding TEXT NOT NULL, sha TEXT NOT NULL, revision TEXT NOT NULL, locks TEXT NOT NULL,
 status TEXT NOT NULL, due INTEGER NOT NULL, checks INTEGER NOT NULL DEFAULT 0,
 updated INTEGER NOT NULL, operation TEXT NOT NULL, policy_revision INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS agent_receipt_due ON agent_provider_receipts(status,due);
CREATE TABLE IF NOT EXISTS agent_claims(request_id TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,response TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS desktop_edit_guard(media_id INTEGER PRIMARY KEY REFERENCES media(id) ON DELETE CASCADE,owner TEXT NOT NULL,expires INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS agent_handoffs(job_id INTEGER PRIMARY KEY REFERENCES agent_jobs(id), human INTEGER NOT NULL CHECK(human IN (0,1)));
CREATE TABLE IF NOT EXISTS agent_handoff_wait(
 job_id INTEGER PRIMARY KEY REFERENCES agent_jobs(id), human INTEGER NOT NULL CHECK(human IN (0,1)),
 finish_inflight INTEGER NOT NULL DEFAULT 0 CHECK(finish_inflight IN (0,1)));
CREATE TABLE IF NOT EXISTS agent_daemon(id INTEGER PRIMARY KEY CHECK(id=1),pid INTEGER,heartbeat INTEGER NOT NULL DEFAULT 0,stop INTEGER NOT NULL DEFAULT 0);
";
pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn error(code: &'static str, message: &'static str) -> IngestError {
    super::contract::feedback(
        code,
        message,
        Some(json!({"action":"correct_or_resume_requested_work"})),
    )
}
fn number(v: &Value, key: &'static str) -> Result<i64, IngestError> {
    v[key]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(|| error("invalid_arguments", key))
}
fn text<'a>(v: &'a Value, key: &'static str) -> Result<&'a str, IngestError> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
        .ok_or_else(|| error("invalid_arguments", key))
}
pub(super) fn digest(v: &Value) -> String {
    format!("{:x}", Sha256::digest(v.to_string().as_bytes()))
}
pub(crate) fn annotation_revision(
    repo: &SqliteCatalog,
    m: &bdm_domain::ingest::StoredMedia,
) -> Result<String, IngestError> {
    let mut q=storage(repo.connection.prepare("SELECT kind,content,state,reviewed,provenance FROM text_artifacts WHERE media_id=?1 AND is_current=1 ORDER BY kind"))?;
    let artifacts: Vec<(String, String, String, bool, String)> = storage(
        q.query_map([m.id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .and_then(|r| r.collect()),
    )?;
    let sidecar = |ext: &str| -> Result<Option<String>, IngestError> {
        Ok(
            crate::datasets::intake::sidecar::optional(&m.path.with_extension(ext))?
                .map(|bytes| format!("{:x}", Sha256::digest(bytes))),
        )
    };
    let (regions, correction): (Option<String>,Option<String>) = storage(repo.connection.query_row(
        "SELECT (SELECT provenance FROM media_quality WHERE media_id=?1),
                (SELECT CASE WHEN json_valid(report) THEN json_extract(report,'$.human_override') END
                   FROM agent_reviews WHERE media_id=?1 AND image_sha256=?2)",
        params![m.id,m.sha256], |r| Ok((r.get(0)?,r.get(1)?))))?;
    let mut revision = json!([artifacts, sidecar("txt")?, sidecar("tags.txt")?, regions]);
    // A manual confirmation matters even if the underlying keep bit is unchanged.
    // Preserve the exact revision shape of catalogs with no curated corrections.
    if let Some(correction) = correction {
        revision
            .as_array_mut()
            .unwrap()
            .push(json!({"curation_feedback":correction}));
    }
    if !m.artist_scope.is_empty() {
        revision
            .as_array_mut()
            .unwrap()
            .push(json!({"artist_scope":m.artist_scope}));
    }
    Ok(digest(&revision))
}
pub(super) fn output_complete(
    repo: &SqliteCatalog,
    m: &bdm_domain::ingest::StoredMedia,
    kind: &str,
) -> Result<bool, IngestError> {
    let row:Option<(String,String,bool,String)>=storage(repo.connection.query_row("SELECT content,state,reviewed,provenance FROM text_artifacts WHERE media_id=?1 AND kind=?2 AND is_current=1",params![m.id,kind],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional())?;
    let Some((content, state, reviewed, provenance)) = row else {
        return Ok(false);
    };
    let artifact = crate::workflows::TextArtifact {
        media_id: m.id,
        kind: kind.into(),
        content: content.clone(),
        state: state.clone(),
        reviewed,
        provenance,
    };
    Ok(state == "complete"
        && !content.trim().is_empty()
        && (kind == "caption" || artifact.is_generated_output() || reviewed)
        && crate::datasets::intake::sidecar::optional(&m.path.with_extension(if kind == "tags" {
            "tags.txt"
        } else {
            "txt"
        }))?
        .is_some_and(|bytes| bytes == content.as_bytes()))
}
fn route(reply: &mut ServiceReply, id: i64, stage: &str, operation: &str) {
    reply.metadata["work_id"] = json!(id);
    reply.metadata["next_stage"] = json!(stage);
    reply.metadata["next"] = json!({"tool":super::operation_tool(operation),"operation":operation,
        "required":["work_id","lease_token","generation"],
        "hint":match operation {"work_view"=>"Inspect the full saved current image; reuse its new SHA.","work_preview"=>"Preview a composition-preserving crop; do not bypass the lease with standalone tools.","work_apply"=>"Apply this exact inspected preview, or assess with crop_outcome=not_improved if it harms expression.","work_assess"=>"Assess current visible pixels. Triage: crop_candidate=true if useful cropping is possible; after crop use verified crop_outcome.","work_annotate"=>"Submit only the requested outputs. Identity merging is local; omit already successful fields when correcting.",_=>"Continue claiming requested work; terminal results stay in history."}});
    if operation == "work_claim" {
        reply.metadata["next"]["required"] = json!(["owner"]);
    } else {
        reply.metadata["next"]["work_id"] = json!(id);
        if operation == "work_preview" {
            reply.metadata["next"]["required"] = json!([
                "work_id",
                "lease_token",
                "generation",
                "expected_sha256",
                "payload"
            ]);
        } else if matches!(operation, "work_apply" | "work_assess" | "work_annotate") {
            reply.metadata["next"]["write_required"] =
                json!(["request_id", "expected_sha256", "payload"]);
        }
    }
}
fn writable(service: &AgentService) -> Result<(), IngestError> {
    if service.settings.writes {
        Ok(())
    } else {
        Err(error(
            "read_only",
            "Restart with --allow-writes for mutations",
        ))
    }
}

pub fn plan(repo: &SqliteCatalog, input: &Value) -> Result<Value, IngestError> {
    if input.as_object().is_none_or(|o| {
        o.keys().any(|key| {
            ![
                "mode",
                "illustration_minimum",
                "vision_agent",
                "media_ids",
                "collection",
                "collection_id",
                "dataset",
                "outputs",
                "overwrite",
                "destination",
                "text_kind",
                "request_id",
                "expected_plan_sha256",
                "export_layout",
                "include_items",
            ]
            .contains(&key.as_str())
        })
    }) {
        return Err(error(
            "invalid_arguments",
            "Unknown job field; consult job_plan schema and correct misspelled options",
        ));
    }
    if let Some(scope) = dataset_bucket::scope(input)? {
        return dataset_bucket::plan(repo, input, scope);
    }
    let mode = input["mode"].as_str().unwrap_or("curate");
    if !matches!(mode, "curate" | "annotate" | "bucket" | "export") {
        return Err(error("unsupported_mode","Modes: curate, annotate, bucket, export. Download uses the existing ingestion command."));
    }
    if let Some(minimum) = input.get("illustration_minimum") {
        if mode != "curate" || !minimum.as_f64().is_some_and(|v| (0.0..=10.0).contains(&v)) {
            return Err(error(
                "invalid_arguments",
                "illustration_minimum requires curate and a number in 0..10",
            ));
        }
    }
    let vision = input
        .get("vision_agent")
        .map(super::vision::Profile::parse)
        .transpose()?;
    if vision.is_some() && !matches!(mode, "curate" | "annotate") {
        return Err(error(
            "invalid_arguments",
            "vision_agent requires curate or annotate",
        ));
    }
    let (ids, collection_id) = if let Some(media_ids) = input.get("media_ids") {
        if input.get("collection_id").is_some() || input.get("collection").is_some() {
            return Err(error(
                "invalid_scope",
                "Choose media_ids, collection_id or collection",
            ));
        }
        let media_ids = media_ids
            .as_array()
            .ok_or_else(|| error("invalid_scope", "Use distinct positive IDs"))?;
        let ids: BTreeSet<i64> = media_ids.iter().filter_map(Value::as_i64).collect();
        if media_ids.len() != ids.len() || ids.iter().any(|n| *n <= 0) {
            return Err(error("invalid_scope", "Use distinct positive IDs"));
        }
        (ids, None)
    } else {
        let id = input
            .get("collection_id")
            .map(|_| number(input, "collection_id"))
            .transpose()?;
        let tag = input
            .get("collection")
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| error("invalid_arguments", "collection"))
            })
            .transpose()?;
        let (id, _) = super::collection_scope::resolve(repo, id, tag)?
            .ok_or_else(|| error("invalid_scope", "Unknown collection"))?;
        let members = super::collection_scope::members(repo, id, 0, 10001)?;
        (members.into_iter().collect(), Some(id))
    };
    if ids.is_empty() || ids.len() > 10000 {
        return Err(error("invalid_scope", "Select 1..10000 existing media IDs"));
    }
    let outputs = input["outputs"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| vec![json!("caption"), json!("tags"), json!("regions")]);
    if outputs.is_empty()
        || outputs
            .iter()
            .any(|o| !matches!(o.as_str(), Some("caption" | "tags" | "regions")))
    {
        return Err(error("invalid_outputs", "Outputs: caption, tags, regions"));
    }
    let mut items = Vec::new();
    for id in &ids {
        super::recycle::require_active(&repo.connection, *id)?;
        let m = repo
            .media_by_id(*id)?
            .ok_or_else(|| error("media_not_found", "Scope contains missing media"))?;
        items.push(json!({"media_id":id,"sha256":m.sha256,"annotation_revision":annotation_revision(repo,&m)?}));
    }
    if mode == "export"
        && (!input["destination"]
            .as_str()
            .is_some_and(|s| Path::new(s).is_absolute())
            || !matches!(input["text_kind"].as_str(), Some("caption" | "tags")))
    {
        return Err(error(
            "invalid_export",
            "Absolute destination and text_kind caption/tags required",
        ));
    }
    let layout = input["export_layout"].as_str().unwrap_or("flat");
    if !matches!(layout, "flat" | "multi-resolution") {
        return Err(error(
            "invalid_export",
            "export_layout: flat or multi-resolution",
        ));
    }
    let mut result = json!({"mode":mode,"items":items,"outputs":outputs,"overwrite":input["overwrite"].as_bool().unwrap_or(false),"destination":input["destination"],"text_kind":input["text_kind"],"export_layout":layout,"scope_count":ids.len(),"effects":if mode=="bucket"{"read_geometry_only"}else if mode=="export"{"managed_export"}else{"selected_annotations_and_review; crop only after explicit Agent preview/apply"}});
    // Bind preview approval to the actual collection even if two scopes currently
    // contain exactly the same media.
    if let Some(id) = collection_id {
        result["collection_id"] = json!(id);
    }
    if let Some(minimum) = input.get("illustration_minimum") {
        result["illustration_minimum"] = minimum.clone();
    }
    if let Some(profile) = vision {
        result["vision_agent"] = json!(profile);
    }
    Ok(result)
}

fn submit(repo: &mut SqliteCatalog, input: Value) -> Result<ServiceReply, IngestError> {
    submit_existing(repo, input, false)
}

fn submit_existing(
    repo: &mut SqliteCatalog,
    input: Value,
    initialize_board: bool,
) -> Result<ServiceReply, IngestError> {
    let request = text(&input, "request_id")?;
    let mut intent = input.clone();
    intent.as_object_mut().unwrap().remove("request_id");
    let fingerprint = digest(&intent);
    let prior: Option<(i64, String)> = storage(
        repo.connection
            .query_row(
                "SELECT id,fingerprint FROM agent_jobs WHERE request_id=?1",
                [request],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional(),
    )?;
    if let Some((id, fp)) = prior {
        if fp != fingerprint {
            return Err(error(
                "idempotency_conflict",
                "request_id reused with different inputs",
            ));
        }
        return Ok(ServiceReply::success(json!({"job_id":id,"replayed":true})));
    }
    let dataset = dataset_bucket::scope(&input)?;
    if dataset.is_some() && input["expected_plan_sha256"].as_str().is_none() {
        return Err(error(
            "plan_confirmation_required",
            "Inspect and confirm the exact whole-dataset plan before submitting.",
        ));
    }
    let plan = plan(repo, &input)?;
    if input["expected_plan_sha256"]
        .as_str()
        .is_some_and(|expected| expected != digest(&plan))
    {
        return Err(error(
            "plan_changed",
            "Scope or annotation changed after preview; inspect a new job_plan",
        ));
    }
    let mut options = plan.clone();
    options.as_object_mut().unwrap().remove("items");
    // Keep the reviewed desktop snapshot and resulting job under the same
    // reserved writer. The existing CLI/MCP path keeps its transaction mode.
    let tx = storage(rusqlite::Transaction::new_unchecked(
        &repo.connection,
        rusqlite::TransactionBehavior::Immediate,
    ))?;
    if let Some((id, previous)) = storage(
        tx.query_row(
            "SELECT id,fingerprint FROM agent_jobs WHERE request_id=?1",
            [request],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional(),
    )? {
        if previous != fingerprint {
            return Err(error(
                "idempotency_conflict",
                "request_id reused with different plan",
            ));
        }
        return Ok(ServiceReply::success(json!({"job_id":id,"replayed":true})));
    }
    if !collection_scope::matches_snapshot(&tx, &plan, input["collection"].as_str())? {
        return Err(error(
            "plan_changed",
            "Collection changed during submission; inspect a new job_plan",
        ));
    }
    if initialize_board {
        if dataset.is_none()
            && input["expected_plan_sha256"].as_str()
                != Some(digest(&self::plan(repo, &input)?).as_str())
        {
            return Err(error(
                "plan_changed",
                "The inspected selection changed before confirmation.",
            ));
        }
        // A freshly initialized local gallery may not have opened an Agent host
        // yet. Install only the existing board query schema with the actual job.
        storage(tx.execute_batch(super::pipeline::SCHEMA))?;
    }
    storage(tx.execute(
        "INSERT INTO workflow_jobs(kind,metadata) VALUES('agent-curation','{}')",
        [],
    ))?;
    let id = tx.last_insert_rowid();
    let job = WorkflowJob {
        id,
        kind: "agent-curation".into(),
        ids: plan["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|x| x["media_id"].as_i64())
            .collect(),
        state: "running".into(),
        mode: plan["mode"].as_str().unwrap().into(),
        ..Default::default()
    };
    storage(tx.execute(
        "UPDATE workflow_jobs SET metadata=?2 WHERE id=?1",
        params![id, serde_json::to_string(&job).unwrap()],
    ))?;
    storage(tx.execute(
        "INSERT INTO agent_jobs VALUES(?1,?2,?3,?4,?5,'running')",
        params![
            id,
            request,
            fingerprint,
            plan.to_string(),
            options.to_string()
        ],
    ))?;
    if let Some(scope) = dataset {
        dataset_bucket::install_work(
            &tx,
            scope,
            id,
            input["expected_plan_sha256"]
                .as_str()
                .ok_or(IngestError::Integrity)?,
        )?;
    } else {
        for item in plan["items"].as_array().unwrap() {
            super::recycle::require_active(
                &tx,
                item["media_id"].as_i64().ok_or(IngestError::Integrity)?,
            )?;
            storage(tx.execute(
            "INSERT INTO agent_work(job_id,media_id,sha,revision,stage) VALUES(?1,?2,?3,?4,'local')",
            params![id, item["media_id"].as_i64(), item["sha256"].as_str(),item["annotation_revision"].as_str()],
        ))?;
        }
    }
    let progress = JobProgress {
        job_id: id,
        state: TaskState::Running,
        processed: 0,
        total: plan["scope_count"].as_i64().ok_or(IngestError::Integrity)?,
    };
    storage(tx.execute(
        "INSERT INTO audit_log(action,metadata) VALUES('agent_job_event',?1)",
        [json!({"job_id":id,"state":"submitted","progress":progress}).to_string()],
    ))?;
    storage(tx.commit())?;
    let next = if dataset.is_some() {
        json!({"operation":"jobs_tick","job_id":id,"hint":"Advance this local geometry-only job. No worker lease or model call is needed."})
    } else {
        json!({"operation":"work_claim","hint":"Run daemon serve or jobs tick for local preflight; then claim Agent work."})
    };
    Ok(ServiceReply::success(
        json!({"job_id":id,"progress":progress,"plan":options,"snapshot_sha256":digest(&plan),"state":"running","next":next}),
    ))
}

pub fn status(repo: &SqliteCatalog, id: i64) -> Result<Value, IngestError> {
    status_page(repo, id, 0, 64, false, false)
}
fn status_page(
    repo: &SqliteCatalog,
    id: i64,
    after: i64,
    limit: u64,
    include_plan: bool,
    include_usage: bool,
) -> Result<Value, IngestError> {
    // State, aggregate counts and the requested page must describe one snapshot.
    let tx = storage(repo.connection.unchecked_transaction())?;
    let (state, raw): (String, String) = storage(tx.query_row(
        "SELECT state,CASE WHEN ?2 THEN plan ELSE options END FROM agent_jobs WHERE id=?1",
        params![id, include_plan],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ))?;
    let mut plan: Value = serde_json::from_str(&raw).map_err(|_| IngestError::Storage)?;
    if !include_plan {
        plan.as_object_mut()
            .ok_or(IngestError::Storage)?
            .remove("items");
    }
    let mut q = storage(
        tx.prepare("SELECT stage,count(*) FROM agent_work WHERE job_id=?1 GROUP BY stage"),
    )?;
    let counts: serde_json::Map<String, Value> = storage(
        q.query_map([id], |r| {
            Ok((r.get::<_, String>(0)?, json!(r.get::<_, i64>(1)?)))
        })
        .and_then(|r| r.collect()),
    )?;
    let mut q=storage(tx.prepare("SELECT id,media_id,sha,stage,owner,expires,generation,last_error,result FROM agent_work WHERE job_id=?1 AND id>?2 ORDER BY id LIMIT ?3"))?;
    let mut items:Vec<Value>=storage(q.query_map(params![id,after,limit+1],|r|Ok(json!({"work_id":r.get::<_,i64>(0)?,"media_id":r.get::<_,i64>(1)?,"sha256":r.get::<_,String>(2)?,"stage":r.get::<_,String>(3)?,"owner":r.get::<_,Option<String>>(4)?,"expires":r.get::<_,i64>(5)?,"generation":r.get::<_,i64>(6)?,"error":r.get::<_,Option<String>>(7)?,"result":r.get::<_,Option<String>>(8)?.and_then(|s|serde_json::from_str::<Value>(&s).ok())}))).and_then(|r|r.collect()))?;
    let more = items.len() > limit as usize;
    items.truncate(limit as usize);
    let questions = super::monitor::pending_reviews(&tx, id)?;
    for item in &mut items {
        if let Some(reason) = item["media_id"]
            .as_u64()
            .and_then(|v| questions.get(&(v as usize)))
        {
            item["pending_review_reason"] = json!(reason);
        }
    }
    let next = if more {
        items.last().and_then(|i| i["work_id"].as_i64())
    } else {
        None
    };
    let mut progress = JobProgress {
        job_id: id,
        state: TaskState::from_stored(&state),
        processed: 0,
        total: 0,
    };
    for (stage, n) in &counts {
        let n = n.as_i64().ok_or(IngestError::Storage)?;
        progress.total += n;
        if matches!(
            stage.as_str(),
            "completed" | "review" | "deferred" | "failed" | "recovery_required" | "cancelled"
        ) {
            progress.processed += n;
        }
    }
    let mut result = json!({"job_id":id,"state":state,"progress":progress,"handoff":if human_turn(&tx,id)? {"human"} else {"agent"},"plan":plan,"counts":counts,"items":items,"next_after_id":next});
    result["pending_review_count"] = json!(questions.len());
    result["standby"] = json!(super::standby::state(&tx, id)?);
    if let Some(human) = handoff::target(&tx, id)? {
        result["handoff_pending"] = json!(if human { "human" } else { "agent" });
    }
    if include_usage {
        result["host_usage"] = super::vision::usage(&tx, id)?;
    }
    Ok(result)
}
fn finish(repo: &mut SqliteCatalog, id: i64) -> Result<(), IngestError> {
    let tx = storage(
        repo.connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
    )?;
    update_progress(&tx, id, None)?;
    storage(tx.commit())
}

/// Delete owned receipts with the work rows and reconcile both job snapshots
/// in the same transaction as media deletion. Keep the immutable input plan.
pub(crate) fn remove_media_work(
    tx: &rusqlite::Transaction<'_>,
    media_id: i64,
) -> Result<(), IngestError> {
    let jobs: Vec<i64> = {
        let mut query =
            storage(tx.prepare("SELECT DISTINCT job_id FROM agent_work WHERE media_id=?1"))?;
        storage(
            query
                .query_map([media_id], |row| row.get(0))
                .and_then(|rows| rows.collect()),
        )?
    };
    storage(tx.execute(
        "DELETE FROM agent_receipts WHERE work_id IN (SELECT id FROM agent_work WHERE media_id=?1)",
        [media_id],
    ))?;
    storage(tx.execute("DELETE FROM agent_work WHERE media_id=?1", [media_id]))?;
    for job in jobs {
        update_progress(tx, job, None)?;
    }
    Ok(())
}

/// Withdraw only idle visual work on the rejected image. Revoking an old
/// generation must never interrupt a writer, another human or an export.
pub(super) fn defer_rejected(
    tx: &rusqlite::Transaction<'_>,
    media: i64,
) -> Result<(), IngestError> {
    let mut q = storage(tx.prepare(
        "UPDATE agent_work SET stage='deferred',lease=NULL,owner=NULL,expires=0,
             generation=generation+1,viewed=NULL,preview=NULL,last_error='desktop_rejected'
         WHERE media_id=?1 AND busy=0 AND stage IN ('local','triage','crop','final','annotation')
           AND job_id IN (SELECT id FROM agent_jobs WHERE state IN ('running','paused')
              AND json_extract(options,'$.mode') IN ('curate','annotate'))
           AND NOT EXISTS(SELECT 1 FROM agent_handoffs h
                          WHERE h.job_id=agent_work.job_id AND h.human=1)
         RETURNING job_id",
    ))?;
    let ids = storage(q.query_map([media], |r| r.get(0)))?;
    let jobs: BTreeSet<i64> = storage(ids.collect())?;
    drop(q);
    for job in jobs {
        update_progress(tx, job, Some("desktop_rejected"))?;
    }
    Ok(())
}

fn update_progress(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    action: Option<&str>,
) -> Result<JobProgress, IngestError> {
    let (current,total,finished,failed):(String,i64,i64,i64)=storage(tx.query_row("SELECT j.state,count(w.id),coalesce(sum(w.stage IN ('completed','review','deferred','failed','recovery_required','cancelled')),0),coalesce(sum(w.stage IN ('failed','recovery_required')),0) FROM agent_jobs j LEFT JOIN agent_work w ON w.job_id=j.id WHERE j.id=?1 GROUP BY j.id",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))))?;
    let terminal = total == finished;
    let stopped = matches!(current.as_str(), "paused" | "cancelled");
    let state = if total == 0 {
        if matches!(current.as_str(), "completed" | "failed" | "cancelled") {
            &current
        } else {
            "cancelled"
        }
    } else if terminal && !stopped {
        if failed > 0 {
            "failed"
        } else {
            "completed"
        }
    } else {
        &current
    };
    storage(tx.execute(
        "UPDATE agent_jobs SET state=?2 WHERE id=?1",
        params![id, state],
    ))?;
    let dismissed = (terminal && !stopped) || state == "cancelled";
    handoff::settle(tx, id)?;
    storage(tx.execute("UPDATE workflow_jobs SET metadata=json_set(metadata,'$.cursor',?2,'$.state',?3,'$.dismissed',json(?4)) WHERE id=?1",params![id,finished,state,if dismissed{"true"}else{"false"}]))?;
    if terminal
        && !storage(tx.query_row(
            "SELECT json_type(options,'$.dataset') IS NOT NULL FROM agent_jobs WHERE id=?1",
            [id],
            |r| r.get::<_, bool>(0),
        ))?
    {
        storage(tx.execute("UPDATE workflow_jobs SET metadata=json_set(metadata,'$.accepted',json((SELECT json_group_array(media_id) FROM agent_work WHERE job_id=?1 AND stage='completed')),'$.recovery',json((SELECT json_group_array(media_id) FROM agent_work WHERE job_id=?1 AND stage IN ('failed','recovery_required')))) WHERE id=?1",[id]))?;
    }
    let progress = JobProgress {
        job_id: id,
        state: TaskState::from_stored(state),
        processed: finished,
        total,
    };
    let mut event = json!({"job_id":id,"terminal":terminal,"progress":progress});
    if let Some(action) = action {
        event["action"] = json!(action);
    }
    storage(tx.execute(
        "INSERT INTO audit_log(action,metadata) VALUES('agent_job_event',?1)",
        [event.to_string()],
    ))?;
    Ok(progress)
}

pub(super) fn human_turn(repo: &rusqlite::Connection, job: i64) -> Result<bool, IngestError> {
    let exists: bool = storage(repo.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='agent_handoffs')",
        [],
        |row| row.get(0),
    ))?;
    if !exists {
        return Ok(false);
    }
    storage(repo.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_handoffs WHERE job_id=?1 AND human=1)",
        [job],
        |row| row.get(0),
    ))
}

pub fn control_id(repo: &mut SqliteCatalog, action: &str, id: i64) -> Result<Value, IngestError> {
    control(repo, action, &json!({"job_id":id}))
}

pub fn managed_download(repo: &SqliteCatalog, id: i64) -> bool {
    super::downloads::managed(repo, id).unwrap_or(false)
}
pub fn control_download(
    repo: &mut SqliteCatalog,
    id: i64,
    action: &str,
) -> Result<Value, IngestError> {
    super::downloads::control(repo, id, action)
}

pub fn control(
    repo: &mut SqliteCatalog,
    action: &str,
    input: &Value,
) -> Result<Value, IngestError> {
    let id = number(input, "job_id")?;
    let tx = storage(
        repo.connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
    )?;
    let current: String = storage(tx.query_row(
        "SELECT state FROM agent_jobs WHERE id=?1",
        [id],
        |r| r.get(0),
    ))?;
    let control: JobAction = serde_json::from_value(json!(action))
        .map_err(|_| error("invalid_action", "pause, resume, cancel or retry"))?;
    let finish = input["finish_inflight"] == true;
    if finish && action != "handoff_human" {
        return Err(error(
            "invalid_arguments",
            "finish_inflight requires an explicit human handoff",
        ));
    }
    if matches!(control, JobAction::Resume | JobAction::Retry) {
        let raw: Option<String> = storage(tx.query_row(
            "SELECT json_extract(options,'$.dataset') FROM agent_jobs WHERE id=?1",
            [id],
            |row| row.get(0),
        ))?;
        if let Some(raw) = raw {
            let scope = serde_json::from_str(&raw).map_err(|_| IngestError::Integrity)?;
            if !dataset_bucket::is_current(&tx, scope)? {
                return Err(error(dataset_bucket::CHANGED, "Dataset revision changed. Inspect a new job; the original authorization is not reopened."));
            }
        }
    }
    let state = TaskState::from_stored(&current)
        .job_transition(&control)
        .ok_or_else(|| {
            error(
                "invalid_transition",
                "Job state does not permit this control action",
            )
        })?;
    match control {
        JobAction::HandoffHuman | JobAction::HandoffAgent => {
            if current != "running" {
                return Err(error(
                    "invalid_transition",
                    "Only an active curation job can be handed off",
                ));
            }
            let mode: String = storage(tx.query_row(
                "SELECT json_extract(options,'$.mode') FROM agent_jobs WHERE id=?1",
                [id],
                |row| row.get(0),
            ))?;
            if mode != "curate" {
                return Err(error(
                    "wrong_mode",
                    "Handoff currently supports curation jobs only",
                ));
            }
            handoff::request(&tx, id, action == "handoff_human", finish)?;
            super::standby::interrupt(&tx, id, true)?;
        }

        JobAction::Pause | JobAction::Cancel => {
            super::standby::interrupt(&tx, id, action == "cancel")?;
            // Seal only unfinished work. Never erase existing receipts, review
            // decisions, or unconfirmed writes while cancelling the rest.
            storage(tx.execute("UPDATE agent_work SET lease=NULL,owner=NULL,expires=0,generation=generation+1,stage=CASE WHEN ?2 THEN 'cancelled' ELSE stage END WHERE job_id=?1 AND busy=0 AND stage IN ('local','triage','crop','final','annotation')",params![id,action=="cancel"]))?;
        }
        JobAction::Resume => {}
        JobAction::Retry => {
            let ambiguous: i64 = storage(tx.query_row(
                "SELECT count(*) FROM agent_work WHERE job_id=?1 AND stage='recovery_required'",
                [id],
                |r| r.get(0),
            ))?;
            if ambiguous > 0 {
                return Err(error(
                    "recovery_required",
                    "Ambiguous writes require reconciliation, not blind replay",
                ));
            }
            storage(tx.execute("UPDATE agent_work SET stage='local',last_error=NULL,lease=NULL,owner=NULL,viewed=NULL,preview=NULL,generation=generation+1 WHERE job_id=?1 AND stage='failed' AND busy=0",[id]))?;
        }
    }
    storage(tx.execute(
        "UPDATE agent_jobs SET state=?2 WHERE id=?1",
        params![id, state],
    ))?;
    let progress = update_progress(&tx, id, Some(action))?;
    let mut result = json!({"job_id":id,"action":action,"progress":progress});
    if let Some(human) = handoff::target(&tx, id)? {
        result["handoff_pending"] = json!(if human { "human" } else { "agent" });
    }
    storage(tx.commit())?;
    Ok(result)
}

const SCOPE_CHANGED: &str = "collection_scope_changed";
fn scope_changed() -> IngestError {
    error(
        SCOPE_CHANGED,
        "Collection membership changed; review the current scope and submit a new plan",
    )
}

// A stale work item must not block other jobs for its media. Keep the
// outcome visible and retryable, but retire its credential and preview.
fn retire_scope(
    tx: &rusqlite::Transaction<'_>,
    job: i64,
    work: i64,
    batch: bool,
) -> Result<usize, IngestError> {
    // Keep single-item retirement a primary-key lookup, including in a sweep.
    let scope = if batch {
        "(id=?2 OR stage='local')"
    } else {
        "id=?2"
    };
    storage(tx.execute(
        &format!(
            "UPDATE agent_work SET stage='failed',last_error=?3,lease=NULL,owner=NULL,
         expires=0,generation=generation+1,viewed=NULL,preview=NULL
         WHERE job_id=?1 AND busy=0 AND {scope}"
        ),
        params![job, work, SCOPE_CHANGED],
    ))
}

// Only sweep live, idle leases. An owner can disconnect before seeing that its
// media left the collection. Such a lease otherwise consumes a concurrency slot
// and the unique media lock, even for another job. Never fence a busy writer
// solely on membership change: its outcome must be reconciled first.
fn retire_revoked_leases(tx: &rusqlite::Transaction<'_>) -> Result<BTreeSet<i64>, IngestError> {
    let mut q = storage(tx.prepare(
        "SELECT w.job_id,w.id FROM agent_work w INDEXED BY agent_expiry
         JOIN agent_jobs j ON j.id=w.job_id
         WHERE w.lease IS NOT NULL AND w.busy=0 AND j.state='running'
           AND CASE WHEN json_valid(j.options) THEN
             json_type(j.options,'$.collection_id')='integer'
             AND json_extract(j.options,'$.collection_id')>0
             AND NOT EXISTS(SELECT 1 FROM collection_media cm
               WHERE cm.collection_id=json_extract(j.options,'$.collection_id')
                 AND cm.media_id=w.media_id)
           END",
    ))?;
    let revoked: Vec<(i64, i64)> = storage(
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .and_then(|rows| rows.collect()),
    )?;
    drop(q);
    let mut retired = BTreeSet::new();
    for (job, work) in revoked {
        retire_scope(tx, job, work, false)?;
        retired.insert(job);
    }
    Ok(retired)
}

// Publish the interruption and progress atomically, once per affected job.
// A subsequent empty poll must not rewrite the entire recovery history.
fn recover_expired_writes(
    tx: &rusqlite::Transaction<'_>,
    at: i64,
    target: i64,
) -> Result<(), IngestError> {
    let mut q = storage(tx.prepare(
        "UPDATE agent_work SET stage='recovery_required',lease=NULL,owner=NULL,busy=0,
         last_error='Ambiguous interrupted write: inspect current artifacts before retry'
         WHERE busy=1 AND expires<=?1 AND (?2=0 OR job_id=?2) RETURNING job_id",
    ))?;
    let jobs: BTreeSet<i64> = storage(
        q.query_map(params![at, target], |r| r.get(0))
            .and_then(|rows| rows.collect()),
    )?;
    drop(q);
    for job in jobs {
        update_progress(tx, job, None)?;
    }
    Ok(())
}

fn claim(repo: &mut SqliteCatalog, input: &Value) -> Result<ServiceReply, IngestError> {
    claim_for(repo, input, false)
}

pub(super) fn claim_query(job: i64) -> String {
    let scope = if job == 0 { "?1=0" } else { "w.job_id=?1" };
    // Count only live leases, under the same IMMEDIATE transaction as assignment.
    // Filter saturated jobs before LIMIT so an unscoped claim can still advance
    // another job. Unconfigured legacy jobs and human handoffs retain v3 behavior.
    // Without these partial indexes SQLite can prefer scanning ALL historical
    // rows to avoid a sort, even when only one lease is live. Submission
    // appends each job's work in a single transaction, so (job,id) is FIFO.
    format!("WITH occupied AS MATERIALIZED (
         SELECT job_id,count(*) AS leases FROM agent_work INDEXED BY agent_expiry
         WHERE lease IS NOT NULL AND (?1=0 OR job_id=?1) GROUP BY job_id
         )
         SELECT w.id,w.job_id,w.media_id,j.options,coalesce(o.leases,0)
         FROM agent_work w INDEXED BY agent_claimable JOIN agent_jobs j ON j.id=w.job_id
         LEFT JOIN occupied o ON o.job_id=w.job_id
         WHERE j.state='running' AND w.stage IN ('triage','crop','final','annotation')
         AND (NOT ?3 OR w.stage IN ('triage','final'))
         AND coalesce((SELECT human FROM agent_handoffs WHERE job_id=w.job_id),0)=?3
         AND NOT EXISTS(SELECT 1 FROM agent_handoff_wait WHERE job_id=w.job_id)
         AND (?3 OR NOT EXISTS(SELECT 1 FROM agent_standby s WHERE s.job_id=w.job_id
             AND s.phase NOT IN ('agent','waiting') AND (s.phase<>'cooperate' OR w.stage='annotation')))
         AND (?3 OR NOT EXISTS(SELECT 1 FROM agent_vision_attempts a
            JOIN agent_provider_receipts p ON p.request_id=a.request_id
            WHERE a.job_id=w.job_id AND a.work_id=w.id AND a.stage=w.stage
            AND (p.status IN ('pending','sent','lost','retrieving','checking','invalid','stale','stopped') OR (p.status='retry' AND p.due>unixepoch()))))
         AND w.lease IS NULL AND {scope}
         AND NOT EXISTS(SELECT 1 FROM desktop_edit_guard g WHERE g.media_id=w.media_id AND g.expires>unixepoch())
         AND (?3 OR o.leases IS NULL OR o.leases < coalesce(json_extract(j.options,'$.vision_agent.max_in_flight'),2147483647))
         AND NOT EXISTS(SELECT 1 FROM agent_work active WHERE active.media_id=w.media_id AND active.lease IS NOT NULL)
         ORDER BY w.job_id,w.id LIMIT ?2")
}

pub(super) fn claim_for(
    repo: &mut SqliteCatalog,
    input: &Value,
    human: bool,
) -> Result<ServiceReply, IngestError> {
    let owner = text(input, "owner")?;
    if owner == super::standby::OWNER {
        return Err(error("reserved_owner", "Reserved internal executor"));
    }
    // Never widen a malformed targeted CLI/legacy request to the whole queue.
    // Typed optional fields are serialized as null when omitted.
    let job = if input["job_id"].is_null() {
        0
    } else {
        number(input, "job_id")?
    };
    let limit = input["limit"].as_u64().unwrap_or(4).clamp(1, 16);
    let ttl = input["ttl_seconds"].as_i64().unwrap_or(600).clamp(30, 1800);
    let tx = storage(
        repo.connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
    )?;
    let request = if input["request_id"].is_null() {
        None
    } else {
        Some(text(input, "request_id")?)
    };
    let fingerprint = digest(&json!([owner, job, limit, ttl]));
    if let Some(request) = request {
        let receipt: Option<(String, String)> = storage(
            tx.query_row(
                "SELECT fingerprint,response FROM agent_claims WHERE request_id=?1",
                [request],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional(),
        )?;
        if let Some((previous, response)) = receipt {
            if previous != fingerprint {
                return Err(error(
                    "idempotency_conflict",
                    "Claim request_id reused with a different owner, scope or lease policy",
                ));
            }
            let mut value: Value =
                serde_json::from_str(&response).map_err(|_| IngestError::Storage)?;
            // A persisted receipt is not a new grant. Do not replay a
            // credential after the task left its approved collection.
            for item in value["items"].as_array().ok_or(IngestError::Storage)? {
                let raw: String = storage(
                    tx.query_row(
                        "SELECT j.options FROM agent_work w JOIN agent_jobs j ON j.id=w.job_id
                     WHERE w.id=?1 AND w.media_id=?2 AND w.job_id=?3 AND w.lease=?4
                       AND w.generation=?5 AND w.expires>?6 AND j.state='running'",
                        params![
                            number(item, "work_id")?,
                            number(item, "media_id")?,
                            number(item, "job_id")?,
                            text(item, "lease_token")?,
                            number(item, "generation")?,
                            now()
                        ],
                        |r| r.get(0),
                    )
                    .optional(),
                )?
                .ok_or_else(|| error("lease_lost", "Claim receipt is no longer active"))?;
                let options = serde_json::from_str(&raw).map_err(|_| IngestError::Storage)?;
                if !collection_scope::still_member(&tx, &options, number(item, "media_id")?)? {
                    let job = number(item, "job_id")?;
                    if retire_scope(&tx, job, number(item, "work_id")?, false)? != 0 {
                        update_progress(&tx, job, Some(SCOPE_CHANGED))?;
                        storage(tx.commit())?;
                    }
                    return Err(scope_changed());
                }
            }
            value["replayed"] = json!(true);
            return Ok(ServiceReply::success(value));
        }
    }
    let at = now();
    recover_expired_writes(&tx, at, 0)?;
    super::standby::expired(&tx, 0)?;
    storage(tx.execute("UPDATE agent_work SET lease=NULL,owner=NULL,viewed=NULL,preview=NULL WHERE lease IS NOT NULL AND busy=0 AND expires<=?1",[at]))?;
    // Older releases could stop between recording recovery_required and
    // finishing a job. Reconcile only stranded terminal jobs, never settled
    // recovery history (or live jobs that still have more work).
    let mut q = storage(tx.prepare(
        "SELECT DISTINCT r.job_id FROM agent_work r INDEXED BY agent_recovery
         JOIN agent_jobs j ON j.id=r.job_id
         WHERE r.stage='recovery_required' AND j.state='running'
           AND NOT EXISTS(SELECT 1 FROM agent_work w WHERE w.job_id=r.job_id
             AND w.stage NOT IN ('completed','review','deferred','failed','recovery_required','cancelled'))",
    ))?;
    let stranded: Vec<i64> = storage(q.query_map([], |r| r.get(0)).and_then(|r| r.collect()))?;
    drop(q);
    for id in stranded {
        update_progress(&tx, id, None)?;
    }
    let mut retired = retire_revoked_leases(&tx)?;
    handoff::settle_ready(&tx, job)?;
    let sql = claim_query(job);
    let mut q = storage(tx.prepare(&sql))?;
    let candidates: Vec<(i64, i64, i64, String, u64)> = storage(
        q.query_map(params![job, limit, human], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .and_then(|r| r.collect()),
    )?;
    drop(q);
    let mut items = Vec::new();
    let mut assigned = std::collections::BTreeMap::new();
    for (id, job_id, media, raw, active) in candidates {
        let options: Value = serde_json::from_str(&raw).map_err(|_| IngestError::Storage)?;
        let leases = assigned.entry(job_id).or_insert(active);
        if !human
            && options["vision_agent"]["max_in_flight"]
                .as_u64()
                .is_some_and(|max| *leases >= max)
        {
            continue;
        }
        if !collection_scope::still_member(&tx, &options, media)? {
            retire_scope(&tx, job_id, id, false)?;
            retired.insert(job_id);
            continue;
        }
        let changed=tx.execute("UPDATE agent_work SET lease=lower(hex(randomblob(32))),owner=?2,expires=?3,generation=generation+1,viewed=NULL,preview=NULL WHERE id=?1 AND lease IS NULL",params![id,owner,at+ttl]);
        match changed {
            Ok(1) => {}
            Ok(_) => continue,
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                continue
            }
            Err(_) => return Err(IngestError::Storage),
        }
        let item=storage(tx.query_row("SELECT job_id,media_id,sha,stage,lease,generation,expires FROM agent_work WHERE id=?1",[id],|r|Ok(json!({"work_id":id,"job_id":r.get::<_,i64>(0)?,"media_id":r.get::<_,i64>(1)?,"expected_sha256":r.get::<_,String>(2)?,"stage":r.get::<_,String>(3)?,"lease_token":r.get::<_,String>(4)?,"generation":r.get::<_,i64>(5)?,"expires":r.get::<_,i64>(6)?}))))?;
        *leases += 1;
        if !human {
            super::standby::resumed(&tx, job_id)?;
        }
        items.push(item);
    }
    for &job in &retired {
        update_progress(&tx, job, Some(SCOPE_CHANGED))?;
    }
    // A targeted claim must not expose unrelated jobs recovered by the sweep.
    retired.retain(|&id| job == 0 || id == job);
    let next = if items.is_empty() {
        if input["job_id"].as_i64().is_some() {
            "job_status"
        } else {
            "jobs_list"
        }
    } else {
        "work_view"
    };
    let mut response = json!({"items":items,"next":{"operation":next,"job_id":input["job_id"],"hint":if next=="work_view"{"Load the full current image for each leased item before deciding."}else{"No claimable work. Check preflight, completion, pause and existing leases; run jobs_tick only when local preflight is pending. Do not busy-poll. A cached empty claim needs a new request_id after readiness changes."}}});
    if !retired.is_empty() {
        // Keep the scan bounded to one batch. More eligible work may follow
        // the invalidated items even if this page has no leases.
        response["scope_changed_jobs"] = json!(retired);
        if items.is_empty() {
            response["next"]["hint"] = json!(
                "Scope changed. Inspect job status and use a new request_id if more work is ready."
            );
        }
    }
    if let Some(request) = request {
        response["claim_request_id"] = json!(request);
        response["replayed"] = json!(false);
        storage(tx.execute(
            "INSERT INTO agent_claims VALUES(?1,?2,?3)",
            params![request, fingerprint, response.to_string()],
        ))?;
    }
    storage(tx.commit())?;
    Ok(ServiceReply::success(response))
}

/// Check membership and retire stale leases under the same SQLite write
/// reservation as the following state change. Never hold it while decoding.
fn scoped_tx<'a>(
    repo: &'a mut SqliteCatalog,
    plan: &Value,
    media: i64,
    work: i64,
    token: &str,
    generation: i64,
) -> Result<rusqlite::Transaction<'a>, IngestError> {
    let tx = storage(
        repo.connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
    )?;
    let job = storage(
        tx.query_row(
            "SELECT w.job_id FROM agent_work w JOIN agent_jobs j ON j.id=w.job_id
         WHERE w.id=?1 AND w.lease=?2 AND w.generation=?3 AND w.busy=0
           AND w.media_id=?4 AND w.expires>?5 AND j.state='running'",
            params![work, token, generation, media, now()],
            |r| r.get::<_, i64>(0),
        )
        .optional(),
    )?
    .ok_or_else(|| error("lease_lost", "Ownership changed during operation"))?;
    if !collection_scope::still_member(&tx, plan, media)? {
        retire_scope(&tx, job, work, false)?;
        update_progress(&tx, job, Some(SCOPE_CHANGED))?;
        storage(tx.commit())?;
        return Err(scope_changed());
    }
    Ok(tx)
}

type WorkRecord = (
    i64,
    i64,
    String,
    String,
    Option<String>,
    i64,
    i64,
    i64,
    Option<String>,
    Option<String>,
    String,
    String,
    String,
);

fn work(
    service: &AgentService,
    repo: &mut SqliteCatalog,
    action: &str,
    input: Value,
) -> Result<ServiceReply, IngestError> {
    let id = number(&input, "work_id")?;
    let token = text(&input, "lease_token")?;
    let generation = number(&input, "generation")?;
    let at = now();
    let row:WorkRecord=storage(repo.connection.query_row("SELECT w.job_id,w.media_id,w.sha,w.stage,w.lease,w.generation,w.expires,w.busy,w.viewed,w.preview,j.options,j.state,w.revision FROM agent_work w JOIN agent_jobs j ON j.id=w.job_id WHERE w.id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?,r.get(10)?,r.get(11)?,r.get(12)?))))?;
    let (
        job_id,
        media_id,
        sha,
        stage,
        lease,
        gen,
        expires,
        busy,
        viewed,
        preview,
        plan_raw,
        job_state,
        work_revision,
    ) = row;
    let request = input["request_id"].as_str();
    let proof = digest(&json!([token, generation]));
    let fingerprint = digest(
        &json!({"action":action,"payload":input["payload"],"expected_sha256":input["expected_sha256"]}),
    );
    if let Some(request) = request {
        if let Some((fp,response,state,receipt_proof))=storage(repo.connection.query_row("SELECT fingerprint,response,state,lease_proof FROM agent_receipts WHERE work_id=?1 AND request_id=?2",params![id,request],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?))).optional())?{
            if proof!=receipt_proof{return Err(error("lease_lost","Receipt belongs to another lease"));}
            if fp!=fingerprint{return Err(error("idempotency_conflict","Use a new request_id for a correction"));}
            if state=="complete"{let metadata:Value=serde_json::from_str(&response.unwrap()).map_err(|_|IngestError::Storage)?;let is_error=metadata["status"]=="error"||metadata.get("error").is_some();return Ok(ServiceReply{metadata,is_error,image:None,vision_tag_vocabulary:None});}
            if state=="intent"{return Err(error("recovery_required","Previous write outcome is ambiguous; never blindly replay"));}
        }
    }
    if lease.as_deref() != Some(token)
        || gen != generation
        || expires <= at
        || busy != 0
        || job_state != "running"
        || !handoff::allows_work(&repo.connection, job_id, id, generation, action, request)?
    {
        return Err(error(
            "lease_lost",
            "Lease expired, fenced, busy or job paused/cancelled",
        ));
    }
    let plan: Value = serde_json::from_str(&plan_raw).map_err(|_| IngestError::Storage)?;
    if action == "heartbeat" {
        let tx = scoped_tx(repo, &plan, media_id, id, token, generation)?;
        let changed=storage(tx.execute("UPDATE agent_work SET expires=?5 WHERE id=?1 AND lease=?2 AND generation=?3 AND expires>?4 AND EXISTS(SELECT 1 FROM agent_jobs WHERE id=job_id AND state='running')",params![id,token,generation,now(),now()+600]))?;
        if changed != 1 {
            return Err(error("lease_lost", "Ownership changed before heartbeat"));
        }
        storage(tx.commit())?;
        return Ok(ServiceReply::success(json!({"expires":at+600})));
    }
    if action == "release" {
        let changed=storage(repo.connection.execute("UPDATE agent_work SET lease=NULL,owner=NULL,viewed=NULL,preview=NULL WHERE id=?1 AND lease=?2 AND generation=?3 AND expires>?4 AND EXISTS(SELECT 1 FROM agent_jobs WHERE id=job_id AND state='running')",params![id,token,generation,now()]))?;
        if changed != 1 {
            return Err(error("lease_lost", "Ownership changed before release"));
        }
        return Ok(ServiceReply::success(json!({"released":true})));
    }
    if plan.get("collection_id").is_some() {
        // Release a revoked lease before doing any work. The next write or
        // pixel delivery checks again after potentially slow decoding.
        storage(scoped_tx(repo, &plan, media_id, id, token, generation)?.commit())?;
    }
    let media = repo
        .media_by_id(media_id)?
        .ok_or(IngestError::InvalidMedia)?;
    if media.sha256 != sha {
        return Err(error(
            "revision_conflict",
            "Image changed; retry only after reviewing current image",
        ));
    }
    if matches!(action, "preview" | "apply" | "assess" | "annotate") {
        repo.require_unedited(media_id)?;
    }
    let settings = Settings {
        project_root: service.settings.project_root.clone(),
        library_root: service.settings.library_root.clone(),
        writes: true,
        permit: Some((id, token.to_owned(), generation)),
        seen: Default::default(),
        previews: Default::default(),
        preview_cache: service.settings.preview_cache.clone(),
    };
    if viewed.as_deref() == Some(&sha) {
        settings.seen.lock().unwrap().insert(sha.clone());
    }
    let profile = plan
        .get("vision_agent")
        .map(super::vision::Profile::parse)
        .transpose()?
        .unwrap_or_default();
    let context = super::vision::Context {
        profile: &profile,
        plan: &plan,
        stage: &stage,
        media: &media,
        revision: &work_revision,
    };
    let mut payload = input["payload"].clone();
    if !payload.is_object() {
        payload = json!({});
    }
    payload["media_id"] = json!(media_id);
    payload["expected_sha256"] = json!(sha);
    if action == "view" {
        payload.as_object_mut().unwrap().remove("expected_sha256");
        let args: ViewArgs = serde_json::from_value(payload.clone()).map_err(|_| {
            error(
                "invalid_arguments",
                "view payload: original and optional bbox only",
            )
        })?;
        let full = !args.original && args.bbox_1000_xyxy.is_none();
        let mut result = tools::view(repo, &settings, args)?;
        if full {
            result.metadata["vision_context"] = context.view();
            if media.edit.as_ref().is_some_and(|e| e.protect_framing()) {
                result.metadata["preserve_manual_crop"] = json!(true);
                result.metadata["crop_instruction"] = json!("Preserve this framing. Set crop_candidate=false and inspect the current image.");
            }
        }
        if stage == "triage" && plan["illustration_minimum"].is_number() {
            let score: Option<f64> = storage(repo.connection.query_row(
                "SELECT json_extract(i.result,'$.score') FROM agent_pipeline_items i JOIN agent_pipelines p ON p.download_id=i.run WHERE p.job_id=?1 AND i.media=?2 AND i.sha=?3",
                params![job_id,media_id,sha], |r| r.get(0),
            ).optional())?.flatten();
            result.metadata["illustration_filter"] = json!({
                "screened_score":score,
                "minimum": plan["illustration_minimum"],
                "exclusions": RULES.iter().map(|(key, _, description)| (key.to_string(), json!(description))).collect::<serde_json::Map<String,Value>>(),
                "instructions": "Before crop or annotation inspect the image. Submit screening=pass, uncertain or an exclusion key, plus aesthetic (0..10). For excluded, uncertain or low scores use work_assess with decision=defer, no crop or annotation. Human animal ears, school themes, lettering and removable edge marks alone are allowed."
            });
        }
        let tx = scoped_tx(repo, &plan, media_id, id, token, generation)?;
        if full {
            let changed=storage(tx.execute("UPDATE agent_work SET viewed=?5,expires=?6 WHERE id=?1 AND lease=?2 AND generation=?3 AND expires>?4 AND EXISTS(SELECT 1 FROM agent_jobs WHERE id=job_id AND state='running')",params![id,token,generation,now(),sha,now()+600]))?;
            if changed != 1 {
                return Err(error(
                    "lease_lost",
                    "Ownership changed while image was being delivered",
                ));
            }
            super::standby::resumed(&tx, job_id)?;
        }
        storage(tx.commit())?;
        route(
            &mut result,
            id,
            &stage,
            match stage.as_str() {
                "triage" | "final" => "work_assess",
                "crop" => "work_preview",
                _ => "work_annotate",
            },
        );
        return Ok(result);
    }
    if viewed.as_deref() != Some(&sha) {
        return Err(error(
            "inspection_required",
            "Use work view on the full current image first",
        ));
    }
    if input["expected_sha256"].as_str() != Some(&sha) {
        return Err(error(
            "revision_conflict",
            "Submit the inspected expected_sha256",
        ));
    }
    let pair = crop_pair::Pair::read(preview.as_deref(), media_id, &sha)?;
    if action == "preview" {
        if stage != "crop" {
            return Err(error(
                "wrong_stage",
                "Crop previews require a crop candidate",
            ));
        }
        let composition = super::control_params::CropComposition::take(&mut payload)?;
        payload["apply"] = json!(false);
        let args: CropArgs = serde_json::from_value(payload.clone()).map_err(|_| {
            error(
                "invalid_arguments",
                "crop payload requires bbox, reason and model",
            )
        })?;
        let mut result = tools::crop(repo, &settings, args)?;
        let candidates = crop_pair::Pair::record(
            pair,
            payload,
            &mut result.metadata,
            composition,
            media.dimensions(),
        )?;
        let encoded = storage(serde_json::to_string(&candidates))?;
        let tx = scoped_tx(repo, &plan, media_id, id, token, generation)?;
        // Reject a late preview if another request replaced a receipt or moved
        // past this stage during native decoding, even on the very same lease.
        let changed = storage(tx.execute(
            "UPDATE agent_work SET preview=?5,expires=?6
             WHERE id=?1 AND lease=?2 AND generation=?3 AND expires>?4
             AND stage='crop' AND sha=?7 AND viewed=?7 AND preview IS ?8",
            params![
                id,
                token,
                generation,
                now(),
                encoded,
                now() + 600,
                sha,
                preview
            ],
        ))?;
        if changed != 1 {
            return Err(error("lease_lost", "Ownership changed during preview"));
        }
        storage(tx.commit())?;
        route(&mut result, id, &stage, "work_apply");
        return Ok(result);
    }
    let allowed = match action {
        "apply" => stage == "crop",
        "assess" => matches!(stage.as_str(), "triage" | "crop" | "final"),
        "annotate" => stage == "annotation",
        _ => false,
    };
    if !allowed {
        return Err(error(
            "wrong_stage",
            "Operation not allowed by the server-owned task stage",
        ));
    }
    let usage = context.take_usage(&mut payload)?;
    let request = text(&input, "request_id")?;
    let tx = scoped_tx(repo, &plan, media_id, id, token, generation)?;
    if !handoff::allows_work(&tx, job_id, id, generation, action, Some(request))? {
        return Err(error("lease_lost", "Handoff started before commit"));
    }
    let claimed = storage(tx.execute(
        "UPDATE agent_work SET busy=1,expires=?4
         WHERE id=?1 AND lease=?2 AND generation=?3 AND busy=0 AND expires>?5
         AND stage=?6 AND sha=?7 AND viewed=?7 AND preview IS ?8",
        params![id, token, generation, at + 300, at, stage, sha, preview],
    ))?;
    if claimed != 1 {
        return Err(error("lease_lost", "Ownership changed before commit"));
    }
    storage(tx.execute(
        "INSERT INTO agent_receipts VALUES(?1,?2,?3,NULL,'intent',?4)",
        params![id, request, fingerprint, proof],
    ))?;
    let human = human_turn(&tx, job_id)?;
    super::standby::resumed(&tx, job_id)?;
    let actor: String = storage(tx.query_row(
        "SELECT coalesce(owner,'Agent') FROM agent_work WHERE id=?1",
        [id],
        |r| r.get(0),
    ))?;
    storage(tx.commit())?;
    let previous_source = std::mem::replace(
        &mut repo.annotation_source,
        super::history::Source::job(job_id, if human { "人工" } else { &actor }, !human),
    );
    let outcome: Result<(ServiceReply, String, String), IngestError> = (|| match action {
        "apply" => {
            let pair = pair
                .as_ref()
                .ok_or_else(|| error("preview_required", "Preview the exact crop first"))?;
            let selected = pair.restore(&settings, Some(&payload))?;
            if payload["overwrite_original"] == true {
                return Err(error(
                    "invalid_arguments",
                    "Leased crops always preserve the verified original",
                ));
            }
            payload["apply"] = json!(true);
            let args: CropArgs = serde_json::from_value(payload).map_err(|_| {
                error(
                    "invalid_arguments",
                    "Invalid payload; check the published schema",
                )
            })?;
            let mut result = tools::crop(repo, &settings, args)?;
            result.metadata["selected_crop"] = selected;
            result.metadata["crop_comparison"] = pair.comparison();
            let updated = repo
                .media_by_id(media_id)?
                .ok_or(IngestError::InvalidMedia)?;
            Ok((result, "final".into(), updated.sha256))
        }
        "assess" => {
            let screening = payload.as_object_mut().unwrap().remove("screening");
            let mut args: AssessArgs = serde_json::from_value(payload).map_err(|_| {
                error(
                    "invalid_arguments",
                    "Invalid payload; check the published schema",
                )
            })?;
            if let Some(minimum) = plan["illustration_minimum"]
                .as_f64()
                .filter(|_| stage == "triage")
            {
                let verdict = screening
                    .as_ref()
                    .and_then(Value::as_str)
                    .unwrap_or("uncertain");
                let reason = match verdict {
                    "pass" => match args.aesthetic.or_else(|| {
                        args.curation
                            .as_ref()
                            .and_then(tools::curation::Assessment::aesthetic)
                    }) {
                        Some(score) if (minimum..=10.0).contains(&score) => None,
                        Some(score) if (0.0..minimum).contains(&score) => Some("美学分不足"),
                        _ => Some("评分待复核"),
                    },
                    other => Some(
                        RULES
                            .iter()
                            .find(|r| r.0 == other)
                            .map_or("内容待复核", |r| r.1),
                    ),
                };
                if let Some(reason) = reason {
                    let mut reply = ServiceReply::success(
                        json!({"decision":"defer","screening_reason":reason,"aesthetic":args.aesthetic,"files_deleted":0}),
                    );
                    if matches!(reason, "内容待复核" | "评分待复核") {
                        reply.metadata["review_reason"] = json!(if args.reason.trim().is_empty() {
                            reason.to_owned()
                        } else {
                            format!("{reason} · {}", args.reason.trim())
                        });
                    }
                    return Ok((reply, "deferred".into(), sha.clone()));
                }
            } else if screening.is_some() && !plan["illustration_minimum"].is_number() {
                return Err(error(
                    "invalid_arguments",
                    "screening requires illustration_minimum",
                ));
            }
            args.stage = if stage == "triage" && args.crop_candidate {
                AssessmentStage::Preliminary
            } else {
                AssessmentStage::Final
            };
            if stage != "triage" {
                args.crop_candidate = false;
            }
            if matches!(args.stage, AssessmentStage::Final)
                && matches!(args.decision, Decision::Keep)
            {
                let elements=args.retained_elements.as_ref().ok_or_else(||error("retained_elements_required","Inspect final pixels and report retained_elements, including [] when none; do not infer absence from source tags"))?;
                if !elements.is_empty()
                    && !plan["outputs"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("regions"))
                {
                    return Err(error("regions_output_required","Retained text/watermarks/stickers require a plan with regions output; preserve the image and submit a reviewed new plan"));
                }
            }
            if let Some(pair) = &pair {
                pair.restore(&settings, None)?;
            }
            let review_reason = args.reason.clone();
            let mut result = tools::assess(repo, &settings, args)?;
            if result.metadata["decision"] == "defer" && result.metadata["stage"] == "final" {
                result.metadata["review_reason"] = json!(review_reason);
            }
            if let Some(pair) = &pair {
                result.metadata["selected_crop"] = json!("ORIGINAL");
                result.metadata["crop_comparison"] = pair.comparison();
            }
            let next = if result.metadata["stage"] == "preliminary" {
                "crop"
            } else {
                match result.metadata["decision"].as_str() {
                    Some("keep") => "annotation",
                    Some("reject") => "review",
                    _ => "deferred",
                }
            };
            Ok((result, next.into(), sha.clone()))
        }
        "annotate" => {
            let outputs = plan["outputs"].as_array().unwrap();
            for (field, target) in [
                ("caption", "caption"),
                ("tags", "tags"),
                ("text_regions", "regions"),
                ("visual_regions", "regions"),
                ("special_elements", "regions"),
                ("training", "caption"),
                ("training", "regions"),
            ] {
                if !payload[field].is_null() && !outputs.contains(&json!(target)) {
                    return Err(error("output_not_requested", field));
                }
            }
            if !payload["review_reasons"].is_null() {
                return Err(error(
                    "output_not_requested",
                    "Use assessment to route review in this job",
                ));
            }
            let mut args: AnnotationArgs = serde_json::from_value(payload).map_err(|_| {
                error(
                    "invalid_arguments",
                    "Invalid payload; check the published schema",
                )
            })?;
            args.require_final_assessment = plan["mode"] == "curate";
            args.overwrite = plan["overwrite"].as_bool().unwrap_or(false)
                || plan["overwrite"].as_i64() == Some(1);
            let mut result = tools::annotate(repo, &settings, args)?;
            let required: Vec<&str> = outputs
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| *s != "regions")
                .collect();
            let regions_done = !outputs.contains(&json!("regions"))
                || result.metadata["annotation_details"]["image_sha256"] == sha;
            let mut done = regions_done;
            let mut blocked = false;
            for kind in required {
                let complete = output_complete(repo, &media, kind)?;
                done &= complete;
                blocked |= !complete
                    && result.metadata["preserved"]
                        .as_array()
                        .is_some_and(|a| a.contains(&json!(kind)));
            }
            if blocked {
                result.metadata["warning"]=json!("Protected text is stale or manually changed. Preserved bytes; review before authorizing a new overwrite plan.");
            }
            Ok((
                result,
                if done {
                    "completed"
                } else if blocked {
                    "deferred"
                } else {
                    "annotation"
                }
                .into(),
                sha.clone(),
            ))
        }
        _ => unreachable!(),
    })();
    repo.annotation_source = previous_source;
    match outcome {
        Ok((mut reply, next, new_sha)) => {
            let operation = match next.as_str() {
                "final" => "work_view",
                "crop" => "work_preview",
                "annotation" => "work_annotate",
                _ => "work_claim",
            };
            route(&mut reply, id, &next, operation);
            if let Some(usage) = usage {
                reply.metadata["host_usage"] = usage;
            }
            let current = repo
                .media_by_id(media_id)?
                .ok_or(IngestError::InvalidMedia)?;
            let revision = annotation_revision(repo, &current)?;
            if matches!(next.as_str(), "crop" | "annotation")
                && (plan.get("vision_agent").is_some()
                    || reply.metadata.get("host_usage").is_some())
            {
                reply.metadata["vision_context"] = super::vision::Context {
                    stage: &next,
                    media: &current,
                    revision: &revision,
                    ..context
                }
                .view();
            }
            let tx = storage(
                repo.connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
            )?;
            let actor = if human_turn(&tx, job_id)? {
                "human"
            } else if actor == super::standby::OWNER {
                "standby"
            } else {
                "agent"
            };
            let checkpoint = super::monitor::WorkCheckpoint {
                work_id: id,
                generation,
                actor: actor.to_owned(),
                stage: stage.clone(),
            };
            reply.metadata["checkpoint"] = json!(checkpoint);
            let summary = json!({"stage":next,"status":reply.metadata["status"],"handoff_actor":actor,"checkpoint":checkpoint,"screening_reason":reply.metadata["screening_reason"],"review_reason":reply.metadata["review_reason"],"aesthetic":reply.metadata["aesthetic"],"saved":reply.metadata["saved"],"preserved":reply.metadata["preserved"],"warning":reply.metadata["warning"],"bucket_plan":reply.metadata["bucket_plan"],"sha256":new_sha});
            let changed=storage(tx.execute("UPDATE agent_work SET stage=CASE WHEN (SELECT state FROM agent_jobs WHERE id=job_id)='cancelled' THEN 'cancelled' ELSE ?2 END,sha=?3,busy=0,viewed=CASE WHEN sha=?3 THEN viewed ELSE NULL END,preview=CASE WHEN sha=?3 THEN preview ELSE NULL END,lease=CASE WHEN ?4 OR (SELECT state FROM agent_jobs WHERE id=job_id)<>'running' THEN NULL ELSE lease END,expires=?5 WHERE id=?1 AND lease=?6 AND generation=?7 AND busy=1",params![id,next,new_sha,matches!(next.as_str(),"completed"|"review"|"deferred"),at+600,token,generation]))?;
            if changed != 1 {
                return Err(error("recovery_required","Effect may have completed after ownership changed; inspect current artifacts before a new plan"));
            }
            storage(tx.execute(
                "UPDATE agent_work SET revision=?2,result=?3 WHERE id=?1",
                params![id, revision, summary.to_string()],
            ))?;
            storage(tx.execute("UPDATE agent_receipts SET state='complete',response=?3 WHERE work_id=?1 AND request_id=?2",params![id,request,reply.metadata.to_string()]))?;
            // Publish the job summary with the successful receipt. If the
            // summary fails, the prior intent remains for cautious recovery.
            update_progress(&tx, job_id, None)?;
            storage(tx.commit())?;
            Ok(reply)
        }
        Err(e) => {
            // The conservative failure path never blindly repeats a possibly
            // committed image/text write. Explicit receipts preserve diagnosis.
            let reply = tools::error_result(e.clone());
            let code = reply.metadata["code"].as_str().unwrap_or("");
            let safe = matches!(
                code,
                "invalid_arguments"
                    | "media_leased"
                    | "preview_required"
                    | "output_not_requested"
                    | "invalid_caption"
                    | "invalid_tags"
                    | "invalid_provenance"
                    | "invalid_text_regions"
                    | "invalid_visual_regions"
                    | "invalid_training"
                    | "invalid_special_elements"
                    | "invalid_review_reasons"
                    | "stale_annotation_details"
                    | "final_assessment_required"
                    | "crop_pending"
                    | "inspection_required"
                    | "invalid_curation"
                    | "invalid_assessment_stage"
                    | "crop_first_required"
                    | "crop_preview_required"
                    | "no_pending_crop"
                    | "bucket_unavailable"
                    | "crop_ratio_required"
                    | "retained_elements_required"
                    | "invalid_retained_elements"
                    | "retained_elements_bbox_required"
                    | "tag_coverage_incomplete"
            );
            let conflict = matches!(
                code,
                "annotation_conflict"
                    | "stale_image"
                    | "human_review_required"
                    | "regions_output_required"
            );
            if safe || conflict {
                storage(repo.connection.execute(
                    "UPDATE agent_work SET busy=0,last_error=?2 WHERE id=?1",
                    params![id, super::contract::safe_message(&e)],
                ))?;
                storage(repo.connection.execute("UPDATE agent_receipts SET state='complete',response=?3 WHERE work_id=?1 AND request_id=?2",params![id,request,reply.metadata.to_string()]))?;
                if conflict {
                    storage(repo.connection.execute(
                        "UPDATE agent_work SET stage=?2,lease=NULL,owner=NULL WHERE id=?1",
                        params![
                            id,
                            if matches!(code, "human_review_required" | "regions_output_required") {
                                "deferred"
                            } else {
                                "failed"
                            }
                        ],
                    ))?;
                }
            } else {
                storage(repo.connection.execute("UPDATE agent_work SET busy=0,stage='recovery_required',lease=NULL,owner=NULL,last_error=?2 WHERE id=?1",params![id,super::contract::safe_message(&e)]))?;
            }
            finish(repo, job_id)?;
            Err(e)
        }
    }
}

pub fn tick(service: &AgentService, repo: &mut SqliteCatalog) -> Result<Value, IngestError> {
    tick_for(service, repo, 0)
}

pub(super) fn tick_for(
    service: &AgentService,
    repo: &mut SqliteCatalog,
    target: i64,
) -> Result<Value, IngestError> {
    let tx = storage(
        repo.connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
    )?;
    // A dead local worker may have partially exported files. Preserve diagnosis
    // and require reconciliation rather than duplicating its side effects.
    recover_expired_writes(&tx, now(), target)?;
    handoff::settle_ready(&tx, target)?;
    let row:Option<(i64,i64,i64,String,String)>=storage(tx.query_row("SELECT w.id,w.job_id,w.media_id,j.options,w.sha FROM agent_work w JOIN agent_jobs j ON j.id=w.job_id WHERE w.stage='local' AND j.state='running' AND (?1=0 OR w.job_id=?1) ORDER BY w.id LIMIT 1",[target],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional())?;
    let Some((id, job, media, raw, expected)) = row else {
        storage(tx.commit())?;
        if target != 0 {
            return Ok(json!({"processed":0}));
        }
        if let Some(progress) = super::pipeline::pending(service, repo)? {
            return Ok(progress);
        }
        return super::downloads::tick(service, repo);
    };
    let mut plan: Value = serde_json::from_str(&raw).map_err(|_| IngestError::Storage)?;
    let dataset = dataset_bucket::scope(&plan)?;
    if let Some(scope) = dataset {
        if !dataset_bucket::is_current(&tx, scope)? {
            let processed = dataset_bucket::retire_pending(&tx, job)?;
            update_progress(&tx, job, Some(dataset_bucket::CHANGED))?;
            storage(tx.commit())?;
            return Ok(json!({"processed":processed,"job_id":job,"stage":"failed",
                "error":dataset_bucket::CHANGED}));
        }
        match super::recycle::require_active(&tx, media) {
            Ok(()) => {}
            Err(IngestError::Feedback { code, .. }) => {
                storage(tx.execute(
                    "UPDATE agent_work SET stage='failed',last_error=?2 WHERE id=?1 AND stage='local'",
                    params![id,code],
                ))?;
                update_progress(&tx, job, None)?;
                storage(tx.commit())?;
                return Ok(
                    json!({"processed":1,"job_id":job,"media_id":media,"stage":"failed","error":code}),
                );
            }
            Err(e) => return Err(e),
        }
    }
    let export = plan["mode"] == "export";
    if export {
        let mut q = storage(
            tx.prepare("SELECT media_id,sha,id FROM agent_work WHERE job_id=?1 ORDER BY id"),
        )?;
        let items: Vec<Value> = storage(
            q.query_map([job], |r| {
                Ok(json!({"media_id":r.get::<_,i64>(0)?,"sha256":r.get::<_,String>(1)?,"work_id":r.get::<_,i64>(2)?}))
            })
            .and_then(|r| r.collect()),
        )?;
        plan["items"] = json!(items);
    }
    let current = if export {
        collection_scope::matches_snapshot(&tx, &plan, None)?
    } else {
        collection_scope::still_member(&tx, &plan, media)?
    };
    if !current {
        let processed = retire_scope(&tx, job, id, export)?;
        update_progress(&tx, job, Some(SCOPE_CHANGED))?;
        storage(tx.commit())?;
        return Ok(
            json!({"processed":processed,"job_id":job,"media_id":media,"stage":"failed","error":SCOPE_CHANGED}),
        );
    }
    if export {
        storage(tx.execute("UPDATE agent_work SET stage='local_running',busy=1,expires=?2 WHERE job_id=?1 AND stage='local'",params![job,now()+300]))?;
    } else {
        storage(tx.execute("UPDATE agent_work SET stage='local_running',busy=1,expires=?2 WHERE id=?1 AND stage='local'",params![id,now()+300]))?;
    }
    storage(tx.commit())?;
    let cancelled = AtomicBool::new(false);
    let done = AtomicBool::new(false);
    let mut dataset_result = None;
    let outcome = std::thread::scope(|scope| {
        if export {
            scope.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(db)=service.connection(false) {
                    let state:Result<String,_>=db.connection.query_row("SELECT state FROM agent_jobs WHERE id=?1",[job],|r|r.get(0));
                    if state.as_deref()!=Ok("running") {cancelled.store(true,std::sync::atomic::Ordering::Relaxed);}
                    let _=db.connection.execute("UPDATE agent_work SET expires=?2 WHERE job_id=?1 AND busy=1 AND stage='local_running'",params![job,now()+300]);
                    let _=db.connection.execute("UPDATE agent_daemon SET heartbeat=?2 WHERE id=1 AND pid=?1",params![std::process::id(),now()]);
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        });
        }
        let result = (|| -> Result<String, IngestError> {
            if export {
                let ids: Vec<i64> = plan["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| i["media_id"].as_i64().unwrap())
                    .collect();
                for item in plan["items"].as_array().unwrap() {
                    tools::media(
                        repo,
                        &service.settings,
                        item["media_id"].as_i64().unwrap(),
                        item["sha256"].as_str(),
                    )?;
                }
                let mut output = repo.new_workflow("export", ids)?;
                output.mode = plan["text_kind"].as_str().unwrap().into();
                output.export_layout = plan["export_layout"].as_str().unwrap_or("flat").into();
                output.dismissed = true;
                crate::export::run(
                    repo,
                    &mut output,
                    Path::new(plan["destination"].as_str().unwrap()),
                    &cancelled,
                    |_| {},
                )?;
                if output.state != "completed" {
                    return Err(error(
                        "export_incomplete",
                        "Export stopped or contains deferred items; inspect export history",
                    ));
                }
                let tx = storage(
                    repo.connection
                        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
                )?;
                for item in plan["items"].as_array().unwrap() {
                    let exported = output
                        .accepted
                        .contains(&item["media_id"].as_i64().unwrap());
                    storage(tx.execute("UPDATE agent_work SET stage=CASE WHEN (SELECT state FROM agent_jobs WHERE id=job_id)='cancelled' THEN 'cancelled' ELSE ?2 END,busy=0,result=?3 WHERE id=?1 AND stage='local_running'",params![item["work_id"].as_i64().unwrap(),if exported{"completed"}else{"deferred"},json!({"exported":exported,"export_job_id":output.id,"reason":if exported{"exported or existing managed output preserved"}else{"not approved or no usable selected TXT"}}).to_string()]))?;
                }
                storage(tx.commit())?;
                return Ok("completed".into());
            }
            let m = tools::media(repo, &service.settings, media, None)?;
            if m.sha256 != expected {
                return Err(error(
                    "revision_conflict",
                    "Snapshot changed before preflight",
                ));
            }
            if plan["illustration_minimum"].is_number() {
                let duplicate: bool = storage(repo.connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM duplicate_candidates WHERE (first_id=?1 OR second_id=?1) AND json_extract(metadata,'$.state')='pending')",
                    [media], |row| row.get(0),
                ))?;
                let reason = if duplicate {
                    Some("待确认重复")
                } else {
                    local_reason(tag_hits(&m.post.tag_string), ALL)
                };
                if let Some(reason) = reason {
                    storage(repo.connection.execute(
                        "UPDATE agent_work SET result=?2 WHERE id=?1",
                        params![
                            id,
                            json!({"screening_reason":reason,"source":"local"}).to_string()
                        ],
                    ))?;
                    return Ok("deferred".into());
                }
            }
            if plan["mode"] == "annotate" && plan["overwrite"] != true {
                let mut complete = true;
                for output in plan["outputs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_str)
                {
                    complete &= if output == "regions" {
                        tools::annotation_details(repo, m.id)?
                            .image_sha256
                            .as_deref()
                            == Some(&m.sha256)
                    } else {
                        output_complete(repo, &m, output)?
                    };
                }
                if complete {
                    return Ok("completed".into());
                }
            }
            let choice = match bdm_domain::training::best_bucket(
                m.dimensions().0,
                m.dimensions().1,
                "original",
            ) {
                Ok(choice) => choice,
                Err(_) if plan["mode"] == "annotate" => return Ok("annotation".into()),
                Err(message) => return Err(error("bucket_unavailable", message)),
            };
            if dataset.is_some() {
                dataset_result = Some(json!({"bucket_plan":choice}).to_string());
                return Ok("completed".into());
            }
            storage(repo.connection.execute(
                "UPDATE agent_work SET result=?2 WHERE id=?1",
                params![id, json!({"bucket_plan":choice}).to_string()],
            ))?;
            repo.audit(
                "agent_bucket_plan",
                &json!({"id":media,"plan":choice}).to_string(),
            )?;
            Ok(if plan["mode"] == "bucket" {
                "completed"
            } else if plan["mode"] == "curate" {
                "triage"
            } else {
                "annotation"
            }
            .into())
        })();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        result
    });
    let (stage, err) = match outcome {
        Ok(stage) => (stage, None),
        Err(_) if export && cancelled.load(std::sync::atomic::Ordering::Relaxed) => {
            ("local".into(), None)
        }
        Err(e) => ("failed".into(), Some(super::contract::safe_message(&e))),
    };
    if let Some(scope) = dataset {
        let tx = storage(
            repo.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        let current = dataset_bucket::is_current(&tx, scope)?;
        if !current {
            dataset_bucket::retire_pending(&tx, job)?;
        }
        let (stage, err, result) = if !current {
            ("failed", Some(dataset_bucket::CHANGED.into()), None)
        } else {
            let sha: Option<String> = storage(
                tx.query_row(
                    "SELECT json_extract(metadata,'$.sha256') FROM media WHERE id=?1",
                    [media],
                    |r| r.get(0),
                )
                .optional(),
            )?
            .flatten();
            let active = match super::recycle::require_active(&tx, media) {
                Ok(()) => true,
                Err(IngestError::Feedback { .. }) => false,
                Err(e) => return Err(e),
            };
            if sha.as_deref() != Some(expected.as_str()) || !active {
                ("failed", Some("revision_conflict".into()), None)
            } else {
                (stage.as_str(), err, dataset_result)
            }
        };
        let changed = storage(tx.execute(
            "UPDATE agent_work SET stage=CASE WHEN (SELECT state FROM agent_jobs WHERE id=job_id)='cancelled'
             THEN 'cancelled' ELSE ?3 END,busy=0,last_error=?4,result=?5
             WHERE job_id=?1 AND id=?2 AND stage='local_running'",
            params![job,id,stage,err,result],
        ))?;
        update_progress(&tx, job, None)?;
        storage(tx.commit())?;
        return Ok(
            json!({"processed":changed,"job_id":job,"media_id":media,"stage":stage,"error":err}),
        );
    }
    // Respect a concurrent pause/cancel. A paused local operation is replanned
    // only after an explicit resume; completed atomic effects are not replayed.
    storage(repo.connection.execute("UPDATE agent_work SET stage=CASE WHEN (SELECT state FROM agent_jobs WHERE id=job_id)='cancelled' THEN 'cancelled' ELSE ?3 END,busy=0,last_error=?4 WHERE job_id=?1 AND (id=?2 OR ?5) AND stage='local_running'",params![job,id,stage,err,export]))?;
    finish(repo, job)?;
    Ok(
        json!({"processed":if export {plan["scope_count"].as_u64().unwrap()}else{1},"job_id":job,"media_id":media,"stage":stage,"error":err}),
    )
}

pub(super) fn dispatch(
    service: &AgentService,
    repo: &mut SqliteCatalog,
    operation: &str,
    input: Value,
) -> Result<ServiceReply, IngestError> {
    if matches!(operation, "doctor" | "status") {
        use bdm_ports::SourceCredentialStore;
        let (dan, gel) = super::downloads::credentials(&service.settings.project_root);
        let credential_state = |store: crate::credentials::NativeCredentialStore| match store.load()
        {
            Ok(Some(_)) => "configured",
            Ok(None) => "not_configured",
            Err(_) => "store_unavailable",
        };
        let count: i64 = storage(repo.connection.query_row(
            "SELECT count(*) FROM media",
            [],
            |r| r.get(0),
        ))?;
        let daemon = daemon_status(&repo.connection, &service.catalog)?;
        let runtime = if input["probe_runtime"].as_bool() == Some(true) {
            service.runtime_probe()
        } else {
            json!({"state":"not_probed","hint":"doctor with probe_runtime=true checks Python and modules without loading models or using the network"})
        };
        return Ok(ServiceReply::success(
            json!({"protocol":"bdm-agent-v3","catalog_readable":true,"media_count":count,"library_exists":service.settings.library_root.is_dir(),"daemon":daemon,"sources":{"danbooru":credential_state(dan),"gelbooru":credential_state(gel)},"models":{"dinov3_weights_present":service.settings.project_root.join("models/dinov3/model.safetensors").is_file(),"runtime":runtime,"weight_integrity":"not_checked"},"network_probed":false,"secrets_returned":false}),
        ));
    }
    if operation == "job_plan" {
        let mut value = plan(repo, &input)?;
        let sha = digest(&value);
        value["plan_sha256"] = json!(sha);
        let paged = value.get("dataset").is_some();
        let truncated =
            value["items"].as_array().unwrap().len() > 16 && input["include_items"] != true;
        if truncated {
            value["items"].as_array_mut().unwrap().truncate(16);
        }
        value["items_truncated"] = json!(truncated || paged);
        return Ok(ServiceReply::success(value));
    }
    if operation == "job_status" {
        return Ok(ServiceReply::success(status_page(
            repo,
            number(&input, "job_id")?,
            input["after_id"].as_i64().unwrap_or(0),
            input["limit"].as_u64().unwrap_or(64).clamp(1, 128),
            input["include_plan"].as_bool().unwrap_or(false),
            input["include_usage"].as_bool().unwrap_or(false),
        )?));
    }
    if operation == "jobs_list" {
        let mut q = storage(
            repo.connection
                .prepare("SELECT id,state FROM agent_jobs WHERE id>?1 ORDER BY id LIMIT ?2"),
        )?;
        let jobs: Vec<Value> = storage(
            q.query_map(
                params![
                    input["after_id"].as_i64().unwrap_or(0),
                    input["limit"].as_u64().unwrap_or(20).clamp(1, 64)
                ],
                |r| Ok(json!({"job_id":r.get::<_,i64>(0)?,"state":r.get::<_,String>(1)?})),
            )
            .and_then(|r| r.collect()),
        )?;
        return Ok(ServiceReply::success(json!({"jobs":jobs})));
    }
    writable(service)?;
    match operation {
        "job_submit" => submit(repo, input),
        "job_control" => Ok(ServiceReply::success(control(
            repo,
            text(&input, "action")?,
            &input,
        )?)),
        "jobs_tick" => {
            let target = if input.get("job_id").is_some() {
                number(&input, "job_id")?
            } else {
                0
            };
            Ok(ServiceReply::success(tick_for(service, repo, target)?))
        }
        "work_claim" => claim(repo, &input),
        "daemon_stop" => stop_daemon(service, repo, &input),
        op if op.starts_with("work_") => work(service, repo, &op[5..], input),
        _ => Err(error(
            "unknown_operation",
            "Unknown operation; check the published schema",
        )),
    }
}

#[derive(serde::Serialize)]
pub(super) struct DaemonStatus {
    pid: u32,
    owner_locked: bool,
    pub(super) alive: bool,
    stop_requested: bool,
}

// A killed process leaves a fresh heartbeat in SQLite. The OS releases its
// exclusive lock even after a hard kill. Never create a file from a read path,
// and never mistake a permissions error for lock contention.
fn daemon_lock_held(catalog: &Path) -> Result<bool, IngestError> {
    let path = storage(catalog.canonicalize())?.with_extension("agent-daemon.lock");
    let probe = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return storage(Err(e)),
    };
    match fs2::FileExt::try_lock_shared(&probe) {
        Ok(()) => Ok(false), // dropping the handle releases our probe
        Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => Ok(true),
        Err(e) => storage(Err(e)),
    }
}

pub(super) fn daemon_status(
    db: &rusqlite::Connection,
    catalog: &Path,
) -> Result<Option<DaemonStatus>, IngestError> {
    // Older read-only catalogs may predate the additive control-plane tables.
    let installed: bool = storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='agent_daemon')",
        [],
        |row| row.get(0),
    ))?;
    if !installed {
        return Ok(None);
    }
    let row: Option<(u32, i64, bool)> = storage(
        db.query_row(
            "SELECT pid,heartbeat,stop FROM agent_daemon WHERE id=1 AND pid>0",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional(),
    )?;
    let Some((pid, heartbeat, stop)) = row else {
        return Ok(None);
    };
    let owner_locked = heartbeat > 0 && daemon_lock_held(catalog)?;
    Ok(Some(DaemonStatus {
        pid,
        owner_locked,
        alive: owner_locked && (0..10).contains(&now().saturating_sub(heartbeat)),
        stop_requested: owner_locked && stop,
    }))
}

fn stop_daemon(
    service: &AgentService,
    repo: &mut SqliteCatalog,
    input: &Value,
) -> Result<ServiceReply, IngestError> {
    if input
        .as_object()
        .is_none_or(|o| o.keys().any(|k| k != "expected_pid"))
    {
        return Err(error(
            "invalid_arguments",
            "daemon_stop accepts only expected_pid",
        ));
    }
    let expected = input
        .get("expected_pid")
        .map(|v| {
            v.as_u64()
                .and_then(|p| u32::try_from(p).ok())
                .filter(|p| *p > 0)
                .ok_or_else(|| {
                    error(
                        "invalid_arguments",
                        "expected_pid must be a positive process ID",
                    )
                })
        })
        .transpose()?;
    // Serialize observation and stop against daemon registration. An obsolete
    // request must neither enqueue a future stop nor stop a different PID.
    let tx = storage(
        repo.connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
    )?;
    let Some(owner) = daemon_status(&tx, &service.catalog)?.filter(|status| status.owner_locked)
    else {
        return Ok(ServiceReply::success(
            json!({"stop_requested":false,"reason":"offline"}),
        ));
    };
    if expected.is_some_and(|pid| pid != owner.pid) {
        return Err(error(
            "invalid_transition",
            "Daemon owner changed; refresh status before stopping",
        ));
    }
    storage(tx.execute(
        "UPDATE agent_daemon SET stop=1 WHERE id=1 AND pid=?1",
        [owner.pid],
    ))?;
    storage(tx.commit())?;
    Ok(ServiceReply::success(
        json!({"stop_requested":true,"pid":owner.pid}),
    ))
}

pub fn serve_daemon(service: AgentService) -> Result<(), Box<dyn std::error::Error>> {
    serve_daemon_with_refresh_schedules(service, false)
}

pub fn serve_daemon_with_refresh_schedules(
    service: AgentService,
    enable_refresh_schedules: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    use fs2::FileExt;
    if !service.settings.writes {
        return Err("Daemon requires --allow-writes".into());
    }
    let path = service.catalog.with_extension("agent-daemon.lock");
    let owner = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    // A read-only status check can briefly hold a shared probe after a crash.
    // Retry contention for a bounded interval, never steal a live OS lock.
    let mut retries = 3;
    while let Err(e) = owner.try_lock_exclusive() {
        if e.raw_os_error() != fs2::lock_contended_error().raw_os_error() {
            return Err(e.into());
        }
        if retries == 0 {
            return Err("A daemon already owns this catalog".into());
        }
        retries -= 1;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let schedule_binding = enable_refresh_schedules
        .then(|| super::downloads::subscription::Binding::open(&service))
        .transpose()?;
    let mut repo = service.connection(false)?;
    if schedule_binding
        .as_ref()
        .is_some_and(|b| !b.matches_file(&service))
    {
        return Err("Catalog file was replaced during daemon startup".into());
    }
    let pid = std::process::id();
    repo.connection.execute(
        "INSERT INTO agent_daemon(id,pid,heartbeat,stop) VALUES(1,?1,?2,0)
         ON CONFLICT(id) DO UPDATE SET pid=excluded.pid,heartbeat=excluded.heartbeat,stop=0",
        params![pid, now()],
    )?;
    // Keep the lock until the owner-scoped exit marker is committed, including
    // when a tick fails. A crash is handled by the read-only lock probe above.
    let outcome = daemon_loop(&service, &mut repo, pid, schedule_binding.as_ref());
    let cleanup = repo.connection.execute(
        "UPDATE agent_daemon SET heartbeat=0 WHERE id=1 AND pid=?1",
        [pid],
    );
    outcome?;
    cleanup?;
    Ok(())
}

fn daemon_loop(
    service: &AgentService,
    repo: &mut SqliteCatalog,
    pid: u32,
    schedule_binding: Option<&super::downloads::subscription::Binding>,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::time::{Duration, Instant};
    let mut last_heartbeat = Instant::now();
    let mut next_schedule_poll = Instant::now();
    let mut fallback = super::standby::Worker::default();
    let mut idle = idle_poll::IdlePoll::default();
    loop {
        let stop: Option<bool> = repo
            .connection
            .query_row(
                "SELECT stop FROM agent_daemon WHERE id=1 AND pid=?1 AND heartbeat>0",
                [pid],
                |r| r.get(0),
            )
            .optional()?;
        match stop {
            Some(true) => return Ok(()),
            Some(false) => {}
            None => return Err("Daemon lost its catalog registration".into()),
        }
        // Idle queue polling never postpones the independent heartbeat.
        if last_heartbeat.elapsed() >= idle_poll::HEARTBEAT_INTERVAL {
            let updated = repo.connection.execute(
                "UPDATE agent_daemon SET heartbeat=?1 WHERE id=1 AND pid=?2 AND stop=0 AND heartbeat>0",
                params![now(),pid],
            )?;
            if updated != 1 {
                continue;
            }
            last_heartbeat = Instant::now();
        }
        fallback.poll(service);
        if tick(service, repo)?["processed"] == 0 {
            if let Some(binding) = schedule_binding.filter(|_| Instant::now() >= next_schedule_poll)
            {
                // Check only on idle ticks; never catch up missed poll intervals.
                match super::downloads::subscription::tick(service, repo, binding) {
                    Ok(()) | Err(IngestError::DatabaseBusy) => {}
                    Err(error) => return Err(error.into()),
                }
                next_schedule_poll = Instant::now() + Duration::from_secs(15);
            }
            std::thread::sleep(idle.delay(
                Instant::now(),
                last_heartbeat + idle_poll::HEARTBEAT_INTERVAL,
                schedule_binding.map(|_| next_schedule_poll),
            ));
        } else {
            idle.worked();
        }
    }
}

mod idle_poll;

#[cfg(test)]
mod claim_tests;
#[cfg(test)]
mod daemon_tests;
#[cfg(test)]
mod sidecar_budget_tests;
