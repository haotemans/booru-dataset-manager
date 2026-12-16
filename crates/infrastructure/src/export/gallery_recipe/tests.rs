use super::*;
use crate::{
    ai::AnnotationDetails,
    workflow_tests::{fixture, Fixture},
};
use bdm_domain::dataset_recipe::{CaptionWeights, RecipeSchema};
use bdm_ports::IngestRepository;
use serde_json::{json, Value};

fn gallery() -> (Fixture, Selection) {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let output = f.directory.path().join("训练配方");
    fs::create_dir(&output).unwrap();
    f.repo
        .import(
            &f.post,
            &root,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let m = f.repo.list_media().unwrap().remove(0);
    f.repo.set_media_keep(m.id, true).unwrap();
    f.repo
        .write_artifact(&m, "tags", "colorful, gradient", "test", "complete")
        .unwrap();
    let s = Selection {
        images: BTreeMap::from([(m.id, m.sha256)]),
        library: root,
        output,
        recipe: Recipe {
            schema: RecipeSchema::V1,
            name: "Foundation".into(),
            version: 1,
            seed: 42,
            validation_basis_points: 200,
            minimum_quality_score: None,
            caption_basis_points: CaptionWeights {
                tags_only: 10000,
                ..Default::default()
            },
        },
        related: vec![],
    };
    (f, s)
}

#[test]
fn verified_recipe_freezes_selected_caption_and_survives_changed_gallery() {
    let (mut f, mut s) = gallery();
    let (&id, sha) = s.images.first_key_value().unwrap();
    f.repo.review_artifact(id, "tags").unwrap();
    let caption = "The picture shows a grid of red and green gradients.";
    let details: AnnotationDetails = serde_json::from_value(json!({
        "image_sha256":sha,"training":{"short_caption":caption}
    }))
    .unwrap();
    f.repo.save_annotation_details(id, &details).unwrap();
    s.recipe.caption_basis_points = CaptionWeights {
        tags_and_caption: 10000,
        ..Default::default()
    };
    let output = s.output.clone();
    let preview = s.inspect(&f.repo).unwrap();
    assert!(preview.copied_bytes() > 1024);
    assert_eq!(preview.plan().assignments.len(), 1);
    assert_eq!(fs::read_dir(&output).unwrap().count(), 0);
    assert!(f.repo.list_workflows().unwrap().is_empty());
    let delivered = preview.export(&mut f.repo).unwrap();
    let receipt = fs::read(&delivered.receipt).unwrap();
    let row: Value = serde_json::from_slice(&receipt).unwrap();
    assert_eq!(
        row["samples"][0]["assignment"]["caption_mode"],
        "tags_and_caption"
    );
    let image = output
        .join("images")
        .join(row["samples"][0]["image"].as_str().unwrap());
    let tags = fs::read_to_string(image.with_extension("txt")).unwrap();
    assert_eq!(row["samples"][0]["text"], format!("{tags}\n\n{caption}"));
    assert!(delivered
        .receipt
        .ends_with(format!("recipe-{:x}.json", Sha256::digest(&receipt))));
    let media = f.repo.media_by_id(id).unwrap().unwrap();
    assert_eq!(fs::read(&image).unwrap(), fs::read(&media.path).unwrap());
    f.repo.set_media_keep(id, false).unwrap();
    fs::write(&image, b"modified").unwrap();
    fs::write(&media.path, b"updated original (test only)").unwrap();
    let pinned =
        offline_snapshot::verify(&output.join("snapshot"), delivered.snapshot.snapshot_sha256)
            .unwrap();
    assert_eq!(pinned.asset_count, 1);
    assert_eq!(f.repo.list_workflows().unwrap()[0].state, "completed");
}

#[test]
fn selection_rejects_unconfirmed_or_changed_text_and_recycled_media() {
    let (mut f, s) = gallery();
    let id = *s.images.first_key_value().unwrap().0;
    assert!(s.prepare(&f.repo).is_err());
    f.repo.review_artifact(id, "tags").unwrap();
    f.repo.connection.execute("INSERT INTO agent_reviews(media_id,image_sha256,decision,report) VALUES(?1,?2,'recycled','{}')",rusqlite::params![id,s.images[&id]]).unwrap();
    assert!(s.prepare(&f.repo).is_err());
    f.repo
        .connection
        .execute("DELETE FROM agent_reviews WHERE media_id=?1", [id])
        .unwrap();
    let output = s.output.clone();
    let proposal = s.inspect(&f.repo).unwrap();
    let media = f.repo.media_by_id(id).unwrap().unwrap();
    f.repo
        .write_ai_artifact(&media, "tags", "newly, reviewed", "test")
        .unwrap();
    f.repo.review_artifact(id, "tags").unwrap();
    assert!(proposal.export(&mut f.repo).is_err());
    assert_eq!(fs::read_dir(&output).unwrap().count(), 0);
    assert!(f.repo.list_workflows().unwrap().is_empty());
}

#[test]
fn foreign_outputs_missing_scores_and_unsupported_captions_are_never_promoted() {
    let (mut f, mut s) = gallery();
    let id = *s.images.first_key_value().unwrap().0;
    f.repo.review_artifact(id, "tags").unwrap();
    s.recipe.minimum_quality_score = Some(80);
    assert!(s.prepare(&f.repo).is_err());
    s.recipe.minimum_quality_score = None;
    s.recipe.caption_basis_points = CaptionWeights {
        bbox_caption: 10000,
        ..Default::default()
    };
    assert!(s.prepare(&f.repo).is_err());
    s.recipe.caption_basis_points = CaptionWeights {
        tags_only: 10000,
        ..Default::default()
    };
    let inside = s.library.join("empty");
    fs::create_dir(&inside).unwrap();
    let output = std::mem::replace(&mut s.output, inside);
    assert!(check_layout(&f.repo, &s).is_err());
    s.output = output.clone();
    let p = s.inspect(&f.repo).unwrap();
    let manual = output.join("manual.txt");
    fs::write(&manual, b"human").unwrap();
    assert!(p.export(&mut f.repo).is_err());
    assert_eq!(fs::read(manual).unwrap(), b"human");
    assert!(f.repo.list_workflows().unwrap().is_empty());
}
