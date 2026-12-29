//! Local stdio MCP adapter. The client supplies the vision/reasoning model.
mod admission;
pub mod budget;
mod changes;
mod collection_scope;
mod composite;
pub mod contract;
mod control_params;
mod desktop_edit;
pub use desktop_edit::DesktopEdit;
pub(crate) mod downloads;
mod edit_pair;
mod gallery_recipe;
mod health;
pub mod history;
pub mod jobs;
pub mod monitor;
mod params;
mod pipeline;
mod preview;
pub(crate) mod recycle;
pub mod service;
pub mod source_use;
pub mod standby;
mod state;
pub mod storage;
mod tools;
mod vision;
pub use edit_pair::isolated_edit_output;
pub use recycle::DesktopDecision;
pub use service::{AgentService, ServiceReply};
pub use state::{snapshot, AgentSnapshot, CatalogObserver};
pub use tools::DeletionReview;
pub use vision::dispatch::{VisionOutcome, VisionTelemetry};
#[cfg(test)]
mod tests;
#[cfg(test)]
mod transport_tests;

// Link-only preflights have no access to the download queue.
mod x_preflight;

use crate::catalog::SqliteCatalog;
use bdm_ports::IngestError;
use control_params::*;
pub use control_params::{operation_schema, SCHEMA_OPERATIONS};
use params::*;
use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router, ServerHandler, ServiceExt,
};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

fn mcp_reply(reply: ServiceReply) -> CallToolResult {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut contents = vec![ContentBlock::text(reply.metadata.to_string())];
    if let Some(image) = reply.image {
        contents.push(ContentBlock::image(
            STANDARD.encode(image.bytes.as_ref()),
            image.mime_type,
        ));
    }
    if reply.is_error {
        CallToolResult::error(contents)
    } else {
        CallToolResult::success(contents)
    }
}

fn overloaded() -> CallToolResult {
    mcp_reply(ServiceReply::error(json!({
        "error": {
            "code": "server_busy",
            "message": "This request did not start. Retry after an in-flight BDM operation completes.",
            "retryable": true
        }
    })))
}

pub const POLICY: &str = include_str!("policy.txt");

#[derive(Clone)]
pub struct AgentServer {
    service: AgentService,
    delegated: standby::Session,
    standby_jobs: Option<std::sync::mpsc::Sender<i64>>,
    tool_router: ToolRouter<Self>,
    admission: admission::Admission,
}

type CropPreviews = std::collections::BTreeMap<(i64, String, [u32; 4]), (String, String)>;
struct Settings {
    project_root: PathBuf,
    library_root: PathBuf,
    writes: bool,
    permit: Option<(i64, String, i64)>,
    seen: Mutex<std::collections::BTreeSet<String>>,
    previews: Mutex<CropPreviews>,
    preview_cache: std::sync::Arc<Mutex<preview::Cache>>,
}

impl AgentServer {
    async fn execute_operation(
        &self,
        operation: String,
        input: serde_json::Value,
    ) -> CallToolResult {
        let Some(permit) = self.admission.operation(&operation) else {
            return overloaded();
        };
        let service = self.service.clone();
        let delegated = self.delegated.clone();
        let standby_jobs = self.standby_jobs.clone();
        match tokio::task::spawn_blocking(move || {
            // Dropping the caller future must not return capacity while
            // the blocking worker still owns the underlying operation.
            let _permit = permit;
            let start = operation == "job_standby"
                && input["confirm"] == true
                && matches!(
                    input["action"].as_str(),
                    Some(
                        "configure"
                            | "handoff"
                            | "quota"
                            | "disconnected"
                            | "cooperate"
                            | "retry_lost"
                    )
                );
            let reply = service.execute(&operation, input);
            if !reply.is_error && start {
                if let (Some(worker), Some(job)) = (standby_jobs, reply.metadata["job_id"].as_i64())
                {
                    let _ = worker.send(job);
                }
            }
            if !reply.is_error
                && matches!(
                    operation.as_str(),
                    "work_claim" | "work_next" | "work_finish"
                )
            {
                delegated.observe(&reply.metadata);
            }
            mcp_reply(reply)
        })
        .await
        {
            Ok(reply) => reply,
            Err(_) => mcp_reply(ServiceReply::error(
                json!({"error":{"code":"worker_failed","message":"Inspect job status before retrying a write"}}),
            )),
        }
    }

    pub fn open(
        catalog: &Path,
        project_root: &Path,
        library_root: &Path,
        writes: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::open_with_resources(
            catalog,
            project_root,
            library_root,
            writes,
            Default::default(),
        )
    }

    fn open_with_resources(
        catalog: &Path,
        project_root: &Path,
        library_root: &Path,
        writes: bool,
        resources: bdm_config::AgentResources,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Ok(Self {
            service: AgentService::open_with_resources(
                catalog,
                project_root,
                library_root,
                writes,
                resources,
            )?,
            tool_router: Self::tool_router(),
            delegated: standby::Session::default(),
            standby_jobs: None,
            admission: admission::Admission::new(resources),
        })
    }

    async fn task<F>(&self, read_only: bool, task: F) -> CallToolResult
    where
        F: FnOnce(&mut SqliteCatalog, &Settings) -> Result<ServiceReply, IngestError>
            + Send
            + 'static,
    {
        let Some(permit) = self.admission.work() else {
            return overloaded();
        };
        let service = self.service.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut repo = service.connection(read_only)?;
            let settings = &service.settings;
            let outcome = task(&mut repo, settings);
            if let Err(error) = &outcome {
                // Keep validation failures diagnosable without recording pixels,
                // credentials or the full submitted training text.
                if settings.writes {
                    let _ = repo.audit(
                        "agent_tool_error",
                        &json!({"error_kind":contract::ErrorKind::classify(error)}).to_string(),
                    );
                }
            }
            outcome.map(mcp_reply)
        })
        .await;
        match outcome {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => mcp_reply(tools::error_result(error)),
            Err(_) => CallToolResult::error(vec![ContentBlock::text(
                "Local tool failed; inspect the image again before retrying.",
            )]),
        }
    }
}

fn operation_tool(operation: &str) -> &'static str {
    match operation {
        "pipeline" => "bdm_pipeline",
        "artist" => "bdm_artist",
        "changes" => "bdm_changes",
        "catalog_health" => "bdm_catalog_health",
        "quality_scan" => "bdm_quality_scan",
        "aesthetic_scan" => "bdm_aesthetic_scan",
        "work_next" => "bdm_work_next",
        "work_apply_view" => "bdm_work_apply_view",
        "work_finish" => "bdm_work_finish",
        "work_claim" => "bdm_work_claim",
        "work_view" => "bdm_work_view",
        "work_preview" => "bdm_work_preview",
        "work_apply" => "bdm_work_apply",
        "work_assess" => "bdm_work_assess",
        "work_annotate" => "bdm_work_annotate",
        "work_heartbeat" | "work_release" => "bdm_work_control",
        "job_plan" | "job_submit" | "jobs_list" | "job_status" | "job_control" | "job_standby"
        | "jobs_tick" => "bdm_job",
        "download_submit"
        | "download_refresh"
        | "download_subscription"
        | "download_query_submit"
        | "download_pixiv_submit"
        | "download_x_preflight"
        | "download_status"
        | "download_control" => "bdm_download",
        "edit_pair" => "bdm_edit_pair",
        "gallery_recipe" => "bdm_gallery_recipe",
        "recycle" => "bdm_recycle",
        "delete_rejected" => "bdm_delete_rejected",
        "delete_media" => "bdm_delete_media",
        "overwrite_media" => "bdm_overwrite_media",
        "import_local" => "bdm_import_local",
        _ => "bdm_agent",
    }
}

#[tool_router]
impl AgentServer {
    #[tool(
        description = "Queue a tag download once and prepare only newly imported IDs for curation. preview_recipe validates portable screening thresholds without starting work or granting permissions. Submit with request_id and query. Status returns the saved recipe. Daemon runs the queue; without it call advance for this download_id. Status returns job_id and counts. Default is local dedup, quality, preferences then Agent triage. Google uploads require explicit permission and max_uploads. Never deletes, crops or exports automatically."
    )]
    async fn bdm_pipeline(&self, Parameters(args): Parameters<Pipeline>) -> CallToolResult {
        self.execute_operation("pipeline".into(), json!(args)).await
    }

    #[tool(
        description = "Check 1..64 scoped IDs locally for integrity, dimensions, contrast, unresolved duplicate pairs and tag exclusions. Returns compact reasons and eligible IDs, no image transfer or edits."
    )]
    async fn bdm_quality_scan(&self, Parameters(args): Parameters<QualityScan>) -> CallToolResult {
        self.execute_operation("quality_scan".into(), json!(args))
            .await
    }

    #[tool(
        description = "Check 1..20 IDs with local gates and reusable Gemini scores. Cache only by default. allow_google_upload requests screening, not permission. Each new upload requires a trusted single-use host approval; Google may charge. No annotation or deletion."
    )]
    async fn bdm_aesthetic_scan(
        &self,
        Parameters(args): Parameters<AestheticScan>,
    ) -> CallToolResult {
        self.execute_operation("aesthetic_scan".into(), json!(args))
            .await
    }

    #[tool(
        description = "Claim ONE image and return its current pixels plus work lease in one call. request_id makes retries return the same claim, never silently claim another image. Use a new ID to advance; an empty claim remains empty on replay. Inspect the image before any decision. Expired/released lease replays fail rather than reclaim. Always sends pixels; display-only JPEG by default."
    )]
    async fn bdm_work_next(&self, Parameters(args): Parameters<WorkNextArgs>) -> CallToolResult {
        self.execute_operation("work_next".into(), json!(args))
            .await
    }

    #[tool(
        description = "Apply the exact inspected crop and return the NEW current pixels in one call. Echo crop ratio/bbox/preview_sha256; saves native PNG. Inspect this returned image before final assessment. If view fails, applied=true/apply_result still reports the saved crop: resume viewing, never recrop blindly. Identical retries reuse the apply receipt."
    )]
    async fn bdm_work_apply_view(
        &self,
        Parameters(args): Parameters<WorkApplyViewArgs>,
    ) -> CallToolResult {
        self.execute_operation("work_apply_view".into(), json!(args))
            .await
    }

    #[tool(
        description = "Finish a viewed image. Optionally set payload.next_owner to receive the next same-job image in next_item after terminal success. Inspect it before any decision. Retry identical arguments to recover the same claim. KEEP requires annotation; REJECT/DEFER forbid it; crop_candidate must be false. Server runs existing checks in order. These are separate recoverable writes: assessment may save even if annotation fails. Read both phase results; correct missing outputs via work_annotate. Exact retries resume/replay child receipts; changed inputs need a new ID. Never skips crop preview or post-crop inspection."
    )]
    async fn bdm_work_finish(
        &self,
        Parameters(args): Parameters<WorkFinishArgs>,
    ) -> CallToolResult {
        self.execute_operation("work_finish".into(), json!(args))
            .await
    }
    #[tool(
        description = "Plan, submit, inspect or control durable jobs. Choose media_ids, collection_id or one exact collection tag, never combined. For local bucketing, choose a whole virtual dataset by exact ID/revision and confirm the inspected plan SHA. Resume only requested outputs. jobs_tick advances one job_id. job_standby action show reads the batch grant, limits and receipts. Configure, transfer or retry a lost paid result only with explicit user permission. Use check with the original request_id for billing uncertainty, never resubmit inference to check."
    )]
    async fn bdm_job(&self, Parameters(args): Parameters<JobRequest>) -> CallToolResult {
        let request = json!(args);
        self.execute_operation(
            request["operation"].as_str().unwrap().into(),
            request["input"].clone(),
        )
        .await
    }

    #[tool(
        description = "Submit/control source downloads; inspect progress by download_id. Use download_query_submit to create/reuse a Booru tag query collection (e.g. \"kay_(arknights)\"), download_submit for an existing collection_id, or download_pixiv_submit with the numeric artist user_id and optional max_works. download_refresh queues only newer post IDs for the latest completed fixed-source Booru run. Use download_subscription to manage opt-in daemon schedules. download_x_preflight only checks X post links offline and never queues a transfer. Safebooru is the General-only Danbooru entrance. The daemon/jobs_tick runs queued transfers."
    )]
    async fn bdm_download(&self, Parameters(args): Parameters<DownloadRequest>) -> CallToolResult {
        let request = json!(args);
        self.execute_operation(
            request["operation"].as_str().unwrap().into(),
            request["input"].clone(),
        )
        .await
    }

    #[tool(
        description = "Claim a small batch of independent leased images after local preflight. Each item returns work_id, lease_token, generation, expected_sha256 and stage. View each current image before deciding; never substitute source tags for inspection."
    )]
    async fn bdm_work_claim(&self, Parameters(args): Parameters<WorkClaimArgs>) -> CallToolResult {
        let mut args = args;
        if args.limit.is_none() {
            args.limit = Some(1);
        }
        self.execute_operation("work_claim".into(), json!(args))
            .await
    }

    #[tool(
        description = "See a leased current image; first full view always sends pixels. Default display is 1024-edge JPEG, stored training pixels unchanged. Use PNG or 2048/detail tiles for small text. An original/tile does not authorize unseen current pixels. known_preview_token suppresses a repeat only after this lease's full view; omit it if the client lost the image."
    )]
    async fn bdm_work_view(&self, Parameters(args): Parameters<WorkViewArgs>) -> CallToolResult {
        self.execute_operation("work_view".into(), json!(args))
            .await
    }

    #[tool(
        description = "Read manually registered artist identities and local collection memberships. Account IDs are strings, not post numbers. Names do not imply identity; membership does not grant reuse rights.",
        annotations(read_only_hint = true)
    )]
    async fn bdm_artist(
        &self,
        Parameters(query): Parameters<crate::artists::Query>,
    ) -> CallToolResult {
        self.execute_operation("artist".into(), json!(query)).await
    }

    #[tool(
        description = "Propose and SEE a crop after inspecting the full current image, in the server's crop stage. Select one exact preset ratio and CURRENT-image bbox; preserve expression/composition, crop edge watermarks only when safe. Returns preview_sha256; inspect the returned image before apply. Display encoding never changes native PNG crop pixels."
    )]
    async fn bdm_work_preview(
        &self,
        Parameters(args): Parameters<WorkPreviewArgs>,
    ) -> CallToolResult {
        self.execute_operation("work_preview".into(), json!(args))
            .await
    }

    #[tool(
        description = "Apply the exact inspected crop proposal, echoing its ratio/bbox/preview_sha256. Saves native-pixel PNG with the verified original preserved. Never guess a preview hash. After saving, view the NEW current image before final assessment or annotation."
    )]
    async fn bdm_work_apply(&self, Parameters(args): Parameters<WorkApplyArgs>) -> CallToolResult {
        self.execute_operation("work_apply".into(), json!(args))
            .await
    }

    #[tool(
        description = "Assess inspected leased current pixels. The SERVER owns preliminary/final stage. In triage set crop_candidate=true only for useful composition-preserving cropping; after a crop outcome report applied/not_improved with real evidence. Final KEEP requires retained_elements (including [] only after observing none). Reject queues human review, never deletes."
    )]
    async fn bdm_work_assess(
        &self,
        Parameters(args): Parameters<WorkAssessArgs>,
    ) -> CallToolResult {
        self.execute_operation("work_assess".into(), json!(args))
            .await
    }

    #[tool(
        description = "Save requested caption/tags/regions for the inspected final image. The SERVER owns image identity, overwrite policy and assessment requirements. Artist/character names merge locally; produce visual content only. Remove redundancy while preserving distinct visible detail; compare view.tag_vocabulary.baseline_tags. Omitted regions preserve, [] clears. Same-call verification/readback; correct only rejected/missing outputs with a new request_id."
    )]
    async fn bdm_work_annotate(
        &self,
        Parameters(args): Parameters<WorkAnnotateArgs>,
    ) -> CallToolResult {
        self.execute_operation("work_annotate".into(), json!(args))
            .await
    }

    #[tool(
        description = "Extend this lease (heartbeat) or release it without a decision. Does not bypass the task stage or modify training images/TXT."
    )]
    async fn bdm_work_control(
        &self,
        Parameters(args): Parameters<WorkControlArgs>,
    ) -> CallToolResult {
        let operation = match args.action {
            WorkControlAction::Heartbeat => "work_heartbeat",
            WorkControlAction::Release => "work_release",
        };
        let mut input = json!(args);
        input.as_object_mut().unwrap().remove("action");
        self.execute_operation(operation.into(), input).await
    }

    #[tool(
        description = "Legacy operation/input adapter retained for compatibility. Prefer bdm_job, bdm_download and the typed bdm_work_* tools: their schemas expose exact arguments without describe. Legacy describe and doctor/status/bucket_plan/character_repair remain available. validate_visual_tags is an offline, read-only check of up to 64 supplied terms; it never grants permission to save. The same service enforces leases, stages, hashes and idempotency for every entry."
    )]
    async fn bdm_agent(&self, Parameters(args): Parameters<OperationArgs>) -> CallToolResult {
        if !matches!(
            args.operation.as_str(),
            "describe"
                | "dataset"
                | "edit_pair"
                | "recycle"
                | "pipeline"
                | "quality_scan"
                | "aesthetic_scan"
                | "character_repair"
                | "validate_visual_tags"
                | "character_relations_status"
                | "character_relations_discover"
                | "character_relations_decide"
                | "character_override"
                | "changes"
                | "catalog_health"
                | "doctor"
                | "download_submit"
                | "download_refresh"
                | "download_subscription"
                | "download_query_submit"
                | "download_status"
                | "download_control"
                | "bucket_plan"
                | "job_plan"
                | "job_submit"
                | "jobs_list"
                | "job_status"
                | "job_control"
                | "job_standby"
                | "jobs_tick"
                | "work_claim"
                | "work_view"
                | "work_preview"
                | "work_apply"
                | "work_assess"
                | "work_annotate"
                | "work_heartbeat"
                | "work_release"
                | "work_next"
                | "work_apply_view"
                | "work_finish"
        ) {
            return mcp_reply(ServiceReply::error(
                json!({"error":{"code":"unknown_operation","message":"Use one of the documented control-plane operations"}}),
            ));
        }
        self.execute_operation(
            args.operation,
            if args.input.is_null() {
                json!({})
            } else {
                args.input
            },
        )
        .await
    }

    #[tool(
        description = "Read dataset workflow and mandatory preservation rules before acting.",
        annotations(read_only_hint = true)
    )]
    fn bdm_policy(&self) -> CallToolResult {
        mcp_reply(self.service.policy())
    }

    #[tool(
        description = "Read one page of committed local catalog invalidations, after an exclusive event ID. Refresh affected state before saving next_cursor. If snapshot_required, refresh the full state first and resume at the returned head. Do not reuse a cursor after changing/restoring catalogs.",
        annotations(read_only_hint = true)
    )]
    async fn bdm_changes(
        &self,
        Parameters(args): Parameters<changes::ChangesArgs>,
    ) -> CallToolResult {
        self.execute_operation("changes".into(), json!(args)).await
    }

    #[tool(
        description = "Scan local SQLite metadata once (up to 30 seconds) for image, review, source, annotation-presence and job counts. Does not read images or validate visual semantics.",
        annotations(read_only_hint = true)
    )]
    async fn bdm_catalog_health(&self, Parameters(args): Parameters<EmptyArgs>) -> CallToolResult {
        self.execute_operation("catalog_health".into(), json!(args))
            .await
    }

    #[tool(
        description = "Inspect or export a resumable training recipe with global partitioning. Optionally select an exact saved dataset revision with scoped text. Export requires the reviewed selection SHA and an isolated destination."
    )]
    async fn bdm_gallery_recipe(
        &self,
        Parameters(args): Parameters<gallery_recipe::Request>,
    ) -> CallToolResult {
        self.execute_operation("gallery_recipe".into(), json!(args))
            .await
    }

    #[tool(
        description = "Page artist/character/query collections and image counts. Filter by collection (name substring) or collection_id; continue with next_after_id.",
        annotations(read_only_hint = true)
    )]
    async fn bdm_collections(&self, Parameters(args): Parameters<ListArgs>) -> CallToolResult {
        self.task(true, move |repo, settings| {
            tools::collections(repo, settings, args)
        })
        .await
    }

    #[tool(
        description = "Page through images by collection_id or unique exact collection tag. Returns IDs, current hashes, dimensions, annotation and agent review states.",
        annotations(read_only_hint = true)
    )]
    async fn bdm_list_media(&self, Parameters(args): Parameters<ListArgs>) -> CallToolResult {
        self.task(true, move |repo, settings| {
            tools::list(repo, settings, args)
        })
        .await
    }

    #[tool(
        description = "Actually see the current image or complete original as an MCP image. Optional 0..1000 detail tile helps inspect small text. Display resizing never changes stored pixels.",
        annotations(read_only_hint = true)
    )]
    async fn bdm_view_image(&self, Parameters(args): Parameters<ViewArgs>) -> CallToolResult {
        self.task(true, move |repo, settings| {
            tools::view(repo, settings, args)
        })
        .await
    }

    #[tool(
        description = "Propose a crop AFTER visually inspecting the current image. Choose ratio from policy.crop_ratios and bbox in current-image 0..1000 coordinates, with a composition-specific reason. apply=false returns exact PNG preview and preview_sha256; inspect it before apply=true. Native PNG pixels are retained with 32 alignment, original preserved by default (pass overwrite_original=true on apply to overwrite and remove the preserved original). Prefer removing a safely removable edge watermark; retain/BBox embedded text or watermarks when removal harms composition."
    )]
    async fn bdm_crop(&self, Parameters(args): Parameters<CropArgs>) -> CallToolResult {
        self.task(!args.apply, move |repo, settings| {
            tools::crop(repo, settings, args)
        })
        .await
    }

    #[tool(
        description = "Restore the complete verified original when expanding a previous crop. This intentionally replaces the current edit; inspect the original and save your desired crop coordinates first."
    )]
    async fn bdm_restore_original(
        &self,
        Parameters(args): Parameters<RestoreArgs>,
    ) -> CallToolResult {
        self.task(false, move |repo, settings| {
            tools::restore(repo, settings, args)
        })
        .await
    }

    #[tool(
        description = "Save caption/tags and optional rich text/visual regions for an inspected CURRENT image, or submit review_reasons only to defer it. Use view.tag_vocabulary; identities merge locally. Invalid terms have per-tag reasons and do not discard valid caption. Same-call readback, verification and next. Omitted region fields preserve; [] clears. overwrite=false preserves successful/manual TXT."
    )]
    async fn bdm_save_annotation(
        &self,
        Parameters(args): Parameters<AnnotationArgs>,
    ) -> CallToolResult {
        self.task(false, move |repo, settings| {
            tools::annotate(repo, settings, args)
        })
        .await
    }

    #[tool(
        description = "Assess inspected current pixels. Preliminary crop_candidate=true defers routing until a useful crop is previewed and the final image reassessed. Do not force previews when no composition-preserving watermark removal is feasible. Final KEEP in durable curation requires retained_elements (text/watermark/sticker/overlay/logo/signature, [] only after inspection found none); matching final-image BBoxes are required when annotating. crop_outcome=applied/not_improved needs real edit/preview evidence. Reject only queues human review."
    )]
    async fn bdm_assess(&self, Parameters(args): Parameters<AssessArgs>) -> CallToolResult {
        self.task(false, move |repo, settings| {
            tools::assess(repo, settings, args)
        })
        .await
    }

    #[tool(
        description = "Run local pHash/DINOv3 candidate analysis on up to 64 explicit image IDs. Never automatically deletes anything. Visually inspect candidate pairs before resolving; similar characters alone are not duplicates."
    )]
    async fn bdm_scan_duplicates(&self, Parameters(args): Parameters<ScanArgs>) -> CallToolResult {
        self.task(false, move |repo, settings| {
            tools::scan(repo, settings, args)
        })
        .await
    }

    #[tool(
        description = "Resolve a pending scanned pair after viewing both current images. Only unedited pixel-identical originals without conflicting reviews are eligible to queue one for human deletion review. Use null to keep distinct variants; leave uncertain pairs pending."
    )]
    async fn bdm_resolve_duplicates(
        &self,
        Parameters(args): Parameters<PairArgs>,
    ) -> CallToolResult {
        self.task(false, move |repo, settings| {
            tools::pair(repo, settings, args)
        })
        .await
    }

    #[tool(
        description = "Discover bounded candidates, inspect an ordered pair (source, target, absolute RGB difference), or publish/resume individually reviewed batch directions. Check actual previews before assigning semantic changes. Publication requires unchanged evidence, eligible images and --allow-writes. Never modifies source images."
    )]
    async fn bdm_edit_pair(
        &self,
        Parameters(args): Parameters<edit_pair::Command>,
    ) -> CallToolResult {
        self.execute_operation("edit_pair".into(), json!(args))
            .await
    }

    #[tool(
        description = "List, preview or commit reversible logical quarantine of ordinary final rejects. Never purges files. Omit expected_plan_sha256 to preview stage/restore; echo the returned plan_sha256 to commit. Restore returns to deferred review."
    )]
    async fn bdm_recycle(&self, Parameters(args): Parameters<recycle::Command>) -> CallToolResult {
        self.execute_operation("recycle".into(), json!(args)).await
    }

    #[tool(
        description = "Legacy deletion request. CLI/MCP cannot authorize permanent deletion. Keep the image queued for local human review; confirm=true is not approval."
    )]
    async fn bdm_delete_rejected(
        &self,
        Parameters(args): Parameters<DeleteRejectedArgs>,
    ) -> CallToolResult {
        self.execute_operation("delete_rejected".into(), json!(args))
            .await
    }

    #[tool(
        description = "Legacy deletion request. CLI/MCP cannot authorize permanent deletion. Keep the image queued for local human review; confirm=true is not approval."
    )]
    async fn bdm_delete_media(
        &self,
        Parameters(args): Parameters<DeleteMediaArgs>,
    ) -> CallToolResult {
        self.execute_operation("delete_media".into(), json!(args))
            .await
    }

    #[tool(
        description = "Overwrite an existing media image in place (requires confirm=true and fresh expected_sha256): either pass source_path to replace stored pixels and thumbnail from a local .png/.jpg/.jpeg/.webp file outside library_root, or pass commit_current_edit=true to permanently overwrite and remove any preserved uncropped original with the current cropped/edited image."
    )]
    async fn bdm_overwrite_media(
        &self,
        Parameters(args): Parameters<OverwriteMediaArgs>,
    ) -> CallToolResult {
        self.task(false, move |repo, settings| {
            tools::overwrite_media(repo, settings, args)
        })
        .await
    }

    #[tool(
        description = "Import 1..=64 local .png/.jpg/.jpeg/.webp image files from absolute paths outside library_root into a target collection (by collection_id or collection tag), keeping source files. For existing collection_id use dry_run=true first, then pass expected_plan_sha256 to detect changed inputs. Inspect imported images with bdm_view_image before cropping, assessing, or annotating."
    )]
    async fn bdm_import_local(
        &self,
        Parameters(args): Parameters<ImportLocalArgs>,
    ) -> CallToolResult {
        self.task(false, move |repo, settings| {
            tools::import_local(repo, settings, args)
        })
        .await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for AgentServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions(POLICY)
    }
}

pub fn serve_stdio(
    catalog: &Path,
    project_root: &Path,
    library_root: &Path,
    writes: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let resources = bdm_config::AgentResources::from_environment()?;
    let mut server =
        AgentServer::open_with_resources(catalog, project_root, library_root, writes, resources)?;
    let delegated = server.delegated.clone();
    let service = server.service.clone();
    server.standby_jobs = standby::mcp_worker(&service);
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async move {
            server
                .serve(rmcp::transport::stdio())
                .await?
                .waiting()
                .await?;
            Ok::<(), Box<dyn std::error::Error>>(())
        });
    let _ = delegated.disconnect(&service);
    result
}
