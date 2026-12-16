//! A collection is identified by its catalog ID. Names are only unique within
//! (provider, category); never use them as a join key or pick the first match.
use super::tools::guidance_error;
use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_ports::{CollectionRepository, IngestError};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

/// None is reserved for an unknown *name*. Only import may create that query.
/// An explicit missing/invalid ID must never fall back to another scope.
pub(super) fn resolve(
    repo: &SqliteCatalog,
    id: Option<i64>,
    tag: Option<&str>,
) -> Result<Option<(i64, String)>, IngestError> {
    let tag = match (id, tag) {
        (Some(id), None) if id > 0 => {
            let found = storage(
                repo.connection
                    .query_row("SELECT tag FROM collections WHERE id=?1", [id], |row| {
                        row.get::<_, String>(0)
                    })
                    .optional(),
            )?;
            return found.map(|name| Some((id, name))).ok_or_else(|| {
                guidance_error(
                    "collection_not_found",
                    "No collection found with this collection_id.",
                    json!({"tool":"bdm_collections"}),
                )
            });
        }
        (None, Some(tag)) if !tag.trim().is_empty() && !tag.chars().any(char::is_control) => tag,
        _ => {
            return Err(guidance_error(
                "invalid_arguments",
                "Supply exactly one positive collection_id or nonempty collection tag.",
                json!({"action":"correct_request","fields":["collection_id","collection"]}),
            ))
        }
    };
    let mut query = storage(
        repo.connection
            .prepare("SELECT id FROM collections WHERE tag=?1 LIMIT 2"),
    )?;
    let ids = storage(
        query
            .query_map([tag], |row| row.get::<_, i64>(0))
            .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>()),
    )?;
    match ids.as_slice() {
        [] => Ok(None),
        [id] => Ok(Some((*id, tag.to_owned()))),
        _ => Err(guidance_error(
            "ambiguous_collection",
            "Multiple collections share this tag. Check provider and kind, then use collection_id.",
            json!({"tool":"bdm_collections","args":{"collection":tag}}),
        )),
    }
}

/// The composite primary key (collection_id, media_id) gives stable, unique pages.
pub(super) fn members(
    repo: &SqliteCatalog,
    id: i64,
    after: i64,
    limit: usize,
) -> Result<Vec<i64>, IngestError> {
    let mut query = storage(repo.connection.prepare(
        "SELECT media_id FROM collection_media WHERE collection_id=?1 AND NOT EXISTS (SELECT 1 FROM agent_reviews WHERE media_id=collection_media.media_id AND decision='recycled') AND media_id>?2 ORDER BY media_id LIMIT ?3",
    ))?;
    storage(
        query
            .query_map(params![id, after, limit], |row| row.get(0))
            .and_then(|rows| rows.collect()),
    )
}

// Only an absent ID denotes an explicit-media job. Corrupt persisted scope
// must not silently grant the direct-media path.
fn bound_id(plan: &Value) -> Result<Option<i64>, IngestError> {
    let options = plan.as_object().ok_or(IngestError::Storage)?;
    options
        .get("collection_id")
        .map(|v| v.as_i64().filter(|id| *id > 0).ok_or(IngestError::Storage))
        .transpose()
}

pub(super) fn still_member(
    db: &rusqlite::Connection,
    plan: &Value,
    media: i64,
) -> Result<bool, IngestError> {
    let Some(collection) = bound_id(plan)? else {
        return Ok(true);
    };
    storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM collection_media WHERE collection_id=?1 AND media_id=?2)",
        [collection, media],
        |r| r.get(0),
    ))
}

/// Submission and batch export require the exact ordered set, not just an
/// equal count. Stream over the composite key in the caller's write transaction.
pub(super) fn matches_snapshot(
    tx: &rusqlite::Transaction<'_>,
    plan: &Value,
    tag: Option<&str>,
) -> Result<bool, IngestError> {
    let Some(collection) = bound_id(plan)? else {
        return Ok(true);
    };
    if let Some(tag) = tag {
        let same: bool = storage(tx.query_row(
            "SELECT count(*)=1 AND min(id)=?2 FROM collections WHERE tag=?1",
            params![tag, collection],
            |r| r.get(0),
        ))?;
        if !same {
            return Ok(false);
        }
    }
    let mut stmt = storage(tx.prepare(
        "SELECT media_id FROM collection_media WHERE collection_id=?1 AND NOT EXISTS (SELECT 1 FROM agent_reviews WHERE media_id=collection_media.media_id AND decision='recycled') ORDER BY media_id",
    ))?;
    let mut rows = storage(stmt.query([collection]))?;
    for item in plan["items"].as_array().ok_or(IngestError::Storage)? {
        let Some(row) = storage(rows.next())? else {
            return Ok(false);
        };
        if Some(storage(row.get::<_, i64>(0))?) != item["media_id"].as_i64() {
            return Ok(false);
        }
    }
    Ok(storage(rows.next())?.is_none())
}

pub(super) fn import_target(
    repo: &mut SqliteCatalog,
    id: Option<i64>,
    tag: Option<&str>,
) -> Result<(i64, String, bool), IngestError> {
    let tag = tag.map(str::trim);
    if let Some((id, name)) = resolve(repo, id, tag)? {
        return Ok((id, name, false));
    }
    let requested = tag.ok_or(IngestError::Storage)?;
    // add_query normalizes the spelling before looking up an existing query.
    // Never let that second lookup silently bind a different, ambiguous name.
    if let Some(normalized) = bdm_domain::catalog::normalize_download_query(requested) {
        if normalized != requested && resolve(repo, None, Some(&normalized))?.is_some() {
            return Err(guidance_error(
                "invalid_arguments",
                "A collection exists with the normalized name. Select its collection_id explicitly.",
                json!({"tool":"bdm_collections","args":{"collection":normalized}}),
            ));
        }
    }
    let added = repo.add_query(requested)?;
    Ok((added.record.id, added.record.name, added.created))
}

#[cfg(test)]
mod tests {
    use crate::agent::{
        monitor, operation_schema,
        tests::{fixture, ok, service},
        AgentServer, Parameters,
    };
    use bdm_ports::CollectionRepository;
    use serde_json::{json, Value};

    #[test]
    fn ambiguous_tags_never_widen_scope_or_choose_a_target() {
        let (mut f, _, m) = fixture();
        let s = service(&f, true);
        let unique = ok(&s, "job_plan", json!({"collection":"character"}));
        assert_eq!(unique["collection_id"], f.collection);
        let second = f.repo.add_query("character").unwrap().record.id;
        let candidates = ok(&s, "collections", json!({"collection":"char"}));
        assert_eq!(candidates["collections"].as_array().unwrap().len(), 2);
        assert_eq!(candidates["collections"][1]["id"], second);

        let png = f.directory.path().join("new.png");
        image::RgbImage::from_pixel(800, 800, image::Rgb([4u8, 5, 6]))
            .save(&png)
            .unwrap();
        for (op, input) in [
            ("list", json!({"collection":"character"})),
            (
                "job_plan",
                json!({"collection":"character","mode":"export"}),
            ),
            (
                "job_submit",
                json!({"collection":"character","request_id":"bad"}),
            ),
            (
                "import_local",
                json!({"paths":[png],"collection":"character","reason":"test","model":"test"}),
            ),
            (
                "import_local",
                json!({"paths":[png],"collection":"CHARACTER","reason":"test","model":"test"}),
            ),
        ] {
            let failure = s.execute(op, input);
            assert!(failure.is_error, "{op}");
            assert_eq!(failure.metadata["code"], "ambiguous_collection", "{op}");
            assert_eq!(failure.metadata["next"]["tool"], "bdm_collections");
        }
        assert!(ok(&s, "jobs_list", json!({}))["jobs"]
            .as_array()
            .unwrap()
            .is_empty());
        assert_eq!(
            ok(&s, "list", json!({}))["images"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(png.is_file());

        let imported = ok(
            &s,
            "import_local",
            json!({"paths":[png],"collection_id":second,"reason":"test","model":"test"}),
        );
        let id = imported["items"][0]["id"].as_i64().unwrap();
        assert_ne!(m.id, id);
        for (collection, expected) in [(f.collection, m.id), (second, id)] {
            let page = ok(&s, "list", json!({"collection_id":collection}));
            assert_eq!(page["images"].as_array().unwrap().len(), 1);
            assert_eq!(page["images"][0]["id"], expected);
        }
        let plan = ok(&s, "job_plan", json!({"collection_id":second}));
        assert_eq!(plan["scope_count"], 1);
        let submitted = ok(
            &s,
            "job_submit",
            json!({"request_id":"second-only","collection_id":second,"expected_plan_sha256":plan["plan_sha256"]}),
        );
        let job_id = submitted["job_id"].as_i64().unwrap();
        let desktop = monitor::read(&s.catalog, Some(-job_id)).unwrap();
        assert_eq!(desktop.items.len(), 1);
        assert_eq!(desktop.items[0].id, id as usize);
    }

    #[test]
    fn invalid_scopes_never_fall_back_to_unfiltered_media() {
        let (f, _, m) = fixture();
        let s = service(&f, false);
        for op in ["list", "job_plan", "collections"] {
            for input in [
                json!({"collection_id":null}),
                json!({"collection_id":0}),
                json!({"collection_id":"1"}),
                json!({"collection_id":-1}),
                json!({"collection_id":f.collection,"collection":"character"}),
                json!({"collection_id":i64::MAX}),
            ] {
                assert!(s.execute(op, input.clone()).is_error, "{op} {input}");
            }
            assert!(operation_schema(op).unwrap()["properties"]["collection_id"].is_object());
        }
        for ids in [json!([m.id]), json!([]), json!("not-an-array")] {
            assert!(
                s.execute(
                    "job_plan",
                    json!({"media_ids":ids,"collection_id":f.collection})
                )
                .is_error
            );
        }
        let missing = ok(&s, "list", json!({"collection":"missing"}));
        assert_eq!(missing["images"], json!([]));
        let selected = ok(&s, "collections", json!({"collection_id":f.collection}));
        assert_eq!(selected["collections"][0]["id"], f.collection);
        let next = ok(
            &s,
            "collections",
            json!({"collection_id":f.collection, "after_id":f.collection}),
        );
        assert_eq!(next["collections"], json!([]));
    }

    #[test]
    fn typed_mcp_and_cli_share_scope_even_when_collections_have_identical_members() {
        let (mut f, _, m) = fixture();
        let s = service(&f, true);
        let second = f.repo.add_query("character").unwrap().record.id;
        let copy = f.directory.path().join("alias.png");
        std::fs::copy(&m.path, &copy).unwrap();
        ok(
            &s,
            "import_local",
            json!({"paths":[copy],"collection_id":second,"reason":"test","model":"test"}),
        );
        let server = AgentServer::open(
            &s.catalog,
            f.directory.path(),
            &f.directory.path().join("library"),
            false,
        )
        .unwrap();
        let input = json!({"collection_id":second,"mode":"annotate"});
        let cli = ok(&s, "job_plan", input.clone());
        let request =
            serde_json::from_value(json!({"operation":"job_plan","input":input})).unwrap();
        let raw = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(server.bdm_job(Parameters(request)));
        let raw = serde_json::to_value(raw).unwrap();
        let mcp: Value = serde_json::from_str(raw["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(mcp["plan_sha256"], cli["plan_sha256"]);
        assert_eq!(mcp["collection_id"], second);
        assert_eq!(mcp["items"][0]["media_id"], m.id);
        let changed = s.execute("job_submit", json!({"request_id":"cannot-retarget","collection_id":f.collection,"mode":"annotate","expected_plan_sha256":cli["plan_sha256"]}));
        assert_eq!(changed.metadata["code"], "plan_changed");
    }
}
