use super::*;
use crate::ai::TrainingAnnotation;

fn bundle() -> serde_json::Value {
    json!({
        "short_caption":"Two figures stand side by side.",
        "long_caption":"The figure at left wears a blue coat. The figure at right wears a white dress.",
        "instances":[
            {"instance_id":"left","character_tag":"character","bbox_1000_xyxy":[0,0,450,1000],
             "caption":"The figure on the left wears a blue coat."},
            {"instance_id":"right","character_tag":"character","bbox_1000_xyxy":[510,120,984,990],
             "caption":"The figure on the right wears a white dress."}
        ]
    })
}

#[test]
fn training_instances_require_local_identities_and_verified_outfit_relations() {
    let (f, _, mut m) = fixture();
    let mut rules = f.repo.tag_rules().unwrap();
    let mut bundle: TrainingAnnotation = serde_json::from_value(bundle()).unwrap();
    m.post.tag_string_character = "hero hero_blue hero_white other".into();
    m.post.tag_string = "hero hero_blue hero_white other 2girls blue_coat white_dress".into();
    m.post.tag_string_general = "2girls blue_coat white_dress".into();
    for tag in ["hero", "hero_blue", "hero_white", "other"] {
        rules.categories.insert(tag.into(), 4);
    }
    for (row, variant, tag) in [
        (0, "hero_blue", "blue coat"),
        (1, "hero_white", "white dress"),
    ] {
        let instance = &mut bundle.instances[row];
        instance.character_tag = Some("hero".into());
        instance.variant_tag = Some(variant.into());
        instance.tags = vec![tag.into()];
    }
    assert_eq!(
        bundle.validate(&m, &rules),
        Err("unverified_character_or_variant")
    );
    for name in ["hero_blue", "hero_white"] {
        rules.confirm_character_relation("hero", name).unwrap();
    }
    assert_eq!(bundle.validate(&m, &rules), Ok(()));
    assert_eq!(bundle.inline_bbox_caption(),
        "<box>0,0,450,1000</box> The figure on the left wears a blue coat.\n<box>510,120,984,990</box> The figure on the right wears a white dress.");
    bundle.instances[1].character_tag = Some("other".into());
    assert_eq!(
        bundle.validate(&m, &rules),
        Err("unverified_character_or_variant")
    );
    bundle.instances[1].character_tag = Some("hero".into());
    rules.reject_character_relation("hero", "hero_white");
    assert_eq!(
        bundle.validate(&m, &rules),
        Err("unverified_character_or_variant")
    );
}

#[test]
fn training_conflicts_fail_before_any_text_is_written() {
    let (mut f, settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    let mut args = annotation_args(&m);
    args.training = Some(serde_json::from_value(bundle()).unwrap());
    let error = tools::annotate(&mut f.repo, &settings, args.clone()).unwrap_err();
    assert_eq!(
        tools::error_result(error).metadata["code"],
        "final_assessment_required"
    );
    tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Keep)).unwrap();
    let before = jobs::annotation_revision(&f.repo, &m).unwrap();
    for (field, value) in [
        ("instance_id", json!("left")),
        ("bbox_1000_xyxy", json!([0, 0, 450, 1000])),
        ("bbox_1000_xyxy", json!([-1, 0, 450, 1000])),
        ("bbox_1000_xyxy", json!([500, 2, 500, 1000])),
        ("bbox_1000_xyxy", json!([500, 2, 700, 1001])),
        ("character_tag", json!("character_lookalike")),
        ("variant_tag", json!("invented_costume")),
        ("tags", json!(["unknown tag"])),
        ("tags", json!(["scenery", "scenery"])),
        ("caption", json!("By @artist")),
        ("caption", json!("<box>0,0,1,1</box>")),
    ] {
        let mut bad = bundle();
        bad["instances"][1][field] = value;
        args.training = Some(serde_json::from_value(bad.clone()).unwrap());
        let error = tools::annotate(&mut f.repo, &settings, args.clone()).unwrap_err();
        assert_eq!(
            tools::error_result(error).metadata["code"],
            "invalid_training",
            "{bad}"
        );
        assert_eq!(jobs::annotation_revision(&f.repo, &m).unwrap(), before);
    }
}

#[test]
fn training_current_crop_only_and_explicit_revision_fence() {
    let (mut f, settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Keep)).unwrap();
    let mut args = annotation_args(&m);
    args.caption = None;
    args.tags = None;
    let mut variants = bundle();
    variants["core_tags"] = json!(["scenery"]);
    variants["short_complement"] = json!("The figures face the sun.");
    variants["long_complement"] = json!("The figures turn toward the sun on the left.");
    variants["style_caption"] = json!("The contours taper.");
    args.training = Some(serde_json::from_value(variants).unwrap());
    let saved = tools::annotate(&mut f.repo, &settings, args.clone()).unwrap();
    let result = &saved.metadata["annotation_details"]["training"];
    assert_eq!(result["core_tag_count"], 1);
    assert_eq!(result["short_complement"], true);
    assert_eq!(result["long_complement"], true);
    assert_eq!(result["style_caption"], true);
    assert_eq!(
        saved.metadata["annotation_details"]["training"]["instance_count"],
        2
    );
    assert_eq!(saved.metadata["verification"]["semantic_approval"], false);
    let original = tools::annotation_details(&f.repo, m.id).unwrap();
    assert_eq!(original.training, args.training);
    let revision = jobs::annotation_revision(&f.repo, &m).unwrap();
    args.overwrite = true;
    args.training.as_mut().unwrap().short_caption = Some("Two people.".into());
    for stale in [None, Some("older".to_string())] {
        args.expected_annotation_revision = stale;
        let err = tools::annotate(&mut f.repo, &settings, args.clone()).unwrap_err();
        assert_eq!(
            tools::error_result(err).metadata["code"],
            "annotation_conflict"
        );
        assert_eq!(tools::annotation_details(&f.repo, m.id).unwrap(), original);
    }
    args.expected_annotation_revision = Some(revision);
    tools::annotate(&mut f.repo, &settings, args.clone()).unwrap();
    let err = tools::annotate(&mut f.repo, &settings, args).unwrap_err();
    assert_eq!(
        tools::error_result(err).metadata["code"],
        "annotation_conflict"
    );
    tools::crop(&mut f.repo, &settings, crop_args(&m, false)).unwrap();
    tools::crop(&mut f.repo, &settings, crop_args(&m, true)).unwrap();
    let current = f.repo.media_by_id(m.id).unwrap().unwrap();
    assert_ne!(current.sha256, m.sha256);
    assert!(tools::annotation_details(&f.repo, m.id)
        .unwrap()
        .training
        .is_none());
    view(&mut f.repo, &settings, m.id);
    // Even if stale metadata reappears, an unrelated region edit cannot rebind it.
    f.repo.save_annotation_details(m.id, &original).unwrap();
    let mut partial = annotation_args(&current);
    partial.tags = None;
    let legacy = tools::annotate(&mut f.repo, &settings, partial.clone()).unwrap();
    assert_eq!(
        legacy.metadata["annotation_details"]["training"]["status"],
        "invalidated"
    );
    assert!(tools::annotation_details(&f.repo, m.id)
        .unwrap()
        .training
        .is_none());
    f.repo.review_artifact(m.id, "caption").unwrap();
    let caption = fs::read(m.path.with_extension("txt")).unwrap();
    f.repo.save_annotation_details(m.id, &original).unwrap();
    partial.caption = None;
    partial.visual_regions = Some(vec![]);
    tools::annotate(&mut f.repo, &settings, partial).unwrap();
    let latest = tools::annotation_details(&f.repo, m.id).unwrap();
    assert!(latest.training.is_none());
    assert_eq!(latest.image_sha256, Some(current.sha256));
    assert_eq!(fs::read(m.path.with_extension("txt")).unwrap(), caption);
}

#[test]
fn training_leased_contract_and_jsonl_roundtrip() {
    let (mut f, _, m) = fixture();
    let s = service(&f, true);
    let raw = fs::read(m.path.with_extension("raw_tags.txt")).unwrap();
    ok(
        &s,
        "job_submit",
        json!({"request_id":"training-1","mode":"curate","media_ids":[m.id],"outputs":["caption","regions"]}),
    );
    ok(&s, "jobs_tick", json!({}));
    let item = ok(&s, "work_claim", json!({"owner":"test"}))["items"][0].clone();
    ok(&s, "work_view", leased_input(&item, "view", json!({})));
    let mut report = serde_json::to_value(assessment(&m, Decision::Keep)).unwrap();
    for key in ["media_id", "expected_sha256"] {
        report.as_object_mut().unwrap().remove(key);
    }
    ok(&s, "work_assess", leased_input(&item, "inspect", report));
    let mut input = json!({"caption":"Two figures.","training":bundle(),"model":"test","reason":"Synthetic contract fixture"});
    input["training"]["instances"][0]["bbox_1000_xyxy"] = json!([0, 0, 0, 0]);
    let invalid = s.execute(
        "work_annotate",
        leased_input(&item, "invalid", input.clone()),
    );
    assert_eq!(invalid.metadata["code"], "invalid_training");
    input["training"] = bundle();
    let request = leased_input(&item, "save", input);
    let saved = ok(&s, "work_annotate", request.clone());
    assert_eq!(saved["next_stage"], "completed");
    assert_eq!(ok(&s, "work_annotate", request), saved);
    assert_eq!(
        fs::read(m.path.with_extension("raw_tags.txt")).unwrap(),
        raw
    );
    let got = ok(&s, "view", json!({"media_id":m.id}));
    assert_eq!(
        got["annotation_revision"],
        jobs::annotation_revision(&f.repo, &m).unwrap()
    );
    assert_eq!(
        got["annotation_details"]["training"]["instances"][1]["instance_id"],
        "right"
    );
    let mut job = f.repo.new_workflow("export", vec![m.id]).unwrap();
    job.mode = "caption".into();
    job.export_layout = "flat".into();
    let root = f.directory.path().join("export");
    crate::export::run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("annotations.jsonl")).unwrap()).unwrap();
    assert_eq!(
        record["annotation_details"]["training"],
        got["annotation_details"]["training"]
    );
    assert_eq!(record["annotation_matches_source_current"], true);
}

#[test]
fn training_cannot_escape_caption_only_output_scope() {
    let (f, _, m) = fixture();
    let (s, item, _) = start_work(&f, m.id, "annotate");
    ok(&s, "work_view", leased_input(&item, "view", json!({})));
    let payload =
        json!({"caption":"Two figures.","training":bundle(),"model":"test","reason":"fixture"});
    let err = s.execute("work_annotate", leased_input(&item, "extra", payload));
    assert_eq!(err.metadata["code"], "output_not_requested");
}

#[test]
fn final_crop_projects_only_visible_verified_outfit_into_both_texts_and_export() {
    use md5::Md5;
    // Synthetic two-panel PNG. The fixture supplies the labels; this tests
    // native crop geometry, not a vision model's ability to identify a person.
    let mut f = crate::workflow_tests::fixture();
    let image = image::RgbImage::from_fn(1600, 800, |x, _| {
        image::Rgb(if x < 800 {
            [220, 120, 30]
        } else {
            [30, 120, 220]
        })
    });
    let mut output = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut output, image::ImageFormat::Png)
        .unwrap();
    f.provider.bytes = output.into_inner();
    f.post.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    f.post.file_size = f.provider.bytes.len() as u64;
    f.post.image_width = 1600;
    f.post.tag_string = "artist hero hero_blue guest 2girls".into();
    f.post.tag_string_character = "hero hero_blue guest".into();
    f.post.tag_string_general = "2girls".into();
    let mut rules = f.repo.tag_rules().unwrap();
    for tag in ["hero", "hero_blue", "guest"] {
        rules.categories.insert(tag.into(), 4);
    }
    for tag in ["solo", "2girls", "blue_coat"] {
        rules.categories.insert(tag.into(), 0);
    }
    rules
        .confirm_character_relation("hero", "hero_blue")
        .unwrap();
    f.repo.save_tag_rules(&rules).unwrap();
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let m = f.repo.list_media().unwrap().remove(0);
    let raw = fs::read(m.path.with_extension("raw_tags.txt")).unwrap();
    let s = service(&f, true);
    ok(&s, "view", json!({"media_id":m.id}));
    let mut proposal = json!({"media_id":m.id,"expected_sha256":m.sha256,
        "bbox_1000_xyxy":[500,0,1000,1000],"ratio":"1:1","model":"fixture","reason":"Right panel"});
    let preview = ok(&s, "crop", proposal.clone());
    proposal["preview_sha256"] = preview["preview_sha256"].clone();
    proposal["apply"] = json!(true);
    ok(&s, "crop", proposal);
    let current = f.repo.media_by_id(m.id).unwrap().unwrap();
    let view = ok(&s, "view", json!({"media_id":m.id}));
    assert_eq!(view["current_edit"]["parent_sha256"], m.sha256);
    ok(
        &s,
        "assess",
        serde_json::to_value(assessment(&current, Decision::Keep)).unwrap(),
    );
    let input = json!({"media_id":m.id,"expected_sha256":current.sha256,
        "caption":"One figure in a blue coat.", "tags":["solo","blue coat"],
        "training":{
            "short_caption":"One figure in blue.",
            "instances":[{"instance_id":"right","character_tag":"hero","variant_tag":"hero_blue",
                "bbox_1000_xyxy":[50,25,980,900],"tags":["blue coat"],"caption":"A blue coat."}],
            "cropped_out":{"parent_sha256":m.sha256,"subjects":[
                {"source_tag":"guest","parent_bbox_1000_xyxy":[100,25,500,980]}]}
        },"model":"fixture","reason":"Left panel removed"});
    let before = jobs::annotation_revision(&f.repo, &current).unwrap();
    for (path, value) in [
        ("/training/cropped_out/parent_sha256", json!(current.sha256)),
        (
            "/training/cropped_out/subjects/0/parent_bbox_1000_xyxy",
            json!([100, 25, 501, 980]),
        ),
        (
            "/training/cropped_out/subjects/0/source_tag",
            json!("hero_blue"),
        ),
        (
            "/training/cropped_out/subjects/0/source_tag",
            json!("lookalike"),
        ),
        ("/training/instances/0/character_tag", json!("guest")),
        ("/tags", json!(["2girls"])),
        ("/caption", json!(null)),
    ] {
        let mut bad = input.clone();
        *bad.pointer_mut(path).unwrap() = value;
        let failed = s.execute("annotate", bad);
        assert_eq!(
            failed.metadata["code"], "invalid_training",
            "{path}: {}",
            failed.metadata
        );
        assert_eq!(
            jobs::annotation_revision(&f.repo, &current).unwrap(),
            before
        );
    }
    // Rounding an edge inward must not excuse a fraction of a visible pixel.
    let mut boundary = current.clone();
    boundary.post.image_width = 1536;
    boundary.edit.as_mut().unwrap().crop.as_mut().unwrap().x = 511;
    let mut training: TrainingAnnotation =
        serde_json::from_value(input["training"].clone()).unwrap();
    training.cropped_out.as_mut().unwrap().subjects[0].parent_bbox_1000_xyxy = [100, 25, 333, 980];
    assert_eq!(
        training.validate(&boundary, &rules),
        Err("empty_or_partially_visible_parent_bbox")
    );
    let saved = ok(&s, "annotate", input.clone());
    assert_eq!(
        saved["annotation_details"]["training"]["cropped_out_count"],
        1
    );
    assert_eq!(saved["annotation_details"]["training"]["instance_count"], 1);
    assert_eq!(
        fs::read_to_string(current.path.with_extension("txt")).unwrap(),
        "@artist, hero blue, One figure in a blue coat."
    );
    assert_eq!(
        fs::read_to_string(current.path.with_extension("tags.txt")).unwrap(),
        "@artist, hero blue, solo, blue coat"
    );
    assert_eq!(
        fs::read(current.path.with_extension("raw_tags.txt")).unwrap(),
        raw
    );
    let mut job = f.repo.new_workflow("export", vec![m.id]).unwrap();
    job.mode = "tags".into();
    job.export_layout = "flat".into();
    let root = f.directory.path().join("export");
    crate::export::run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let row: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("annotations.jsonl")).unwrap()).unwrap();
    assert_eq!(
        row["source"]["tag_string_character"],
        "hero hero_blue guest"
    );
    assert_eq!(row["annotation_details"]["training"], input["training"]);
    assert_eq!(row["annotation_matches_source_current"], true);
    assert_eq!(
        fs::read_to_string(root.join(format!("media_{}.txt", m.id))).unwrap(),
        "@artist, hero blue, solo, blue coat"
    );
    let mut partial = input.clone();
    partial.as_object_mut().unwrap().remove("training");
    partial["overwrite"] = json!(true);
    assert_eq!(
        s.execute("annotate", partial).metadata["code"],
        "annotation_conflict"
    );
    f.repo.review_artifact(m.id, "caption").unwrap();
    let mut overwrite = input;
    overwrite["overwrite"] = json!(true);
    overwrite["expected_annotation_revision"] =
        json!(jobs::annotation_revision(&f.repo, &current).unwrap());
    assert_eq!(
        s.execute("annotate", overwrite).metadata["code"],
        "human_review_required"
    );
    // An independent optimization using the original source cannot rebind the
    // omitted identity into an otherwise valid crop export.
    f.repo
        .write_artifact(
            &current,
            "tags",
            "@artist, hero blue, guest, solo",
            "other",
            "complete",
        )
        .unwrap();
    job.cursor = 0;
    assert!(crate::export::preview(&f.repo, &job).is_err());
}

#[test]
fn dense_failure_rolls_back_both_txt_versions_before_materialization() {
    let (mut f, settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Keep)).unwrap();
    let mut args = annotation_args(&m);
    args.training = Some(serde_json::from_value(bundle()).unwrap());
    let before = jobs::annotation_revision(&f.repo, &m).unwrap();
    f.repo
        .connection
        .execute_batch(
            "CREATE TEMP TRIGGER stop_dense BEFORE UPDATE OF provenance ON media_quality
         BEGIN SELECT RAISE(ABORT, 'synthetic dense storage fault'); END;",
        )
        .unwrap();
    assert!(tools::annotate(&mut f.repo, &settings, args).is_err());
    assert_eq!(jobs::annotation_revision(&f.repo, &m).unwrap(), before);
}

fn expression_sheet() -> serde_json::Value {
    let mut instances = Vec::new();
    let mut cells = Vec::new();
    for index in 0..16 {
        let (x, y) = (index % 4 * 250, index / 4 * 250);
        let expression = if index % 2 == 0 {
            "smiling"
        } else {
            "frowning"
        };
        let id = format!("cell_{index}");
        cells.push(json!({"instance_id":id,"expression":expression,"action":"Facing forward."}));
        instances.push(json!({"instance_id":id, "character_tag":"character",
            "bbox_1000_xyxy":[x,y,x+250,y+250],"tags":[],
            "caption":format!("A {expression} face.")}));
    }
    // Payload order is deliberately independent of geometric order.
    instances.reverse();
    json!({"short_caption":"Sixteen faces alternate between two expressions.",
        "instances":instances,"expression_sheet":cells})
}

#[test]
fn leased_expression_sheet_keeps_whole_png_and_exports_all_sixteen_cells() {
    use md5::Md5;
    let mut f = crate::workflow_tests::fixture();
    let image = image::RgbImage::from_fn(800, 800, |x, y| {
        let (dx, dy) = ((x % 200) as i32 - 100, (y % 200) as i32 - 100);
        let mouth = if x / 200 % 2 == 0 {
            42 - dx * dx / 80
        } else {
            24 + dx * dx / 80
        };
        let eye = (dx.abs() - 26).pow(2) + (dy + 22).pow(2) < 64;
        let ink = dx.abs() < 40 && (dy - mouth).abs() <= 3;
        image::Rgb(if eye || ink {
            [30, 30, 30]
        } else if dx * dx + dy * dy <= 90 * 90 {
            [241, 199, 105]
        } else {
            [255, 255, 255]
        })
    });
    let mut output = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut output, image::ImageFormat::Png)
        .unwrap();
    f.provider.bytes = output.into_inner();
    f.post.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    f.post.file_size = f.provider.bytes.len() as u64;
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let m = f.repo.list_media().unwrap().remove(0);
    let original = fs::read(&m.path).unwrap();
    let s = service(&f, true);
    ok(
        &s,
        "job_submit",
        json!({"request_id":"sheet-job","mode":"curate","media_ids":[m.id],"outputs":["caption","regions"]}),
    );
    ok(&s, "jobs_tick", json!({}));
    let item = ok(&s, "work_claim", json!({"owner":"fixture"}))["items"][0].clone();
    ok(&s, "work_view", leased_input(&item, "view", json!({})));
    let mut report = serde_json::to_value(assessment(&m, Decision::Keep)).unwrap();
    for key in ["media_id", "expected_sha256"] {
        report.as_object_mut().unwrap().remove(key);
    }
    ok(&s, "work_assess", leased_input(&item, "inspect", report));
    let input = json!({"caption":"A four by four sheet of yellow faces.",
        "training":expression_sheet(),"reason":"Synthetic sheet fixture", "model":"fixture"});
    let mut invalid = input.clone();
    invalid["training"]["expression_sheet"][0]["instance_id"] = json!("cell_1");
    let error = s.execute("work_annotate", leased_input(&item, "bad", invalid));
    assert_eq!(error.metadata["code"], "invalid_training");
    let saved = ok(
        &s,
        "work_annotate",
        leased_input(&item, "save", input.clone()),
    );
    let layout = &saved["annotation_details"]["training"]["expression_layout"];
    assert_eq!(layout["layout"], "grid");
    assert_eq!(
        (layout["rows"].as_u64(), layout["columns"].as_u64()),
        (Some(4), Some(4))
    );
    assert_eq!(layout["same_character"], true);
    assert_eq!(layout["row_major_instance_ids"][4], "cell_4");
    assert_eq!(layout["split_requires_visual_review"], true);
    drop(s);
    let got = ok(&service(&f, true), "view", json!({"media_id":m.id}));
    assert_eq!(got["annotation_details"]["training"], input["training"]);
    let mut job = f.repo.new_workflow("export", vec![m.id]).unwrap();
    job.mode = "caption".into();
    job.export_layout = "flat".into();
    let root = f.directory.path().join("export");
    crate::export::run(
        &mut f.repo,
        &mut job,
        &root,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("annotations.jsonl")).unwrap()).unwrap();
    assert_eq!(&record["expression_layout"], layout);
    assert_eq!(record["annotation_details"]["training"], input["training"]);
    assert_eq!(
        record["inline_bbox_caption"]
            .as_str()
            .unwrap()
            .lines()
            .count(),
        16
    );
    assert_eq!(
        fs::read(root.join(record["image"].as_str().unwrap())).unwrap(),
        original
    );
    assert_eq!(fs::read(m.path).unwrap(), original);
}

#[test]
fn irregular_expression_sheet_preserves_uncertainty_and_rejects_unlinked_prose() {
    let (f, _, m) = fixture();
    let rules = f.repo.tag_rules().unwrap();
    let mut data: TrainingAnnotation = serde_json::from_value(expression_sheet()).unwrap();
    data.instances[0].bbox_1000_xyxy[0] = 680;
    data.instances[0].character_tag = None;
    assert_eq!(data.validate(&m, &rules), Ok(()));
    let layout = data.expression_layout().unwrap();
    assert_eq!(layout["layout"], "irregular");
    assert!(layout["same_character"].is_null());
    assert!(layout["row_major_instance_ids"].is_null());
    let mut bad = data.clone();
    bad.short_caption = None;
    assert_eq!(bad.validate(&m, &rules), Err("incomplete_expression_sheet"));
    bad = data.clone();
    bad.expression_sheet[0].expression = "By @artist".into();
    assert_eq!(bad.validate(&m, &rules), Err("identity_in_training_prose"));
    bad = data;
    bad.expression_sheet[3].instance_id = "not_a_box".into();
    assert_eq!(
        bad.validate(&m, &rules),
        Err("invalid_or_duplicate_expression_cell")
    );
}

#[test]
fn manual_instances_fence_stale_humans_agents_and_preserve_locked_people() {
    let (mut f, settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Keep)).unwrap();
    let mut args = annotation_args(&m);
    args.caption = None;
    args.tags = None;
    args.training = Some(serde_json::from_value(bundle()).unwrap());
    tools::annotate(&mut f.repo, &settings, args.clone()).unwrap();
    let before = tools::annotation_details(&f.repo, m.id).unwrap();
    let rev = f.repo.region_revision(m.id, &before).unwrap();
    let mut rows = before.training.as_ref().unwrap().instances.clone();
    rows[0].bbox_1000_xyxy = [0, 12, 470, 1000];
    let before_fence = f.repo.agent_pixel_fence(&m).unwrap();
    let save = |rows| {
        f.repo
            .commit_manual_regions(m.id, &m.sha256, &rev, rows, vec!["left".into()])
    };
    let mut invalid = rows.clone();
    invalid[1].bbox_1000_xyxy = invalid[0].bbox_1000_xyxy;
    assert!(save(invalid).is_err());
    assert_eq!(tools::annotation_details(&f.repo, m.id).unwrap(), before);
    let manual = save(rows.clone()).unwrap();
    assert!(save(rows).is_err());
    assert!(f.repo.region_revision(m.id, &before).is_err());
    assert!(f.repo.check_pixel_fence(&m, Some(&before_fence)).is_err());
    tools::crop(&mut f.repo, &settings, crop_args(&m, false)).unwrap();
    let crop = tools::crop(&mut f.repo, &settings, crop_args(&m, true)).unwrap_err();
    assert_eq!(
        tools::error_result(crop).metadata["code"],
        "human_review_required"
    );
    assert_eq!(f.repo.media_by_id(m.id).unwrap().unwrap().sha256, m.sha256);
    assert_eq!(manual.manual_region_revision, Some(1));
    assert_eq!(manual.locked_instances, ["left"]);
    let rev2 = f.repo.region_revision(m.id, &manual).unwrap();
    assert_ne!(rev, rev2);
    args.overwrite = true;
    args.expected_annotation_revision = Some(rev);
    let e = tools::annotate(&mut f.repo, &settings, args.clone()).unwrap_err();
    assert_eq!(
        tools::error_result(e).metadata["code"],
        "annotation_conflict"
    );
    args.expected_annotation_revision = Some(rev2);
    let e = tools::annotate(&mut f.repo, &settings, args.clone()).unwrap_err();
    assert_eq!(
        tools::error_result(e).metadata["code"],
        "human_review_required"
    );
    args.training = manual.training.clone();
    args.training.as_mut().unwrap().instances[1].caption = "A figure in a light dress.".into();
    tools::annotate(&mut f.repo, &settings, args).unwrap();
    let updated = tools::annotation_details(&f.repo, m.id).unwrap();
    assert_eq!(updated.locked_instances, ["left"]);
    assert_eq!(
        updated.training.unwrap().instances[0],
        manual.training.unwrap().instances[0]
    );
    let n: i64 = f
        .repo
        .connection
        .query_row(
            "SELECT count(*) FROM audit_log WHERE action='manual_region_edit'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn standalone_instance_patch_needs_fresh_view_revision_and_preserves_other_rows() {
    let (mut f, settings, m) = fixture();
    view(&mut f.repo, &settings, m.id);
    tools::assess(&mut f.repo, &settings, assessment(&m, Decision::Keep)).unwrap();
    let mut args = annotation_args(&m);
    args.caption = None;
    args.tags = None;
    args.training = Some(serde_json::from_value(bundle()).unwrap());
    tools::annotate(&mut f.repo, &settings, args.clone()).unwrap();
    let before = tools::annotation_details(&f.repo, m.id).unwrap();
    let revision = jobs::annotation_revision(&f.repo, &m).unwrap();
    let mut changed = args.training.take().unwrap().instances[0].clone();
    changed.caption = "A figure wearing a loose blue coat.".into();
    let mut raw = serde_json::to_value(args).unwrap();
    raw["instance_patch"] = json!(changed);
    raw["overwrite"] = json!(true);
    let submit = |repo: &mut SqliteCatalog, payload: &serde_json::Value| {
        tools::annotate(
            repo,
            &settings,
            serde_json::from_value(payload.clone()).unwrap(),
        )
    };
    assert!(submit(&mut f.repo, &raw).is_err());
    raw["expected_annotation_revision"] = json!(revision);
    let mut mixed = raw.clone();
    mixed["caption"] = json!("Unexpected global replacement.");
    assert!(submit(&mut f.repo, &mixed).is_err());
    let mut missing = raw.clone();
    missing["instance_patch"]["instance_id"] = json!("new");
    assert!(submit(&mut f.repo, &missing).is_err());
    assert_eq!(tools::annotation_details(&f.repo, m.id).unwrap(), before);
    assert!(submit(&mut f.repo, &raw).is_ok());
    let mut expected = before.training.unwrap();
    expected.instances[0] = changed;
    assert_eq!(
        tools::annotation_details(&f.repo, m.id).unwrap().training,
        Some(expected)
    );
    assert!(submit(&mut f.repo, &raw).is_err());
}
