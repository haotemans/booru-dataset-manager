//! Headless entry point. JSON stdout is reserved for machine-readable results.
use bdm_infrastructure::{
    agent::{jobs, operation_schema, AgentService, SCHEMA_OPERATIONS},
    catalog::SqliteCatalog,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, io::Read, path::PathBuf};

mod dataset_recipe;
mod dataset_split;
mod offline_snapshot;
mod remote;
mod standard_tags;
mod trainer_records;
mod vision_run;
mod watch;

const HELP: &str = "bdm <operation> --catalog ABS_DB --project-root ABS_DIR --library-root ABS_DIR [--input FILE|-] [--output IMAGE] [--allow-writes]
Schema discovery (no database required): bdm schema [operation]
Local vision host pipe: vision-run ... --allow-writes --input ABS_RUN_CONFIG
  Trusted host on stdin/stdout only; see docs/integrations/VISION_RUN.md for framing.
Read-only remote: remote-read --host bdm-ALIAS --input FILE|- [--output ABS_JPEG]
  Fixed SSH subsystem only. One-shot remote-read-serve is never started automatically.
  See docs/integrations/REMOTE_READ.md for server roots, offline piping and cursor recovery.
Read-only: changes (one page), watch (JSONL stream); same --input {\"after\":0,\"limit\":64}.
Catalog health: catalog_health scans SQLite metadata on request (no image reads).
Read-only: validate_visual_tags checks supplied terms against local evidence and the published dictionary.
Offline dataset partition (no database required): bdm dataset-split --input FILE|-
Local artist style timeline and derived training tags: bdm artist-style --help
Danbooru standard dictionary: bdm standard-tags status|lookup|sync|abandon --root ABS_APP_DIR [--name TAG | --pages 1..32] [--full] [--allow-writes]
Offline training recipe (no database required): bdm dataset-recipe --recipe FILE --manifest FILE
Verified training input: bdm trainer-records --frozen-export ABS_DIR --manifest-sha256 SHA --partition train|validation --resolution 768|1024|1536|2048
Offline snapshot (existing disjoint absolute directories required):
  bdm snapshot-create --approved-export ABS_DIR --store ABS_DIR
  bdm snapshot-verify --store ABS_DIR --snapshot SHA256
Plan or export a full-gallery training recipe: gallery_recipe (inspect then export).
Review a related edit pair: edit_pair (discover; inspect: --output ABS_PNG; export/export_batch: --allow-writes)
Operations: policy, describe, doctor, status, collections, dataset, list, view, bucket_plan,
artist (identity queries), artist_edit (manual identity changes; CLI only),
character_repair (media_ids, apply=false by default; existing verified rules only),
job_plan, job_submit, jobs_list, job_status, job_control, job_standby, jobs_tick,
download_submit, download_query_submit, download_refresh, download_subscription, download_pixiv_submit, download_status, download_control,
download_x_preflight (offline X post links only; never fetches or queues media),
work_claim, work_view, work_preview, work_apply, work_assess, work_annotate,
work_next (claim+view), work_apply_view (apply+view), work_finish (final assessment+annotation),
work_heartbeat, work_release, recycle, daemon-serve, daemon_stop, mcp-serve, init.
download_submit source: automatic|danbooru|safebooru|gelbooru. Safebooru uses safebooru.donmai.us (General only, shared Danbooru account/IDs).
daemon-serve --enable-refresh-schedules explicitly permits eligible subscriptions on this catalog.
Readonly by default. Inputs are JSON objects; '-' reads stdin. View output requires
an explicit --output path. No GUI or hosted model is started.
Preview options in view/work_view/work_preview: preview={max_edge:256..2048,format:png|jpeg};
work operations put preview inside payload. Default PNG; JPEG display previews require .jpg/.jpeg output.
work_next uses top-level preview; work_apply_view uses payload={crop,preview}. These two new image operations default to JPEG.
Stored training images and native PNG crops are never recompressed by preview options.
Local Agent resources: BDM_AGENT_RESOURCE_PROFILE=eco|balanced|performance (balanced default);
BDM_AGENT_WORK_SLOTS=1..4 and BDM_AGENT_PREVIEW_CACHE_MIB=0..64 override the profile.
BDM_AGENT_PREVIEW_DISK_MIB=1..2048 opts in to a local view cache with --allow-writes (default 0).
Examples: bdm job_plan ... --input plan.json
          bdm job_submit ... --input plan.json --allow-writes
          bdm daemon-serve ... --allow-writes";

fn artist_python() -> std::process::Command {
    #[cfg(windows)]
    if let (None, Some(local)) = (
        std::env::var_os("BDM_ANALYSIS_PYTHON"),
        std::env::var_os("LOCALAPPDATA"),
    ) {
        let runtime = PathBuf::from(local).join("BDM/artist-style/runtime/Scripts/python.exe");
        if runtime.is_file() {
            return std::process::Command::new(runtime);
        }
    }
    bdm_infrastructure::visual::python_command()
}

fn run() -> Result<bool, Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let Some(operation) = args.next() else {
        println!("{HELP}");
        return Ok(true);
    };
    if matches!(operation.as_str(), "--help" | "-h" | "help") {
        println!("{HELP}");
        return Ok(true);
    }
    if matches!(operation.as_str(), "remote-read" | "remote-read-serve") {
        remote::run(&operation, args)?;
        return Ok(true);
    }
    if operation == "artist-style" {
        // The signed-off Windows payload contains just the two executables
        // and their manifest/notice. Keep the report and its template from
        // this exact build together, even in a standalone installation.
        let bundle = tempfile::Builder::new().prefix("bdm-style-").tempdir()?;
        for (name, content) in [
            (
                "artist_style.py",
                include_str!("../../../scripts/artist_style.py"),
            ),
            (
                "artist_style_gallery.py",
                include_str!("../../../scripts/artist_style_gallery.py"),
            ),
            (
                "artist_dataset_preflight.py",
                include_str!("../../../scripts/artist_dataset_preflight.py"),
            ),
            (
                "artist_timeline.html",
                include_str!("../../../scripts/artist_timeline.html"),
            ),
        ] {
            std::fs::write(bundle.path().join(name), content)?;
        }
        let mut command = artist_python();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let status = command
            .args(["-E", "-B", "-X", "utf8"])
            .arg(bundle.path().join("artist_style.py"))
            .args(args)
            .status()?;
        return Ok(status.success());
    }
    if operation == "trainer-records" {
        // Stdout is the verified training stream. Other CLI commands keep
        // their established JSON error envelope below.
        return Ok(match trainer_records::run(args) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("trainer-records: {error}");
                false
            }
        });
    }
    if operation == "dataset-recipe" {
        dataset_recipe::run(args)?;
        return Ok(true);
    }
    if operation == "standard-tags" {
        standard_tags::run(args)?;
        return Ok(true);
    }
    if operation == "dataset-split" {
        dataset_split::run(args)?;
        return Ok(true);
    }
    if matches!(operation.as_str(), "snapshot-create" | "snapshot-verify") {
        offline_snapshot::run(&operation, args)?;
        return Ok(true);
    }
    if operation == "schema" {
        let requested = args.next();
        if args.next().is_some() {
            return Err("Usage: bdm schema [operation] (no database flags needed)".into());
        }
        let value = if let Some(operation) = requested {
            json!({"operation":operation,"input_schema":operation_schema(&operation).ok_or("Unknown schema operation")?,"display_defaults":"Legacy CLI image operations default to PNG; compound CLI image operations and typed MCP work tools default to JPEG. Set preview.format explicitly to choose.","envelope":"work payload excludes server-owned identity/overwrite/stage fields"})
        } else {
            json!({"operations":SCHEMA_OPERATIONS})
        };
        println!("{value}");
        return Ok(true);
    }
    let mut flags = BTreeMap::new();
    let mut writes = false;
    let mut enable_refresh_schedules = false;
    while let Some(key) = args.next() {
        if key == "--allow-writes" {
            writes = true;
            continue;
        }
        if key == "--enable-refresh-schedules"
            && operation == "daemon-serve"
            && !enable_refresh_schedules
        {
            enable_refresh_schedules = true;
            continue;
        }
        if ![
            "--catalog",
            "--project-root",
            "--library-root",
            "--input",
            "--output",
        ]
        .contains(&key.as_str())
        {
            return Err("Unknown option; use bdm --help".into());
        }
        let value = args.next().ok_or("Missing option value")?;
        if flags.insert(key, value).is_some() {
            return Err("Duplicate option".into());
        }
    }
    let path = |key: &str| -> Result<PathBuf, Box<dyn std::error::Error>> {
        let p = PathBuf::from(flags.get(key).ok_or_else(|| format!("Required: {key}"))?);
        if !p.is_absolute() {
            return Err(format!("{key} must be absolute").into());
        }
        Ok(p)
    };
    if operation == "vision-run"
        && (!writes || flags.contains_key("--output") || path("--input").is_err())
    {
        return Err(
            "vision-run requires --allow-writes, --input ABS_RUN_CONFIG, and no --output".into(),
        );
    }
    let catalog = path("--catalog")?;
    let project = path("--project-root")?;
    let library = path("--library-root")?;
    if operation == "init" {
        if !writes {
            return Err("init requires --allow-writes".into());
        }
        if !project.is_dir() || !library.is_dir() {
            return Err("Project/library directories must already exist".into());
        }
        let _repo = SqliteCatalog::open(&catalog)?;
        println!("{}", json!({"initialized":true}));
        return Ok(true);
    }
    if operation == "mcp-serve" {
        bdm_infrastructure::agent::serve_stdio(&catalog, &project, &library, writes)?;
        return Ok(true);
    }
    let read_input = || -> Result<Value, Box<dyn std::error::Error>> {
        let input: Value = if let Some(file) = flags.get("--input") {
            let mut body = String::new();
            if file == "-" {
                std::io::stdin()
                    .take(4 * 1024 * 1024 + 1)
                    .read_to_string(&mut body)?;
            } else {
                std::fs::File::open(file)?
                    .take(4 * 1024 * 1024 + 1)
                    .read_to_string(&mut body)?;
            }
            if body.len() > 4 * 1024 * 1024 {
                return Err("Input exceeds 4 MiB".into());
            }
            serde_json::from_str(&body)?
        } else {
            json!({})
        };
        if !input.is_object() {
            return Err("Input must be a JSON object".into());
        }
        Ok(input)
    };
    // Parse this recipe input exactly once before choosing the scoped
    // startup path. Even a malformed dataset value must not fall through
    // to legacy writable initialization.
    let recipe_input = if operation == "gallery_recipe" {
        Some(read_input()?)
    } else {
        None
    };
    // Read-only diagnostics never create auxiliary tables or make recovery writes, even
    // when the caller passes a shared set of write-enabled CLI flags.
    let diagnostic = matches!(
        operation.as_str(),
        "changes" | "watch" | "catalog_health" | "validate_visual_tags"
    );
    let service = if recipe_input
        .as_ref()
        .is_some_and(|i| i.get("dataset").is_some())
    {
        AgentService::open_scoped_recipe_for_command_line(&catalog, &project, &library, writes)?
    } else {
        AgentService::open_for_command_line(&catalog, &project, &library, writes && !diagnostic)?
    };
    if operation == "daemon-serve" {
        jobs::serve_daemon_with_refresh_schedules(service, enable_refresh_schedules)?;
        return Ok(true);
    }
    let input = match recipe_input {
        Some(input) => input,
        None => read_input()?,
    };
    if operation == "vision-run" {
        return vision_run::run(&service, input);
    }
    if operation == "watch" {
        return watch::run(&catalog, &service, input);
    }
    let edit_preview = operation == "edit_pair" && input["action"] == "inspect";
    if edit_preview
        || matches!(
            operation.as_str(),
            "view" | "work_view" | "work_preview" | "work_next" | "work_apply_view"
        )
    {
        let output=flags.get("--output").ok_or("Image operations require --output ABS_PNG; inspect that image before submitting decisions")?;
        let p = PathBuf::from(output);
        if !p.is_absolute() || p.exists() {
            return Err("--output must be an absolute unused image path".into());
        }
        let preview = if operation == "view" || operation == "work_next" {
            &input["preview"]
        } else {
            &input["payload"]["preview"]
        };
        let jpeg = if edit_preview {
            if !bdm_infrastructure::agent::isolated_edit_output(
                &library,
                p.parent().ok_or("Missing output directory")?,
            ) {
                return Err(
                    "Use an existing isolated preview directory outside the library".into(),
                );
            }
            false
        } else if preview.is_null() {
            matches!(operation.as_str(), "work_next" | "work_apply_view")
        } else {
            preview["format"] == "jpeg"
        };
        let extension = p
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if (jpeg && !matches!(extension.as_str(), "jpg" | "jpeg")) || (!jpeg && extension != "png")
        {
            return Err("--output extension must match the preview format (.png by default, .jpg/.jpeg for JPEG)".into());
        }
    }
    let mut result = service.execute(&operation, input);
    if let Some(image) = result.image {
        if let Some(output) = flags.get("--output") {
            let path = PathBuf::from(output);
            if !path.is_absolute() {
                return Err("--output must be absolute".into());
            }
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            file.write_all(&image.bytes)?;
            result.metadata["image_file"] = json!(path);
            result.metadata["image_mime_type"] = json!(image.mime_type);
        } else {
            result.metadata["image_output_required"] = json!(true);
        }
    }
    println!("{}", result.metadata);
    Ok(!result.is_error)
}
fn main() {
    match run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(2),
        Err(e) => {
            println!(
                "{}",
                json!({"error":{"code":"cli_error","message":e.to_string()}})
            );
            std::process::exit(2)
        }
    }
}
