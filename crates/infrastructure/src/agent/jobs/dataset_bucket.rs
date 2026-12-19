//! One exact, geometry-only authorization for an entire virtual dataset.
//! Membership is read in bounded cohorts. The existing agent_work rows are
//! the durable scope, not a GUI page, mutable view or giant JSON array.
use super::{digest, error, json, storage, Value};
use crate::{catalog::SqliteCatalog, datasets::freeze::Scope};
use bdm_ports::IngestError;
use rusqlite::{params, Connection, Transaction};
use sha2::{Digest, Sha256};

pub(super) const CHANGED: &str = "dataset_scope_changed";
const COHORT: usize = 128;

pub(super) fn scope(input: &Value) -> Result<Option<Scope>, IngestError> {
    let Some(value) = input.get("dataset") else {
        return Ok(None);
    };
    let scope: Scope = serde_json::from_value(value.clone()).map_err(|_| {
        error(
            "invalid_scope",
            "Choose a dataset ID and its exact positive revision.",
        )
    })?;
    if scope.id <= 0 || scope.expected_revision <= 0 {
        return Err(error(
            "invalid_scope",
            "Use a positive dataset ID and revision.",
        ));
    }
    Ok(Some(scope))
}

pub(super) fn validate(input: &Value) -> Result<(), IngestError> {
    if input["mode"] != "bucket"
        || [
            "media_ids",
            "collection_id",
            "collection",
            "destination",
            "text_kind",
            "export_layout",
            "illustration_minimum",
            "vision_agent",
            "outputs",
        ]
        .iter()
        .any(|key| input.get(*key).is_some())
        || input
            .get("overwrite")
            .is_some_and(|v| v.as_bool() != Some(false))
    {
        return Err(error(
            "invalid_scope",
            "A whole dataset supports local bucketing only. Do not mix selectors, annotation, export or host options.",
        ));
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
pub(super) struct Inventory {
    count: i64,
    membership: String,
}

impl Inventory {
    pub(super) fn plan(&self, scope: Scope) -> Value {
        json!({"mode":"bucket","dataset":scope,"scope_count":self.count,
            "membership_sha256":self.membership,"items":[],"item_source":"job_status",
            "outputs":[],"overwrite":false,"effects":"read_geometry_only"})
    }
}

pub(super) fn scan(
    conn: &Connection,
    scope: Scope,
    mut accept: impl FnMut(i64, &str) -> Result<(), IngestError>,
) -> Result<Inventory, IngestError> {
    scope.check(conn)?;
    let mut hash = Sha256::new();
    hash.update(b"bdm-dataset-bucket-membership-v1");
    let mut last = 0;
    let mut count = 0i64;
    let mut q = storage(conn.prepare(
        "SELECT m.media_id,json_extract(i.metadata,'$.sha256')
           FROM virtual_dataset_members m LEFT JOIN media i ON i.id=m.media_id
          WHERE m.dataset_id=?1 AND m.media_id>?2 ORDER BY m.media_id LIMIT ?3",
    ))?;
    loop {
        let page: Vec<(i64, Option<String>)> = storage(
            q.query_map(params![scope.id, last, COHORT], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .and_then(|rows| rows.collect()),
        )?;
        if page.is_empty() {
            break;
        }
        for (id, sha) in page {
            last = id;
            let sha = sha
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| {
                    error(
                        "media_unavailable",
                        "A dataset member is missing its verified image identity.",
                    )
                })?;
            super::super::recycle::require_active(conn, id)?;
            hash.update(id.to_le_bytes());
            hash.update(sha.as_bytes());
            count = count.checked_add(1).ok_or(IngestError::Integrity)?;
            accept(id, &sha)?;
        }
    }
    if count == 0 {
        return Err(error("invalid_scope", "The selected dataset is empty."));
    }
    Ok(Inventory {
        count,
        membership: format!("{:x}", hash.finalize()),
    })
}

pub(super) fn plan(
    repo: &SqliteCatalog,
    input: &Value,
    scope: Scope,
) -> Result<Value, IngestError> {
    validate(input)?;
    let tx = storage(repo.connection.unchecked_transaction())?;
    let result = scan(&tx, scope, |_, _| Ok(()))?.plan(scope);
    storage(tx.commit())?;
    Ok(result)
}

pub(super) fn install_work(
    tx: &Transaction<'_>,
    scope: Scope,
    job: i64,
    expected: &str,
) -> Result<(), IngestError> {
    let mut insert = storage(tx.prepare_cached(
        "INSERT INTO agent_work(job_id,media_id,sha,revision,stage) VALUES(?1,?2,?3,'','local')",
    ))?;
    let observed = scan(tx, scope, |id, sha| {
        storage(insert.execute(params![job, id, sha]))?;
        Ok(())
    })?
    .plan(scope);
    if digest(&observed) != expected {
        return Err(error(
            "plan_changed",
            "Dataset image identities changed. Inspect the whole dataset again.",
        ));
    }
    Ok(())
}

pub(super) fn is_current(tx: &Connection, scope: Scope) -> Result<bool, IngestError> {
    match scope.check(tx) {
        Ok(()) => Ok(true),
        Err(IngestError::Feedback {
            code: "dataset_conflict" | "dataset_not_found",
            ..
        }) => Ok(false),
        Err(e) => Err(e),
    }
}

pub(super) fn retire_pending(tx: &Transaction<'_>, job: i64) -> Result<usize, IngestError> {
    storage(tx.execute(
        "UPDATE agent_work SET stage='failed',last_error=?2
         WHERE job_id=?1 AND stage='local' AND busy=0",
        params![job, CHANGED],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{
        jobs::desktop_caption::Proposal,
        tests::{fixture, ok, service},
        CatalogObserver,
    };

    #[test]
    fn whole_dataset_past_ten_thousand_is_atomic_reopenable_and_local_only() {
        let (mut f, _, media) = fixture();
        let db = f.directory.path().join("catalog.sqlite3");
        let writer = service(&f, true);
        let reader = service(&f, false);
        let create = |name: &str| {
            ok(
                &writer,
                "dataset",
                json!({"action":"create","metadata":{"name":name}}),
            )["dataset_id"]
                .as_i64()
                .unwrap()
        };
        let large = create("All logical members");
        let small = create("Thirty-three members");
        let tx = f.repo.connection.transaction().unwrap();
        // One real managed PNG and many synthetic logical rows. The scope
        // and scheduler are real; this is not a disk/decode scale benchmark.
        let mut copy = tx
            .prepare(
                "INSERT INTO media(id,md5,metadata,keep)
             SELECT ?2,?3,json_set(metadata,'$.id',?2,'$.post.md5',?3),keep FROM media WHERE id=?1",
            )
            .unwrap();
        let mut join = tx
            .prepare("INSERT INTO virtual_dataset_members(dataset_id, media_id) VALUES(?1,?2)")
            .unwrap();
        let last = media.id + 10_000;
        for id in media.id..=last {
            if id != media.id {
                copy.execute(params![media.id, id, format!("{id:032x}")])
                    .unwrap();
            }
            join.execute(params![large, id]).unwrap();
            if id < media.id + 33 {
                join.execute(params![small, id]).unwrap();
            }
        }
        drop((copy, join));
        tx.commit().unwrap();

        let dataset_plan_request =
            json!({"mode":"bucket","dataset":{"id":large,"expected_revision":1}});
        let planned = ok(&reader, "job_plan", dataset_plan_request.clone());
        assert_eq!(planned["scope_count"], 10_001);
        assert_eq!(planned["items"], json!([]));
        assert_eq!(planned["items_truncated"], true);
        assert_eq!(planned["effects"], "read_geometry_only");
        let inspect = |s: &crate::agent::AgentService, op, input: Value, code| {
            let r = s.execute(op, input);
            assert!(r.is_error, "{}", r.metadata);
            assert_eq!(r.metadata["code"], code, "{}", r.metadata);
        };
        let counts = || -> (i64, i64, i64) {
            let q = &f.repo.connection;
            q.query_row(
                "SELECT (SELECT count(*) FROM agent_jobs),(SELECT count(*) FROM agent_work),
                (SELECT count(*) FROM workflow_jobs WHERE kind='agent-curation')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
        };
        assert_eq!(counts(), (0, 0, 0)); // preview did not stage records
        let mut confirmation = dataset_plan_request.clone();
        confirmation["request_id"] = json!("same-confirmation");
        inspect(
            &writer,
            "job_submit",
            confirmation.clone(),
            "plan_confirmation_required",
        );
        confirmation["expected_plan_sha256"] = planned["plan_sha256"].clone();
        inspect(&reader, "job_submit", confirmation.clone(), "read_only");
        let mut caption = confirmation.clone();
        caption["mode"] = json!("annotate");
        inspect(&writer, "job_submit", caption, "invalid_scope");
        assert_eq!(counts(), (0, 0, 0));

        f.repo
            .connection
            .execute_batch(&format!(
            "CREATE TRIGGER test_block_last BEFORE INSERT ON agent_work WHEN NEW.media_id={last}
             BEGIN SELECT RAISE(ABORT,'synthetic tail rejection'); END;"
        ))
            .unwrap();
        assert!(writer.execute("job_submit", confirmation.clone()).is_error);
        assert_eq!(counts(), (0, 0, 0)); // late cohort rolls back job, all items, and receipt
        f.repo
            .connection
            .execute_batch("DROP TRIGGER test_block_last;")
            .unwrap();
        let created = ok(&writer, "job_submit", confirmation.clone());
        let job = created["job_id"].as_i64().unwrap();
        assert_eq!(counts(), (1, 10_001, 1));
        assert_eq!(created["next"]["operation"], "jobs_tick");
        assert_eq!(ok(&writer, "job_submit", confirmation)["job_id"], job);
        let last_work: i64 = f
            .repo
            .connection
            .query_row(
                "SELECT id FROM agent_work WHERE job_id=?1 AND media_id=?2",
                params![job, last],
                |r| r.get(0),
            )
            .unwrap();
        let page = ok(
            &reader,
            "job_status",
            json!({"job_id":job,"after_id":last_work-1,"limit":1}),
        );
        assert_eq!(page["items"][0]["media_id"], last);

        let source = std::fs::read(&media.path).unwrap();
        let caption_path = media.path.with_extension("txt");
        let caption = std::fs::read(&caption_path).unwrap();
        let mcp = crate::agent::AgentServer::open(
            &db,
            f.directory.path(),
            &f.directory.path().join("library"),
            true,
        )
        .unwrap();
        let transport = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let tick_request = json!({"operation":"jobs_tick","input":{"job_id":job}});
        let payload = serde_json::from_value(tick_request).unwrap();
        let result =
            transport.block_on(mcp.bdm_job(rmcp::handler::server::wrapper::Parameters(payload)));
        let raw = serde_json::to_value(result).unwrap();
        assert_ne!(raw["isError"], true, "{raw}");
        let bucket: Value =
            serde_json::from_str(raw["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(bucket["stage"], "completed");
        assert_eq!(bucket["media_id"], media.id);
        let status = ok(&reader, "job_status", json!({"job_id":job,"limit":1}));
        assert!(status["items"][0]["result"]["bucket_plan"].is_object());
        assert!(status["items"][0]["owner"].is_null());
        assert_eq!(
            ok(
                &writer,
                "work_claim",
                json!({"job_id":job,"owner":"no-lease"})
            )["items"],
            json!([])
        );

        ok(
            &writer,
            "job_control",
            json!({"job_id":job,"action":"pause"}),
        );
        ok(
            &writer,
            "dataset",
            json!({"action":"members","dataset_id":large,"expected_revision":1,"remove":[last]}),
        );
        inspect(
            &writer,
            "job_control",
            json!({"job_id":job,"action":"resume"}),
            CHANGED,
        );
        inspect(
            &writer,
            "job_plan",
            dataset_plan_request,
            "dataset_conflict",
        );
        assert_eq!(counts(), (1, 10_001, 1));

        // The actual desktop proposal adapter opens an exact whole scope;
        // use the same durable authorization after reopening it.
        let identity = CatalogObserver::file_identity(&db).unwrap();
        let proposal = Proposal::inspect_dataset(&db, identity, small, 1).unwrap();
        assert_eq!(proposal.count(), 33);
        drop(proposal.clone());
        assert_eq!(counts(), (1, 10_001, 1));
        let local = proposal.confirm().unwrap();
        drop(writer);
        let writer = service(&f, true);
        assert_eq!(proposal.confirm().unwrap(), local);
        for _ in 0..33 {
            assert_eq!(
                ok(&writer, "jobs_tick", json!({"job_id":local}))["stage"],
                "completed"
            );
        }
        let done = ok(&reader, "job_status", json!({"job_id":local,"limit":64}));
        assert_eq!(done["state"], "completed");
        assert_eq!(done["items"].as_array().unwrap().len(), 33);
        assert_eq!(std::fs::read(&media.path).unwrap(), source);
        assert_eq!(std::fs::read(&caption_path).unwrap(), caption);

        // Separate global-gallery authorization, well above the old GUI cap.
        let picked: Vec<_> = (media.id..media.id + 65).collect();
        let gallery = Proposal::inspect(&db, identity, &picked).unwrap();
        assert_eq!(gallery.count(), 65);
        let caption_job = gallery.confirm().unwrap();
        assert_eq!(gallery.confirm().unwrap(), caption_job);
        let status = ok(
            &reader,
            "job_status",
            json!({"job_id":caption_job,"limit":128}),
        );
        assert_eq!(status["items"].as_array().unwrap().len(), 65);
        assert_eq!(status["plan"]["outputs"], json!(["caption"]));
        assert_eq!(status["plan"]["overwrite"], false);
        assert!(status["plan"].get("vision_agent").is_none());

        // This paused, unrelated worker really has an expired in-progress
        // claim in SQLite. Scoped tick must not recover it as a side effect.
        ok(
            &writer,
            "job_control",
            json!({"job_id":caption_job,"action":"pause"}),
        );
        let unrelated = status["items"][0]["work_id"].as_i64().unwrap();
        assert_eq!(
            f.repo
                .connection
                .execute(
                    "UPDATE agent_work SET stage='local_running',busy=1,expires=1
                 WHERE id=?1 AND job_id=?2 AND stage='local'",
                    params![unrelated, caption_job],
                )
                .unwrap(),
            1
        );
        let states = || {
            f.repo
                .connection
                .query_row(
                    "SELECT stage,busy,expires,last_error FROM agent_work WHERE id=?1",
                    [unrelated],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .unwrap()
        };
        let expired = states();
        assert_eq!(expired, ("local_running".into(), 1, 1, None));
        assert_eq!(
            ok(&writer, "jobs_tick", json!({"job_id":local}))["processed"],
            0
        );
        assert_eq!(states(), expired);
        // Positive control: original unscoped maintenance must still recognize
        // the same expired record. No retries, real SQL worker recovery.
        ok(&writer, "jobs_tick", json!({}));
        let recovered = states();
        assert_eq!(
            (recovered.0.as_str(), recovered.1),
            ("recovery_required", 0)
        );
        assert!(recovered.3.is_some());
    }
}
