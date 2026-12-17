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
    let planned =
        selection.inspect_batches(&repo, request.all_kept, request.batch_size, missing)?;
    let summary = storage(serde_json::to_value(planned.summary()))?;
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
