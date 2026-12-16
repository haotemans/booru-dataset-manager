//! A bounded read model. No post URLs, private roots, credentials or raw errors.
use super::*;
use bdm_domain::sources::DownloadSource;

pub(super) fn dashboard(
    service: &AgentService,
    tx: &Transaction<'_>,
    binding: Option<&Binding>,
    before: Option<i64>,
    page: &mut Value,
) -> Result<(), IngestError> {
    if before.is_some_and(|id| id <= 0) {
        return Err(error("before_download_id must be positive"));
    }
    page["daemon"] = json!(super::super::super::jobs::daemon_status(
        tx,
        &service.catalog
    )?);
    page["local_binding"] = json!(binding.is_some());
    page["downloads"] = json!([]);
    page["next_before_download_id"] = Value::Null;
    // A fresh desktop database may not have initialized pipelines yet.
    let installed: bool = storage(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='agent_pipelines')",
        [],
        |row| row.get(0),
    ))?;
    if !installed {
        return Ok(());
    }
    let mut query = storage(tx.prepare(
        "SELECT a.id,a.state,i.metadata,
          EXISTS(SELECT 1 FROM agent_pipelines p WHERE p.download_id=a.id),
          EXISTS(SELECT 1 FROM agent_refresh_subscriptions s WHERE s.binding=?2
             AND s.head_download_id=a.id AND s.state!='cancelled')
         FROM agent_downloads a CROSS JOIN ingest_jobs i ON i.id=a.id
         WHERE a.id<=?1 ORDER BY a.id DESC LIMIT 25",
    ))?;
    let mut rows = storage(query.query(params![
        before.map_or(i64::MAX, |id| id - 1),
        binding.map(|v| &v.digest)
    ]))?;
    let mut downloads = Vec::new();
    let mut last = None;
    for _ in 0..24 {
        let Some(row) = storage(rows.next())? else {
            break;
        };
        let id: i64 = storage(row.get(0))?;
        last = Some(id);
        if storage(row.get::<_, bool>(3))? {
            continue;
        }
        let state: String = storage(row.get(1))?;
        let job: IngestJob = storage(serde_json::from_str(&storage(row.get::<_, String>(2))?))?;
        let source = match job.source_mode {
            DownloadSource::Danbooru => RefreshSource::Danbooru,
            DownloadSource::Gelbooru => RefreshSource::Gelbooru,
            DownloadSource::Safebooru => RefreshSource::Safebooru,
            _ => continue,
        };
        if job.root != service.settings.library_root
            || job.progress.next_refresh_id.is_some()
            || job.id != id
        {
            continue;
        }
        let subscribed = storage(row.get::<_, bool>(4))?;
        let eligible = if binding.is_some() && !subscribed && state == "completed" {
            match refresh::eligible(service, tx, id, job.collection_id, source) {
                Ok(_) => true,
                Err(IngestError::Integrity | IngestError::Feedback { .. }) => false,
                Err(error) => return Err(error),
            }
        } else {
            false
        };
        downloads.push(json!({
            "download_id":id,"collection_id":job.collection_id,"tag":job.tag,
            "source":source_code(source),"state":state,"progress":job.progress,
            "eligible":eligible,"subscribed":subscribed,"minimum_short_side":job.minimum_short_side
        }));
    }
    if storage(rows.next())?.is_some() {
        page["next_before_download_id"] = json!(last);
    }
    page["downloads"] = json!(downloads);
    Ok(())
}
