use rmcp::schemars;
use serde::{Deserialize, Serialize};

/// Bounded control-plane operations. Business payloads use the same schemas as
/// the standalone tools; lease credentials never belong inside payload.
#[derive(Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OperationArgs {
    pub operation: String,
    #[serde(default)]
    pub input: serde_json::Value,
}

#[derive(Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ListArgs {
    /// Exact local ID. Omit for an unfiltered list; null is not a valid ID.
    #[serde(default, deserialize_with = "supplied")]
    #[schemars(with = "i64", range(min = 1))]
    pub collection_id: Option<i64>,
    #[serde(default, deserialize_with = "collection_tag")]
    #[schemars(with = "String", length(min = 1))]
    pub collection: Option<String>,
    pub after_id: i64,
    pub limit: Option<usize>,
    /// Media list only. At most 128 reviews examined per call. Follow next_after_id even on empty pages.
    #[serde(default, deserialize_with = "supplied")]
    pub curation_queue: Option<super::tools::curation::Queue>,
}

// Option's default deserializer would turn an explicit null into "list everything".
pub(super) fn supplied<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

pub(super) fn collection_tag<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<String>, D::Error> {
    let tag = String::deserialize(d)?;
    if tag.trim().is_empty() || tag.chars().any(char::is_control) {
        return Err(serde::de::Error::custom("invalid collection tag"));
    }
    Ok(Some(tag))
}

/// Offline lexical check only. Does not make a term eligible for annotation writes.
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ValidateVisualTagsArgs {
    #[schemars(range(min = 1))]
    pub media_id: i64,
    /// At most 64 candidate strings, up to 256 bytes each; returned by input index.
    #[schemars(length(min = 1, max = 64))]
    pub tags: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewArgs {
    pub media_id: i64,
    #[serde(default)]
    pub original: bool,
    /// Optional detail tile: left, top, right, bottom in 0..1000.
    pub bbox_1000_xyxy: Option<[u32; 4]>,
    /// Display-only options. Never resize or recompress stored training images.
    #[serde(default)]
    pub preview: super::preview::PreviewOptions,
}

#[derive(Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CropArgs {
    pub media_id: i64,
    pub expected_sha256: String,
    /// Coordinates are relative to the CURRENT image, not its display thumbnail.
    pub bbox_1000_xyxy: [u32; 4],
    /// Choose one of the existing 17 fixed ratios after inspecting composition.
    #[serde(default)]
    pub ratio: Option<String>,
    /// Echo the inspected preview's SHA when applying a durable crop proposal.
    #[serde(default)]
    pub preview_sha256: Option<String>,
    #[serde(default)]
    pub apply: bool,
    /// Permanently discard the preserved uncropped original after applying the crop.
    #[serde(default)]
    pub overwrite_original: bool,
    pub reason: String,
    pub model: String,
    /// Display-only crop preview options; saved crops remain native-pixel PNG.
    #[serde(default)]
    pub preview: super::preview::PreviewOptions,
}

#[derive(Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreArgs {
    pub media_id: i64,
    pub expected_sha256: String,
    pub reason: String,
    pub model: String,
}

// Standalone and leased annotations share one field definition. Lease-only tools
// cannot accept identity/hash/overwrite fields inside their business payload.
macro_rules! annotation_args {
    ($name:ident { $($extra:tt)* }) => {
    #[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct $name {
    $($extra)*
    /// Visual description only; identities merge locally, artist first. Omit to preserve the existing caption while correcting other requested outputs.
    pub caption: Option<String>,
    /// Complete generic visual tag list. Redundancy cleanup is allowed; preserve distinct visible details. Compare view.tag_vocabulary.baseline_tags; large reductions are blocked for review. Spaces instead of underscores.
    pub tags: Option<Vec<String>>,
    /// Omit to preserve existing regions; [] explicitly clears. Coordinates refer to full current image.
    pub text_regions: Option<Vec<Region>>,
    /// Omit to preserve; [] clears. Only x_ray and cross_section are valid.
    pub special_elements: Option<Vec<String>>,
    /// Optional compound-composition regions. Omit to preserve; [] clears. Use regions for important insets/overlays, not mandatory segmentation of simple images.
    pub visual_regions: Option<Vec<crate::ai::VisualRegion>>,
    /// Complete dense training bundle on the final accepted image; omit to preserve.
    /// A leased job must authorize both caption and regions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub training: Option<crate::ai::TrainingAnnotation>,
    pub reason: String,
    pub model: String,
    }
    };
}
annotation_args!(AnnotationArgs {
    pub media_id: i64,
    pub expected_sha256: String,
    /// Standalone focused recheck: one complete replacement for an existing unlocked instance.
    /// Inspect the full current view first, then a detail tile if needed. Requires
    /// overwrite, expected_annotation_revision and no other annotation outputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_patch: Option<crate::ai::SubjectInstance>,
    /// Echo the latest full view's annotation_revision for standalone training replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_annotation_revision: Option<String>,
    /// Nonempty reasons defer for human review; never delete the image.
    pub review_reasons: Option<Vec<String>>,
    #[serde(default)]
    pub require_final_assessment: bool,
    #[serde(default)]
    pub overwrite: bool,
});
annotation_args!(AnnotationPayload {
    /// Optional measured usage for one actual host inference. Never report the same call twice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_usage: Option<super::vision::HostUsage>,
});

pub type Region = crate::ai::TextRegion;

#[derive(Clone, Copy, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Keep,
    Reject,
    Defer,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AssessmentStage {
    Preliminary,
    #[default]
    Final,
}

#[derive(Clone, Copy, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CropOutcome {
    /// Requires an actual crop whose parent hash is the pending original hash.
    Applied,
    /// Keep original composition only after viewing at least one exact crop preview at the same hash.
    NotImproved,
}

#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RetainedElement {
    Text,
    Watermark,
    Sticker,
    Overlay,
    Logo,
    Signature,
}

macro_rules! assessment_args {
    ($name:ident { $($extra:tt)* }) => {
    #[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct $name {
    $($extra)*
    /// Optional curated screening of the inspected image; never infers scores from tags or popularity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curation: Option<super::tools::curation::Assessment>,
    /// 0..10, or null when no reliable judgement is possible.
    pub aesthetic: Option<f64>,
    pub training_suitability: Option<f64>,
    pub composition: Option<f64>,
    pub detail: Option<f64>,
    pub watermark_present: Option<bool>,
    /// Final current-image inspection inventory. [] means no visible text or overlays;
    /// every declared retained kind needs its own matching BBox evidence at annotation.
    #[serde(default)]
    pub retained_elements: Option<Vec<RetainedElement>>,
    pub style: String,
    pub decision: Decision,
    /// Preliminary stage only. Defers final routing until a safe crop is tried and the actual result reassessed.
    #[serde(default)]
    pub crop_candidate: bool,
    /// Final stage after a pending crop: applied or not_improved. The server verifies the edit/preview evidence.
    pub crop_outcome: Option<CropOutcome>,
    pub reason: String,
    pub model: String,
    }
    };
}
assessment_args!(AssessArgs {
    pub media_id: i64,
    pub expected_sha256: String,
    /// Preliminary results cannot approve or reject; durable jobs own this field.
    #[serde(default)]
    pub stage: AssessmentStage,
});
assessment_args!(AssessmentPayload {
    /// Optional measured usage for one actual host inference. Never report the same call twice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_usage: Option<super::vision::HostUsage>,
    /// Illustration triage only. Report pass, uncertain or the exclusion key from work_view.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screening: Option<String>,
});

#[derive(Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScanArgs {
    /// At most 64 explicit IDs. Scanning never deletes library images.
    pub media_ids: Vec<i64>,
    pub similarity: Option<f32>,
}

#[derive(Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairArgs {
    pub first_id: i64,
    pub second_id: i64,
    /// Same order as first_id, second_id.
    pub expected_sha256: [String; 2],
    /// Null keeps both. Only unedited pixel-identical pending candidates may queue the other for human review.
    pub survivor_id: Option<i64>,
    pub reason: String,
    pub model: String,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteRejectedArgs {
    /// 1..=64 distinct media IDs already queued with decision='reject' in agent_reviews.
    pub media_ids: Vec<i64>,
    /// Legacy request flag; never an approval. Permanent deletion requires trusted local review.
    pub confirm: bool,
    pub reason: String,
    pub model: String,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteMediaArgs {
    /// 1..=64 distinct media IDs to permanently delete from disk and catalog.
    pub media_ids: Vec<i64>,
    /// Optional per-ID current SHA-256 hashes (same order as media_ids) to guard against stale deletes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<Vec<String>>,
    /// Optional surviving media ID outside media_ids to inherit collection, source, and text associations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub survivor_id: Option<i64>,
    /// Legacy request flag; never an approval. Permanent deletion requires trusted local review.
    pub confirm: bool,
    pub reason: String,
    pub model: String,
}

#[derive(Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverwriteMediaArgs {
    pub media_id: i64,
    pub expected_sha256: String,
    /// Absolute path to a local .png/.jpg/.jpeg/.webp image outside library_root to replace stored pixels in place (mutually exclusive with commit_current_edit=true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    /// Permanently overwrite and remove any preserved uncropped original with the current edited image (mutually exclusive with source_path).
    #[serde(default)]
    pub commit_current_edit: bool,
    /// Minimum width and height when replacing from source_path (default 1, valid 1..=16384).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_short_side: Option<u32>,
    /// Composite alpha onto white when replacing with a transparent PNG/WebP (defaults to existing media setting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flatten_transparency: Option<bool>,
    /// Must be true to permanently overwrite files on disk and in catalog.
    pub confirm: bool,
    pub reason: String,
    pub model: String,
}

// A preview with blocked items returns null instead of a usable plan digest.
// Explicitly passing that null must never fall back to the legacy unguarded import.
fn supplied_import_digest<'de, D>(input: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    String::deserialize(input).map(Some)
}

#[derive(Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportLocalArgs {
    /// Opt in for this import only: store eligible oversized images as quality-92 JPEG masters, never remove local originals. Requires dry_run then the matching plan.
    #[serde(default)]
    pub training_master_only: bool,
    /// Inspect a batch without changing media or collections. Requires an existing collection_id.
    #[serde(default)]
    pub dry_run: bool,
    /// Reject changes since dry_run. A checksum is not permission to remove source files.
    #[serde(default, deserialize_with = "supplied_import_digest")]
    #[schemars(with = "String")]
    pub expected_plan_sha256: Option<String>,
    /// 1..=64 distinct absolute paths to local .png/.jpg/.jpeg/.webp image files outside library_root.
    pub paths: Vec<String>,
    /// Existing target collection ID (mutually exclusive with collection).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_id: Option<i64>,
    /// Existing collection tag or new query collection tag (mutually exclusive with collection_id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    /// Optional space-separated artist tag(s) for newly imported images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    /// Optional space-separated character tag(s) for newly imported images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub character: Option<String>,
    /// Optional space-separated general tag(s) for newly imported images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub general_tags: Option<String>,
    /// Optional rating: g, s, q, or e (default g).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<String>,
    /// Minimum width and height in pixels (default 800, valid 1..=16384).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_short_side: Option<u32>,
    /// Composite alpha onto white when importing transparent PNG/WebP (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flatten_transparency: Option<bool>,
    /// Mark newly imported images as keep=true immediately (default false).
    #[serde(default)]
    pub keep: bool,
    pub reason: String,
    pub model: String,
}

#[derive(Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CharacterRelationsStatusArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_ids: Option<Vec<i64>>,
}

#[derive(Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CharacterRelationsDiscoverArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_ids: Option<Vec<i64>>,
    /// Re-check character tags even if already recorded in discovered_characters.
    #[serde(default)]
    pub refresh: bool,
    /// When true, mark non-conflicting Danbooru implications verified immediately;
    /// false (default) queues newly discovered relations for review.
    #[serde(default)]
    pub auto_verify: bool,
}

#[derive(Clone, Copy, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CharacterRelationAction {
    Confirm,
    Reject,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CharacterRelationDecision {
    pub base: String,
    pub variant: String,
    pub action: CharacterRelationAction,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CharacterRelationsDecideArgs {
    pub decisions: Vec<CharacterRelationDecision>,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CharacterOverrideArgs {
    pub media_id: i64,
    pub expected_sha256: String,
    /// Base character tags explicitly preserved on this image despite variant rules.
    #[serde(default)]
    pub keep_bases: Vec<String>,
    /// Base character tags explicitly confirmed redundant on this image despite multi-person counts.
    #[serde(default)]
    pub drop_bases: Vec<String>,
    pub reason: String,
    pub model: String,
}
