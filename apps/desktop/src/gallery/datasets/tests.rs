use super::{capture::Fixture, *};
use std::time::{Duration, Instant};

fn frame(
    f: &mut Fixture,
    ctx: &egui::Context,
    events: Vec<egui::Event>,
) -> Vec<(String, egui::Pos2)> {
    frame_with_drops(f, ctx, events, vec![])
}

fn frame_with_drops(
    f: &mut Fixture,
    ctx: &egui::Context,
    events: Vec<egui::Event>,
    dropped_files: Vec<egui::DroppedFile>,
) -> Vec<(String, egui::Pos2)> {
    f.app
        .ingest
        .thumbnails
        .poll(ctx, &mut f.app.ingest.textures);
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(1050., 720.),
            )),
            events,
            dropped_files,
            ..Default::default()
        },
        |ctx| f.app.shell(ctx),
    );
    output
        .shapes
        .into_iter()
        .filter_map(|s| match s.shape {
            egui::Shape::Text(t) => {
                Some((t.galley.text().to_owned(), t.pos + t.galley.size() * 0.5))
            }
            egui::Shape::Mesh(m)
                if m.calc_bounds().width() <= 66.
                    && f.app
                        .ingest
                        .textures
                        .get(&(f.ids[0] as usize))
                        .is_some_and(|t| t.id() == m.texture_id) =>
            {
                Some(("member-image".to_owned(), m.calc_bounds().center()))
            }
            _ => None,
        })
        .collect()
}
fn click(f: &mut Fixture, ctx: &egui::Context, label: &str) {
    let text = frame(f, ctx, vec![]);
    let pos = text
        .iter()
        .find_map(|(s, p)| (s == label).then_some(*p))
        .unwrap_or_else(|| panic!("missing {label}: {text:?}"));
    for pressed in [None, Some(true), Some(false)] {
        let mut events = vec![egui::Event::PointerMoved(pos)];
        if let Some(pressed) = pressed {
            events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }
        frame(f, ctx, events);
    }
    let started = Instant::now();
    let deadline = started + Duration::from_secs(5);
    while f.app.dataset_panel.as_ref().is_some_and(|p| {
        p.busy.is_some() || p.recipe.busy() || p.intake.as_ref().is_some_and(intake::Editor::busy)
    }) {
        assert!(
            Instant::now() < deadline,
            "dataset worker stalled; action={label:?} elapsed_ms={} recipe_worker={:?}",
            started.elapsed().as_millis(),
            f.app
                .dataset_panel
                .as_ref()
                .and_then(|p| p.recipe.worker_diagnostic()),
        );
        frame(f, ctx, vec![]);
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn members(f: &Fixture, id: i64) -> (i64, Vec<usize>) {
    match f.scope.request(detail(id, None, 0)).unwrap().view.unwrap() {
        View::Detail {
            dataset, media_ids, ..
        } => (dataset.revision, media_ids),
        _ => panic!("unexpected page"),
    }
}

#[test]
fn gallery_confirmation_roundtrip_preserves_original_and_deletion_state() {
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let mut f = Fixture::new().unwrap();
    let id = f.ids[0] as usize;
    let path = f.app.ingest.stored[&id].path.clone();
    let original = std::fs::read(&path).unwrap();
    f.app.dataset_panel.as_mut().unwrap().name = "本地测试".into();
    click(&mut f, &ctx, "新建空集");
    let Some(View::Detail { dataset, .. }) = &f.app.dataset_panel.as_ref().unwrap().view else {
        panic!("no detail");
    };
    let set = dataset.dataset_id;
    f.app.selected_media.insert(id);
    click(&mut f, &ctx, "加入图库所选 (1)");
    assert_eq!(members(&f, set), (1, vec![]));
    click(&mut f, &ctx, "取消");
    assert_eq!(members(&f, set), (1, vec![]));
    click(&mut f, &ctx, "加入图库所选 (1)");
    f.app.selected_media.insert(f.ids[1] as usize);
    frame(&mut f, &ctx, vec![]);
    assert!(f.app.dataset_panel.as_ref().unwrap().review.is_none());
    f.app.selected_media.remove(&(f.ids[1] as usize));
    click(&mut f, &ctx, "加入图库所选 (1)");
    click(&mut f, &ctx, "确认加入");
    assert_eq!(members(&f, set), (2, vec![id]));
    click(&mut f, &ctx, "加入图库所选 (1)");
    click(&mut f, &ctx, "确认加入");
    assert_eq!(members(&f, set), (2, vec![id]));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !f.app.ingest.textures.contains_key(&id) {
        assert!(
            Instant::now() < deadline,
            "waiting for the actual thumbnail"
        );
        frame(&mut f, &ctx, vec![]);
        std::thread::sleep(Duration::from_millis(5));
    }
    click(&mut f, &ctx, "member-image");
    click(&mut f, &ctx, "移出成员 (1)");
    click(&mut f, &ctx, "确认移出");
    assert_eq!(members(&f, set), (3, vec![]));
    assert_eq!(std::fs::read(path).unwrap(), original);
    assert!(f.app.pending_deletion.is_empty());
    assert_eq!(f.app.selected_media, BTreeSet::from([id]));
}

#[test]
fn external_change_blocks_stale_review_and_switching_libraries_discards_it() {
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let mut f = Fixture::new().unwrap();
    let set = f.create().unwrap();
    f.app.selected_media.insert(f.ids[0] as usize);
    click(&mut f, &ctx, "加入图库所选 (1)");
    f.scope
        .request(Command::Members {
            dataset_id: set,
            expected_revision: 1,
            add: vec![f.ids[1]],
            remove: vec![],
        })
        .unwrap();
    click(&mut f, &ctx, "确认加入");
    assert!(f
        .app
        .dataset_panel
        .as_ref()
        .unwrap()
        .error
        .unwrap()
        .contains("已被修改"));
    assert_eq!(members(&f, set), (2, vec![f.ids[1] as usize]));
    click(&mut f, &ctx, "刷新列表");
    assert!(
        matches!(&f.app.dataset_panel.as_ref().unwrap().view,Some(View::List{datasets,..}) if datasets.len()==1 && datasets[0].member_count==1)
    );
    click(&mut f, &ctx, &format!("#{set} · 1 张   合成测试 · 渐变色"));
    click(&mut f, &ctx, "加入图库所选 (1)");
    assert!(f.app.dataset_panel.as_ref().unwrap().review.is_some());
    f.app.prefs.root.push_str("-other");
    frame(&mut f, &ctx, vec![]);
    assert!(f.app.dataset_panel.is_none());
}

#[cfg(debug_assertions)]
#[test]
fn native_capture_stages_use_real_queries_and_thumbnails() {
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let mut f = Fixture::new().unwrap();
    for stage in 0..6 {
        if stage > 0 {
            f.advance(stage).unwrap();
        }
        let text = frame(&mut f, &ctx, vec![]);
        assert!(text.iter().any(|(t, _)| t == "虚拟训练集"));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while f.app.ingest.textures.len() < 3 {
        assert!(Instant::now() < deadline);
        f.app
            .ingest
            .thumbnails
            .poll(&ctx, &mut f.app.ingest.textures);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(f
        .app
        .dataset_panel
        .as_ref()
        .unwrap()
        .error
        .unwrap()
        .contains("已被修改"));
    for step in 6..9 {
        f.advance(step).unwrap();
        let text = frame(&mut f, &ctx, vec![]);
        let expected = ["预检配方", "确认导出并冻结", "已冻结并校验 3 张"][step - 6];
        assert!(text.iter().any(|(t, _)| t.contains(expected)), "{text:?}");
    }
}

#[test]
fn gallery_recipe_checks_selection_and_freezes_real_gallery_exports() {
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let mut f = Fixture::new().unwrap();
    let dest = f.scope.catalog.parent().unwrap().join("训练包");
    std::fs::create_dir(&dest).unwrap();
    let mut repo = SqliteCatalog::connect_existing(&f.scope.catalog, false).unwrap();
    for &id in &f.ids {
        let media = repo.media_by_id(id).unwrap().unwrap();
        repo.write_artifact(&media, "tags", "gradient, colorful", "human", "complete")
            .unwrap();
        repo.review_artifact(id, "tags").unwrap();
        f.app.selected_media.insert(id as usize);
    }
    click(&mut f, &ctx, "配方导出");
    f.app.dataset_panel.as_mut().unwrap().recipe.output = dest.to_str().unwrap().into();
    click(&mut f, &ctx, "预检配方");
    let editor = &f.app.dataset_panel.as_ref().unwrap().recipe;
    assert!(editor.approved.is_some(), "{:?}", editor.error);
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
    f.app.selected_media.remove(&(f.ids[2] as usize));
    frame(&mut f, &ctx, vec![]);
    assert!(f
        .app
        .dataset_panel
        .as_ref()
        .unwrap()
        .recipe
        .approved
        .is_none());
    click(&mut f, &ctx, "预检配方");
    click(&mut f, &ctx, "确认导出并冻结");
    let editor = &f.app.dataset_panel.as_ref().unwrap().recipe;
    assert!(
        editor
            .notice
            .as_ref()
            .is_some_and(|v| v.contains("校验 2 张")),
        "{:?}",
        editor.error
    );
    let receipt = std::fs::read_dir(dest.join("snapshot"))
        .unwrap()
        .filter_map(|r| r.ok())
        .find(|r| r.file_name().to_string_lossy().starts_with("recipe-"))
        .unwrap();
    let receipt: serde_json::Value =
        serde_json::from_slice(&std::fs::read(receipt.path()).unwrap()).unwrap();
    let samples = receipt["samples"].as_array().unwrap();
    assert_eq!(samples.len(), 2);
    for sample in samples {
        let image = dest.join("images").join(sample["image"].as_str().unwrap());
        assert_eq!(
            sample["text"],
            std::fs::read_to_string(image.with_extension("txt")).unwrap()
        );
        assert_eq!(image::image_dimensions(image).unwrap(), (240, 180));
    }
    assert_eq!(repo.list_workflows().unwrap()[0].state, "completed");
    assert!(f.app.pending_deletion.is_empty());
}

#[test]
fn gallery_recipe_all_kept_has_no_visible_page_dependency() {
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let mut f = Fixture::new().unwrap();
    let dest = f.scope.catalog.parent().unwrap().join("全库配方");
    std::fs::create_dir(&dest).unwrap();
    let mut repo = SqliteCatalog::connect_existing(&f.scope.catalog, false).unwrap();
    for &id in &f.ids {
        let media = repo.media_by_id(id).unwrap().unwrap();
        repo.write_artifact(&media, "tags", "gradient, colorful", "human", "complete")
            .unwrap();
        repo.review_artifact(id, "tags").unwrap();
    }
    assert!(f.app.selected_media.is_empty());
    click(&mut f, &ctx, "配方导出");
    f.app.dataset_panel.as_mut().unwrap().recipe.output = dest.display().to_string();
    click(&mut f, &ctx, "全部已保留");
    click(&mut f, &ctx, "预检配方");
    assert!(std::fs::read_dir(&dest).unwrap().next().is_none());
    // Take a bounded, best-effort snapshot while the fixture is still alive.
    // This is diagnostic only: keep the existing wait/receipt assertions and
    // rethrow the original failure. Never print paths, filenames or contents.
    let export = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        click(&mut f, &ctx, "确认分批导出并冻结");
    }));
    if let Err(failure) = export {
        if !failure
            .downcast_ref::<String>()
            .is_some_and(|message| message.starts_with("dataset worker stalled;"))
        {
            std::panic::resume_unwind(failure);
        }
        fn file_count(dir: &std::path::Path, prefix: &str, extension: &str) -> usize {
            std::fs::read_dir(dir)
                .ok()
                .into_iter()
                .flatten()
                .take(32)
                .filter_map(|entry| entry.ok())
                .filter(|entry| {
                    entry.file_type().is_ok_and(|kind| kind.is_file())
                        && entry.file_name().to_string_lossy().starts_with(prefix)
                        && entry.path().extension().is_some_and(|ext| ext == extension)
                })
                .count()
        }

        fn part_milestones(part: &std::path::Path, kind: &'static str) {
            let images = part.join("images");
            let receipts = images.join(".bdm-manifests");
            let snapshot = part.join("snapshot");
            eprintln!(
                "recipe part milestones: kind={kind} images={} texts={} image_receipts={} index={} index_receipt={} snapshot_objects_started={} snapshot_manifests={} recipe_receipts={} part_receipt={}",
                file_count(&images, "media_", "png"),
                file_count(&images, "media_", "txt"),
                file_count(&receipts, "media_", "json"),
                images.join("annotations.jsonl").is_file(),
                receipts.join("annotations-index.json").is_file(),
                snapshot.join("blobs").is_dir(),
                file_count(&snapshot.join("snapshots"), "", "jsonl"),
                file_count(&snapshot, "recipe-", "json"),
                part.join("part.json").is_file(),
            );
        }

        let staged: Vec<_> = std::fs::read_dir(&dest)
            .ok()
            .into_iter()
            .flatten()
            .take(32)
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry.file_type().is_ok_and(|kind| kind.is_dir())
                    && entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".bdm-part-")
            })
            .take(4)
            .collect();
        let promoted = dest.join("part-000000");
        eprintln!(
            "recipe export milestones: plan={} export_lock={} staged_count={} promoted={} final_manifest={}",
            dest.join("plan.json").is_file(),
            dest.join(".bdm-export-lock").is_file(),
            staged.len(),
            promoted.is_dir(),
            dest.join("manifest.json").is_file(),
        );
        for part in staged {
            part_milestones(&part.path(), "staged");
        }
        if promoted.is_dir() {
            part_milestones(&promoted, "promoted");
        }
        std::panic::resume_unwind(failure);
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dest.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["summary"]["planned"], f.ids.len());
    assert_eq!(manifest["summary"]["all_kept"], true);
}

#[test]
fn local_image_preview_cancel_and_confirm_bind_the_selected_dataset_and_caption() {
    use bdm_infrastructure::datasets::TextKind;
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let mut f = Fixture::new().unwrap();
    let set = f.create().unwrap();
    f.app.prefs.minimum_short_side = 1;
    let path = f.scope.catalog.with_file_name("输入图.png");
    image::RgbImage::from_pixel(260, 180, image::Rgb([77, 25, 103]))
        .save(&path)
        .unwrap();
    std::fs::write(path.with_extension("txt"), "本集独立文本").unwrap();
    let original = std::fs::read(&path).unwrap();
    for confirm in [false, true] {
        click(&mut f, &ctx, "本地导入");
        click(&mut f, &ctx, "粘贴图片绝对路径");
        frame(
            &mut f,
            &ctx,
            vec![egui::Event::Paste(path.to_string_lossy().into_owned())],
        );
        click(&mut f, &ctx, "读取同名 .txt 作为本集 Caption");
        click(&mut f, &ctx, "预检");
        let shown = frame(&mut f, &ctx, vec![]);
        assert!(shown.iter().any(|(s, _)| s == "本集独立文本"), "{shown:?}");
        assert_eq!(members(&f, set), (1, vec![]));
        if !confirm {
            click(&mut f, &ctx, "取消");
            assert_eq!(members(&f, set), (1, vec![]));
        } else {
            click(&mut f, &ctx, "确认导入并保留源文件");
            assert_intake_receipt(&mut f, &ctx);
            click(&mut f, &ctx, "返回训练集");
        }
    }
    let (_, members) = members(&f, set);
    assert_eq!(members.len(), 1);
    let field = SqliteCatalog::connect_existing(&f.scope.catalog, true)
        .unwrap()
        .dataset(
            &f.scope.library,
            Command::MemberText {
                dataset_id: set,
                media_id: members[0] as i64,
                kind: TextKind::Caption,
            },
        )
        .unwrap();
    assert_eq!(field["effective_text"], "本集独立文本");
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(
        std::fs::read_to_string(path.with_extension("txt")).unwrap(),
        "本集独立文本"
    );
}

#[test]
fn dropped_image_and_caption_require_review_and_reuse_without_clearing_source() {
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let mut f = Fixture::new().unwrap();
    let set = f.create().unwrap();
    f.app.prefs.minimum_short_side = 1;
    let path = f.scope.catalog.with_file_name("拖入 图像.png");
    image::RgbImage::from_pixel(240, 180, image::Rgb([28, 61, 92]))
        .save(&path)
        .unwrap();
    let original = std::fs::read(&path).unwrap();
    let caption = path.with_extension("txt");
    std::fs::write(&caption, "原始文本与 Windows CRLF\r\n").unwrap();
    let dropped = |path: std::path::PathBuf| egui::DroppedFile {
        path: Some(path),
        ..Default::default()
    };
    let sources = f.scope.library.join("originals");
    let count = || std::fs::read_dir(&sources).unwrap().count();
    let before = count();
    for confirm in [false, true] {
        click(&mut f, &ctx, "本地导入");
        frame_with_drops(
            &mut f,
            &ctx,
            vec![],
            vec![dropped(path.clone()), dropped(caption.clone())],
        );
        assert!(frame(&mut f, &ctx, vec![])
            .iter()
            .any(|(label, _)| label.contains("一次只可拖入")));
        frame_with_drops(&mut f, &ctx, vec![], vec![dropped(path.clone())]);
        assert_eq!(members(&f, set), (1, vec![]));
        assert_eq!(count(), before);
        click(&mut f, &ctx, "读取同名 .txt 作为本集 Caption");
        click(&mut f, &ctx, "预检");
        assert_eq!(members(&f, set), (1, vec![]));
        assert_eq!(count(), before);
        if !confirm {
            click(&mut f, &ctx, "取消");
        } else {
            click(&mut f, &ctx, "确认导入并保留源文件");
            assert_intake_receipt(&mut f, &ctx);
        }
    }
    let (_, ids) = members(&f, set);
    assert_eq!(ids.len(), 1);
    assert_eq!(count(), before + 1);
    let mut repo = SqliteCatalog::connect_existing(&f.scope.catalog, true).unwrap();
    let id = ids[0] as i64;
    let managed = repo.media_by_id(id).unwrap().unwrap();
    assert_eq!(std::fs::read(&managed.path).unwrap(), original);
    let field = repo
        .dataset(
            &f.scope.library,
            Command::MemberText {
                dataset_id: set,
                media_id: id,
                kind: bdm_infrastructure::datasets::TextKind::Caption,
            },
        )
        .unwrap();
    assert_eq!(field["effective_text"], "原始文本与 Windows CRLF\r\n");
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(
        std::fs::read_to_string(&caption).unwrap(),
        "原始文本与 Windows CRLF\r\n"
    );
}

#[test]
fn local_image_preview_projects_geometry_without_processing_exif_or_icc() {
    use image::{
        codecs::png::{PngDecoder, PngEncoder},
        ImageDecoder, ImageEncoder,
    };
    use std::io::Cursor;
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let mut f = Fixture::new().unwrap();
    let set = f.create().unwrap();
    f.app.prefs.minimum_short_side = 1;
    let path = f.scope.catalog.with_file_name("large transparent.png");
    let rgba = image::RgbaImage::from_pixel(4096, 1100, image::Rgba([64, 14, 233, 9]));
    // Little-endian TIFF IFD0 with orientation 6 (90° clockwise).
    // The color-profile payload is synthetic; this tests retention, not display.
    let exif = b"II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
    let profile = b"synthetic profile payload".to_vec();
    let mut input = Vec::new();
    let mut png = PngEncoder::new(&mut input);
    png.set_exif_metadata(exif.clone()).unwrap();
    png.set_icc_profile(profile.clone()).unwrap();
    png.write_image(rgba.as_raw(), 4096, 1100, image::ExtendedColorType::Rgba8)
        .unwrap();
    let mut metadata = PngDecoder::new(Cursor::new(&input)).unwrap();
    assert_eq!(metadata.exif_metadata().unwrap(), Some(exif));
    assert_eq!(metadata.icc_profile().unwrap(), Some(profile));
    std::fs::write(&path, &input).unwrap();
    let originals = f.scope.library.join("originals");
    let managed = || std::fs::read_dir(&originals).unwrap().count();
    let before = managed();
    click(&mut f, &ctx, "本地导入");
    click(&mut f, &ctx, "粘贴图片绝对路径");
    frame(
        &mut f,
        &ctx,
        vec![egui::Event::Paste(path.to_string_lossy().into_owned())],
    );
    click(&mut f, &ctx, "预检");
    let labels = frame(&mut f, &ctx, vec![]);
    assert!(
        labels.iter().any(|(s, _)| s == "源文件像素 4096 × 1100 px"),
        "{labels:?}"
    );
    assert!(
        labels.iter().any(|(s, _)| {
            s.contains("等比尺寸参考 3951 × 1061 px") && s.contains("只算尺寸；本次不缩小原件")
        }),
        "{labels:?}"
    );
    click(&mut f, &ctx, "取消");
    assert_eq!(members(&f, set), (1, vec![]));
    assert_eq!(std::fs::read(&path).unwrap(), input);
    assert_eq!(managed(), before);
}

// Both the success and error screens have a return button. Verify the actual
// committed worker receipt, not the presence of a shared navigation control.
fn assert_intake_receipt(f: &mut Fixture, ctx: &egui::Context) {
    let labels = frame(f, ctx, vec![]);
    assert!(
        labels
            .iter()
            .any(|(s, _)| s.contains("已在本训练集，源文件保留")),
        "no confirmed intake receipt; visible labels: {labels:?}"
    );
}

#[test]
fn local_intake_budget_contention_preserves_input_and_allows_explicit_retry() {
    // The desktop depends on the normal infrastructure build. Isolate its real
    // per-user ledger in a child process instead of changing process-global
    // HOME/LOCALAPPDATA underneath other parallel tests.
    const NAME: &str = "gallery::datasets::tests::local_intake_budget_contention_preserves_input_and_allows_explicit_retry";
    const CHILD: &str = "BDM_TEST_DATASET_INTAKE_BUSY_HOME";
    if std::env::var_os(CHILD).is_none() {
        let temp = tempfile::tempdir().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .current_dir(temp.path())
            .env(CHILD, temp.path())
            .env("HOME", temp.path())
            .env("LOCALAPPDATA", temp.path())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "child failed: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let test_home = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
    assert_eq!(
        std::env::current_dir().unwrap().canonicalize().unwrap(),
        test_home.canonicalize().unwrap()
    );
    assert_eq!(
        std::env::var_os("HOME").as_deref(),
        Some(test_home.as_os_str())
    );
    assert_eq!(
        std::env::var_os("LOCALAPPDATA").as_deref(),
        Some(test_home.as_os_str())
    );
    #[cfg(windows)]
    let ledger = test_home.join("bdm/volume-budget-v1/claims.sqlite3");
    #[cfg(not(windows))]
    let ledger = test_home.join(".local/state/bdm/volume-budget-v1/claims.sqlite3");
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let mut f = Fixture::new().unwrap();
    let set = f.create().unwrap();
    f.app.prefs.minimum_short_side = 1;
    let path = f.scope.catalog.with_file_name("保留源.png");
    image::RgbImage::from_pixel(48, 32, image::Rgb([77, 25, 103]))
        .save(&path)
        .unwrap();
    let original = std::fs::read(&path).unwrap();
    let txt = path.with_extension("txt");
    std::fs::write(&txt, "保留注释").unwrap();
    drop(bdm_infrastructure::volume_budget::reserve_existing(&f.scope.library, 0).unwrap());
    let mut db =
        rusqlite::Connection::open_with_flags(ledger, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .unwrap();
    let blocker = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    click(&mut f, &ctx, "本地导入");
    click(&mut f, &ctx, "粘贴图片绝对路径");
    frame(
        &mut f,
        &ctx,
        vec![egui::Event::Paste(path.display().to_string())],
    );
    click(&mut f, &ctx, "读取同名 .txt 作为本集 Caption");
    click(&mut f, &ctx, "预检");
    f.app
        .dataset_panel
        .as_mut()
        .unwrap()
        .intake
        .as_mut()
        .unwrap()
        .trace_confirmation("locked-ledger");
    click(&mut f, &ctx, "确认导入并保留源文件");
    let labels = frame(&mut f, &ctx, vec![]);
    assert!(labels.iter().any(|(s, _)| s == BUSY_NOTICE), "{labels:?}");
    assert!(!labels.iter().any(|(s, _)| s.contains("已在本训练集")));
    assert_eq!(members(&f, set), (1, vec![]));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(std::fs::read_to_string(&txt).unwrap(), "保留注释");
    drop(blocker);
    frame(&mut f, &ctx, vec![]);
    assert_eq!(members(&f, set), (1, vec![])); // releasing the lock is not approval
    click(&mut f, &ctx, "预检");
    f.app
        .dataset_panel
        .as_mut()
        .unwrap()
        .intake
        .as_mut()
        .unwrap()
        .trace_confirmation("explicit-retry");
    click(&mut f, &ctx, "确认导入并保留源文件");
    assert_intake_receipt(&mut f, &ctx);
    assert_eq!(members(&f, set).1.len(), 1);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(std::fs::read_to_string(&txt).unwrap(), "保留注释");
}

#[cfg(target_os = "linux")]
#[test]
fn local_transfer_shows_separate_confirmation_and_preserves_recovery_bytes() {
    let ctx = egui::Context::default();
    crate::theme::setup(&ctx);
    let mut f = Fixture::new().unwrap();
    let set = f.create().unwrap();
    f.app.prefs.minimum_short_side = 1;
    let path = f.scope.catalog.with_file_name("待移交.png");
    image::RgbImage::from_pixel(40, 38, image::Rgb([92, 11, 75]))
        .save(&path)
        .unwrap();
    let original = std::fs::read(&path).unwrap();
    click(&mut f, &ctx, "本地导入");
    click(&mut f, &ctx, "粘贴图片绝对路径");
    frame(
        &mut f,
        &ctx,
        vec![egui::Event::Paste(path.to_string_lossy().into_owned())],
    );
    click(&mut f, &ctx, "入库后把所选图文移至源盘恢复目录");
    click(&mut f, &ctx, "预检");
    assert!(path.is_file());
    assert_eq!(members(&f, set), (1, vec![]));
    click(&mut f, &ctx, "确认移交到恢复目录");
    let labels = frame(&mut f, &ctx, vec![]);
    assert!(
        labels
            .iter()
            .any(|(label, _)| label.contains("原路径已移交")),
        "{labels:?}"
    );
    let hold = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|it| it.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".bdm-intake-")
        })
        .expect("durable source recovery directory");
    assert!(!path.exists());
    assert!(hold.join("intent.json").is_file());
    assert_eq!(std::fs::read(hold.join("source-image")).unwrap(), original);
    assert_eq!(members(&f, set).1.len(), 1);
}
