//! Typed public envelopes. The existing service remains the sole workflow owner.
use super::{
    params::{AnnotationPayload, AssessmentPayload},
    preview::PreviewOptions,
};
use crate::datasets::TextKind;
use rmcp::schemars;
use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkClaimArgs {
    /// Actual client/worker name. Do not claim more images than you can inspect.
    pub owner: String,
    pub job_id: Option<i64>,
    /// 1..16; default 1. Each image must still be viewed independently.
    pub limit: Option<u32>,
    /// Lease lifetime 30..1800 seconds; default 600.
    pub ttl_seconds: Option<u32>,
    /// Optional idempotent claim receipt. Reuse only for the same owner/scope;
    /// an empty result stays empty until a new request ID is used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkNextArgs {
    pub owner: String,
    pub job_id: Option<i64>,
    pub ttl_seconds: Option<u32>,
    /// One request claims at most one image. Retry this exact ID after an
    /// interrupted response; use a new ID to advance to another image.
    pub request_id: String,
    #[serde(default = "PreviewOptions::compact")]
    pub preview: PreviewOptions,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplyViewPayload {
    pub crop: CropApplyPayload,
    #[serde(default = "PreviewOptions::compact")]
    pub preview: PreviewOptions,
}
pub type WorkApplyViewArgs = WorkWriteArgs<ApplyViewPayload>;

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FinishPayload {
    /// Optional owner for one same-job claim and preview after a terminal save.
    /// Omit when stopping. Retries reuse the original claim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_owner: Option<String>,
    /// Final judgement only: crop_candidate must be false. Preview/apply any
    /// needed crop and view the saved current image before this call.
    pub assessment: AssessmentPayload,
    /// Required for KEEP, forbidden for REJECT/DEFER. Requested visual outputs
    /// only; identities and overwrite policy remain server-owned.
    pub annotation: Option<AnnotationPayload>,
}
pub type WorkFinishArgs = WorkWriteArgs<FinishPayload>;

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ViewPayload {
    pub original: bool,
    /// Detail tile in CURRENT image 0..1000 coordinates. A tile/original does
    /// not replace viewing the full current image before a visual decision.
    pub bbox_1000_xyxy: Option<[u32; 4]>,
    pub preview: PreviewOptions,
}
impl Default for ViewPayload {
    fn default() -> Self {
        Self {
            original: false,
            bbox_1000_xyxy: None,
            preview: PreviewOptions::compact(),
        }
    }
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkViewArgs {
    pub work_id: i64,
    pub lease_token: String,
    pub generation: i64,
    #[serde(default)]
    pub payload: ViewPayload,
}

#[derive(Clone, Copy, Deserialize, Serialize, schemars::JsonSchema)]
pub enum CropRatio {
    #[serde(rename = "21:9")]
    Wide21_9,
    #[serde(rename = "2:1")]
    Wide2_1,
    #[serde(rename = "16:9")]
    Wide16_9,
    #[serde(rename = "16:10")]
    Wide16_10,
    #[serde(rename = "3:2")]
    Wide3_2,
    #[serde(rename = "7:5")]
    Wide7_5,
    #[serde(rename = "4:3")]
    Wide4_3,
    #[serde(rename = "5:4")]
    Wide5_4,
    #[serde(rename = "1:1")]
    Square,
    #[serde(rename = "4:5")]
    Tall4_5,
    #[serde(rename = "3:4")]
    Tall3_4,
    #[serde(rename = "5:7")]
    Tall5_7,
    #[serde(rename = "2:3")]
    Tall2_3,
    #[serde(rename = "10:16")]
    Tall10_16,
    #[serde(rename = "9:16")]
    Tall9_16,
    #[serde(rename = "1:2")]
    Tall1_2,
    #[serde(rename = "9:21")]
    Tall9_21,
}

macro_rules! crop_payload {
    ($name:ident { $($extra:tt)* }) => {
        #[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            /// [left,top,right,bottom], integers 0..1000 relative to CURRENT pixels.
            pub bbox_1000_xyxy: [u32; 4],
            pub ratio: CropRatio,
            /// Explain how this proposal preserves the actual visible composition.
            pub reason: String,
            pub model: String,
            $($extra)*
        }
    };
}
#[derive(Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CropComposition {
    /// Full current-image xyxy in 0..1000. Every protected rectangle must fit after alignment.
    pub protected_regions: Vec<[u32; 4]>,
    /// Full current-image xyxy in 0..1000. Must be disjoint from the final native selection.
    pub removed_regions: Vec<[u32; 4]>,
    pub predicted_benefits: Vec<String>,
    pub risks: Vec<String>,
}

crop_payload!(CropPreviewPayload {
    /// Optional visual rationale for the candidate. A second distinct preview enables A/B comparison.
    #[serde(skip_serializing_if="Option::is_none")]
    pub composition: Option<CropComposition>,
    #[serde(default="PreviewOptions::compact")]
    pub preview: PreviewOptions,
});
crop_payload!(CropApplyPayload {
    /// Echo the exact inspected crop preview's SHA, never a display file hash.
    pub preview_sha256: String,
    /// Optional measured host usage for the crop decision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_usage: Option<super::vision::HostUsage>,
});

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkPreviewArgs {
    pub work_id: i64,
    pub lease_token: String,
    pub generation: i64,
    pub expected_sha256: String,
    pub payload: CropPreviewPayload,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkWriteArgs<P> {
    pub work_id: i64,
    pub lease_token: String,
    pub generation: i64,
    pub expected_sha256: String,
    /// Unique for this exact write; reuse only when retrying identical arguments.
    pub request_id: String,
    pub payload: P,
}
pub type WorkApplyArgs = WorkWriteArgs<CropApplyPayload>;
pub type WorkAssessArgs = WorkWriteArgs<AssessmentPayload>;
pub type WorkAnnotateArgs = WorkWriteArgs<AnnotationPayload>;

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkControlAction {
    Heartbeat,
    Release,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkControlArgs {
    pub action: WorkControlAction,
    pub work_id: i64,
    pub lease_token: String,
    pub generation: i64,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobMode {
    Curate,
    Annotate,
    Bucket,
    Export,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    Caption,
    Tags,
    Regions,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ExportLayout {
    Flat,
    MultiResolution,
}
macro_rules! job_plan_args {
    ($name:ident { $($extra:tt)* }) => {
        #[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            pub mode: JobMode,
            /// Optional external-host routing and per-job Agent lease limit. Curate/annotate only.
            #[serde(default, deserialize_with="super::params::supplied", skip_serializing_if="Option::is_none")]
            #[schemars(with="super::vision::Profile")]
            pub vision_agent: Option<super::vision::Profile>,
            /// Curate only. Enable the illustration preset and require this aesthetic minimum (0..10).
            #[serde(skip_serializing_if="Option::is_none")]
            pub illustration_minimum: Option<f64>,
            /// Choose one scope: 1..10000 distinct media IDs, collection_id or a unique exact collection tag.
            #[serde(default, deserialize_with="super::params::supplied", skip_serializing_if="Option::is_none")]
            #[schemars(with="Vec<i64>",length(min=1,max=10000))]
            pub media_ids: Option<Vec<i64>>,
            #[serde(default, deserialize_with="super::params::collection_tag", skip_serializing_if="Option::is_none")]
            #[schemars(with="String",length(min=1))]
            pub collection: Option<String>,
            #[serde(default, deserialize_with="super::params::supplied", skip_serializing_if="Option::is_none")]
            #[schemars(with="i64",range(min=1))]
            pub collection_id: Option<i64>,
            /// Bucket only: all members of this exact virtual dataset revision.
            #[serde(default, deserialize_with="super::params::supplied", skip_serializing_if="Option::is_none")]
            #[schemars(with="crate::datasets::freeze::Scope")]
            pub(crate) dataset: Option<crate::datasets::freeze::Scope>,
            #[serde(skip_serializing_if="Option::is_none")]
            pub outputs: Option<Vec<OutputKind>>,
            #[serde(default)]
            pub overwrite: bool,
            /// Export only: absolute directory, text_kind required; flat by default.
            #[serde(skip_serializing_if="Option::is_none")]
            pub destination: Option<String>,
            #[serde(skip_serializing_if="Option::is_none")]
            pub text_kind: Option<TextKind>,
            #[serde(skip_serializing_if="Option::is_none")]
            pub export_layout: Option<ExportLayout>,
            #[serde(default)]
            pub include_items: bool,
            $($extra)*
        }
    };
}
job_plan_args!(JobPlanArgs {});
job_plan_args!(JobSubmitArgs {
    pub request_id: String,
    #[serde(skip_serializing_if="Option::is_none")]
    pub expected_plan_sha256: Option<String>,
});
#[derive(Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct JobsListArgs {
    pub after_id: i64,
    pub limit: Option<u32>,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobStatusArgs {
    pub job_id: i64,
    #[serde(default)]
    pub after_id: i64,
    pub limit: Option<u32>,
    #[serde(default)]
    pub include_plan: bool,
    /// Aggregate optional host reports from successful write receipts for this job.
    #[serde(default)]
    pub include_usage: bool,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobAction {
    Pause,
    Resume,
    Retry,
    Cancel,
    HandoffHuman,
    HandoffAgent,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobControlArgs {
    pub job_id: i64,
    pub action: JobAction,
}
#[derive(Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmptyArgs {}

#[derive(Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobTickArgs {
    /// If set, advance one local item of only this exact job.
    #[serde(
        default,
        deserialize_with = "super::params::supplied",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "i64", range(min = 1))]
    pub job_id: Option<i64>,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(tag = "operation", content = "input", deny_unknown_fields)]
#[schemars(extend("type" = "object"))]
pub enum JobRequest {
    #[serde(rename = "job_plan")]
    Plan(JobPlanArgs),
    #[serde(rename = "job_submit")]
    Submit(JobSubmitArgs),
    #[serde(rename = "jobs_list")]
    List(JobsListArgs),
    #[serde(rename = "job_status")]
    Status(JobStatusArgs),
    #[serde(rename = "job_control")]
    Control(JobControlArgs),
    /// Advance queued work, including explicitly authorized pipeline screening.
    #[serde(rename = "jobs_tick")]
    Tick(JobTickArgs),
}

#[derive(Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DownloadMode {
    #[default]
    Automatic,
    Danbooru,
    #[serde(alias = "safedanbooru")]
    Safebooru,
    Gelbooru,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DownloadSubmitArgs {
    /// Only for this explicitly sourced job. Oversized eligible downloads are stored as JPEG masters, not archived originals; remote originals may expire.
    #[serde(default)]
    pub training_master_only: bool,
    pub request_id: String,
    pub collection_id: i64,
    /// Safebooru is safebooru.donmai.us, General-only with no fallback.
    #[serde(default)]
    pub source: DownloadMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum_short_side: Option<u32>,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DownloadRefreshArgs {
    pub request_id: String,
    /// Latest completed non-pipeline download in this chain.
    pub download_id: i64,
    /// Must match the completed scope, not a new collection.
    pub collection_id: i64,
    /// Must match the pinned source. Automatic and fallback runs are ineligible.
    pub source: RefreshSource,
}
#[derive(Clone, Copy, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RefreshSource {
    Danbooru,
    #[serde(alias = "safedanbooru")]
    Safebooru,
    Gelbooru,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionAction {
    Pause,
    Resume,
    Cancel,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum DownloadSubscriptionArgs {
    Create {
        request_id: String,
        download_id: i64,
        collection_id: i64,
        source: RefreshSource,
        /// Seconds between refresh starts (30 minutes to 30 days).
        #[schemars(range(min = 1800, max = 2592000))]
        interval_seconds: i64,
    },
    List {
        #[serde(skip_serializing_if = "Option::is_none")]
        after_id: Option<i64>,
    },
    /// Schedules, their head counters and one bounded page of recent downloads.
    Dashboard {
        #[serde(skip_serializing_if = "Option::is_none")]
        after_id: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        before_download_id: Option<i64>,
    },
    Control {
        subscription_id: i64,
        command: SubscriptionAction,
        #[serde(skip_serializing_if = "Option::is_none")]
        expected_version: Option<String>,
    },
    /// Change the period, without activating paused or copied schedules.
    Reschedule {
        subscription_id: i64,
        expected_version: String,
        #[schemars(range(min = 1800, max = 2592000))]
        interval_seconds: i64,
    },
    /// Make the listed active schedules due; only an opted-in daemon can claim.
    Expedite {
        #[schemars(length(min = 1, max = 64))]
        items: Vec<SubscriptionRevision>,
    },
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionRevision {
    pub subscription_id: i64,
    pub expected_version: String,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DownloadQuerySubmitArgs {
    /// Only for this explicitly sourced job. Oversized eligible downloads are stored as JPEG masters, not archived originals; remote originals may expire.
    #[serde(default)]
    pub training_master_only: bool,
    pub request_id: String,
    /// Booru tag query joined with spaces (AND), e.g. "kay_(arknights)".
    pub query: String,
    /// Safebooru is safebooru.donmai.us, General-only with no fallback.
    #[serde(default)]
    pub source: DownloadMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum_short_side: Option<u32>,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PixivDownloadSubmitArgs {
    pub request_id: String,
    pub user_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum_short_side: Option<u32>,
    /// Limit to this many newest artwork entries. Each entry can have multiple pages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_works: Option<u32>,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct XPreflightArgs {
    /// HTTPS X/Twitter post links. One invalid URL rejects the entire batch.
    #[schemars(length(min = 1, max = 100))]
    pub links: Vec<String>,
    /// Optional scenario limit, not authorization or a full cost estimate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_read_budget_microusd: Option<u32>,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DownloadStatusArgs {
    pub download_id: i64,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DownloadAction {
    Pause,
    Resume,
    Retry,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DownloadControlArgs {
    pub download_id: i64,
    pub action: DownloadAction,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(tag = "operation", content = "input", deny_unknown_fields)]
#[schemars(extend("type" = "object"))]
pub enum DownloadRequest {
    #[serde(rename = "download_submit")]
    Submit(DownloadSubmitArgs),
    #[serde(rename = "download_refresh")]
    Refresh(DownloadRefreshArgs),
    #[serde(rename = "download_subscription")]
    Subscription(DownloadSubscriptionArgs),
    #[serde(rename = "download_query_submit")]
    QuerySubmit(DownloadQuerySubmitArgs),
    #[serde(rename = "download_pixiv_submit")]
    PixivSubmit(PixivDownloadSubmitArgs),
    #[serde(rename = "download_x_preflight")]
    XPreflight(XPreflightArgs),
    #[serde(rename = "download_status")]
    Status(DownloadStatusArgs),
    #[serde(rename = "download_control")]
    Control(DownloadControlArgs),
}

#[derive(Clone, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DoctorArgs {
    pub probe_runtime: bool,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaIdArgs {
    pub media_id: i64,
    /// Current full-image digest. Required when sending composition observations.
    pub expected_sha256: Option<String>,
    /// Optional observed regions: protect subjects, avoid dispensable edges.
    /// Geometry only; neither this query nor the suggested boxes authorize an edit.
    pub composition: Option<CropComposition>,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkLeaseArgs {
    pub work_id: i64,
    pub lease_token: String,
    pub generation: i64,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QualityScan {
    /// 1..64 distinct current media IDs. Local only.
    pub media_ids: Vec<i64>,
    pub minimum_short_side: Option<u32>,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AestheticScan {
    /// 1..20 IDs. Runs local checks first. No upload unless explicitly authorized.
    pub media_ids: Vec<i64>,
    pub minimum_short_side: Option<u32>,
    pub illustration_minimum: Option<f64>,
    #[serde(default)]
    pub allow_google_upload: bool,
}

/// Portable local screening thresholds. No query, credentials, upload permission or cost budget.
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScreeningRecipe {
    #[schemars(range(min = 1, max = 1))]
    pub version: u32,
    #[schemars(range(min = 1, max = 16384))]
    pub minimum_short_side: u32,
    #[schemars(range(min = 0, max = 10))]
    pub illustration_minimum: f64,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(extend("type" = "object"))]
pub enum Pipeline {
    /// Validate/export screening settings. No download, job, upload or permission grant.
    PreviewRecipe {
        recipe: Option<ScreeningRecipe>,
    },
    Submit {
        request_id: String,
        query: String,
        #[serde(default)]
        source: DownloadMode,
        /// Reuse a previewed recipe instead of the two legacy threshold fields.
        recipe: Option<ScreeningRecipe>,
        minimum_short_side: Option<u32>,
        illustration_minimum: Option<f64>,
        /// Explicit permission to send passing originals to Google. Defaults to local + Agent.
        #[serde(default)]
        allow_google_upload: bool,
        /// Hard per-pipeline request budget. Required with upload permission.
        max_uploads: Option<u32>,
    },
    Status {
        download_id: i64,
        /// Omit for counts only. Set 0 for the first page of 24 results.
        after_id: Option<i64>,
    },
    Advance {
        download_id: i64,
    },
    Retry {
        download_id: i64,
    },
}

#[derive(Clone, Copy, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovedCleanupAction {
    Status,
    Advance,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovedCleanupArgs {
    pub action: ApprovedCleanupAction,
    /// Exact one-time-delivered local approval capability. Not a numeric job ID.
    #[schemars(length(min = 64, max = 64))]
    pub capability: String,
}

pub const SCHEMA_OPERATIONS: &[&str] = &[
    "pipeline",
    "quality_scan",
    "aesthetic_scan",
    "policy",
    "doctor",
    "status",
    "changes",
    "catalog_health",
    "collections",
    "dataset",
    "list",
    "view",
    "validate_visual_tags",
    "crop",
    "restore",
    "annotate",
    "assess",
    "scan",
    "pair",
    "edit_pair",
    "gallery_recipe",
    "recycle",
    "approved_cleanup",
    "delete_rejected",
    "delete_media",
    "overwrite_media",
    "import_local",
    "character_relations_status",
    "character_relations_discover",
    "character_relations_decide",
    "character_override",
    "bucket_plan",
    "artist",
    "artist_edit",
    "job_plan",
    "job_submit",
    "jobs_list",
    "job_status",
    "job_control",
    "jobs_tick",
    "download_submit",
    "download_refresh",
    "download_subscription",
    "download_query_submit",
    "download_pixiv_submit",
    "download_x_preflight",
    "download_status",
    "download_control",
    "work_claim",
    "work_view",
    "work_preview",
    "work_apply",
    "work_assess",
    "work_annotate",
    "work_heartbeat",
    "work_release",
    "work_next",
    "work_apply_view",
    "work_finish",
];

/// Pure schema discovery: no catalog, filesystem, credentials or network access.
pub fn operation_schema(operation: &str) -> Option<serde_json::Value> {
    use super::params::*;
    macro_rules! schema {
        ($t:ty) => {
            serde_json::to_value(schemars::schema_for!($t)).ok()
        };
    }
    match operation {
        "policy" | "status" | "catalog_health" => schema!(EmptyArgs),
        "jobs_tick" => schema!(JobTickArgs),
        "doctor" => schema!(DoctorArgs),
        "quality_scan" => schema!(QualityScan),
        "aesthetic_scan" => schema!(AestheticScan),
        "pipeline" => schema!(Pipeline),
        "changes" => schema!(super::changes::ChangesArgs),
        "collections" | "list" => schema!(ListArgs),
        "dataset" => schema!(crate::datasets::Command),
        "view" => schema!(ViewArgs),
        "validate_visual_tags" => schema!(ValidateVisualTagsArgs),
        "crop" => schema!(CropArgs),
        "restore" => schema!(RestoreArgs),
        "annotate" => schema!(AnnotationArgs),
        "assess" => schema!(AssessArgs),
        "scan" => schema!(ScanArgs),
        "pair" => schema!(PairArgs),
        "edit_pair" => schema!(super::edit_pair::Command),
        "gallery_recipe" => schema!(super::gallery_recipe::Request),
        "recycle" => schema!(super::recycle::Command),
        "approved_cleanup" => schema!(ApprovedCleanupArgs),
        "delete_rejected" => schema!(DeleteRejectedArgs),
        "delete_media" => schema!(DeleteMediaArgs),
        "overwrite_media" => schema!(OverwriteMediaArgs),
        "import_local" => schema!(ImportLocalArgs),
        "character_relations_status" => schema!(CharacterRelationsStatusArgs),
        "character_relations_discover" => schema!(CharacterRelationsDiscoverArgs),
        "character_relations_decide" => schema!(CharacterRelationsDecideArgs),
        "character_override" => schema!(CharacterOverrideArgs),
        "bucket_plan" => schema!(MediaIdArgs),
        "artist" => schema!(crate::artists::Query),
        "artist_edit" => schema!(crate::artists::Edit),
        "job_plan" => schema!(JobPlanArgs),
        "job_submit" => schema!(JobSubmitArgs),
        "jobs_list" => schema!(JobsListArgs),
        "job_status" => schema!(JobStatusArgs),
        "job_control" => schema!(JobControlArgs),
        "download_submit" => schema!(DownloadSubmitArgs),
        "download_refresh" => schema!(DownloadRefreshArgs),
        "download_subscription" => schema!(DownloadSubscriptionArgs),
        "download_query_submit" => schema!(DownloadQuerySubmitArgs),
        "download_pixiv_submit" => schema!(PixivDownloadSubmitArgs),
        "download_x_preflight" => schema!(XPreflightArgs),
        "download_status" => schema!(DownloadStatusArgs),
        "download_control" => schema!(DownloadControlArgs),
        "work_claim" => schema!(WorkClaimArgs),
        "work_view" => schema!(WorkViewArgs),
        "work_preview" => schema!(WorkPreviewArgs),
        "work_apply" => schema!(WorkApplyArgs),
        "work_assess" => schema!(WorkAssessArgs),
        "work_annotate" => schema!(WorkAnnotateArgs),
        "work_heartbeat" | "work_release" => schema!(WorkLeaseArgs),
        "work_next" => schema!(WorkNextArgs),
        "work_apply_view" => schema!(WorkApplyViewArgs),
        "work_finish" => schema!(WorkFinishArgs),
        _ => None,
    }
}
