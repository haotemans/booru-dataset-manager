//! CLI and typed MCP share the same data plan and review token.
use super::{contract::feedback, AgentService, ServiceReply};
use crate::{
    datasets::freeze::Scope as DatasetScope,
    export::gallery_recipe::{MissingScore, Selection},
    ingest::storage,
};
use bdm_domain::dataset_recipe::Recipe;
use bdm_ports::IngestError;
use rmcp::schemars;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::PathBuf, sync::atomic::AtomicBool};

#[derive(Clone, Copy, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    Inspect,
    Export,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    action: Action,
    /// Choose all kept/current items, without supplying a giant list.
    #[serde(default)]
    all_kept: bool,
    /// An explicit selection, mutually exclusive with all_kept.
    #[serde(default)]
    media_ids: Vec<i64>,
    /// Read exactly this saved dataset revision, including its scoped text.
    /// Mutually exclusive with all_kept and explicit media_ids.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_dataset"
    )]
    #[schemars(with = "DatasetScope")]
    dataset: Option<DatasetScope>,
    /// Existing, separate absolute output folder (not inside the library).
    output: PathBuf,
    /// A bdm-dataset-recipe-v1 object.
    recipe: Value,
    #[serde(default = "default_batch")]
    batch_size: usize,
    /// exclude, await_review, keep_human_reviewed or ignore.
    #[serde(default)]
    missing_score: Option<String>,
    #[serde(default)]
    related: Vec<[i64; 2]>,
    /// Inspect only: opt in to advisory training-bin counts. Defaults to false;
    /// export ignores this option, and it does not change the selection SHA.
    #[serde(default)]
    include_training_buckets: bool,
    /// Required for export, copied from the reviewed inspect result.
    #[serde(default)]
    expected_selection_sha256: Option<String>,
}

fn present_dataset<'de, D: serde::Deserializer<'de>>(
    data: D,
) -> Result<Option<DatasetScope>, D::Error> {
    DatasetScope::deserialize(data).map(Some)
}

fn default_batch() -> usize {
    128
}

pub(super) fn run(service: &AgentService, request: Request) -> Result<ServiceReply, IngestError> {
    let export = matches!(request.action, Action::Export);
    if export && !service.settings.writes {
        return Err(feedback(
            "read_only",
            "Recipe export requires a write-enabled host.",
            None,
        ));
    }
    let scopes = usize::from(!request.media_ids.is_empty())
        + usize::from(request.all_kept)
        + usize::from(request.dataset.is_some());
    if scopes != 1
        || request
            .dataset
            .is_some_and(|s| s.id <= 0 || s.expected_revision <= 0)
        || request.media_ids.iter().any(|id| *id <= 0)
        || !(1..=256).contains(&request.batch_size)
        || request
            .related
            .iter()
            .any(|[a, b]| *a <= 0 || *b <= 0 || a == b)
        || !super::isolated_edit_output(&service.settings.library_root, &request.output)
    {
        return Err(feedback("invalid_arguments",
            "Choose exactly one scope: all_kept, positive media_ids, or a dataset ID and its positive expected revision. Use a batch size from 1 to 256, valid related edges, and a separate existing output folder.", None));
    }
    let expected = request.expected_selection_sha256.as_deref();
    if export
        && expected.is_none_or(|s| {
            s.len() != 64
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    {
        return Err(feedback(
            "invalid_arguments",
            "Export requires the inspected selection SHA-256.",
            None,
        ));
    }
    let mut repo = if request.dataset.is_some() {
        service.scoped_recipe_connection(true)?
    } else {
        service.connection(!export)?
    };
    let recipe: Recipe = serde_json::from_value(request.recipe).map_err(|_| {
        feedback(
            "invalid_arguments",
            "Use a valid bdm-dataset-recipe-v1 object.",
            None,
        )
    })?;
    let missing = match request.missing_score.as_deref().unwrap_or("exclude") {
        "exclude" => MissingScore::Exclude,
        "await_review" => MissingScore::AwaitReview,
        "keep_human_reviewed" => MissingScore::KeepHumanReviewed,
        "ignore" => MissingScore::Ignore,
        _ => {
            return Err(feedback(
                "invalid_arguments",
                "Unknown missing_score policy.",
                None,
            ))
        }
    };
    let selection = || Selection {
        images: BTreeMap::new(),
        output: request.output.clone(),
        library: service.settings.library_root.clone(),
        recipe: recipe.clone(),
        related: request.related.clone(),
    };
    let mut legacy = selection();
    if !request.media_ids.is_empty() {
        legacy.resolve_ids(&repo, request.media_ids)?;
    }
    let mut planned = if let Some(dataset) = request.dataset {
        selection().inspect_dataset(
            &repo,
            dataset,
            request.batch_size,
            missing,
            !export && request.include_training_buckets,
        )?
    } else if !export && request.include_training_buckets {
        legacy.inspect_batches_with_training_buckets(
            &repo,
            request.all_kept,
            request.batch_size,
            missing,
        )?
    } else {
        legacy.inspect_batches(&repo, request.all_kept, request.batch_size, missing)?
    };
    let mut summary = storage(serde_json::to_value(planned.summary()))?;
    if let Some(dataset) = request.dataset {
        summary["dataset"] = json!(dataset);
    }
    summary["available_bytes_at_preflight"] = json!(planned.available_bytes());
    if let Some(buckets) = planned.training_buckets() {
        summary["training_bucket_projection"] = storage(serde_json::to_value(buckets))?;
    }
    if !export {
        return Ok(ServiceReply::success(summary));
    }
    let check_digest = |candidate: &crate::export::gallery_recipe::BatchProposal| {
        if expected != Some(candidate.summary().selection_sha256.to_string().as_str()) {
            return Err(feedback(
                "plan_changed",
                "Catalog or recipe changed; inspect again. No files written.",
                None,
            ));
        }
        Ok(())
    };
    check_digest(&planned)?;
    if let Some(dataset) = request.dataset {
        // Bad scope or stale confirmation must not open a writable connection.
        // The guarded export rechecks the catalog, scope and parts on this
        // connection before verifying the final receipt at its writer fence.
        repo = service.scoped_recipe_connection(false)?;
        planned =
            selection().inspect_dataset(&repo, dataset, request.batch_size, missing, false)?;
        check_digest(&planned)?;
    }
    let manifest = planned.export(&mut repo, &AtomicBool::new(false), |_, _| {})?;
    Ok(ServiceReply::success(
        json!({"manifest":manifest,"summary":summary}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{tests::fixture, AgentServer};
    use rmcp::handler::server::wrapper::Parameters;

    fn put_text(service: &AgentService, id: i64, media: i64, kind: &str, text: Value) -> i64 {
        let field = fixture_dataset_op(
            service,
            json!({
                "action":"member_text", "dataset_id":id, "media_id":media, "kind":kind,
            }),
        );
        fixture_dataset_op(service, json!({
            "action":"set_member_text", "dataset_id":id, "media_id":media, "kind":kind,
            "expected_revision":field["revision"], "expected_text_revision":field["text_revision"],
            "text":text,
        }))["revision"].as_i64().unwrap()
    }
    fn fixture_dataset_op(service: &AgentService, input: Value) -> Value {
        crate::agent::tests::ok(service, "dataset", input)
    }

    #[test]
    fn explicit_dataset_recipe_freezes_distinct_texts_and_rejects_stale_confirmation() {
        use std::fs;
        let (mut f, _, media) = fixture();
        f.repo.set_media_keep(media.id, true).unwrap();
        f.repo
            .write_artifact(&media, "tags", "cloud, water", "fixture", "complete")
            .unwrap();
        f.repo.review_artifact(media.id, "tags").unwrap();
        f.repo
            .write_artifact(&media, "caption", "Blue water.", "fixture", "complete")
            .unwrap();
        f.repo
            .save_annotation_details(
                media.id,
                &crate::ai::AnnotationDetails {
                    image_sha256: Some(media.sha256.clone()),
                    training: Some(
                        serde_json::from_value(json!({"short_caption":"Blue water."})).unwrap(),
                    ),
                    ..Default::default()
                },
            )
            .unwrap();
        let before =
            ["png", "tags.txt", "txt"].map(|ext| fs::read(media.path.with_extension(ext)).unwrap());
        let writer = crate::agent::tests::service(&f, true);
        let reader = crate::agent::tests::service(&f, false);
        let root = f.directory.path();
        let fresh = |name: &str| {
            let output = root.join(name);
            fs::create_dir(&output).unwrap();
            output
        };
        let payload = |output: &std::path::Path| {
            json!({
                "action":"inspect", "output":output, "batch_size":1,
                "recipe":{
                    "schema":"bdm-dataset-recipe-v1","name":"Scope proof","version":1,"seed":42,
                    "validation_basis_points":0,"caption_basis_points":{"tags_and_caption":10000}
                }
            })
        };
        let plain = fresh("plain");
        let mut legacy = payload(&plain);
        legacy["media_ids"] = json!([media.id]);
        legacy["recipe"]["caption_basis_points"] = json!({"tags_only":10000});
        let run = |svc: &AgentService, p| crate::agent::tests::ok(svc, "gallery_recipe", p);
        let legacy_sha = run(&reader, legacy.clone())["selection_sha256"].clone();
        let create = |name, tags, caption| {
            let id =
                fixture_dataset_op(&writer, json!({"action":"create","metadata":{"name":name}}))
                    ["dataset_id"]
                    .as_i64()
                    .unwrap();
            fixture_dataset_op(
                &writer,
                json!({"action":"members", "dataset_id":id,
                "expected_revision":1, "add":[media.id]}),
            );
            put_text(
                &writer,
                id,
                media.id,
                "tags",
                json!({"mode":"custom","content":tags}),
            );
            let revision = put_text(
                &writer,
                id,
                media.id,
                "caption",
                json!({"mode":"custom","content":caption}),
            );
            json!({"id":id,"expected_revision":revision})
        };
        let scopes = [
            create("角色", "角色专用", "一片静水。"),
            create("画师", "风格专用", "Blue water under clouds."),
        ];
        assert_eq!(run(&reader, legacy.clone())["selection_sha256"], legacy_sha);
        let server = AgentServer::open(
            &root.join("catalog.sqlite3"),
            root,
            &root.join("library"),
            true,
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let call = |payload: Value| {
            let result = rt.block_on(
                server.bdm_gallery_recipe(Parameters(serde_json::from_value(payload).unwrap())),
            );
            assert_ne!(result.is_error, Some(true), "{:?}", result.content);
            serde_json::from_str::<Value>(&result.content[0].as_text().unwrap().text).unwrap()
        };
        for (i, (scope, expected)) in scopes
            .iter()
            .zip([
                "角色专用\n\n一片静水。",
                "风格专用\n\nBlue water under clouds.",
            ])
            .enumerate()
        {
            let output = fresh(&format!("scoped-{i}"));
            let mut input = payload(&output);
            input["dataset"] = scope.clone();
            let summary = run(&reader, input.clone());
            assert_eq!(
                call(input.clone())["selection_sha256"],
                summary["selection_sha256"]
            );
            assert_eq!(summary["dataset"], *scope);
            assert_eq!(summary["planned"], 1);
            assert!(output.read_dir().unwrap().next().is_none());
            let mut mixed = input.clone();
            mixed["media_ids"] = json!([media.id]);
            assert!(reader.execute("gallery_recipe", mixed).is_error);
            input["action"] = json!("export");
            input["expected_selection_sha256"] = summary["selection_sha256"].clone();
            assert!(reader.execute("gallery_recipe", input.clone()).is_error);
            call(input.clone());
            assert!(writer.execute("gallery_recipe", input).is_error); // completed package immutable
            let load = |p| serde_json::from_slice::<Value>(&fs::read(p).unwrap()).unwrap();
            let manifest = load(output.join("manifest.json"));
            assert_eq!(manifest["dataset"], *scope);
            let part = &manifest["parts"][0];
            assert_eq!(part["asset_count"], 1);
            let folder = output.join("part-000000");
            let receipt = load(folder.join(format!(
                "snapshot/recipe-{}.json",
                part["receipt_sha256"].as_str().unwrap()
            )));
            assert_eq!(receipt["dataset"], *scope);
            let sample = &receipt["samples"][0];
            assert_eq!(sample["text"], expected);
            assert_eq!(sample["assignment"]["image_sha256"], media.sha256);
            assert_eq!(
                sample["member_text_revisions"]["caption"]
                    .as_str()
                    .unwrap()
                    .len(),
                64
            );
            let flat_tags =
                fs::read_to_string(folder.join(format!("images/media_{}.txt", media.id))).unwrap();
            assert_eq!(flat_tags, "cloud, water"); // provenance pair, not the scoped sample
            let training_image = folder
                .join("images")
                .join(sample["image"].as_str().unwrap());
            assert_eq!(fs::read(&training_image).unwrap(), before[0]);
            fs::write(training_image, b"outside trainer edit").unwrap();
            assert_eq!(fs::read(&media.path).unwrap(), before[0]);
        }

        let output = fresh("stale");
        let mut stale = payload(&output);
        stale["dataset"] = scopes[0].clone();
        let summary = run(&reader, stale.clone());
        let id = scopes[0]["id"].as_i64().unwrap();
        let revision = put_text(&writer, id, media.id, "caption", json!({"mode":"blank"}));
        stale["action"] = json!("export");
        stale["expected_selection_sha256"] = summary["selection_sha256"].clone();
        assert_eq!(
            writer.execute("gallery_recipe", stale.clone()).metadata["code"],
            "dataset_conflict"
        );
        stale["dataset"]["expected_revision"] = json!(revision);
        assert_eq!(
            writer.execute("gallery_recipe", stale.clone()).metadata["code"],
            "plan_changed"
        );
        stale["action"] = json!("inspect");
        stale["recipe"]["caption_basis_points"] = json!({"short_caption":10000});
        let mut inherited_control = stale.clone();
        inherited_control.as_object_mut().unwrap().remove("dataset");
        inherited_control["media_ids"] = json!([media.id]);
        assert_eq!(run(&reader, inherited_control)["planned"], 1);
        assert_eq!(run(&reader, stale.clone())["planned"], 0);
        // Removing a member after explicitly clearing both overlays invalidates the old exact scope.
        put_text(&writer, id, media.id, "caption", json!({"mode":"inherit"}));
        let revision = put_text(&writer, id, media.id, "tags", json!({"mode":"inherit"}));
        fixture_dataset_op(
            &writer,
            json!({"action":"members","dataset_id":id,
            "expected_revision":revision,"remove":[media.id]}),
        );
        stale["dataset"]["expected_revision"] = json!(revision);
        assert_eq!(
            reader.execute("gallery_recipe", stale).metadata["code"],
            "dataset_conflict"
        );
        assert!(output.read_dir().unwrap().next().is_none());

        let missing_source_dir = fresh("changed-source");
        let mut changed_source = payload(&missing_source_dir);
        changed_source["dataset"] = scopes[1].clone();
        assert_eq!(run(&reader, changed_source.clone())["planned"], 1);
        f.repo
            .write_artifact(
                &media,
                "caption",
                "Water under a dark sky.",
                "fixture",
                "complete",
            )
            .unwrap();
        let rejected = reader.execute("gallery_recipe", changed_source);
        assert_eq!(rejected.metadata["code"], "dataset_text_conflict");
        assert!(missing_source_dir.read_dir().unwrap().next().is_none());
        // Restore global source just for the final byte-isolation assertion.
        f.repo
            .write_artifact(&media, "caption", "Blue water.", "fixture", "complete")
            .unwrap();
        legacy["action"] = json!("export");
        legacy["expected_selection_sha256"] = legacy_sha;
        let legacy_result = run(&writer, legacy);
        assert!(legacy_result["summary"].get("dataset").is_none());
        assert_eq!(
            ["png", "tags.txt", "txt"].map(|ext| fs::read(media.path.with_extension(ext)).unwrap()),
            before
        );
    }

    #[test]
    fn scoped_recipe_declines_leased_unfinished_and_replaced_catalogs() {
        use crate::catalog::SqliteCatalog;
        use std::fs;
        let (mut f, _, m) = fixture();
        f.repo.set_media_keep(m.id, true).unwrap();
        f.repo
            .write_artifact(&m, "tags", "cloud, water", "fixture", "complete")
            .unwrap();
        f.repo.review_artifact(m.id, "tags").unwrap();
        let writer = crate::agent::tests::service(&f, true);
        let id = fixture_dataset_op(
            &writer,
            json!({"action":"create","metadata":{"name":"pinned"}}),
        )["dataset_id"]
            .as_i64()
            .unwrap();
        fixture_dataset_op(
            &writer,
            json!({"action":"members","dataset_id":id,"expected_revision":1,"add":[m.id]}),
        );
        let root = f.directory.path();
        let output = root.join("guarded");
        fs::create_dir(&output).unwrap();
        let mut input = json!({
            "action":"inspect","dataset":{"id":id,"expected_revision":2},"output":output,
            "recipe":{"schema":"bdm-dataset-recipe-v1","name":"Guarded","version":1,
            "seed":42,"validation_basis_points":0,"caption_basis_points":{"tags_only":10000}}
        });
        let preview = crate::agent::tests::ok(&writer, "gallery_recipe", input.clone());
        input["action"] = json!("export");
        input["expected_selection_sha256"] = preview["selection_sha256"].clone();
        let (_, item, _) = crate::agent::tests::start_work(&f, m.id, "annotate");
        assert_eq!(
            writer.execute("gallery_recipe", input.clone()).metadata["code"],
            "media_leased"
        );
        let work = item["work_id"].as_i64().unwrap();
        // Inject an expired but unfinished write, then a recovery-required result.
        f.repo
            .connection
            .execute("UPDATE agent_work SET busy=1,expires=0 WHERE id=?1", [work])
            .unwrap();
        assert_eq!(
            writer.execute("gallery_recipe", input.clone()).metadata["code"],
            "media_recovery_required"
        );
        f.repo
            .connection
            .execute(
                "UPDATE agent_work SET busy=0,lease=NULL,stage='recovery_required' WHERE id=?1",
                [work],
            )
            .unwrap();
        assert_eq!(
            writer.execute("gallery_recipe", input.clone()).metadata["code"],
            "media_recovery_required"
        );
        assert!(output.read_dir().unwrap().next().is_none());

        let path = root.join("catalog.sqlite3");
        let server = AgentServer::open(&path, root, &root.join("library"), true).unwrap();
        let replacement = root.join("pending.png");
        image::RgbImage::from_pixel(800, 800, image::Rgb([95, 25, 100]))
            .save(&replacement)
            .unwrap();
        fs::remove_file(&m.thumbnail).unwrap();
        fs::create_dir(&m.thumbnail).unwrap();
        assert!(f
            .repo
            .overwrite_media_from_file(m.id, &m.sha256, &replacement, 1, false)
            .is_err());
        fs::remove_dir(&m.thumbnail).unwrap();
        let pictured = fs::read(&m.path).unwrap();
        input["dataset"]["expected_revision"] = json!(1); // stale and must not publish
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let refused = rt.block_on(
            server.bdm_gallery_recipe(Parameters(serde_json::from_value(input.clone()).unwrap())),
        );
        assert_eq!(refused.is_error, Some(true), "{:?}", refused.content);
        assert!(!m.thumbnail.exists());
        assert_eq!(fs::read(&m.path).unwrap(), pictured);
        assert_eq!(
            f.repo
                .connection
                .query_row("SELECT count(*) FROM overwrite_journal", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert!(output.read_dir().unwrap().next().is_none());

        // An existing service is bound to the catalog it opened, not merely its path.
        let bytes = fs::read(&m.path).unwrap();
        drop(f.repo);
        fs::rename(&path, root.join("previous.sqlite3")).unwrap();
        drop(SqliteCatalog::open(&path).unwrap());
        let incoming = fs::read(&path).unwrap();
        assert_eq!(
            writer.execute("gallery_recipe", input).metadata["code"],
            "catalog_changed"
        );
        assert_eq!(fs::read(path).unwrap(), incoming);
        assert_eq!(fs::read(&m.path).unwrap(), bytes);
        assert!(output.read_dir().unwrap().next().is_none());
    }

    #[test]
    fn read_only_inspection_and_digest_guarded_mcp_publication_share_recipe() {
        let (mut f, _, m) = fixture();
        f.repo.set_media_keep(m.id, true).unwrap();
        f.repo
            .write_artifact(&m, "tags", "cloud, water", "fixture", "complete")
            .unwrap();
        f.repo.review_artifact(m.id, "tags").unwrap();
        let root = f.directory.path();
        let output = root.join("new-training-output");
        std::fs::create_dir(&output).unwrap();
        let readonly = AgentService::open(
            &root.join("catalog.sqlite3"),
            root,
            &root.join("library"),
            false,
        )
        .unwrap();
        let mut input = json!({
            "action":"inspect",
            "all_kept":true,
            "batch_size":1,
            "output":output,
            "recipe":{
                "schema":"bdm-dataset-recipe-v1",
                "name":"foundation",
                "version":1,
                "seed":42,
                "validation_basis_points":200,
                "caption_basis_points":{"tags_only":10000}
            }
        });
        let preview = readonly.execute("gallery_recipe", input.clone());
        assert!(!preview.is_error, "{}", preview.metadata);
        assert_eq!(preview.metadata["planned"], 1);
        assert!(preview.metadata.get("training_bucket_projection").is_none());
        assert!(output.read_dir().unwrap().next().is_none());
        let server = AgentServer::open(
            &root.join("catalog.sqlite3"),
            root,
            &root.join("library"),
            true,
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let call = |parameters: Value| {
            rt.block_on(
                server.bdm_gallery_recipe(Parameters(serde_json::from_value(parameters).unwrap())),
            )
        };
        let mut projected_input = input.clone();
        projected_input["include_training_buckets"] = json!(true);
        let projected = call(projected_input);
        assert_ne!(projected.is_error, Some(true), "{:?}", projected.content);
        let projected: Value =
            serde_json::from_str(&projected.content[0].as_text().unwrap().text).unwrap();
        assert_eq!(
            projected["selection_sha256"],
            preview.metadata["selection_sha256"]
        );
        let tiers = projected["training_bucket_projection"]
            .as_array()
            .expect("tier projections");
        assert_eq!(tiers.len(), 4);
        assert_eq!(tiers[0]["resolution"], 768);
        assert_eq!(tiers[0]["bins"][0]["width"], 768);
        assert_eq!(tiers[0]["bins"][0]["height"], 768);
        assert_eq!(
            tiers[0]["bins"][0]["train"].as_u64().unwrap()
                + tiers[0]["bins"][0]["validation"].as_u64().unwrap(),
            1
        );
        assert_eq!(tiers[3]["bins"][0]["width"], 800);
        assert_eq!(tiers[3]["unbucketed"], 0);
        assert!(output.read_dir().unwrap().next().is_none());
        input["action"] = json!("export");
        input["expected_selection_sha256"] = json!("0".repeat(64));
        assert!(readonly.execute("gallery_recipe", input.clone()).is_error);
        // Clients may reuse the inspect parameters for export. The extra field
        // must not trigger another projection or alter legacy receipts.
        input["include_training_buckets"] = json!(true);
        let changed = call(input.clone());
        assert_eq!(changed.is_error, Some(true));
        assert!(output.read_dir().unwrap().next().is_none());
        input["expected_selection_sha256"] = preview.metadata["selection_sha256"].clone();
        let result = call(input);
        assert_ne!(result.is_error, Some(true), "{:?}", result.content);
        let delivered: Value =
            serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
        assert!(delivered["summary"]
            .get("training_bucket_projection")
            .is_none());
        assert!(output.join("manifest.json").is_file());
        assert!(output.join("part-000000").is_dir());
    }
}
