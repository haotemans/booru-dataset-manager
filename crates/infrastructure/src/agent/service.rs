//! Transport-independent operations used by the headless CLI and MCP adapter.
use super::{control_params::EmptyArgs, params::*, tools, Settings, POLICY};
use crate::catalog::SqliteCatalog;
use bdm_config::AgentResources;
use bdm_ports::{CatalogError, IngestError};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopLocalMasterScope {
    pub catalog: PathBuf,
    pub project: PathBuf,
    pub library: PathBuf,
    pub identity: (u64, u64, std::time::SystemTime),
    pub collection_id: i64,
    pub minimum_short_side: u32,
}

#[derive(Clone, Debug)]
pub struct ServiceImage {
    pub bytes: Arc<[u8]>,
    pub mime_type: &'static str,
}

#[derive(Debug)]
pub struct ServiceReply {
    pub metadata: Value,
    pub image: Option<ServiceImage>,
    pub is_error: bool,
    /// Sanitized source-snapshot metadata for the trusted vision bridge only.
    /// Not serialized as part of CLI or MCP response metadata.
    pub(super) vision_tag_vocabulary: Option<Value>,
}
impl ServiceReply {
    pub fn success(metadata: Value) -> Self {
        Self {
            metadata,
            image: None,
            is_error: false,
            vision_tag_vocabulary: None,
        }
    }
    pub fn error(metadata: Value) -> Self {
        Self {
            metadata,
            image: None,
            is_error: true,
            vision_tag_vocabulary: None,
        }
    }
}

#[derive(Clone)]
pub struct AgentService {
    pub(super) catalog: PathBuf,
    recipe_identity: Option<(u64, u64, std::time::SystemTime)>,
    pub(super) google_approval: Option<super::source_use::OneShot>,
    pub(super) settings: Arc<Settings>,
    resources: AgentResources,
}
impl AgentService {
    pub(super) fn runtime_probe(&self) -> Value {
        use std::io::Read;
        use std::process::Stdio;
        let mut child=match crate::visual::python_command().args(["-c","import importlib.util,json; print(json.dumps({name:importlib.util.find_spec(name) is not None for name in ['torch','timm','PIL','numpy']}))"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn(){Ok(c)=>c,Err(_)=>return json!({"python_ready":false,"reason":"unavailable"})};
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let mut text = String::new();
                    if let Some(stdout) = child.stdout.take() {
                        let _ = stdout.take(4096).read_to_string(&mut text);
                    }
                    return json!({"python_ready":status.success(),"modules":serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),"model_loaded":false});
                }
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(25))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return json!({"python_ready":false,"reason":"timeout_or_exit"});
                }
            }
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
            AgentResources::default(),
        )
    }

    /// Honor the headless operator's environment while leaving embedded desktop
    /// and library callers on their unchanged local defaults.
    pub fn open_for_command_line(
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
            AgentResources::from_environment()?,
        )
    }

    /// Scoped recipe CLI startup must not replay pending writes or install
    /// tables before the user's exact dataset and selection token are checked.
    pub fn open_scoped_recipe_for_command_line(
        catalog: &Path,
        project_root: &Path,
        library_root: &Path,
        writes: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::open_operation(
            catalog,
            project_root,
            library_root,
            writes,
            AgentResources::from_environment()?,
            true,
        )
    }

    pub(super) fn open_with_resources(
        catalog: &Path,
        project_root: &Path,
        library_root: &Path,
        writes: bool,
        resources: AgentResources,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::open_operation(
            catalog,
            project_root,
            library_root,
            writes,
            resources,
            false,
        )
    }

    fn open_operation(
        catalog: &Path,
        project_root: &Path,
        library_root: &Path,
        writes: bool,
        resources: AgentResources,
        scoped_recipe: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        if !catalog.is_absolute()
            || !project_root.is_absolute()
            || !library_root.is_absolute()
            || !catalog.is_file()
        {
            return Err("Existing catalog and absolute project/library paths required".into());
        }
        let (catalog_path, recipe_identity) = if scoped_recipe {
            let canonical = catalog.canonicalize()?;
            let expected = super::CatalogObserver::file_identity(&canonical);
            let _repo = SqliteCatalog::connect_existing_metadata(&canonical, true)?;
            if expected.is_none() || super::CatalogObserver::file_identity(&canonical) != expected {
                return Err("Catalog identity changed; reopen before freezing this recipe".into());
            }
            (canonical, expected)
        } else {
            let repo = SqliteCatalog::connect_existing(catalog, !writes)?;
            if writes {
                repo.connection.execute_batch(super::jobs::SCHEMA)?;
                repo.connection.execute_batch(super::downloads::SCHEMA)?;
                repo.connection.execute_batch(super::pipeline::SCHEMA)?;
                repo.connection.execute_batch("CREATE INDEX IF NOT EXISTS collection_tag_page ON collections(tag,id); CREATE INDEX IF NOT EXISTS media_collections_page ON collection_media(media_id,collection_id);")?;
            }
            let canonical = catalog.canonicalize()?;
            let identity = super::CatalogObserver::file_identity(&canonical);
            (canonical, identity)
        };
        Ok(Self {
            catalog: catalog_path,
            recipe_identity,
            google_approval: None,
            resources,
            settings: Arc::new(Settings {
                project_root: project_root.canonicalize()?,
                library_root: library_root.canonicalize()?,
                writes,
                permit: None,
                seen: Default::default(),
                previews: Default::default(),
                preview_cache: Arc::new(std::sync::Mutex::new(super::preview::Cache::new(
                    resources.preview_cache_max_bytes(),
                    resources.preview_disk_max_bytes(writes),
                ))),
            }),
        })
    }
    pub(super) fn connection(&self, read_only: bool) -> Result<SqliteCatalog, IngestError> {
        SqliteCatalog::connect_existing(&self.catalog, read_only || !self.settings.writes).map_err(
            |error| match error {
                CatalogError::DatabaseBusy => IngestError::DatabaseBusy,
                CatalogError::Schema => IngestError::Catalog(CatalogError::Schema),
                _ => IngestError::Storage,
            },
        )
    }
    pub(super) fn scoped_recipe_connection(
        &self,
        read_only: bool,
    ) -> Result<SqliteCatalog, IngestError> {
        let changed = || {
            super::contract::feedback(
                "catalog_changed",
                "This host's catalog was replaced. Reopen and inspect the dataset again.",
                None,
            )
        };
        if self.recipe_identity.is_none()
            || super::CatalogObserver::file_identity(&self.catalog) != self.recipe_identity
        {
            return Err(changed());
        }
        let repo = SqliteCatalog::connect_existing_metadata(
            &self.catalog,
            read_only || !self.settings.writes,
        )
        .map_err(|error| match error {
            CatalogError::DatabaseBusy => IngestError::DatabaseBusy,
            CatalogError::Schema => IngestError::Catalog(CatalogError::Schema),
            _ => IngestError::Storage,
        })?;
        if super::CatalogObserver::file_identity(&self.catalog) != self.recipe_identity {
            return Err(changed());
        }
        Ok(repo)
    }

    /// Check the desktop selection and storage at dialog open and again in
    /// the worker. This is read-only: preparing the directory is a separate
    /// explicit action and neither preview nor confirmation creates its root.
    pub fn verify_desktop_training_master_scope(
        scope: &DesktopLocalMasterScope,
    ) -> Result<(), IngestError> {
        let missing = || {
            super::contract::feedback(
                "desktop_master_storage_missing",
                "Set an existing local library directory before importing a training master.",
                None,
            )
        };
        if !scope.library.is_absolute() {
            return Err(missing());
        }
        match std::fs::metadata(&scope.library) {
            Ok(metadata) if metadata.is_dir() => (),
            Ok(_) => return Err(missing()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(missing()),
            Err(_) => {
                return Err(super::contract::feedback(
                    "desktop_master_storage_unavailable",
                    "The configured local library directory could not be read.",
                    None,
                ))
            }
        }
        if super::CatalogObserver::file_identity(&scope.catalog) != Some(scope.identity) {
            return Err(super::contract::feedback(
                "catalog_changed",
                "The catalog was replaced.",
                None,
            ));
        }
        Ok(())
    }

    /// A GUI-only receipt path. Use the same local ingest contract as CLI/MCP,
    /// but bind the operation to the catalog identity captured before preview.
    /// Preview opens metadata read-only and does not install Agent schemas.
    pub fn desktop_training_master(
        scope: &DesktopLocalMasterScope,
        source: &Path,
        confirmed_plan: Option<&str>,
    ) -> Result<Value, IngestError> {
        let DesktopLocalMasterScope {
            catalog,
            project,
            library,
            identity,
            collection_id,
            minimum_short_side,
        } = scope;
        fn changed() -> IngestError {
            super::contract::feedback("catalog_changed", "The catalog was replaced.", None)
        }
        Self::verify_desktop_training_master_scope(scope)?;
        let service = Self::open_operation(
            catalog,
            project,
            library,
            true,
            AgentResources::default(),
            true,
        )
        .map_err(|_| IngestError::Storage)?;
        if service.recipe_identity != Some(*identity) {
            return Err(changed());
        }
        let mut repo = service.scoped_recipe_connection(confirmed_plan.is_none())?;
        let path = source.to_str().ok_or(IngestError::InvalidMedia)?;
        let mut input = json!({
            "paths": [path],
            "collection_id": collection_id,
            "minimum_short_side": minimum_short_side,
            "training_master_only": true,
            "reason": "Confirmed in desktop local import",
            "model": "desktop-human",
        });
        if let Some(fingerprint) = confirmed_plan {
            input["expected_plan_sha256"] = json!(fingerprint);
        } else {
            input["dry_run"] = json!(true);
        }
        let args = serde_json::from_value(input).map_err(|_| IngestError::InvalidMedia)?;
        tools::import_local(&mut repo, &service.settings, args).map(|r| r.metadata)
    }

    /// Desktop-only entry; MCP callers cannot claim the human turn.
    pub fn claim_human(&self, job_id: i64) -> ServiceReply {
        if !self.settings.writes {
            return ServiceReply::error(json!({"error":"A writable catalog is required"}));
        }
        match self.connection(false).and_then(|mut repo| {
            super::jobs::claim_for(
                &mut repo,
                &json!({"job_id":job_id,"owner":"desktop-human","limit":1}),
                true,
            )
        }) {
            Ok(reply) => reply,
            Err(error) => tools::error_result(error),
        }
    }

    pub fn policy(&self) -> ServiceReply {
        ServiceReply::success(
            json!({"protocol":"bdm-agent-v3","instructions":POLICY,"writes_enabled":self.settings.writes,
        "google_screening":{"approval":"trusted_host_one_shot","scope":"catalog_library_media_sha256_sources_pipeline","cache_only_by_default":true},
        "vision_agent":super::vision::policy(),
        "agent_resources":{"profile":self.resources.mode(),"custom_overrides":self.resources.overridden(),"gpu_required":false,"memory_limit_enforced":false},
        "mcp_admission":{"work":self.resources.work_slots(),"control":super::admission::CONTROL_LIMIT,"scope":"per_stdio_server","overload_code":"server_busy","rejected_requests_started":false},
        "capabilities":["pipeline_screening_recipe_v1","vision_routing","host_usage","training_instances_v1","ab_crop_candidates","finish_next","pipeline","quality_scan","aesthetic_scan","rich_text_regions","visual_regions","review_reasons","dataset_jsonl","crop_first_assessment","bucket_planning","jobs","work_leases","sql_paging","preset_crop_proposal","composition_geometry","retained_element_boxes","tag_coverage_guard","typed_work_tools","display_preview_cache","compound_work","idempotent_claims","bidirectional_curation_handoff"],
        "compound_tools":{"next":"bdm_work_next","apply_view":"bdm_work_apply_view","finish":"bdm_work_finish","inspection":"Inspect actual returned pixels before subsequent decisions; no crop-preview bypass","write_semantics":"Ordered recoverable phases, not atomic rollback; read assessment/annotation results independently"},
        "typed_tools":{"pipeline":"bdm_pipeline","quality_scan":"bdm_quality_scan","aesthetic_scan":"bdm_aesthetic_scan","jobs":"bdm_job","downloads":"bdm_download","claim":"bdm_work_claim","view":"bdm_work_view","preview":"bdm_work_preview","apply":"bdm_work_apply","assess":"bdm_work_assess","annotate":"bdm_work_annotate","lease":"bdm_work_control","legacy":"bdm_agent"},
        "display_preview":{"new_work_tools_default":"1024-edge JPEG quality 90","legacy_default":"1024-edge PNG","max_edge_range":[256,2048],"memory_cache_max_bytes":self.resources.preview_cache_max_bytes(),"disk_cache_max_bytes":self.resources.preview_disk_max_bytes(self.settings.writes),"disk_cache_max_entries":if self.resources.preview_disk_max_bytes(self.settings.writes) == 0 {0}else{super::preview::DISK_ENTRIES},"memory_cache_max_entries":if self.resources.preview_cache_max_bytes() == 0 {0}else{super::preview::MAX_ENTRIES},"native_training_pixels_unchanged":true,"repeat_full_view":"Send known_preview_token only if this client retains the inspected preview; first view of a lease and changed current SHA always return pixels"},
        "crop_ratios":bdm_domain::training::RATIOS.iter().map(|r|r.0).collect::<Vec<_>>(),
        "catalog_health":{"version":1,"operation":"catalog_health","tool":"bdm_catalog_health","scan":"full_local_metadata","visual_semantics_verified":false},
        "catalog_changes":{"version":1,"operation":"changes","tool":"bdm_changes","cli_stream":"watch","max_page_size":256,"snapshot_on_gap":true},
        "image_retention":{"original":1,"current":1,"thumbnail":1},"next":{"action":"resolve_scope_then_submit_or_inspect"}}),
        )
    }
    pub fn execute(&self, operation: &str, input: Value) -> ServiceReply {
        let work_id = input.get("work_id").and_then(Value::as_i64);
        let mut reply = match self.try_execute(operation, input) {
            Ok(r) => r,
            Err(e) => {
                let mut reply = tools::error_result(e);
                if operation.starts_with("work_") && super::SCHEMA_OPERATIONS.contains(&operation) {
                    reply.metadata["next"]["operation"] = json!(operation);
                    reply.metadata["next"]["work_id"] = json!(work_id);
                }
                reply
            }
        };
        if let Some(operation) = reply.metadata["next"]["operation"].as_str() {
            reply.metadata["next"]["tool"] = json!(super::operation_tool(operation));
        }
        reply
    }
    fn try_execute(&self, operation: &str, input: Value) -> Result<ServiceReply, IngestError> {
        macro_rules! args {
            ($t:ty) => {
                serde_json::from_value::<$t>(input).map_err(|_| super::contract::feedback(
                    "invalid_arguments","Invalid payload; check the published schema",
                    Some(json!({"action":"check_schema"}))
                ))?
            };
        }
        if operation == "gallery_recipe" {
            return super::gallery_recipe::run(self, args!(super::gallery_recipe::Request));
        }
        if operation == "edit_pair" {
            return super::edit_pair::dispatch(self, args!(super::edit_pair::Command));
        }
        if operation == "recycle" {
            return super::recycle::dispatch(self, args!(super::recycle::Command));
        }
        if operation == "dataset" {
            let command: crate::datasets::Command =
                serde_json::from_value(input).map_err(|_| {
                    super::contract::feedback(
                        "invalid_arguments",
                        "Invalid virtual dataset operation. Check describe.",
                        None,
                    )
                })?;
            if !command.read_only() && !self.settings.writes {
                return Err(super::contract::feedback(
                    "read_only",
                    "Dataset edits require a write-enabled host.",
                    None,
                ));
            }
            let mut db = self.connection(command.read_only())?;
            return db
                .dataset(&self.settings.library_root, command)
                .map(ServiceReply::success);
        }
        if operation == "catalog_health" {
            let _: EmptyArgs = args!(EmptyArgs);
            return super::health::run(&self.connection(true)?);
        }
        if operation == "validate_visual_tags" {
            return tools::validate_visual_tags(
                &self.connection(true)?,
                &self.settings,
                args!(ValidateVisualTagsArgs),
            );
        }
        let read_only = (operation == "pipeline"
            && matches!(input["action"].as_str(), Some("preview_recipe" | "status")))
            || (operation == "character_repair" && input["apply"] != true)
            || (operation == "download_subscription"
                && matches!(input["action"].as_str(), Some("list" | "dashboard")))
            || matches!(
                operation,
                "quality_scan"
                    | "changes"
                    | "collections"
                    | "list"
                    | "view"
                    | "character_relations_status"
                    | "bucket_plan"
                    | "doctor"
                    | "status"
                    | "jobs_list"
                    | "job_status"
                    | "artist"
                    | "job_plan"
                    | "policy"
                    | "download_status"
                    | "download_x_preflight"
                    | "describe"
            );
        let mut repo = self.connection(read_only)?;
        let settings = &self.settings;
        match operation {
            "download_x_preflight" => Ok(super::x_preflight::preview(input)),
            "pipeline" => {
                super::pipeline::dispatch(self, &mut repo, args!(super::control_params::Pipeline))
            }
            "quality_scan" => {
                super::pipeline::quality(self, &repo, args!(super::control_params::QualityScan))
            }
            "artist" => repo
                .artist(args!(crate::artists::Query))
                .map(ServiceReply::success),
            "artist_edit" => {
                if !settings.writes {
                    return Err(super::contract::feedback(
                        "read_only",
                        "Manual artist edits require a write-enabled host.",
                        None,
                    ));
                }
                repo.artist_edit(args!(crate::artists::Edit))
                    .map(ServiceReply::success)
            }
            "aesthetic_scan" => {
                super::pipeline::aesthetic(self, &repo, args!(super::control_params::AestheticScan))
            }
            "describe" => {
                let name = input["operation"].as_str().unwrap_or("");
                let mut schema=match name.trim_start_matches("work_") {
                    "view"=>serde_json::to_value(rmcp::schemars::schema_for!(ViewArgs)),
                    "preview"|"apply"|"crop"=>serde_json::to_value(rmcp::schemars::schema_for!(CropArgs)),
                    "annotate"=>serde_json::to_value(rmcp::schemars::schema_for!(AnnotationArgs)),
                    "assess"=>serde_json::to_value(rmcp::schemars::schema_for!(AssessArgs)),
                    _=>return Ok(ServiceReply::success(json!({"operation":name,"input_schema":super::operation_schema(name),"hint":"Typed MCP tools expose their complete schemas directly. CLI: bdm schema OPERATION requires no database."}))),
                }.map_err(|_|IngestError::Storage)?;
                if name.starts_with("work_") {
                    for key in [
                        "media_id",
                        "expected_sha256",
                        "overwrite",
                        "require_final_assessment",
                        "apply",
                        "overwrite_original",
                    ] {
                        if let Some(props) = schema["properties"].as_object_mut() {
                            props.remove(key);
                        }
                        if let Some(required) = schema["required"].as_array_mut() {
                            required.retain(|v| v != key);
                        }
                    }
                }
                if matches!(
                    name.trim_start_matches("work_"),
                    "preview" | "apply" | "crop"
                ) {
                    if schema["required"].is_null() {
                        schema["required"] = json!([]);
                    }
                    schema["required"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!("ratio"));
                    if name == "work_apply" {
                        schema["required"]
                            .as_array_mut()
                            .unwrap()
                            .push(json!("preview_sha256"));
                    }
                    schema["properties"]["ratio"] = json!({"type":"string","enum":bdm_domain::training::RATIOS.iter().map(|r|r.0).collect::<Vec<_>>()});
                }
                Ok(ServiceReply::success(
                    json!({"operation":name,"input_schema":super::operation_schema(name),"payload_schema":schema,"work_envelope":{"required":["work_id","lease_token","generation"],"writes_also_require":["request_id","expected_sha256","payload"]},"server_owned":["media_id","overwrite","require_final_assessment","apply","stage"]}),
                ))
            }
            "policy" => Ok(self.policy()),
            "character_repair" => {
                let apply = input["apply"].as_bool().unwrap_or(false);
                if apply && !settings.writes {
                    return Err(super::contract::feedback(
                        "read_only",
                        "Restart with --allow-writes for prefix repair",
                        None,
                    ));
                }
                let ids: Vec<i64> = serde_json::from_value(input["media_ids"].clone())
                    .map_err(|_| IngestError::InvalidMedia)?;
                for id in &ids {
                    let m = repo.media_by_id(*id)?.ok_or(IngestError::InvalidMedia)?;
                    tools::media(
                        &repo,
                        settings,
                        *id,
                        if apply { Some(&m.sha256) } else { None },
                    )?;
                }
                Ok(ServiceReply::success(
                    repo.repair_character_outputs(&ids, apply)?,
                ))
            }
            "changes" => super::changes::read(&repo, args!(super::changes::ChangesArgs)),
            "collections" => tools::collections(&mut repo, settings, args!(ListArgs)),
            "list" => tools::list(&mut repo, settings, args!(ListArgs)),
            "view" => tools::view(&mut repo, settings, args!(ViewArgs)),
            "crop" => tools::crop(&mut repo, settings, args!(CropArgs)),
            "restore" => tools::restore(&mut repo, settings, args!(RestoreArgs)),
            "annotate" => tools::annotate(&mut repo, settings, args!(AnnotationArgs)),
            "assess" => tools::assess(&mut repo, settings, args!(AssessArgs)),
            "scan" => tools::scan(&mut repo, settings, args!(ScanArgs)),
            "pair" => tools::pair(&mut repo, settings, args!(PairArgs)),
            "delete_rejected" => {
                tools::delete_rejected(&mut repo, settings, args!(DeleteRejectedArgs))
            }
            "delete_media" => tools::delete_media(&mut repo, settings, args!(DeleteMediaArgs)),
            "overwrite_media" => {
                tools::overwrite_media(&mut repo, settings, args!(OverwriteMediaArgs))
            }
            "import_local" => tools::import_local(&mut repo, settings, args!(ImportLocalArgs)),
            "character_relations_status" => tools::character_relations_status(
                &repo,
                settings,
                args!(CharacterRelationsStatusArgs),
            ),
            "character_relations_discover" => tools::character_relations_discover(
                &mut repo,
                settings,
                args!(CharacterRelationsDiscoverArgs),
            ),
            "character_relations_decide" => tools::character_relations_decide(
                &mut repo,
                settings,
                args!(CharacterRelationsDecideArgs),
            ),
            "character_override" => {
                tools::character_override(&mut repo, settings, args!(CharacterOverrideArgs))
            }
            "work_next" | "work_apply_view" | "work_finish" => {
                super::composite::dispatch(self, &mut repo, operation, input)
            }
            "download_submit"
            | "download_refresh"
            | "download_subscription"
            | "download_query_submit"
            | "download_pixiv_submit"
            | "download_control"
            | "download_status" => super::downloads::dispatch(self, &mut repo, operation, input),
            "bucket_plan" => super::preview::composition::plan(
                &repo,
                settings,
                args!(super::control_params::MediaIdArgs),
            ),
            _ => super::jobs::dispatch(self, &mut repo, operation, input),
        }
    }
}
