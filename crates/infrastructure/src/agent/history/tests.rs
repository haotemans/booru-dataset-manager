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
