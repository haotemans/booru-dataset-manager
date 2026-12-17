//! One independently reviewed direction at a time. Immutable packages are
//! the durable checkpoints, not the caller's last saved response.
use super::*;

#[derive(Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(in crate::agent) struct Item {
    pair: Pair,
    expected_plan_sha256: String,
    expected_preview_sha256: String,
    review: Box<Review>,
}

fn grounded(review: &Review) -> String {
    let mut text = String::new();
    for region in &review.changed_regions {
        let [l, t, r, b] = region.bbox;
        text.push_str(&format!("<box>{l},{t},{r},{b}</box> "));
    }
    text.push_str(&review.instruction_long);
    text
}

pub(super) fn run(
    service: &AgentService,
    store: PathBuf,
    items: Vec<Item>,
) -> Result<ServiceReply> {
    require_writer(service)?;
    let store = output_root(&service.settings.library_root, &store)?;
    let mut seen = BTreeSet::new();
    if !(1..=8).contains(&items.len()) || items.iter().any(|item| !seen.insert(item.pair.media_ids))
    {
        return Err(invalid(
            "Supply 1..8 distinct, independently inspected directions; one review per direction.",
        ));
    }
    // Reject structurally incomplete batches before any publication.
    for item in &items {
        item.review.validate()?;
        validate_ids(&item.pair)?;
    }
    let mut completed = vec![];
    let mut failed = vec![];
    let mut reused = 0usize;
    for (index, item) in items.into_iter().enumerate() {
        let ids = item.pair.media_ids;
        let instruction = grounded(&item.review);
        let export = Some(Export {
            review: item.review,
            store: store.clone(),
            expected_plan_sha256: item.expected_plan_sha256,
            expected_preview_sha256: item.expected_preview_sha256,
            resume: true,
        });
        match process(service, item.pair, export) {
            Ok(reply) => {
                if reply.metadata["reused"] == true {
                    reused += 1;
                }
                completed.push(json!({"index":index,"receipt":reply.metadata,"instruction_grounded":instruction}));
            }
            Err(error) => {
                failed.push(json!({"index":index,"media_ids":ids,"error":super::super::contract::public_error(&error)}));
            }
        }
    }
    let summary = json!({"status":if failed.is_empty(){"completed"}else{"incomplete"},
        "published":completed.len()-reused,"reused":reused,"files_exported":(completed.len()-reused)*3,
        "completed":completed,"failed":failed,"originals_modified":false,"atomicity":"per_pair"});
    if failed.is_empty() {
        Ok(ServiceReply::success(summary))
    } else {
        Ok(ServiceReply::error(summary))
    }
}
