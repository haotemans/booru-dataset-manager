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

fn batch_fixture(n: i64) -> (Fixture, Selection) {
    let (mut f, mut s) = gallery();
    let mut m = f.repo.media_by_id(1).unwrap().unwrap();
    f.repo.review_artifact(1, "tags").unwrap();
    let tx = f.repo.connection.transaction().unwrap();
    for i in 2..=n {
        m.id = i;
        m.post.id = i;
        m.path = s.library.join(format!("source_{i}.png"));
        let img = image::RgbImage::from_pixel(16, 16, image::Rgb([0, i as u8, (i >> 8) as u8]));
        img.save(&m.path).unwrap();
        let bytes = fs::read(&m.path).unwrap();
        m.sha256 = format!("{:x}", Sha256::digest(&bytes));
        m.source_sha256 = m.sha256.clone();
        m.post.md5 = format!("{:x}", md5::Md5::digest(&bytes));
        m.post.file_size = bytes.len() as u64;
        m.post.image_width = 16;
        m.post.image_height = 16;
        let tags = "colorful, gradient";
        fs::write(m.path.with_extension("tags.txt"), tags).unwrap();
        tx.execute(
            "INSERT INTO media(id,md5,metadata,keep) VALUES(?1,?2,?3,1)",
            rusqlite::params![i, &m.post.md5, serde_json::to_string(&m).unwrap()],
        )
        .unwrap();
        tx.execute("INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state,reviewed) VALUES(?1,'tags',?2,?3,'test','complete',1)",rusqlite::params![i,tags,hash(tags).to_string()]).unwrap();
    }
    tx.commit().unwrap();
    s.images.clear();
    s.recipe.validation_basis_points = 5000;
    (f, s)
}

#[test]
fn v318_final_curated_score_used_without_synthesizing_missing_ratings() {
    let (f, mut s) = batch_fixture(2);
    s.recipe.minimum_quality_score = Some(85);
    let report = json!({"media_id":1,"expected_sha256":f.repo.media_by_id(1).unwrap().unwrap().sha256,"model":"synthetic","stage":"final","decision":"keep","curation_route":{"policy":"curation_v1","queue":"premium"},
      "curation":{"scores":{"aesthetics":85,"technical_quality":56}}});
    f.repo.connection.execute("INSERT INTO agent_reviews(media_id,image_sha256,decision,report) SELECT id,json_extract(metadata,'$.sha256'),'keep',?1 FROM media WHERE id=1",[report.to_string()]).unwrap();
    let plan = s
        .inspect_batches(&f.repo, true, 128, MissingScore::AwaitReview)
        .unwrap();
    assert_eq!(plan.summary().planned, 1);
    assert_eq!(plan.summary().excluded["awaiting_aesthetic"], 1);
    let mut s = Selection {
        images: BTreeMap::new(),
        recipe: plan.request().recipe.clone(),
        output: plan.request().output.clone(),
        library: plan.request().library.clone(),
        related: vec![],
    };
    s.recipe.minimum_quality_score = Some(86);
    let plan = s
        .inspect_batches(&f.repo, true, 128, MissingScore::KeepHumanReviewed)
        .unwrap();
    assert_eq!(plan.summary().planned, 1);
    assert_eq!(plan.summary().excluded["below_floor"], 1);
}

fn execute_batch(n: i64) {
    let (mut f, mut s) = batch_fixture(n);
    let output = s.output.clone();
    let mut planned = n as usize;
    if n >= 257 {
        // A filtered-out bridge is in neither exported part.
        s.related = vec![[1, 129], [129, n]];
        f.repo.set_media_keep(129, false).unwrap();
        planned -= 1;
    }
    let p = s
        .inspect_batches(&f.repo, true, 128, MissingScore::Exclude)
        .unwrap();
    let expected = p.summary().selection_sha256;
    assert_eq!(p.summary().planned, planned);
    let pause = AtomicBool::new(false);
    let manifest = if n >= 257 {
        let s = Selection {
            images: BTreeMap::new(),
            recipe: p.request().recipe.clone(),
            output: output.clone(),
            library: p.request().library.clone(),
            related: p.request().related.clone(),
        };
        assert!(p
            .export(&mut f.repo, &pause, |_, _| pause
                .store(true, std::sync::atomic::Ordering::Relaxed))
            .is_err());
        assert!(!output.join("manifest.json").exists());
        let receipt = output.join("part-000000/part.json");
        let prior = identity(&receipt).unwrap();
        let path = f.directory.path().join("catalog.sqlite3");
        f.repo = SqliteCatalog::connect_existing(&path, false).unwrap();
        let resumed = s
            .inspect_batches(&f.repo, true, 128, MissingScore::Exclude)
            .unwrap();
        assert!(resumed.is_resume());
        assert_eq!(resumed.summary().selection_sha256, expected);
        let path = resumed
            .export(&mut f.repo, &AtomicBool::new(false), |_, _| {})
            .unwrap();
        assert_eq!(identity(&receipt).unwrap(), prior);
        path
    } else {
        p.export(&mut f.repo, &pause, |_, _| {}).unwrap()
    };
    let manifest: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    let mut ids = BTreeSet::new();
    let mut linked = Vec::new();
    for part in manifest["parts"].as_array().unwrap() {
        let ordinal = part["ordinal"].as_u64().unwrap();
        let dir = output.join(format!("part-{ordinal:06}"));
        let receipt = dir.join(format!(
            "snapshot/recipe-{}.json",
            part["receipt_sha256"].as_str().unwrap()
        ));
        let data: Value = serde_json::from_slice(&fs::read(receipt).unwrap()).unwrap();
        for sample in data["samples"].as_array().unwrap() {
            let a = &sample["assignment"];
            let id = a["asset_id"].as_i64().unwrap();
            assert!(ids.insert(id));
            assert_eq!(
                super::super::file_sha(&dir.join("images").join(sample["image"].as_str().unwrap()))
                    .unwrap(),
                a["image_sha256"]
            );
            if n >= 257 && (id == 1 || id == n) {
                assert_eq!(a["cohort_id"], 1);
                linked.push(a["partition"].clone());
            }
        }
    }
    assert_eq!(ids.len(), planned);
    if n >= 257 {
        assert_eq!(linked.len(), 2);
        assert_eq!(linked[0], linked[1]);
    }
    println!(
        "batch_export source={n} verified={planned} parts={} fingerprint={expected}",
        manifest["parts"].as_array().unwrap().len()
    );
}

#[test]
fn v312_v315_v317_filtered_bridge_and_verified_resume() {
    execute_batch(258);
}

#[test]
#[ignore = "creates and verifies 1000 independent PNG files with complete snapshots"]
fn v313_thousand_files() {
    execute_batch(1001);
}

#[test]
fn v316_changed_catalog_and_tampered_part_cannot_finish() {
    let (mut f, s) = batch_fixture(3);
    let p = s
        .inspect_batches(&f.repo, true, 1, MissingScore::Exclude)
        .unwrap();
    let output = p.request().output.clone();
    let request = || Selection {
        images: BTreeMap::new(),
        recipe: p.request().recipe.clone(),
        output: output.clone(),
        library: p.request().library.clone(),
        related: vec![],
    };
    let (s, s2) = (request(), request());
    let pause = AtomicBool::new(false);
    assert!(p
        .export(&mut f.repo, &pause, |_, _| pause
            .store(true, std::sync::atomic::Ordering::Relaxed))
        .is_err());
    f.repo.set_media_keep(3, false).unwrap();
    assert!(s
        .inspect_batches(&f.repo, true, 1, MissingScore::Exclude)
        .is_err());
    f.repo.set_media_keep(3, true).unwrap();
    let p = s2
        .inspect_batches(&f.repo, true, 1, MissingScore::Exclude)
        .unwrap();
    fs::write(
        output.join("part-000000/images/media_1.txt"),
        "human change",
    )
    .unwrap();
    assert!(p
        .export(&mut f.repo, &AtomicBool::new(false), |_, _| {})
        .is_err());
    assert!(!output.join("manifest.json").exists());
}

#[test]
#[ignore = "real SQLite catalog graph, metadata only; no million-file copy"]
fn v314_million_graph_with_filtered_rows() {
    let (f, mut s) = batch_fixture(1);
    let mut start = 2;
    // Deliberately synthetic metadata: this exercises exactly the indexed
    // global planning step, not file validation or real visual assessment.
    for n in [1, 255, 256, 257, 513, 1000, 10_000, 100_000, 1_000_000] {
        if n >= start {
            let tx = f.repo.connection.unchecked_transaction().unwrap();
            tx.execute(
                "WITH RECURSIVE cnt(i) AS (SELECT ?1 UNION ALL SELECT i+1 FROM cnt WHERE i<?2)
             INSERT INTO media(id,md5,metadata,keep)
             SELECT i,printf('%032x',i),json_object('sha256',printf('%064x',i)),1 FROM cnt",
                rusqlite::params![start, n],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state,reviewed)
               SELECT id,'tags','tag','x','test','complete',1 FROM media WHERE id>=?1",
                [start],
            )
            .unwrap();
            tx.commit().unwrap();
            start = n + 1;
        }
        s.related = if n >= 257 {
            vec![[1, 129], [129, n]]
        } else {
            vec![]
        };
        let t = std::time::Instant::now();
        let graph = batches::graph(&f.repo, &s, true).unwrap();
        assert_eq!(graph.selected.len(), n as usize);
        let mut total = 0;
        for group in graph.selected.chunks(128) {
            let records = batches::subset(&s, group);
            assert_eq!(records.images.len(), group.len());
            total += records.images.len();
        }
        assert_eq!(total, n as usize);
        if n >= 257 {
            assert_eq!(graph.selected.last().unwrap().split.cohort_id, 1);
        }
        println!(
            "synthetic_sqlite_partition n={n} batches={} elapsed_ms={:.3}",
            graph.selected.len().div_ceil(128),
            t.elapsed().as_secs_f64() * 1000.
        );
    }
    f.repo
        .connection
        .execute("UPDATE media SET keep=0 WHERE id=129", [])
        .unwrap();
    let graph = batches::graph(&f.repo, &s, true).unwrap();
    assert_eq!(graph.selected.len(), 999_999);
    assert_eq!(graph.selected.last().unwrap().split.cohort_id, 1);
}

#[test]
fn v315_unselected_duplicate_and_derivative_chains_stay_together() {
    let (f, mut s) = batch_fixture(4);
    f.repo
        .connection
        .execute("INSERT INTO duplicate_candidates VALUES(1,2,'{}')", [])
        .unwrap();
    f.repo.connection.execute("UPDATE media SET metadata=json_set(metadata,'$.source_sha256',(SELECT json_extract(metadata,'$.sha256') FROM media WHERE id=2)) WHERE id=3",[]).unwrap();
    s.related = vec![[3, 4]];
    s.resolve_ids(&f.repo, [1, 4]).unwrap();
    let graph = batches::graph(&f.repo, &s, false).unwrap();
    assert_eq!(graph.selected[0].split.cohort_id, 1);
    assert_eq!(graph.selected[1].split.cohort_id, 1);
}

#[test]
fn all_kept_counts_unapproved_tags_without_including_or_blocking_them() {
    let (f, s) = batch_fixture(4);
    f.repo
        .connection
        .execute("UPDATE text_artifacts SET reviewed=0 WHERE media_id=2", [])
        .unwrap();
    f.repo
        .connection
        .execute(
            "UPDATE text_artifacts SET state='pending' WHERE media_id=3",
            [],
        )
        .unwrap();
    let plan = s
        .inspect_batches(&f.repo, true, 128, MissingScore::Exclude)
        .unwrap();
    assert_eq!(plan.summary().planned, 2);
    assert_eq!(plan.summary().excluded["unreviewed_tags"], 1);
    assert_eq!(plan.summary().excluded["missing_tags"], 1);
}

#[test]
fn changed_completed_part_blocks_final_publication() {
    let (mut f, s) = batch_fixture(3);
    let output = s.output.clone();
    let plan = s
        .inspect_batches(&f.repo, true, 1, MissingScore::Exclude)
        .unwrap();
    let result = plan.export(&mut f.repo, &AtomicBool::new(false), |n, _| {
        if n == 2 {
            fs::write(
                output.join("part-000000/images/annotations.jsonl"),
                "changed",
            )
            .unwrap();
        }
    });
    assert!(result.is_err());
    assert!(!output.join("manifest.json").exists());
}

// Abrupt process exit deliberately skips TempDir, SQLite, and lock destructors.
// The parent, not the interrupted worker, owns the synthetic fixture's lifetime.
#[test]
fn v317_reopen_after_abrupt_worker_exit() {
    const CHILD: &str = "BDM_TEST_RECIPE_CHILD_STDIN";
    if std::env::var_os(CHILD).is_some() {
        let (root, recipe): (PathBuf, Recipe) = serde_json::from_reader(std::io::stdin()).unwrap();
        assert!(root.starts_with(std::env::temp_dir()));
        let mut repo =
            SqliteCatalog::connect_existing(&root.join("catalog.sqlite3"), false).unwrap();
        let request = Selection {
            recipe,
            images: BTreeMap::new(),
            library: root.join("library"),
            output: root.join("训练配方"),
            related: vec![],
        };
        let plan = request
            .inspect_batches(&repo, true, 1, MissingScore::Exclude)
            .unwrap();
        let _ = plan.export(&mut repo, &AtomicBool::new(false), |_, _| {
            std::process::exit(73)
        });
        panic!("child did not publish its first part");
    }
    let (mut f, s) = batch_fixture(3);
    let mut process = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "export::gallery_recipe::tests::v317_reopen_after_abrupt_worker_exit",
        ])
        .env(CHILD, "1")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(
        process.stdin.take().unwrap(),
        &(f.directory.path(), &s.recipe),
    )
    .unwrap();
    assert_eq!(process.wait().unwrap().code(), Some(73));
    assert!(!s.output.join("manifest.json").exists());
    let receipt = s.output.join("part-000000/part.json");
    let prior = identity(&receipt).unwrap();
    let plan = s
        .inspect_batches(&f.repo, true, 1, MissingScore::Exclude)
        .unwrap();
    assert!(plan.is_resume());
    let path = plan
        .export(&mut f.repo, &AtomicBool::new(false), |_, _| {})
        .unwrap();
    assert!(path.is_file());
    assert_eq!(identity(&receipt).unwrap(), prior);
}

#[test]
fn v315_audited_edit_pairs_include_historical_bridges() {
    let (f, mut s) = batch_fixture(4);
    for (action, ids) in [("edit_pair_export", [1, 80]), ("edit_pair_reuse", [80, 4])] {
        f.repo
            .connection
            .execute(
                "INSERT INTO audit_log(action,metadata) VALUES(?1,?2)",
                rusqlite::params![action, json!({"media_ids":ids}).to_string()],
            )
            .unwrap();
    }
    s.resolve_ids(&f.repo, [1, 4]).unwrap();
    let graph = batches::graph(&f.repo, &s, false).unwrap();
    assert_eq!(graph.selected.len(), 2);
    assert_eq!(graph.selected[0].split.cohort_id, 1);
    assert_eq!(graph.selected[1].split.cohort_id, 1);
}

#[test]
fn v318_wrong_review_image_cannot_pass_aesthetic_floor() {
    let (f, mut s) = batch_fixture(1);
    s.recipe.minimum_quality_score = Some(85);
    let report = json!({"media_id":1,"expected_sha256":"0".repeat(64),"stage":"final","decision":"keep",
        "curation_route":{"policy":"curation_v1","queue":"premium"},"curation":{"scores":{"aesthetics":100}}});
    f.repo.connection.execute("INSERT INTO agent_reviews(media_id,image_sha256,decision,report) SELECT id,json_extract(metadata,'$.sha256'),'keep',?1 FROM media WHERE id=1",[report.to_string()]).unwrap();
    let plan = s
        .inspect_batches(&f.repo, true, 128, MissingScore::Exclude)
        .unwrap();
    assert_eq!(plan.summary().planned, 0);
    assert_eq!(plan.summary().excluded["missing_aesthetic"], 1);
}

#[test]
fn unreviewed_final_tags_bound_to_current_frame_can_export() {
    let (mut f, s) = batch_fixture(1);
    f.repo
        .connection
        .execute("UPDATE text_artifacts SET reviewed=0 WHERE media_id=1", [])
        .unwrap();
    let media = f.repo.media_by_id(1).unwrap().unwrap();
    f.repo
        .save_annotation_details(
            media.id,
            &AnnotationDetails {
                tags_image_sha256: Some(media.sha256),
                tags_content_sha256: Some(hash("colorful, gradient").to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    let plan = s
        .inspect_batches(&f.repo, true, 128, MissingScore::Exclude)
        .unwrap();
    assert_eq!(plan.summary().planned, 1);
    assert!(plan
        .export(&mut f.repo, &AtomicBool::new(false), |_, _| {})
        .unwrap()
        .is_file());
}

#[test]
fn v316_external_catalog_change_fences_the_final_manifest() {
    let (f, s) = batch_fixture(3);
    let plan = s
        .inspect_batches(&f.repo, true, 2, MissingScore::Exclude)
        .unwrap();
    let revision = batches::catalog_revision(&f.repo).unwrap();
    let db = f.directory.path().join("catalog.sqlite3");
    let writer = SqliteCatalog::connect_existing(&db, false).unwrap();
    writer
        .connection
        .execute("INSERT INTO duplicate_candidates VALUES(1,3,'{}')", [])
        .unwrap();
    let manifest = plan.request().output.join("manifest.json");
    assert!(batches::publish_verified(&f.repo, &plan, revision, &manifest, b"{}").is_err());
    assert!(!manifest.exists());
}

#[test]
fn v316_unexpected_image_in_part_blocks_completion() {
    let (mut f, s) = batch_fixture(2);
    let output = s.output.clone();
    let plan = s
        .inspect_batches(&f.repo, true, 1, MissingScore::Exclude)
        .unwrap();
    let result = plan.export(&mut f.repo, &AtomicBool::new(false), |n, _| {
        if n == 1 {
            let images = output.join("part-000000/images");
            fs::copy(images.join("media_1.png"), images.join("unexpected.png")).unwrap();
        }
    });
    assert!(result.is_err());
    assert!(!output.join("manifest.json").exists());
}

#[test]
fn final_receipt_heartbeat_only_advances_the_writer_fence() {
    let (f, s) = batch_fixture(3);
    let proposal = s
        .inspect_batches(&f.repo, true, 2, MissingScore::Exclude)
        .unwrap();
    let db = f.directory.path().join("catalog.sqlite3");
    let writer = SqliteCatalog::connect_existing(&db, false).unwrap();
    writer
        .connection
        .execute(
            "INSERT INTO agent_daemon(id,pid,heartbeat,stop) VALUES(1,12345,1,0)",
            [],
        )
        .unwrap();
    let before = batches::catalog_revision(&f.repo).unwrap();
    writer.connection.execute("UPDATE agent_daemon SET heartbeat=2 WHERE id=1 AND pid=12345 AND stop=0 AND heartbeat>0", []).unwrap();
    assert_ne!(batches::catalog_revision(&f.repo).unwrap(), before);
    let manifest = proposal.request().output.join("manifest.json");
    let error =
        batches::publish_verified(&f.repo, &proposal, before, &manifest, b"{}").unwrap_err();
    assert!(
        matches!(
            error,
            IngestError::Feedback {
                code: "recipe_final_revision_changed",
                ..
            }
        ),
        "{error:?}"
    );
    assert!(!manifest.exists());
}

fn assert_complete_shards_but_no_final_receipt(root: &Path) {
    assert!(root.join("plan.json").is_file());
    for dir in ["part-000000", "part-000001"] {
        assert!(root.join(dir).join("part.json").is_file());
    }
    assert!(!root.join("manifest.json").exists());
}

fn isolated_heartbeat_writer(f: &Fixture) -> SqliteCatalog {
    let writer =
        SqliteCatalog::connect_existing(&f.directory.path().join("catalog.sqlite3"), false)
            .unwrap();
    writer
        .connection
        .execute(
            "INSERT INTO agent_daemon(id,pid,heartbeat,stop) VALUES(1,12345,1,0)",
            [],
        )
        .unwrap();
    writer
}

fn synthetic_daemon_heartbeat(writer: &SqliteCatalog) {
    assert_eq!(writer.connection.execute(
        "UPDATE agent_daemon SET heartbeat=heartbeat+1 WHERE id=1 AND pid=12345 AND stop=0 AND heartbeat>0", [],
    ).unwrap(), 1);
}

#[test]
fn final_receipt_rechecks_verified_shards_after_one_heartbeat() {
    let (mut f, s) = batch_fixture(4);
    let root = s.output.clone();
    let writer = isolated_heartbeat_writer(&f);
    let plan = s
        .inspect_batches(&f.repo, true, 2, MissingScore::Exclude)
        .unwrap();
    let mut attempts = 0;
    let manifest = plan
        .export_with_final_probe(
            &mut f.repo,
            &AtomicBool::new(false),
            |_, _| {},
            || {
                assert_complete_shards_but_no_final_receipt(&root);
                attempts += 1;
                if attempts == 1 {
                    synthetic_daemon_heartbeat(&writer);
                }
            },
        )
        .unwrap();
    assert_eq!(attempts, 2);
    assert_eq!(manifest, root.join("manifest.json"));
    let package: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    assert_eq!(package["summary"]["planned"], 4);
    assert_eq!(package["parts"].as_array().unwrap().len(), 2);
}

#[test]
fn final_receipt_does_not_publish_after_cohort_changes_during_verification() {
    let (mut f, s) = batch_fixture(4);
    let root = s.output.clone();
    let writer = isolated_heartbeat_writer(&f);
    let plan = s
        .inspect_batches(&f.repo, true, 2, MissingScore::Exclude)
        .unwrap();
    let mut attempts = 0;
    let result = plan.export_with_final_probe(
        &mut f.repo,
        &AtomicBool::new(false),
        |_, _| {},
        || {
            assert_complete_shards_but_no_final_receipt(&root);
            attempts += 1;
            assert_eq!(attempts, 1);
            writer
                .connection
                .execute("INSERT INTO duplicate_candidates VALUES(1,3,'{}')", [])
                .unwrap();
        },
    );
    assert!(result.is_err());
    assert_eq!(attempts, 1, "changed graph must fail during reinspection");
    assert_complete_shards_but_no_final_receipt(&root);
}

#[test]
fn final_receipt_sustained_catalog_writes_leave_a_recoverable_terminal_conflict() {
    let (mut f, s) = batch_fixture(4);
    let root = s.output.clone();
    let writer = isolated_heartbeat_writer(&f);
    let plan = s
        .inspect_batches(&f.repo, true, 2, MissingScore::Exclude)
        .unwrap();
    let mut attempts = 0;
    let error = plan
        .export_with_final_probe(
            &mut f.repo,
            &AtomicBool::new(false),
            |_, _| {},
            || {
                assert_complete_shards_but_no_final_receipt(&root);
                attempts += 1;
                synthetic_daemon_heartbeat(&writer);
            },
        )
        .unwrap_err();
    assert_eq!(attempts, 2);
    assert!(matches!(
        error,
        IngestError::Feedback {
            code: "recipe_final_revision_changed",
            ..
        }
    ));
    assert_complete_shards_but_no_final_receipt(&root);
}

#[test]
fn bucket_projection_counts_only_final_split_members_across_parts_without_rewriting_v1() {
    let (mut f, s) = batch_fixture(3);
    f.repo.set_media_keep(3, false).unwrap();
    let out = s.output.clone();
    let preflight = s
        .inspect_batches_with_training_buckets(&f.repo, true, 1, MissingScore::Exclude)
        .unwrap();
    let expected_split = preflight
        .selected
        .iter()
        .find(|m| m.split.asset_id == 1)
        .unwrap()
        .split
        .partition;
    assert_eq!(preflight.summary().planned, 2);
    for t in preflight.training_buckets().unwrap() {
        // The 16x16 source is still exported at native size, but never upscaled
        // just to fill a training bucket. The non-kept row must not be counted.
        assert_eq!(t.unbucketed, 1);
        assert_eq!(t.bins.len(), 1);
        let size = if t.resolution == 768 { 768 } else { 800 };
        let b = &t.bins[&(size, size)];
        assert_eq!(
            b.train,
            usize::from(expected_split == bdm_domain::dataset_split::Partition::Train)
        );
        assert_eq!(
            b.validation,
            usize::from(expected_split == bdm_domain::dataset_split::Partition::Validation)
        );
        assert_eq!(t.trainer_trimmed, 0);
    }
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    preflight
        .export(&mut f.repo, &AtomicBool::new(false), |_, _| {})
        .unwrap();
    let header: Value = serde_json::from_slice(&fs::read(out.join("plan.json")).unwrap()).unwrap();
    assert!(header["summary"]
        .get("training_bucket_projection")
        .is_none());
    assert!(out.join("manifest.json").is_file());
}

#[test]
fn export_phase_added_only_to_detailed_file_failures() {
    use std::io::{Error, ErrorKind};
    let error = super::in_export_phase(
        "预留配方凭据空间",
        super::storage(Err::<(), _>(Error::from(ErrorKind::WouldBlock))),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        super::IngestError::StorageDetails(details)
            if details.starts_with("预留配方凭据空间：") && details.contains("WouldBlock")
    ));
    for error in [
        super::IngestError::DatabaseBusy,
        super::IngestError::DiskFull,
        super::IngestError::Integrity,
    ] {
        let expected = std::mem::discriminant(&error);
        let actual = super::in_export_phase("生成冻结快照", Err::<(), _>(error)).unwrap_err();
        assert_eq!(std::mem::discriminant(&actual), expected);
    }
}

#[test]
fn late_receipt_conflict_preserves_both_source_and_existing_output() {
    let (mut f, s) = gallery();
    let id = *s.images.first_key_value().unwrap().0;
    f.repo.review_artifact(id, "tags").unwrap();
    let media = f.repo.media_by_id(id).unwrap().unwrap();
    let source = fs::read(&media.path).unwrap();
    let retry = Selection {
        output: s.output.with_file_name("独立重试目录"),
        images: s.images.clone(),
        library: s.library.clone(),
        recipe: s.recipe.clone(),
        related: s.related.clone(),
    };
    let first = s.inspect(&f.repo).unwrap();
    let mut occupant = None;
    let error = match first.export_inner(&mut f.repo, |path| {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .unwrap()
            .write_all(b"existing user's file")
            .unwrap();
        occupant = Some(path.to_owned());
    }) {
        Ok(_) => panic!("a conflicting receipt must not be reported as delivered"),
        Err(error) => error,
    };
    assert!(matches!(error,
        IngestError::StorageDetails(details)
        if details.starts_with("发布配方凭据：") && details.contains("AlreadyExists")
    ));
    let occupant = occupant.unwrap();
    assert_eq!(fs::read(&occupant).unwrap(), b"existing user's file");
    assert_eq!(fs::read(&media.path).unwrap(), source);
    assert_eq!(
        fs::read_dir(occupant.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("recipe-"))
            .count(),
        1,
    );

    fs::create_dir(&retry.output).unwrap();
    let retry = retry.inspect(&f.repo).unwrap().export(&mut f.repo).unwrap();
    let receipt = fs::read(&retry.receipt).unwrap();
    assert!(retry
        .receipt
        .ends_with(format!("recipe-{:x}.json", Sha256::digest(&receipt))));
    assert_eq!(retry.snapshot.asset_count, 1);
    assert_eq!(fs::read(&occupant).unwrap(), b"existing user's file");
}

#[test]
fn legacy_scoped_text_omission_keeps_v1_fingerprint_bytes() {
    // Golden digest from the exact pre-dataset V1 Captions serialization;
    // filesystem paths and catalog timestamps are deliberately not involved.
    let legacy = Captions {
        dimensions: (800, 800),
        image: "media_1.png".into(),
        bytes: 100,
        annotation: None,
        score: None,
        score_source: None,
        score_model: None,
        reviewed: true,
        media_revision: ContentHash::from([0xab; 32]),
        review_revision: None,
        artifact_id: 4,
        tags: "cloud, water".into(),
        short: Some("Rain on water.".into()),
        long: None,
        bbox: String::new(),
        dataset_text: None,
    };
    assert_eq!(
        digest(&legacy).unwrap().to_string(),
        "7ac70b9932b6aeb62026c984f3901f2d19396fa67940dba0fbcfda77cfab959d"
    );
}

#[test]
fn scoped_export_writer_fence_rechecks_before_creating_any_output_file() {
    let (mut f, mut selection) = gallery();
    let id = *selection.images.first_key_value().unwrap().0;
    f.repo.review_artifact(id, "tags").unwrap();
    let dataset = f
        .repo
        .dataset(
            &selection.library,
            serde_json::from_value(json!({"action":"create","metadata":{"name":"fenced dataset"}}))
                .unwrap(),
        )
        .unwrap();
    let dataset_id = dataset["dataset_id"].as_i64().unwrap();
    f.repo.dataset(&selection.library,
        serde_json::from_value(json!({"action":"members","dataset_id":dataset_id,"expected_revision":1,"add":[id]})).unwrap()).unwrap();
    selection.images.clear();
    let output = selection.output.clone();
    let scope = DatasetScope {
        id: dataset_id,
        expected_revision: 2,
    };
    let proposal = selection
        .inspect_dataset(&f.repo, scope, 1, MissingScore::Exclude, false)
        .unwrap();
    // A different SQLite connection commits a changed row after writer-side
    // inspection. The exact dataset revision is still unchanged.
    let mut other = SqliteCatalog::connect_existing_metadata(
        &f.directory.path().join("catalog.sqlite3"),
        false,
    )
    .unwrap();
    other.set_media_keep(id, false).unwrap();
    assert!(proposal
        .export(&mut f.repo, &AtomicBool::new(false), |_, _| {})
        .is_err());
    assert!(output.read_dir().unwrap().next().is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn anima_metadata_exports_verified_scoped_utf8_and_never_revives_blank_or_uses_flat_txt() {
    use crate::export::anima_metadata::convert;
    use bdm_domain::dataset_split::Partition;

    let (mut f, mut selection) = batch_fixture(3);
    let library = selection.library.clone();
    let output = selection.output.clone();
    let mut ids = f
        .repo
        .list_media()
        .unwrap()
        .into_iter()
        .map(|item| item.id)
        .collect::<Vec<_>>();
    ids.sort_unstable();
    let ds = f
        .repo
        .dataset(
            &library,
            serde_json::from_value(json!({"action":"create","metadata":{"name":"Anima"}})).unwrap(),
        )
        .unwrap();
    let did = ds["dataset_id"].as_i64().unwrap();
    f.repo
        .dataset(
            &library,
            serde_json::from_value(
                json!({"action":"members","dataset_id":did,"expected_revision":1,"add":ids}),
            )
            .unwrap(),
        )
        .unwrap();
    for id in &ids {
        let media = f.repo.media_by_id(*id).unwrap().unwrap();
        f.repo
            .save_annotation_details(
                *id,
                &AnnotationDetails {
                    image_sha256: Some(media.sha256),
                    training: Some(
                        serde_json::from_value(
                            json!({"short_caption":"Inherited English caption."}),
                        )
                        .unwrap(),
                    ),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let root = f.directory.path();
    let loaded = |act, id, revision, token, text| {
        let mut cmd = json!({"action":act,"dataset_id":did,"media_id":id,"kind":"caption"});
        if act == "set_member_text" {
            cmd["expected_revision"] = revision;
            cmd["expected_text_revision"] = token;
            cmd["text"] = text;
        }
        serde_json::from_value::<crate::datasets::Command>(cmd).unwrap()
    };
    let custom = "中文 Caption — scene.\n保留换行。";
    for (id, spec) in [
        (ids[1], json!({"mode":"custom","content":custom})),
        (ids[2], json!({"mode":"blank"})),
    ] {
        let view = f
            .repo
            .dataset(
                &library,
                loaded("member_text", id, Value::Null, Value::Null, Value::Null),
            )
            .unwrap();
        f.repo
            .dataset(
                &library,
                loaded(
                    "set_member_text",
                    id,
                    view["revision"].clone(),
                    view["text_revision"].clone(),
                    spec,
                ),
            )
            .unwrap();
    }
    selection.images.clear();
    selection.recipe.validation_basis_points = 5000;
    selection.recipe.seed = (0..1000)
        .find(|&seed| {
            let assignments = bdm_domain::dataset_split::partition_assets(
                ids.clone(),
                std::iter::empty(),
                seed,
                5000,
            )
            .unwrap();
            assignments[0].partition == Partition::Train
                && assignments[1].partition == Partition::Validation
        })
        .unwrap();
    selection.recipe.caption_basis_points = CaptionWeights {
        short_caption: 10_000,
        ..Default::default()
    };
    let proposal = selection
        .inspect_dataset(
            &f.repo,
            DatasetScope {
                id: did,
                expected_revision: 4,
            },
            1,
            MissingScore::Exclude,
            false,
        )
        .unwrap();
    assert_eq!(proposal.summary().planned, 2);
    let manifest = proposal
        .export(&mut f.repo, &AtomicBool::new(false), |_, _| {})
        .unwrap();
    let sha = ContentHash::from(<[u8; 32]>::from(Sha256::digest(
        fs::read(manifest).unwrap(),
    )));
    let destination = root.join("anima");
    fs::create_dir(&destination).unwrap();
    let target = destination.join("train.json");
    let conversion = convert(&output, sha, Partition::Train, &target).unwrap();
    let data: Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    assert_eq!(conversion.images, 1);
    assert_eq!(conversion.image_dir, output.canonicalize().unwrap());
    assert_eq!(
        conversion.metadata_sha256,
        ContentHash::from(<[u8; 32]>::from(Sha256::digest(fs::read(&target).unwrap())))
    );
    let validation_dir = root.join("anima-validation");
    fs::create_dir(&validation_dir).unwrap();
    let validation_target = validation_dir.join("validation.json");
    let validation = convert(&output, sha, Partition::Validation, &validation_target).unwrap();
    assert_eq!(validation.images, 1);
    let validation_data: Value =
        serde_json::from_slice(&fs::read(&validation_target).unwrap()).unwrap();
    let rows = data.as_object().unwrap();
    let validation_rows = validation_data.as_object().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(validation_rows.len(), 1);
    let path_a = rows.keys().next().unwrap().clone();
    let path_b = validation_rows.keys().next().unwrap().clone();
    for (key, expected, id, metadata) in [
        (&path_a, "Inherited English caption.", ids[0], &data),
        (&path_b, custom, ids[1], &validation_data),
    ] {
        let name = format!("media_{id}.png");
        assert_eq!(Path::new(key).file_name().unwrap(), name.as_str());
        assert_eq!(metadata[key]["caption"], expected);
        assert!(metadata[key].get("tags").is_none());
        assert_eq!(
            metadata[key]["image_size"],
            json!(f.repo.media_by_id(id).unwrap().unwrap().dimensions())
        );
        assert!(output.join(key).is_file());
        assert!(!fs::read_to_string(output.join(key).with_extension("txt"))
            .unwrap()
            .contains(expected));
    }
    let stable = fs::read(&target).unwrap();
    // Optional acceptance exercises the real bdm process and exact upstream
    // loader on the generated conversion, never an external library or model.
    if let Some(cli) = std::env::var_os("BDM_ANIMA_CLI") {
        let folder = root.join("real-command");
        fs::create_dir(&folder).unwrap();
        let produced = folder.join("train.json");
        let command = std::process::Command::new(cli)
            .arg("anima-metadata")
            .arg("--frozen-export")
            .arg(&output)
            .arg("--manifest-sha256")
            .arg(sha.to_string())
            .args(["--partition", "train"])
            .arg("--output")
            .arg(&produced)
            .output()
            .unwrap();
        assert!(
            command.status.success(),
            "{}",
            String::from_utf8_lossy(&command.stdout)
        );
        assert_eq!(fs::read(&produced).unwrap(), stable);
        let val_folder = root.join("real-command-val");
        fs::create_dir(&val_folder).unwrap();
        let val_produced = val_folder.join("validation.json");
        let args = [
            std::ffi::OsStr::new("anima-metadata"),
            std::ffi::OsStr::new("--frozen-export"),
            output.as_os_str(),
        ];
        let command = std::process::Command::new(std::env::var_os("BDM_ANIMA_CLI").unwrap())
            .args(args)
            .arg("--manifest-sha256")
            .arg(sha.to_string())
            .args(["--partition", "validation"])
            .arg("--output")
            .arg(&val_produced)
            .output()
            .unwrap();
        assert!(
            command.status.success(),
            "{}",
            String::from_utf8_lossy(&command.stdout)
        );
        assert_eq!(
            fs::read(&val_produced).unwrap(),
            fs::read(&validation_target).unwrap()
        );
        if let Some(upstream) = std::env::var_os("BDM_ANIMA_UPSTREAM_LOADER") {
            let verifier = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../scripts/verify_anima_loader_contract.py");
            for generated in [produced, val_produced] {
                let result = std::process::Command::new("python3")
                    .arg(&verifier)
                    .arg(&upstream)
                    .arg("--metadata")
                    .arg(generated)
                    .arg("--image-dir")
                    .arg(&output)
                    .output()
                    .unwrap();
                assert!(
                    result.status.success(),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
                println!("{}", String::from_utf8_lossy(&result.stdout));
            }
        }
    }
    assert!(convert(&output, sha, Partition::Train, &target).is_err());
    assert_eq!(fs::read(&target).unwrap(), stable);
    let empty = root.join("empty");
    fs::create_dir(&empty).unwrap();
    let rejected = empty.join("unpublished.json");
    assert!(convert(
        &output,
        ContentHash::from([0; 32]),
        Partition::Train,
        &rejected
    )
    .is_err());
    assert!(convert(&output, sha, Partition::Train, &output.join("unsafe.json")).is_err());

    // Missing exact file cannot fall back to another extension with the same stem.
    let stored = output.join(path_a);
    let alias = stored.with_extension("jpg");
    fs::rename(&stored, &alias).unwrap();
    assert!(convert(&output, sha, Partition::Train, &rejected).is_err());
    fs::rename(alias, &stored).unwrap();
    fs::write(stored, b"changed image bytes").unwrap();
    assert!(convert(&output, sha, Partition::Train, &rejected).is_err());
    assert!(fs::read_dir(empty).unwrap().next().is_none());
}
