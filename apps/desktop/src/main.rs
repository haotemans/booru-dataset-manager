#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent_board;
mod agent_sync;
mod api_profiles;
mod app;
mod catalog;
mod collections;
#[cfg(test)]
mod desktop_bench;
mod diagnostics;
mod dialogs;
mod gallery;
mod gelbooru_settings;
mod image_editor;
mod ingest;
mod media_review;
mod model;
mod modelscope_settings;
mod pages;
mod paths;
mod quality;
mod redownload;
mod renderer;
mod review;
mod review_ui;
mod shared_catalog;
mod similarity_review;
mod sources;
mod tags;
mod theme;
mod thumbnails;
mod widgets;
mod window_chrome;
mod workflows;

use eframe::egui;

fn main() -> eframe::Result<()> {
    let args: Vec<_> = std::env::args().collect();
    if args.get(1).is_some_and(|s| s == "--subscription-worker") {
        let result = agent_board::subscriptions::run_daemon(&args);
        std::process::exit(if result.is_ok() { 0 } else { 2 });
    }
    let received = args.iter().position(|arg| arg == "--received-data");
    if let Some(index) = received {
        let result = args
            .get(index + 1)
            .ok_or("Missing received data directory.")
            .and_then(|path| paths::set_received_data_directory(path.into()));
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
    if args.iter().any(|arg| arg == "--mcp-server") {
        let path_arg = |name: &str, fallback: std::path::PathBuf| {
            args.iter()
                .position(|arg| arg == name)
                .and_then(|i| args.get(i + 1))
                .map(std::path::PathBuf::from)
                .unwrap_or(fallback)
        };
        let catalog = path_arg("--catalog", paths::data_directory().join("catalog.sqlite3"));
        let project = path_arg("--project-root", paths::project_root());
        let library = path_arg("--library-root", paths::library_directory());
        let outcome = bdm_infrastructure::agent::serve_stdio(
            &catalog,
            &project,
            &library,
            args.iter().any(|arg| arg == "--allow-writes"),
        );
        if let Err(error) = &outcome {
            eprintln!("MCP server failed: {error}");
        }
        std::process::exit(if outcome.is_ok() { 0 } else { 1 });
    }
    if let Some(index) = args.iter().position(|arg| arg == "--repair-crops-png") {
        let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
            let backup =
                std::path::PathBuf::from(args.get(index + 1).ok_or("missing backup directory")?);
            let catalog = args
                .iter()
                .position(|arg| arg == "--catalog")
                .and_then(|index| args.get(index + 1))
                .ok_or("missing --catalog")?;
            if !backup.is_absolute() || !std::path::Path::new(catalog).is_absolute() {
                return Err("absolute paths required".into());
            }
            let apply = args.iter().any(|arg| arg == "--apply");
            let mut repo =
                bdm_infrastructure::catalog::SqliteCatalog::open(std::path::Path::new(catalog))?;
            let originals = args
                .iter()
                .position(|arg| arg == "--native-originals")
                .and_then(|index| args.get(index + 1));
            let report = if let Some(originals) = originals {
                let originals = std::path::Path::new(originals);
                if !originals.is_absolute() {
                    return Err("absolute originals path required".into());
                }
                repo.rebuild_native_crops_from_originals(&backup, apply, originals)?
            } else {
                repo.repair_jpeg_crops_as_png(&backup, apply)?
            };
            bdm_infrastructure::editing::write_crop_png_report(
                &backup.join(if apply { "applied.json" } else { "audit.json" }),
                &report,
            )?;
            Ok(())
        })();
        if let Err(error) = &outcome {
            eprintln!("PNG remediation failed: {error}");
        }
        std::process::exit(if outcome.is_ok() { 0 } else { 1 });
    }
    let capture_path = args
        .iter()
        .position(|arg| arg == "--capture")
        .and_then(|i| args.get(i + 1));
    let capture = capture_path.is_some();
    let import_capture = args.iter().any(|s| s == "--capture-import-preflight");
    let dataset_capture = args.iter().any(|s| s == "--capture-datasets");
    if (dataset_capture || import_capture)
        && (!cfg!(debug_assertions) || !capture || dataset_capture && import_capture)
    {
        eprintln!("Dataset screenshots require a debug build with --capture <fresh directory>.");
        std::process::exit(2);
    }
    let log_directory = capture_path
        .map(|path| std::path::Path::new(path).join("logs"))
        .unwrap_or_else(|| paths::data_directory().join("logs"));
    if let Err(error) = diagnostics::install(&log_directory) {
        eprintln!(
            "Unable to initialize diagnostics at {}: {error}",
            log_directory.display()
        );
    }
    let compact = std::env::args().any(|arg| arg == "--compact");
    diagnostics::event(format!(
        "analysis_python program={:?}",
        bdm_infrastructure::visual::python_command().get_program()
    ));
    let viewport = egui::ViewportBuilder::default();
    #[cfg(bdm_brand_icon)]
    let viewport = match eframe::icon_data::from_png_bytes(include_bytes!("../brand/64.png")) {
        Ok(icon) => viewport.with_icon(icon),
        Err(_) => {
            diagnostics::event("invalid brand icon; keeping default window icon");
            viewport
        }
    };
    let result = renderer::run(
        &args,
        paths::window_title(),
        eframe::NativeOptions {
            persistence_path: Some(
                capture_path
                    .map(|path| std::path::Path::new(path).join(".state"))
                    .unwrap_or_else(|| paths::data_directory().join("app.ron")),
            ),
            persist_window: !capture && !compact,
            viewport: viewport
                .with_decorations(!cfg!(target_os = "windows"))
                .with_minimize_button(true)
                .with_maximize_button(true)
                .with_inner_size(if compact {
                    [1050.0, 720.0]
                } else {
                    [1440.0, 960.0]
                })
                .with_min_inner_size([1050.0, 720.0]),
            ..Default::default()
        },
        Box::new(|cc| {
            #[cfg(debug_assertions)]
            if let Some(dir) = capture_path.filter(|_| dataset_capture || import_capture) {
                return gallery::datasets::capture::launch(cc, dir.into(), import_capture);
            }
            Ok(Box::new(app::BdmApp::new(cc)))
        }),
        (!capture).then_some(log_directory.as_path()),
    );
    match &result {
        Ok(()) => diagnostics::event("shutdown result=ok"),
        Err(error) => diagnostics::event(format!("shutdown result=error error={error}")),
    }
    if result.is_ok() {
        if let Some(directory) = paths::catalog_restart() {
            let restarted = std::env::current_exe().and_then(|exe| {
                let mut command = std::process::Command::new(exe);
                if let Some(directory) = directory {
                    command.arg("--received-data").arg(directory);
                }
                if compact {
                    command.arg("--compact");
                }
                if let Some((i, arg)) = args
                    .iter()
                    .enumerate()
                    .find(|(_, arg)| *arg == "--renderer" || arg.starts_with("--renderer="))
                {
                    command.arg(arg);
                    if arg == "--renderer" {
                        command.arg(&args[i + 1]);
                    }
                }
                command.spawn()
            });
            if let Err(error) = restarted {
                diagnostics::event(format!("catalog restart failed: {error}"));
                std::process::exit(1);
            }
        }
    }
    result
}
