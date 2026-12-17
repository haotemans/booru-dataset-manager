//! Directed editing examples, separate from duplicate resolution. No ranking
//! action, automatic cross product, change to keep flags or destructive crop.
use super::{contract::feedback, jobs, service::ServiceImage, tools, AgentService, ServiceReply};
use crate::{catalog::SqliteCatalog, export::offline_snapshot, ingest::storage};
use bdm_domain::ingest::StoredMedia;
use bdm_ports::IngestError;
use rmcp::schemars;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

mod batch;
mod discover;
mod pixels;
mod publish;
mod sample;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, IngestError>;

#[derive(Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(extend("type" = "object"))]
pub(super) enum Command {
    /// Discover groups in indexed similarity edges or adjacent imports. Limit bounds pixel probes, 1..8.
    Discover {
        #[serde(default)]
        source: discover::Source,
        /// Pass the previous next_after key with the same source until null.
        after: Option<[i64; 2]>,
        limit: usize,
    },
    /// Sample catalog hints only: 2..256 related ordered IDs, representative first; 1..16 results.
    Sample { media_ids: Vec<i64>, limit: usize },
    /// Inspect the left source, middle target and right unsupervised difference.
    Inspect { pair: Pair },
    /// Publish or resume 1..8 reviewed directions after explicit export approval.
    ExportBatch {
        store: PathBuf,
        items: Vec<batch::Item>,
    },
    /// Export only on explicit request after reviewing the paired pixels.
    Export {
        pair: Pair,
        /// Existing, separate output parent. Creates a new content-named subdirectory.
        store: PathBuf,
        expected_plan_sha256: String,
        expected_preview_sha256: String,
        review: Box<Review>,
    },
}
#[derive(Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Pair {
    /// In order: source, target. Reversing direction requires independent review.
    media_ids: [i64; 2],
    expected_sha256: [String; 2],
    /// One domain preset or original. Width and height are aligned natively.
    ratio: Option<String>,
    /// Both images use this top-left point in current native pixels. Default: centered.
    origin: Option<[u32; 2]>,
}

#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
enum EditType {
    ExpressionChange,
    EyeChange,
    MouthChange,
    HairstyleChange,
    OutfitChange,
    AccessoryChange,
    PoseChange,
    HandChange,
    ObjectAdd,
    ObjectRemove,
    CharacterAdd,
    CharacterRemove,
    BackgroundChange,
    LightingChange,
    ColorChange,
    WeatherChange,
    SketchToLineart,
    LineartToColor,
    SketchToFinished,
    CompositeEdit,
}
#[derive(Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Region {
    /// Visible difference on the shared output crop, 0..1000, [left,top,right,bottom].
    bbox: [u32; 4],
    description: String,
}
#[derive(Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Review {
    /// Self-reported only. Use unknown if no actual model ID is available.
    model: String,
    reviewer: String,
    /// Explicit host assertion, NOT a server-generated semantics score.
    inspected_and_aligned: bool,
    edit_types: Vec<EditType>,
    instruction_short: String,
    instruction_long: String,
    changed_regions: Vec<Region>,
    preserve: Vec<String>,
}

fn invalid(reason: &'static str) -> IngestError {
    feedback("invalid_edit_pair", reason, None)
}
fn conflict() -> IngestError {
    feedback(
        "annotation_conflict",
        "Pair, review, pixels or plan changed. Inspect both sides again.",
        None,
    )
}

impl Review {
    fn validate(&self) -> Result<()> {
        let text = |s: &str, max| {
            !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
        };
        if !self.inspected_and_aligned
            || !text(&self.model, 128)
            || !text(&self.reviewer, 128)
            || !text(&self.instruction_short, 384)
            || !text(&self.instruction_long, 2048)
            || self.instruction_long.trim() == self.instruction_short.trim()
            || !(1..=8).contains(&self.edit_types.len())
            || self.edit_types.iter().collect::<BTreeSet<_>>().len() != self.edit_types.len()
            || !(1..=16).contains(&self.preserve.len())
            || self.preserve.iter().any(|s| !text(s, 256))
            || !(1..=16).contains(&self.changed_regions.len())
        {
            return Err(invalid("Require inspected and aligned images, reviewer/model, 1..8 edit types, distinct instructions, preserved features and 1..16 regions."));
        }
        let mut boxes = BTreeSet::new();
        for region in &self.changed_regions {
            let [l, t, r, b] = region.bbox;
            if !text(&region.description, 512)
                || l >= r
                || t >= b
                || r > 1000
                || b > 1000
                || !boxes.insert(region.bbox)
            {
                return Err(invalid("Supply distinct nonempty, described regions on the output crop in 0..1000 xyxy."));
            }
        }
        Ok(())
    }
    fn permitted(&self, purposes: &[Value]) -> bool {
        self.edit_types.iter().all(|kind| {
            purposes.iter().any(|p| {
                p == "editing"
                    || match kind {
                        EditType::SketchToLineart | EditType::SketchToFinished => {
                            p == "sketch_to_image"
                        }
                        EditType::LineartToColor => p == "colorization",
                        EditType::ExpressionChange
                        | EditType::EyeChange
                        | EditType::MouthChange => p == "expression_transfer",
                        EditType::OutfitChange => p == "outfit_transfer",
                        _ => false,
                    }
            })
        })
    }
}

fn eligibility(media: &StoredMedia, row: &Value, review: Option<&Review>) -> Result<Value> {
    if row.is_null() && media.keep {
        return Ok(json!("approved"));
    }
    let report = &row["report"];
    if row["image_sha256"] != media.sha256
        || report["stage"] != "final"
        || report["crop_candidate"] != false
        || report["media_id"] != media.id
        || report["expected_sha256"] != media.sha256
        || !report["annotation_hold"].is_null()
        || report["recycle"].is_object()
    {
        return Err(conflict());
    }
    if media.keep
        && row["decision"] == "keep"
        && (report["decision"] == "keep" || report["human_override"]["human_decision"] == "keep")
    {
        return Ok(json!("approved"));
    }
    let route = &report["curation_route"];
    if !media.keep
        && row["decision"] == "defer"
        && report["decision"] == "defer"
        && report["proposed_decision"] == "keep"
        && report["curation"].is_object()
        && report["human_override"].is_null()
        && route["queue"] == "special_use"
        && route["policy"] == "curation_v1"
    {
        if let Some(purposes) = route["eligible_for"].as_array() {
            if purposes.iter().any(|v| {
                matches!(
                    v.as_str(),
                    Some(
                        "editing"
                            | "sketch_to_image"
                            | "colorization"
                            | "expression_transfer"
                            | "outfit_transfer"
                    )
                )
            }) && review.is_none_or(|r| r.permitted(purposes))
            {
                return Ok(json!({"special_use":purposes}));
            }
        }
    }
    Err(feedback(
        "invalid_transition",
        "Use approved images or final eligible special-use editing samples only.",
        None,
    ))
}

struct Input {
    media: StoredMedia,
    proof: Value,
}

fn snapshot(
    service: &AgentService,
    repo: &SqliteCatalog,
    pair: &Pair,
    review: Option<&Review>,
) -> Result<[Input; 2]> {
    let one = |side: usize| -> Result<Input> {
        let id = pair.media_ids[side];
        let media = tools::media(
            repo,
            &service.settings,
            id,
            Some(&pair.expected_sha256[side]),
        )?;
        let pending: bool = storage(repo.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=?1)
              OR EXISTS(SELECT 1 FROM agent_work WHERE media_id=?1 AND busy<>0)",
            [id],
            |r| r.get(0),
        ))?;
        let row = repo.agent_review_value(id)?.unwrap_or(Value::Null);
        // Unlike the display path, never silently drop malformed review holds.
        let raw: Option<String> = storage(
            repo.connection
                .query_row(
                    "SELECT provenance FROM media_quality WHERE media_id=?1",
                    [id],
                    |r| r.get(0),
                )
                .optional(),
        )?;
        let details = raw
            .as_deref()
            .map(serde_json::from_str::<crate::ai::AnnotationDetails>)
            .transpose()
            .map_err(|_| conflict())?
            .unwrap_or_default();
        if pending || !details.review_reasons.is_empty() {
            return Err(conflict());
        }
        let approval = eligibility(&media, &row, review)?;
        // annotation_revision includes both sidecars; bound their input too.
        for ext in ["txt", "tags.txt"] {
            let meta = storage(media.path.with_extension(ext).symlink_metadata())?;
            if !meta.is_file() || meta.len() > 65536 {
                return Err(conflict());
            }
        }
        let revision = jobs::annotation_revision(repo, &media)?;
        let proof = json!({"media_id":id,"sha256":media.sha256,"dimensions":media.dimensions(),
            "annotation_revision":revision,"approval":approval,
            "review_sha256":jobs::digest(&row),"catalog_revision":jobs::digest(&json!(media))});
        Ok(Input { media, proof })
    };
    Ok([one(0)?, one(1)?])
}

/// CLI display images and exports share the same no-link, no-overlap checks.
pub fn isolated_edit_output(library: &Path, output: &Path) -> bool {
    output_root(library, output).is_ok()
}
fn output_root(library: &Path, output: &Path) -> Result<PathBuf> {
    let root = offline_snapshot::directory(output)?;
    let source = offline_snapshot::directory(library)?;
    if offline_snapshot::nested(&root, &source)? || offline_snapshot::nested(&source, &root)? {
        return Err(invalid(
            "Use a separate existing output parent outside the library.",
        ));
    }
    Ok(root)
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
struct Export {
    review: Box<Review>,
    store: PathBuf,
    expected_plan_sha256: String,
    expected_preview_sha256: String,
    resume: bool,
}

fn require_writer(service: &AgentService) -> Result<()> {
    if !service.settings.writes {
        return Err(feedback(
            "read_only",
            "Edit export requires a write-enabled host.",
            None,
        ));
    }
    Ok(())
}
fn validate_ids(pair: &Pair) -> Result<()> {
    if pair.media_ids[0] == pair.media_ids[1] || pair.media_ids.iter().any(|&id| id <= 0) {
        return Err(invalid("Select two distinct positive catalog IDs."));
    }
    Ok(())
}
pub(super) fn dispatch(service: &AgentService, command: Command) -> Result<ServiceReply> {
    let (pair, export) = match command {
        Command::Discover {
            source,
            after,
            limit,
        } => return discover::run(service, source, after, limit),
        Command::Sample { media_ids, limit } => return sample::sample(service, media_ids, limit),
        Command::Inspect { pair } => (pair, None),
        Command::ExportBatch { store, items } => return batch::run(service, store, items),
        Command::Export {
            pair,
            review,
            store,
            expected_plan_sha256,
            expected_preview_sha256,
        } => {
            require_writer(service)?;
            review.validate()?;
            let store = output_root(&service.settings.library_root, &store)?;
            (
                pair,
                Some(Export {
                    review,
                    store,
                    expected_plan_sha256,
                    expected_preview_sha256,
                    resume: false,
                }),
            )
        }
    };
    process(service, pair, export)
}

fn process(service: &AgentService, pair: Pair, export: Option<Export>) -> Result<ServiceReply> {
    validate_ids(&pair)?;
    let repo = service.connection(export.is_none())?;
    let tx = storage(repo.connection.unchecked_transaction())?;
    let [left, right] = snapshot(
        service,
        &repo,
        &pair,
        export.as_ref().map(|e| e.review.as_ref()),
    )?;
    storage(tx.commit())?;
    let images = pixels::analyze(
        &left.media,
        &right.media,
        &pair,
        export.as_ref().map(|e| e.review.as_ref()),
    )?;
    let preview = images.comparison()?;
    let preview_sha = sha(&preview);
    let plan = json!({"schema":"bdm-edit-proof-v1","source":left.proof,"target":right.proof,
        "geometry":images.geometry,"difference":images.difference,"preview_sha256":preview_sha});
    let fingerprint = jobs::digest(&plan);
    let Some(Export {
        review,
        store,
        expected_plan_sha256,
        expected_preview_sha256,
        resume,
    }) = export
    else {
        return Ok(ServiceReply {
            metadata: json!({"plan":plan,"plan_sha256":fingerprint,
            "preview_sha256":preview_sha,"panels":["source","target","absolute_rgb_difference"],
            "semantics_verified":false,"files_exported":0,
            "next":{"action":"inspect_alignment_and_changes_before_explicit_export"}}),
            image: Some(ServiceImage {
                bytes: preview.into(),
                mime_type: "image/png",
            }),
            is_error: false,
            vision_tag_vocabulary: None,
        });
    };
    if expected_plan_sha256 != fingerprint || expected_preview_sha256 != preview_sha {
        return Err(conflict());
    }
    let staged = publish::stage(&store, &plan, &review, &images, resume)?;
    // Never hold the catalog writer while decoding, comparing or encoding.
    let _guard = repo.media_lock.lock().map_err(|_| IngestError::Storage)?;
    let tx = storage(Transaction::new_unchecked(
        &repo.connection,
        TransactionBehavior::Immediate,
    ))?;
    let [l, r] = snapshot(service, &repo, &pair, Some(&review))?;
    if l.proof != left.proof || r.proof != right.proof {
        return Err(conflict());
    }
    let receipt = staged.publish(&repo, &store, &fingerprint, pair.media_ids, resume)?;
    storage(tx.commit()).map_err(|_| {
        feedback(
            "recovery_required",
            "The package was published; verify the manifest before retrying the audit.",
            Some(receipt.clone()),
        )
    })?;
    Ok(ServiceReply::success(receipt))
}
