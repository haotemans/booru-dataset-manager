//! Shared validation for one bounded-by-history Booru update.
use super::{enqueue, fail, replay, AgentService, ServiceReply, SqliteCatalog};
use crate::{
    agent::control_params::{DownloadRefreshArgs, RefreshSource},
    ingest::storage,
};
use bdm_domain::{
    ingest::{IngestJob, IngestProgress, RefreshWindow},
    sources::{DownloadSource, SourceProvider},
};
use bdm_ports::IngestError;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(super) fn submit(
    service: &AgentService,
    repo: &mut SqliteCatalog,
    input: Value,
) -> Result<ServiceReply, IngestError> {
    let args: DownloadRefreshArgs =
        serde_json::from_value(input).map_err(|_| fail("Invalid download_refresh arguments"))?;
    if super::subscription::reserved_request_id(&args.request_id)
        || args.download_id <= 0
        || args.collection_id <= 0
        || args.request_id.trim().is_empty()
        || args.request_id.len() > 128
        || args.request_id.chars().any(char::is_control)
    {
        return Err(fail(
            "A request ID and positive download and collection IDs are required",
        ));
    }
    let scope = json!([
        "download_refresh_v1",
        args.download_id,
        args.collection_id,
        args.source
    ]);
    let fingerprint = format!("{:x}", Sha256::digest(scope.to_string().as_bytes()));
    let tx = storage(
        repo.connection
            .transaction_with_behavior(TransactionBehavior::Immediate),
    )?;
    if let Some(reply) = replay(&tx, &args.request_id, &fingerprint)? {
        return Ok(reply);
    }

    super::subscription::check_manual_refresh(service, &tx, args.download_id)?;
    let (prior, after_post_id) = eligible(
        service,
        &tx,
        args.download_id,
        args.collection_id,
        args.source,
    )?;
    let job = successor(
        &tx,
        prior,
        after_post_id,
        &args.request_id,
        &fingerprint,
        false,
    )?;
    storage(tx.commit())?;
    Ok(ServiceReply::success(json!({
        "download_id":job.id, "collection_id":args.collection_id,
        "refresh":job.progress.refresh, "state":"queued",
        "next":{"operation":"jobs_tick","hint":"The daemon or jobs_tick will run this one update."}
    })))
}

pub(super) fn eligible(
    service: &AgentService,
    tx: &rusqlite::Transaction<'_>,
    download_id: i64,
    collection_id: i64,
    source: RefreshSource,
) -> Result<(IngestJob, i64), IngestError> {
    let (mode, provider) = match source {
        RefreshSource::Danbooru => (DownloadSource::Danbooru, SourceProvider::Danbooru),
        RefreshSource::Safebooru => (DownloadSource::Safebooru, SourceProvider::Danbooru),
        RefreshSource::Gelbooru => (DownloadSource::Gelbooru, SourceProvider::Gelbooru),
    };
    let (raw, tag): (String, String) = storage(
        tx.query_row(
            "SELECT i.metadata,c.tag FROM agent_downloads a
             JOIN ingest_jobs i ON i.id=a.id JOIN collections c ON c.id=i.collection_id
             WHERE a.id=?1 AND a.state='completed' AND c.id=?2 AND c.provider!='pixiv'
               AND NOT EXISTS (SELECT 1 FROM agent_pipelines p WHERE p.download_id=a.id)",
            params![download_id, collection_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional(),
    )?
    .ok_or_else(|| fail("Use a completed single-source download in the same collection"))?;
    let prior: IngestJob = storage(serde_json::from_str(&raw))?;
    if prior.id != download_id
        || prior.collection_id != collection_id
        || prior.tag != tag
        || bdm_domain::catalog::normalize_download_query(&tag).as_deref() != Some(tag.as_str())
        || prior.root != service.settings.library_root
        || prior.state != "completed"
        || prior.error.is_some()
        || prior.progress.failed != 0
        || !prior.failed_posts.is_empty()
        || prior.source_mode != mode
        || prior.provider != provider
        || prior.primary_before_id.is_some()
        || prior.fallback_reason.is_some()
        || prior.pixiv_max_works.is_some()
        || !bdm_domain::ingest::valid_minimum_short_side(prior.minimum_short_side)
    {
        return Err(fail(
            "Previous scope, source or checkpoint changed; check status before refreshing",
        ));
    }
    if prior.progress.next_refresh_id.is_some() {
        return Err(fail(
            "A successor already exists. Follow download_status progress.next_refresh_id",
        ));
    }
    let after_post_id = completed_floor(tx, &prior)?;
    Ok((prior, after_post_id))
}

pub(super) fn successor(
    tx: &rusqlite::Transaction<'_>,
    prior: IngestJob,
    after_post_id: i64,
    request_id: &str,
    fingerprint: &str,
    start: bool,
) -> Result<IngestJob, IngestError> {
    let refresh = RefreshWindow {
        parent_download_id: prior.id,
        after_post_id,
    };
    let parent = prior.id;
    let mut job = IngestJob {
        submission: None,
        batch_paused: false,
        training_master_only: false,
        id: 0,
        state: if start { "running" } else { "queued" }.into(),
        before_id: None,
        dismissed: false,
        progress: IngestProgress {
            refresh: Some(refresh),
            ..Default::default()
        },
        ..prior
    };
    enqueue(tx, &mut job, request_id, fingerprint)?;
    // BEGIN IMMEDIATE serializes retries and competing clients. Link the
    // successor atomically, without rewriting unknown fields on old records.
    if storage(tx.execute(
        "UPDATE ingest_jobs SET metadata=json_set(metadata,'$.progress.next_refresh_id',?2)
         WHERE id=?1 AND json_extract(metadata,'$.progress.next_refresh_id') IS NULL",
        params![parent, job.id],
    ))? != 1
    {
        return Err(IngestError::Integrity);
    }
    Ok(job)
}

/// Outcomes are keyed by (job, provider, post). The descending resume cursor is
/// the *oldest* ID processed, never the floor for a fresh update. Filtered and
/// reused posts count as examined; incomplete runs cannot supply a floor.
fn completed_floor(tx: &rusqlite::Transaction<'_>, prior: &IngestJob) -> Result<i64, IngestError> {
    let progress = &prior.progress;
    let previous = match &progress.refresh {
        Some(window)
            if window.parent_download_id > 0
                && window.parent_download_id < prior.id
                && (0..i64::MAX).contains(&window.after_post_id) =>
        {
            window.after_post_id
        }
        Some(_) => return Err(IngestError::Integrity),
        None => 0,
    };
    let total = progress
        .imported
        .checked_add(progress.duplicates)
        .and_then(|v| v.checked_add(progress.skipped));
    if total != Some(progress.examined) {
        return Err(IngestError::Integrity);
    }
    let provider = prior.provider.key();
    // Separate min/max probes use the composite primary key; avoid a full
    // history scan inside the write transaction even for very large runs.
    let (oldest, newest): (Option<i64>, Option<i64>) = storage(tx.query_row(
        "SELECT
           (SELECT min(post_id) FROM ingest_outcomes WHERE job_id=?1 AND provider=?2),
           (SELECT max(post_id) FROM ingest_outcomes WHERE job_id=?1 AND provider=?2)",
        params![prior.id, provider],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ))?;
    match (oldest, newest) {
        (None, None) if progress.examined == 0 && prior.before_id.is_none() => Ok(previous),
        (Some(lo), Some(hi))
            if Some(lo) == prior.before_id
                && lo > previous
                && hi < i64::MAX
                && progress.examined > 0
                && (progress.examined == 1) == (lo == hi) =>
        {
            Ok(hi)
        }
        _ => Err(IngestError::Integrity),
    }
}

#[cfg(test)]
mod tests;
