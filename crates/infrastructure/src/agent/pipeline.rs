//! Download-scoped, restartable preparation. No lease bypass and no automatic deletion.
mod scan;
use super::{
    control_params::{AestheticScan, Pipeline, QualityScan, ScreeningRecipe},
    downloads, jobs, tools, AgentService, ServiceReply,
};
use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_ports::IngestError;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::sync::atomic::AtomicBool;

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS agent_pipelines(
 download_id INTEGER PRIMARY KEY REFERENCES agent_downloads(id), options TEXT NOT NULL,
 stage TEXT NOT NULL DEFAULT 'download', uploads INTEGER NOT NULL DEFAULT 0,
 job_id INTEGER, error TEXT, resume_stage TEXT, baseline INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS agent_pipeline_items(
 run INTEGER NOT NULL, media INTEGER NOT NULL, sha TEXT NOT NULL, result TEXT,
 PRIMARY KEY(run,media)
);
CREATE INDEX IF NOT EXISTS agent_monitor_jobs ON agent_pipelines(job_id);
CREATE INDEX IF NOT EXISTS agent_monitor_media ON agent_work(job_id,media_id);
CREATE INDEX IF NOT EXISTS agent_pipeline_remaining ON agent_pipeline_items(run,media) WHERE result IS NULL;
CREATE INDEX IF NOT EXISTS agent_pipeline_ready ON agent_pipelines(stage,download_id);
CREATE TABLE IF NOT EXISTS agent_upload_intent(
 run INTEGER PRIMARY KEY, media INTEGER NOT NULL, sha TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS agent_screen_cache(key TEXT PRIMARY KEY,result TEXT NOT NULL);
";

fn fail(reason: &'static str) -> IngestError {
    super::contract::feedback("pipeline_error", reason, None)
}

fn lock(service: &AgentService) -> Result<std::fs::File, IngestError> {
    let file = storage(
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(service.catalog.with_extension("screen.lock")),
    )?;
    fs2::FileExt::try_lock_exclusive(&file)
        .map_err(|_| fail("Screening busy; check status before retry"))?;
    Ok(file)
}

pub(super) fn quality(
    service: &AgentService,
    repo: &SqliteCatalog,
    args: QualityScan,
) -> Result<ServiceReply, IngestError> {
    scan::Scan {
        side: args.minimum_short_side.unwrap_or(800),
        minimum: 7.0,
        vision: false,
        upload: false,
        pipeline: None,
        client: None,
    }
    .batch(service, repo, args.media_ids)
}

pub(super) fn aesthetic(
    service: &AgentService,
    repo: &SqliteCatalog,
    args: AestheticScan,
) -> Result<ServiceReply, IngestError> {
    if !service.settings.writes && args.allow_google_upload {
        return Err(fail("Upload requires writable service"));
    }
    let _guard = args
        .allow_google_upload
        .then(|| lock(service))
        .transpose()?;
    scan::Scan {
        side: args.minimum_short_side.unwrap_or(800),
        minimum: args.illustration_minimum.unwrap_or(7.0),
        vision: true,
        upload: args.allow_google_upload,
        pipeline: None,
        client: None,
    }
    .batch(service, repo, args.media_ids)
}

impl ScreeningRecipe {
    fn resolve(
        recipe: Option<Self>,
        side: Option<u32>,
        minimum: Option<f64>,
    ) -> Result<Self, IngestError> {
        if recipe.is_some() && (side.is_some() || minimum.is_some()) {
            return Err(fail("Use recipe or inline screening thresholds, not both"));
        }
        let recipe = recipe.unwrap_or(Self {
            version: 1,
            minimum_short_side: side.unwrap_or(800),
            illustration_minimum: minimum.unwrap_or(7.0),
        });
        if recipe.version != 1
            || !bdm_domain::ingest::valid_minimum_short_side(recipe.minimum_short_side)
            || !(0.0..=10.0).contains(&recipe.illustration_minimum)
        {
            return Err(fail(
                "Unsupported recipe version or invalid screening thresholds",
            ));
        }
        Ok(recipe)
    }

    // Old runs predate the version field, but already froze BOTH thresholds.
    // Never substitute today's defaults for corrupt or absent persisted values.
    fn persisted(options: &Value) -> Result<Self, IngestError> {
        let recipe = storage(serde_json::from_value(json!({
            "version":options.get("recipe_version").cloned().unwrap_or(json!(1)),
            "minimum_short_side":options["minimum_short_side"],
            "illustration_minimum":options["illustration_minimum"],
        })))?;
        Self::resolve(Some(recipe), None, None)
    }
}

fn status(repo: &SqliteCatalog, id: i64, after: Option<i64>) -> Result<Value, IngestError> {
    let (mut value, options) = storage(repo.connection.query_row(
        "SELECT p.stage,a.state,p.uploads,p.job_id,p.error,i.collection_id,json_extract(p.options,'$.max_uploads'),
         (SELECT media FROM agent_upload_intent WHERE run=p.download_id),p.options
         FROM agent_pipelines p JOIN agent_downloads a ON a.id=p.download_id
         JOIN ingest_jobs i ON i.id=a.id WHERE p.download_id=?1",
        [id],
        |r| Ok((json!({
            "download_id":id,"stage":r.get::<_,String>(0)?,"download_state":r.get::<_,String>(1)?,
            "uploads":r.get::<_,i64>(2)?,"job_id":r.get::<_,Option<i64>>(3)?,"error":r.get::<_,Option<String>>(4)?,
            "collection_id":r.get::<_,i64>(5)?,"max_uploads":r.get::<_,u64>(6)?,"unconfirmed_upload":r.get::<_,Option<i64>>(7)?
        }), r.get::<_,String>(8)?)),
    ).optional())?.ok_or_else(||fail("Unknown pipeline download_id"))?;
    value["recipe"] = json!(ScreeningRecipe::persisted(&storage(
        serde_json::from_str(&options)
    )?)?);
    let (total,checked,passed):(i64,i64,i64)=storage(repo.connection.query_row("SELECT count(*),count(result),count(*) FILTER(WHERE json_extract(result,'$.pass')=1) FROM agent_pipeline_items WHERE run=?1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))))?;
    value["counts"] = json!({"imported":total,"checked":checked,"passed":passed,"held":checked-passed,"remaining":total-checked});
    value["uploads_remaining"] = json!(value["max_uploads"]
        .as_u64()
        .unwrap_or_default()
        .saturating_sub(value["uploads"].as_u64().unwrap_or_default()));
    if let Some(after) = after {
        let mut q=storage(repo.connection.prepare("SELECT result FROM agent_pipeline_items WHERE run=?1 AND media>?2 AND result IS NOT NULL ORDER BY media LIMIT 25"))?;
        let raw: Vec<String> = storage(
            q.query_map(params![id, after], |r| r.get(0))
                .and_then(|rows| rows.collect()),
        )?;
        let items: Vec<Value> = raw
            .iter()
            .take(24)
            .map(|s| serde_json::from_str(s))
            .collect::<Result<_, _>>()
            .map_err(|_| IngestError::Storage)?;
        if raw.len() > 24 {
            value["next_after_id"] = items[23]["media_id"].clone();
        }
        value["items"] = json!(items);
    }
    if let Some(job) = value["job_id"].as_i64() {
        let state: String = storage(repo.connection.query_row(
            "SELECT state FROM agent_jobs WHERE id=?1",
            [job],
            |r| r.get(0),
        ))?;
        let mut q = storage(
            repo.connection
                .prepare("SELECT stage,count(*) FROM agent_work WHERE job_id=?1 GROUP BY stage"),
        )?;
        let counts: serde_json::Map<String, Value> = storage(
            q.query_map([job], |r| {
                Ok((r.get::<_, String>(0)?, json!(r.get::<_, i64>(1)?)))
            })
            .and_then(|rows| rows.collect()),
        )?;
        let human = jobs::human_turn(&repo.connection, job)?;
        value["handoff"] = json!(if human { "human" } else { "agent" });
        value["job_state"] = json!(state);
        value["work_counts"] = Value::Object(counts);
        if state == "running" && value["work_counts"]["local"].is_number() {
            value["next"] = json!({"operation":"pipeline","action":"advance","download_id":id});
        } else if state == "running" && human {
            // Local preflight can still run, but only the desktop may claim human work.
            value["waiting_for"] = json!("human");
        } else if state == "running" {
            value["next"] =
                json!({"operation":"work_next","job_id":job,"required":["owner","request_id"]});
        }
    } else if value["stage"] == "failed" {
        value["next"] = json!({"operation":"pipeline","action":"retry","download_id":id});
    } else if matches!(
        value["download_state"].as_str(),
        Some("paused" | "failed" | "deferred")
    ) {
        value["next"] = json!({"operation":"download_control","download_id":id,"action":if value["download_state"]=="paused" {"resume"} else {"retry"}});
    } else if value["stage"] != "empty" {
        value["next"] = json!({"operation":"pipeline","action":"advance","download_id":id,"hint":"Use status if a daemon is active; check download_control for paused or failed transfers."});
    }
    Ok(value)
}

pub(super) fn dispatch(
    service: &AgentService,
    repo: &mut SqliteCatalog,
    args: Pipeline,
) -> Result<ServiceReply, IngestError> {
    if let Pipeline::PreviewRecipe { recipe } = args {
        return Ok(ServiceReply::success(json!({
            "recipe": ScreeningRecipe::resolve(recipe, None, None)?,
        })));
    }
    if let Pipeline::Status {
        download_id,
        after_id,
    } = args
    {
        return Ok(ServiceReply::success(status(repo, download_id, after_id)?));
    }
    if !service.settings.writes {
        return Err(fail("Writable service required"));
    }
    let id = match args {
        Pipeline::Submit {
            request_id,
            query,
            source,
            recipe,
            minimum_short_side,
            illustration_minimum,
            allow_google_upload,
            max_uploads,
        } => {
            let recipe =
                ScreeningRecipe::resolve(recipe, minimum_short_side, illustration_minimum)?;
            let budget = max_uploads.unwrap_or(0);
            if allow_google_upload != (budget > 0) || budget > 10000 {
                return Err(fail(
                    "Google uploads require explicit permission and max_uploads 1..10000 together",
                ));
            }
            let reply = downloads::dispatch(
                service,
                repo,
                "pipeline_submit",
                json!({"request_id":request_id,"query":query,"source":source,"minimum_short_side":recipe.minimum_short_side,"illustration_minimum":recipe.illustration_minimum,"recipe_version":recipe.version,"max_uploads":budget}),
            )?;
            reply.metadata["download_id"]
                .as_i64()
                .ok_or(IngestError::Storage)?
        }
        Pipeline::Retry { download_id } => {
            let _guard = lock(service)?;
            let tx = storage(repo.connection.transaction())?;
            let changed = storage(tx.execute("UPDATE agent_pipelines SET stage=resume_stage,error=NULL WHERE download_id=?1 AND stage='failed'",[download_id]))?;
            if changed == 1 {
                storage(tx.execute(
                    "DELETE FROM agent_upload_intent WHERE run=?1",
                    [download_id],
                ))?;
            }
            storage(tx.commit())?;
            download_id
        }
        Pipeline::Advance { download_id } => {
            let state = status(repo, download_id, None)?;
            if let Some(job) = state["job_id"].as_i64() {
                for _ in 0..64 {
                    if jobs::tick_for(service, repo, job)?["processed"] == 0 {
                        break;
                    }
                }
            } else {
                if state["download_state"] == "queued" {
                    downloads::tick_for(service, repo, download_id)?;
                }
                advance(service, repo, download_id)?;
            }
            download_id
        }
        Pipeline::Status { .. } | Pipeline::PreviewRecipe { .. } => unreachable!(),
    };
    Ok(ServiceReply::success(status(repo, id, None)?))
}

pub(super) fn pending(
    service: &AgentService,
    repo: &mut SqliteCatalog,
) -> Result<Option<Value>, IngestError> {
    let id:Option<i64>=storage(repo.connection.query_row("SELECT download_id FROM agent_pipelines p JOIN agent_downloads a ON a.id=p.download_id WHERE p.stage IN ('download','screen') AND a.state='completed' ORDER BY download_id LIMIT 1",[],|r|r.get(0)).optional())?;
    let Some(id) = id else { return Ok(None) };
    Ok(Some(advance(service, repo, id)?))
}

fn advance(
    service: &AgentService,
    repo: &mut SqliteCatalog,
    id: i64,
) -> Result<Value, IngestError> {
    let Ok(_guard) = lock(service) else {
        return Ok(json!({"processed":0,"busy":true}));
    };
    let row:Option<(String,String)>=storage(repo.connection.query_row("SELECT p.stage,p.options FROM agent_pipelines p JOIN agent_downloads a ON a.id=p.download_id WHERE p.download_id=?1 AND p.stage IN ('download','screen') AND a.state='completed'",[id],|r|Ok((r.get(0)?,r.get(1)?))).optional())?;
    let Some((stage, raw)) = row else {
        return Ok(json!({"processed":0}));
    };
    let options: Value = storage(serde_json::from_str(&raw))?;
    let result = if stage == "download" {
        prepare(service, repo, id)
    } else {
        screen(service, repo, id, &options)
    };
    if let Err(err) = result {
        let message = match err {
            IngestError::Feedback {
                code: "pipeline_error" | "permission_denied",
                message,
                ..
            } => Some(message.to_owned()),
            _ => None,
        }
        .unwrap_or_else(|| "Preparation failed; inspect the local catalog and retry".to_string());
        storage(repo.connection.execute("UPDATE agent_pipelines SET resume_stage=stage,stage='failed',error=?2 WHERE download_id=?1",params![id,message]))?;
    }
    Ok(json!({"processed":1,"download_id":id,"phase":stage}))
}

fn prepare(service: &AgentService, repo: &mut SqliteCatalog, id: i64) -> Result<(), IngestError> {
    // Scope is proven by provider + post + import outcome, not a collection-wide diff.
    storage(repo.connection.execute(
        "INSERT OR IGNORE INTO agent_pipeline_items(run,media,sha)
        SELECT p.download_id,s.media_id,json_extract(m.metadata,'$.sha256')
        FROM agent_pipelines p JOIN ingest_outcomes o ON o.job_id=p.download_id
        JOIN media_sources s ON s.provider=o.provider AND s.post_id=o.post_id
        JOIN media m ON m.id=s.media_id JOIN ingest_jobs j ON j.id=o.job_id
        JOIN collection_media cm ON cm.media_id=m.id AND cm.collection_id=j.collection_id
        WHERE p.download_id=?1 AND o.outcome='imported' AND m.id>p.baseline",
        [id],
    ))?;
    let mut q = storage(repo.connection.prepare(
        "SELECT media FROM agent_pipeline_items WHERE run=?1 ORDER BY media LIMIT 10001",
    ))?;
    let ids: Vec<i64> = storage(
        q.query_map([id], |r| r.get(0))
            .and_then(|rows| rows.collect()),
    )?;
    drop(q);
    if ids.len() > 10000 {
        return Err(fail("More than 10000 imports; split into scoped jobs"));
    }
    for media in &ids {
        tools::media(repo, &service.settings, *media, None)?;
    }
    if ids.len() > 1 {
        let mut job = repo.new_workflow("agent-dedup", ids.clone())?;
        job.dismissed = true;
        job.review_similarity = Some(0.95);
        crate::visual::run(
            repo,
            &mut job,
            &service.settings.project_root.join("models/dinov3"),
            &AtomicBool::new(false),
            |_| {},
        )?;
        if job.state != "completed" {
            return Err(fail(
                "Dedup incomplete; verify DINOv3 and image integrity before retry",
            ));
        }
    }
    storage(repo.connection.execute(
        "UPDATE agent_pipelines SET stage=?2 WHERE download_id=?1",
        params![id, if ids.is_empty() { "empty" } else { "screen" }],
    ))?;
    Ok(())
}

fn screen(
    service: &AgentService,
    repo: &mut SqliteCatalog,
    id: i64,
    options: &Value,
) -> Result<(), IngestError> {
    let upload = options["max_uploads"].as_u64().unwrap_or_default() > 0;
    let recipe = ScreeningRecipe::persisted(options)?;
    let mut batch = scan::Scan {
        side: recipe.minimum_short_side,
        minimum: recipe.illustration_minimum,
        vision: upload,
        upload,
        pipeline: Some(id),
        client: None,
    };
    let mut q=storage(repo.connection.prepare("SELECT media,sha FROM agent_pipeline_items WHERE run=?1 AND result IS NULL ORDER BY media LIMIT ?2"))?;
    let limit = 64;
    let chunk: Vec<(i64, String)> = storage(
        q.query_map(params![id, limit], |r| Ok((r.get(0)?, r.get(1)?)))
            .and_then(|rows| rows.collect()),
    )?;
    drop(q);
    for (media, sha) in chunk {
        let result = batch.check(service, repo, media, Some(&sha))?;
        // A tick may consume a whole run of cache hits or local exclusions.
        // Yield after the first network attempt to keep daemon controls responsive.
        storage(repo.connection.execute(
            "UPDATE agent_pipeline_items SET result=?3 WHERE run=?1 AND media=?2",
            params![id, media, result.to_string()],
        ))?;
        if batch.client.is_some() {
            break;
        }
    }
    let more: bool = storage(repo.connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_pipeline_items WHERE run=?1 AND result IS NULL)",
        [id],
        |r| r.get(0),
    ))?;
    if more {
        return Ok(());
    }
    let mut q=storage(repo.connection.prepare("SELECT media,sha FROM agent_pipeline_items WHERE run=?1 AND json_extract(result,'$.pass')=1 ORDER BY media"))?;
    let passed: Vec<(i64, String)> = storage(
        q.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .and_then(|rows| rows.collect()),
    )?;
    drop(q);
    if passed.is_empty() {
        storage(repo.connection.execute(
            "UPDATE agent_pipelines SET stage='empty' WHERE download_id=?1",
            [id],
        ))?;
        return Ok(());
    }
    let ids: Vec<i64> = passed.iter().map(|p| p.0).collect();
    let mut input = json!({"mode":"curate","media_ids":ids,"illustration_minimum":batch.minimum,"overwrite":false,"request_id":format!("bdm-pipeline-{id}")});
    let plan = jobs::plan(repo, &input)?;
    for (item, (media, sha)) in plan["items"]
        .as_array()
        .ok_or(IngestError::Storage)?
        .iter()
        .zip(&passed)
    {
        if item["media_id"] != *media || item["sha256"] != *sha {
            return Err(fail(
                "Image changed after screening; inspect before continuing",
            ));
        }
    }
    input["expected_plan_sha256"] = json!(jobs::digest(&plan));
    let job = jobs::dispatch(service, repo, "job_submit", input)?;
    let job_id = job.metadata["job_id"]
        .as_i64()
        .ok_or(IngestError::Storage)?;
    storage(repo.connection.execute(
        "UPDATE agent_pipelines SET stage='curate',job_id=?2 WHERE download_id=?1",
        params![id, job_id],
    ))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tests::{fixture, leased_input, ok, service, start_work};

    #[test]
    fn v4_thresholds_remain_exportable_but_corrupt_or_future_recipes_fail_closed() {
        let old = json!({"minimum_short_side":513,"illustration_minimum":8.5,"max_uploads":2});
        assert_eq!(
            json!(ScreeningRecipe::persisted(&old).unwrap()),
            json!({"version":1,"minimum_short_side":513,"illustration_minimum":8.5})
        );
        for key in ["minimum_short_side", "illustration_minimum"] {
            let mut corrupt = old.clone();
            corrupt.as_object_mut().unwrap().remove(key);
            assert!(ScreeningRecipe::persisted(&corrupt).is_err());
        }
        let mut future = old;
        future["recipe_version"] = json!(2);
        assert!(ScreeningRecipe::persisted(&future).is_err());
    }

    #[test]
    fn cache_only_rechecks_threshold_and_never_reuses_changed_pixels() {
        let (f, _, mut m) = fixture();
        let s = service(&f, true);
        let (w, h) = m.dimensions();
        let save = |m: &mut bdm_domain::ingest::StoredMedia, level: u8| {
            image::RgbImage::from_fn(w, h, |x, _| {
                image::Rgb([if x < w / 2 { 0 } else { level }; 3])
            })
            .save(&m.path)
            .unwrap();
            m.sha256 = crate::editing::hash(&m.path).unwrap();
            f.repo
                .connection
                .execute(
                    "UPDATE media SET metadata=?1 WHERE id=?2",
                    params![serde_json::to_string(m).unwrap(), m.id],
                )
                .unwrap();
        };
        save(&mut m, 200);
        f.repo
            .connection
            .execute(
                "INSERT INTO agent_screen_cache VALUES(?1,?2)",
                params![
                    format!("gemini-decision-1:illustration-v1:{}", m.sha256),
                    json!({"score":8.0,"passes_probability":0.9,"exclusions":[0,0,0,0,0,0,0,0]})
                        .to_string()
                ],
            )
            .unwrap();
        let check = |id: i64, minimum: i64| {
            ok(
                &s,
                "aesthetic_scan",
                json!({"media_ids":[id],"illustration_minimum":minimum}),
            )
        };
        assert_eq!(check(m.id, 8)["passed_ids"], json!([m.id]));
        let held = check(m.id, 9);
        assert_eq!(held["items"][0]["cached"], true);
        assert_eq!(held["passed_ids"], json!([]));
        let run = ok(
            &s,
            "pipeline",
            json!({"action":"submit","query":"cache_test","request_id":"cache1"}),
        );
        let id = run["download_id"].as_i64().unwrap();
        f.repo
            .connection
            .execute(
                "UPDATE agent_downloads SET state='completed' WHERE id=?1",
                [id],
            )
            .unwrap();
        f.repo
            .connection
            .execute(
                "UPDATE agent_pipelines SET stage='screen' WHERE download_id=?1",
                [id],
            )
            .unwrap();
        f.repo
            .connection
            .execute(
                "INSERT INTO agent_pipeline_items(run,media,sha) VALUES(?1,?2,?3)",
                params![id, m.id, m.sha256],
            )
            .unwrap();
        let action = json!({"action":"advance","download_id":id});
        let db = &f.repo.connection;
        db.execute("UPDATE agent_pipelines SET uploads=1,options=json_set(options,'$.max_uploads',1) WHERE download_id=?1",[id]).unwrap();
        db.execute(
            "INSERT INTO agent_upload_intent VALUES(?1,?2,?3)",
            params![id, m.id, m.sha256],
        )
        .unwrap();
        // Already-cached scores recover an interrupted transaction even at the cap.
        let queued = ok(&s, "pipeline", action.clone());
        assert!(queued["unconfirmed_upload"].is_null());
        assert_eq!(queued["uploads_remaining"], 0);
        assert_eq!(queued["stage"], "curate");
        let ready = ok(&s, "pipeline", action.clone());
        assert_eq!(ready["work_counts"]["triage"], 1);
        assert_eq!(ready["next"]["tool"], "bdm_work_next");
        assert_eq!(ok(&s, "pipeline", action)["job_id"], queued["job_id"]);
        save(&mut m, 180);
        assert_eq!(check(m.id, 7)["items"][0]["reason"], "not_scored");
        let mut scan = scan::Scan {
            side: 800,
            minimum: 7.0,
            vision: true,
            upload: true,
            pipeline: Some(id),
            client: None,
        };
        db.execute(
            "INSERT INTO agent_upload_intent VALUES(?1,?2,?3)",
            params![id, m.id, m.sha256],
        )
        .unwrap();
        assert!(scan.check(&s, &f.repo, m.id, None).is_err());
        assert!(scan.client.is_none());
        db.execute("DELETE FROM agent_upload_intent WHERE run=?1", [id])
            .unwrap();
        let blocked = scan.check(&s, &f.repo, m.id, None).unwrap();
        assert_eq!(blocked["reason"], "upload_limit");
        assert!(scan.client.is_none());
        db.execute(
            "UPDATE agent_pipelines SET uploads=0 WHERE download_id=?1",
            [id],
        )
        .unwrap();
        let denied = scan.check(&s, &f.repo, m.id, None).unwrap_err();
        assert_eq!(
            super::super::contract::public_error(&denied)["code"],
            "permission_denied"
        );
        assert!(scan.client.is_none());
        assert_eq!(db.query_row("SELECT uploads+(SELECT count(*) FROM agent_upload_intent WHERE run=?1) FROM agent_pipelines WHERE download_id=?1",[id],|r|r.get::<_,i64>(0)).unwrap(),0);
        let result = s.execute(
            "aesthetic_scan",
            json!({"media_ids":[m.id],"allow_google_upload":true}),
        );
        assert!(result.is_error);
        assert_eq!(result.metadata["error_kind"], "permission_denied");
    }

    #[test]
    fn pipeline_waits_for_human_then_resumes_same_item_at_annotation() {
        let (f, _, m) = fixture();
        let (s, old, job) = start_work(&f, m.id, "curate");
        let run = ok(
            &s,
            "pipeline",
            json!({"action":"submit","query":"sky","request_id":"handoff-run"}),
        );
        let id = run["download_id"].as_i64().unwrap();
        let db = &f.repo.connection;
        db.execute(
            "UPDATE agent_downloads SET state='completed' WHERE id=?1",
            [id],
        )
        .unwrap();
        db.execute(
            "UPDATE agent_pipelines SET stage='curate',job_id=?2 WHERE download_id=?1",
            params![id, job],
        )
        .unwrap();
        let status = || ok(&s, "pipeline", json!({"action":"status","download_id":id}));
        ok(
            &s,
            "job_control",
            json!({"job_id":job,"action":"handoff_human"}),
        );
        let waiting = status();
        assert_eq!(waiting["handoff"], "human");
        assert_eq!(waiting["waiting_for"], "human");
        assert!(waiting.get("next").is_none());
        let claim = |request: &str| {
            ok(
                &s,
                "work_next",
                json!({"owner":"agent","job_id":job,"request_id":request}),
            )
        };
        assert_eq!(claim("waiting")["items"], json!([]));
        let manual = s.claim_human(job);
        assert!(!manual.is_error, "{}", manual.metadata);
        let item = &manual.metadata["items"][0];
        assert_eq!(item["work_id"], old["work_id"]);
        ok(&s, "work_view", leased_input(item, "view", json!({})));
        let report = json!({"decision":"keep","reason":"Human inspected this image","model":"human","style":"illustration","retained_elements":[]});
        ok(&s, "work_assess", leased_input(item, "keep", report));
        assert_eq!(status()["work_counts"]["annotation"], 1);
        ok(
            &s,
            "job_control",
            json!({"job_id":job,"action":"handoff_agent"}),
        );
        let resumed = status();
        assert_eq!(resumed["handoff"], "agent");
        assert!(resumed.get("waiting_for").is_none());
        assert_eq!(resumed["next"]["tool"], "bdm_work_next");
        let next = claim("resumed");
        assert_eq!(next["work"]["work_id"], old["work_id"]);
        assert_eq!(next["claim"]["items"][0]["stage"], "annotation");
    }

    #[test]
    fn local_scans_are_bounded_and_do_not_touch_files() {
        let (f, _, m) = fixture();
        let s = service(&f, true);
        let before = std::fs::read(&m.path).unwrap();
        let args = json!({"media_ids":[m.id]});
        let result = ok(&s, "quality_scan", args.clone());
        assert_eq!(result["items"][0]["media_id"], m.id);
        assert!(
            s.execute("quality_scan", json!({"media_ids":[m.id,m.id]}))
                .is_error
        );
        assert!(
            s.execute(
                "aesthetic_scan",
                json!({"media_ids":[],"allow_google_upload":true})
            )
            .is_error
        );
        assert!(
            s.execute(
                "aesthetic_scan",
                json!({"media_ids":[m.id],"illustration_minimum":11})
            )
            .is_error
        );
        assert_eq!(ok(&s, "aesthetic_scan", args)["passed_ids"], json!([]));
        assert_eq!(std::fs::read(m.path).unwrap(), before);
    }

    #[test]
    fn pipeline_is_idempotent_and_empty_download_cannot_claim_existing_collection() {
        let (f, _, m) = fixture();
        let s = service(&f, true);
        let input = json!({"action":"submit","query":"blue_archive","request_id":"pipe1"});
        let first = ok(&s, "pipeline", input.clone());
        let id = first["download_id"].as_i64().unwrap();
        assert_eq!(first["stage"], "download");
        assert_eq!(ok(&s, "pipeline", input)["download_id"], id);
        assert!(
            s.execute(
                "pipeline",
                json!({"action":"submit","query":"other","request_id":"pipe1"})
            )
            .is_error
        );
        assert!(s.execute("pipeline",json!({"action":"submit","query":"other","request_id":"pipe2","allow_google_upload":true})).is_error);
        assert!(
            s.execute(
                "pipeline",
                json!({"action":"submit","query":"other","request_id":"pipe3","max_uploads":2})
            )
            .is_error
        );
        f.repo
            .connection
            .execute(
                "INSERT OR IGNORE INTO collection_media(collection_id,media_id) VALUES(?1,?2)",
                params![first["collection_id"].as_i64().unwrap(), m.id],
            )
            .unwrap();
        f.repo
            .connection
            .execute(
                "UPDATE agent_downloads SET state='completed' WHERE id=?1",
                [id],
            )
            .unwrap();
        ok(&s, "jobs_tick", json!({}));
        let result = ok(&s, "pipeline", json!({"action":"status","download_id":id}));
        assert_eq!(result["stage"], "empty");
        assert_eq!(result["counts"]["imported"], 0);
        assert!(result["job_id"].is_null());
    }

    #[test]
    fn imported_image_is_screened_before_claim() {
        let (f, _, m) = fixture();
        let s = service(&f, true);
        let first = ok(
            &s,
            "pipeline",
            json!({"action":"submit","query":"sky","request_id":"p"}),
        );
        let id = first["download_id"].as_i64().unwrap();
        let db = &f.repo.connection;
        db.execute(
            "UPDATE agent_pipelines SET baseline=0 WHERE download_id=?1",
            [id],
        )
        .unwrap();
        db.execute(
            "INSERT OR IGNORE INTO collection_media(collection_id,media_id) VALUES(?1,?2)",
            params![first["collection_id"].as_i64().unwrap(), m.id],
        )
        .unwrap();
        db.execute("INSERT INTO ingest_outcomes(job_id,post_id,outcome,provider) SELECT ?1,post_id,'imported',provider FROM media_sources WHERE media_id=?2",params![id,m.id]).unwrap();
        db.execute(
            "UPDATE agent_downloads SET state='completed' WHERE id=?1",
            [id],
        )
        .unwrap();
        let action = json!({"action":"advance","download_id":id});
        let first = ok(&s, "pipeline", action.clone());
        assert_eq!(first["counts"]["imported"], 1);
        assert_eq!(first["stage"], "screen");
        let summary = ok(&s, "pipeline", action);
        assert!(summary.get("items").is_none());
        let result = ok(
            &s,
            "pipeline",
            json!({"action":"status","download_id":id,"after_id":0}),
        );
        assert_eq!(result["counts"]["checked"], 1);
        assert_eq!(result["uploads"], 0);
        assert_eq!(result["items"][0]["media_id"], m.id);
        assert_eq!(
            result["job_id"].is_number(),
            result["items"][0]["pass"] == true
        );
    }
}
