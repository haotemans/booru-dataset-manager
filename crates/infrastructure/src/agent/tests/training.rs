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
    args.training = Some(serde_json::from_value(bundle()).unwrap());
    let saved = tools::annotate(&mut f.repo, &settings, args.clone()).unwrap();
    assert_eq!(
        saved.metadata["annotation_details"]["training"]["instance_count"],
        2
    );
    assert_eq!(saved.metadata["verification"]["semantic_approval"], false);
    let original = tools::annotation_details(&f.repo, m.id).unwrap();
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
