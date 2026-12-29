use super::*;
use crate::agent::tests::fixture;
use crate::ai::TrainingAnnotation;

fn pick(fields: &[Field]) -> Selection {
    Selection {
        fields: fields.iter().copied().collect(),
        ..Default::default()
    }
}

fn bundle(m: &StoredMedia, mark: &str) -> AnnotationDetails {
    AnnotationDetails {
        image_sha256: Some(m.sha256.clone()),
        training: Some(TrainingAnnotation {
            short_caption: Some(format!("Small {mark} shape.")),
            long_caption: Some(format!("A larger {mark} shape is centered.")),
            style_tags: vec!["cel shading".into()],
            style_caption: Some(format!("Smooth {mark} shading.")),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn install_style_terms(repo: &mut SqliteCatalog) {
    let mut rules = repo.tag_rules().unwrap();
    for tag in ["cel_shading", "hard_edges"] {
        rules.categories.insert(tag.into(), 0);
    }
    repo.save_tag_rules(&rules).unwrap();
}

#[test]
fn rollback_per_field_protects_locks_and_later_manual_changes_and_can_undo() {
    let (mut f, _, m) = fixture();
    let repo = &mut f.repo;
    install_style_terms(repo);
    let original = bundle(&m, "original");
    original
        .training
        .as_ref()
        .unwrap()
        .validate(&m, &repo.tag_rules().unwrap())
        .unwrap();
    repo.save_annotation_details(m.id, &original).unwrap();
    repo.annotation_source = Source::job(45, "Agent", true);
    let next = bundle(&m, "next");
    repo.save_annotation_details(m.id, &next).unwrap();
    repo.save_annotation_details(m.id, &next).unwrap();
    let changes = timeline(repo, m.id).unwrap().changes;
    assert_eq!(changes.iter().filter(|v| v.job == Some(45)).count(), 3);
    repo.annotation_source = Source::default();
    let mut manual = next.clone();
    manual.training.as_mut().unwrap().short_caption = Some("Manual text.".into());
    repo.save_annotation_details(m.id, &manual).unwrap();
    set_lock(repo, m.id, &m.sha256, Field::Style, true, 0).unwrap();
    let p = preview(repo, Target::Batch(45), pick(&FIELDS)).unwrap();
    assert_eq!(p.rows.len(), 3);
    assert_eq!(p.counts(), (1, 1, 0));
    let report = apply(repo, &p, &BTreeSet::new()).unwrap();
    assert_eq!(
        (report.images, report.fields, report.skipped.len()),
        (1, 1, 2),
        "{:?}",
        report.skipped
    );
    assert_eq!(apply(repo, &p, &BTreeSet::new()).unwrap(), report);
    let now = timeline(repo, m.id).unwrap();
    assert_eq!(now.current[&Field::Short], "Manual text.");
    assert_eq!(
        now.current[&Field::Style]["description"],
        "Smooth next shading."
    );
    assert_eq!(
        now.current[&Field::Long],
        "A larger original shape is centered."
    );
    let undo = preview(repo, Target::Undo(report.operation), pick(&FIELDS)).unwrap();
    assert_eq!(apply(repo, &undo, &BTreeSet::new()).unwrap().fields, 1);
    assert_eq!(repo.list_annotation_details().unwrap()[&m.id], manual);
}

#[test]
fn rollback_rechecks_versions_and_image_without_rewriting_unrelated_sidecars() {
    let (mut f, _, mut m) = fixture();
    let repo = &mut f.repo;
    repo.write_ai_artifact(&m, "caption", "Old caption.", "test")
        .unwrap();
    let old = std::fs::read(m.path.with_extension("txt")).unwrap();
    repo.annotation_source = Source::job(33, "Agent", true);
    repo.write_ai_artifact(&m, "caption", "Updated caption.", "test")
        .unwrap();
    repo.write_ai_artifact(&m, "caption", "Corrected caption.", "test")
        .unwrap();
    let p = preview(repo, Target::Batch(33), pick(&[Field::Caption])).unwrap();
    assert_eq!(p.rows.len(), 1);
    repo.annotation_source = Source::job(34, "Agent 2", true);
    repo.write_ai_artifact(&m, "caption", "Latest words.", "test")
        .unwrap();
    let allow = BTreeSet::from([(m.id, Field::Caption)]);
    assert_eq!(apply(repo, &p, &allow).unwrap().fields, 0);
    let p = preview(repo, Target::Batch(33), pick(&[Field::Caption])).unwrap();
    assert!(matches!(p.rows[0].state, Disposition::LaterAgent(_, 34)));
    assert_eq!(apply(repo, &p, &BTreeSet::new()).unwrap().fields, 0);
    let report = apply(repo, &p, &allow).unwrap();
    assert_eq!(report.fields, 1);
    assert_eq!(std::fs::read(m.path.with_extension("txt")).unwrap(), old);
    let undo = preview(repo, Target::Undo(report.operation), pick(&FIELDS)).unwrap();
    m.sha256 = "b".repeat(64);
    repo.connection
        .execute(
            "UPDATE media SET metadata=?1 WHERE id=?2",
            params![json!(m).to_string(), m.id],
        )
        .unwrap();
    assert_eq!(apply(repo, &undo, &allow).unwrap().fields, 0);
}

#[test]
fn restored_style_is_one_linked_change_even_when_authorization_goes_stale() {
    let (mut f, _, m) = fixture();
    let repo = &mut f.repo;
    install_style_terms(repo);
    let old = bundle(&m, "flat");
    repo.save_annotation_details(m.id, &old).unwrap();
    repo.annotation_source = Source::job(8, "Agent", true);
    let mut new = bundle(&m, "sharp");
    new.training.as_mut().unwrap().style_tags = vec!["hard edges".into()];
    repo.save_annotation_details(m.id, &new).unwrap();
    let p = preview(repo, Target::Batch(8), pick(&[Field::Style, Field::Long])).unwrap();
    set_lock(repo, m.id, &m.sha256, Field::Style, true, 0).unwrap();
    set_lock(repo, m.id, &m.sha256, Field::Style, false, 1).unwrap();
    let report = apply(repo, &p, &BTreeSet::new()).unwrap();
    assert_eq!(report.fields, 1, "{:?}", report.skipped);
    assert_eq!(report.skipped[0].1, Field::Style);
    let p = preview(repo, Target::Batch(8), pick(&[Field::Style])).unwrap();
    assert_eq!(apply(repo, &p, &BTreeSet::new()).unwrap().fields, 1);
    let t = repo.list_annotation_details().unwrap()[&m.id]
        .training
        .clone()
        .unwrap();
    assert_eq!(t.style_tags, vec!["cel shading"]);
    assert_eq!(t.style_caption.as_deref(), Some("Smooth flat shading."));
    assert_eq!(t.short_caption.as_deref(), Some("Small sharp shape."));
}

#[test]
fn hundred_images_count_only_real_changes_and_preserve_eight_conflicts() {
    let (mut f, _, base) = fixture();
    let repo = &mut f.repo;
    let ids: Vec<i64> = (101..=200).collect();
    let job = repo.new_workflow("optimize", ids.clone()).unwrap();
    for (i, id) in ids.iter().copied().enumerate() {
        let mut m = base.clone();
        m.id = id;
        m.path = base.path.with_file_name(format!("copy-{id}.png"));
        m.post.tag_string_artist = format!("artist_{}", i % 3);
        m.artist_scope.clear();
        std::fs::hard_link(&base.path, &m.path).unwrap();
        repo.connection
            .execute(
                "INSERT INTO media(id,md5,metadata,keep) VALUES(?1,?2,?3,1)",
                params![id, format!("{id:032x}"), json!(m).to_string()],
            )
            .unwrap();
        repo.annotation_source = Source::default();
        repo.write_ai_artifact(&m, "tags", "scenery", "initial")
            .unwrap();
        if i < 80 {
            repo.annotation_source = Source::job(job.id, "Agent", true);
            repo.write_ai_artifact(&m, "tags", "scenery, clouds", "batch")
                .unwrap();
            if i < 4 {
                repo.write_ai_artifact(&m, "tags", "scenery, sky", "correction")
                    .unwrap();
            }
        }
        if (72..77).contains(&i) {
            repo.annotation_source = Source::default();
            repo.write_ai_artifact(&m, "tags", "scenery, manual", "manual")
                .unwrap();
        } else if (77..80).contains(&i) {
            repo.connection
                .execute(
                    "UPDATE media SET metadata=json_set(metadata,'$.sha256',?2) WHERE id=?1",
                    params![id, "b".repeat(64)],
                )
                .unwrap();
        }
    }
    let target = Target::Batch(job.id);
    let mut selection = pick(&[Field::Tags]);
    selection.artist = "artist_1".into();
    let artist = preview(repo, target, selection).unwrap();
    assert_eq!(artist.total, 33);
    assert!(artist.rows.iter().all(|r| (r.media - 101) % 3 == 1));
    let plan = preview(repo, target, pick(&[Field::Tags])).unwrap();
    assert_eq!(plan.counts(), (72, 8, 20));
    let report = apply(repo, &plan, &BTreeSet::new()).unwrap();
    assert_eq!(
        (report.images, report.fields, report.skipped.len()),
        (72, 72, 8)
    );
    assert_eq!(apply(repo, &plan, &BTreeSet::new()).unwrap(), report);
    for (i, id) in ids.iter().enumerate() {
        let after = timeline(repo, *id).unwrap();
        let tag = after.current[&Field::Tags]["content"].as_str().unwrap();
        assert_eq!(tag.contains("manual"), (72..77).contains(&i));
        assert_eq!(tag.contains("clouds"), (77..80).contains(&i));
        assert!(!tag.contains("sky"));
        assert!(after.current[&Field::Caption].is_null());
    }
}

#[test]
fn cannot_bind_displaced_regions_or_style_to_new_pixels() {
    let (mut f, _, m) = fixture();
    let repo = &mut f.repo;
    install_style_terms(repo);
    let mut old = bundle(&m, "previous");
    old.image_sha256 = Some("a".repeat(64));
    repo.save_annotation_details(m.id, &old).unwrap();
    repo.annotation_source = Source::job(701, "Agent", true);
    repo.save_annotation_details(m.id, &bundle(&m, "updated"))
        .unwrap();
    let p = preview(repo, Target::Batch(701), pick(&[Field::Style])).unwrap();
    assert_eq!(p.counts(), (0, 1, 0));
    assert_eq!(apply(repo, &p, &BTreeSet::new()).unwrap().fields, 0);
    assert_eq!(
        timeline(repo, m.id).unwrap().current[&Field::Style]["description"],
        "Smooth updated shading."
    );
}

#[test]
fn undo_single_text_field_from_a_batch_restores_only_the_selected_sidecar() {
    let (mut f, _, m) = fixture();
    let repo = &mut f.repo;
    let original_tags = timeline(repo, m.id).unwrap().current[&Field::Tags].clone();
    repo.annotation_source = Source::job(702, "Agent", true);
    repo.write_ai_artifact(&m, "caption", "Caption.", "test")
        .unwrap();
    repo.write_ai_artifact(&m, "tags", "flat color", "test")
        .unwrap();
    let plan = preview(
        repo,
        Target::Batch(702),
        pick(&[Field::Tags, Field::Caption]),
    )
    .unwrap();
    let r = apply(repo, &plan, &BTreeSet::new()).unwrap();
    assert_eq!(r.fields, 2);
    assert!(!m.path.with_extension("txt").exists());
    let mut scope = pick(&[Field::Caption]);
    scope.media = Some([m.id].into());
    let undo = preview(repo, Target::Undo(r.operation), scope).unwrap();
    assert_eq!(apply(repo, &undo, &BTreeSet::new()).unwrap().fields, 1);
    assert_eq!(
        std::fs::read_to_string(m.path.with_extension("txt")).unwrap(),
        "Caption."
    );
    assert_eq!(
        timeline(repo, m.id).unwrap().current[&Field::Tags],
        original_tags
    );
}
