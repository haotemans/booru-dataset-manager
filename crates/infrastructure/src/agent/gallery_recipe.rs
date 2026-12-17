//! CLI and typed MCP share the same data plan and review token.
use super::{contract::feedback, AgentService, ServiceReply};
use crate::{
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
    if request.media_ids.is_empty() != request.all_kept
        || request.media_ids.iter().any(|id| *id <= 0)
        || !(1..=256).contains(&request.batch_size)
        || request
            .related
            .iter()
            .any(|[a, b]| *a <= 0 || *b <= 0 || a == b)
        || !super::isolated_edit_output(&service.settings.library_root, &request.output)
    {
        return Err(feedback("invalid_arguments",
            "Use all_kept or positive explicit media IDs, a batch size from 1 to 256, valid related edges, and a separate existing output folder.", None));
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
    let mut repo = service.connection(!export)?;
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
    let mut selection = Selection {
        images: BTreeMap::new(),
        output: request.output,
        library: service.settings.library_root.clone(),
        recipe,
        related: request.related,
    };
    if !request.all_kept {
        selection.resolve_ids(&repo, request.media_ids)?;
    }
    let planned = if !export && request.include_training_buckets {
        selection.inspect_batches_with_training_buckets(
            &repo,
            request.all_kept,
            request.batch_size,
            missing,
        )?
    } else {
        selection.inspect_batches(&repo, request.all_kept, request.batch_size, missing)?
    };
    let mut summary = storage(serde_json::to_value(planned.summary()))?;
    summary["available_bytes_at_preflight"] = json!(planned.available_bytes());
    if let Some(buckets) = planned.training_buckets() {
        summary["training_bucket_projection"] = storage(serde_json::to_value(buckets))?;
    }
    if !export {
        return Ok(ServiceReply::success(summary));
    }
    if expected != Some(planned.summary().selection_sha256.to_string().as_str()) {
        return Err(feedback(
            "plan_changed",
            "Catalog or recipe changed; inspect again. No files written.",
            None,
        ));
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
