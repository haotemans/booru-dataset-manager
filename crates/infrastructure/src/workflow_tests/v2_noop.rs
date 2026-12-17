use super::*;
use rusqlite::params;
use std::time::Instant;

fn import(f: &mut Fixture) -> bdm_domain::ingest::StoredMedia {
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
    f.repo.list_media().unwrap().remove(0)
}

fn counts(repo: &SqliteCatalog) -> (i64, i64) {
    repo.connection
        .query_row(
            "SELECT coalesce((SELECT max(id) FROM bdm_catalog_evt_v1),0),
                    (SELECT count(*) FROM audit_log)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

#[test]
fn repeat_saves_preserve_source_and_do_not_emit_catalog_changes() {
    let mut f = fixture();
    let m = import(&mut f);
    let original = fs_bytes(&m.path);
    f.repo
        .write_artifact(
            &m,
            "caption",
            "A steady view.",
            "manual:test",
            "needs_review",
        )
        .unwrap();

    let before = counts(&f.repo);
    f.repo.review_artifact(m.id, "caption").unwrap();
    let after_review = counts(&f.repo);
    assert_eq!(after_review, (before.0 + 1, before.1 + 1));
    f.repo.review_artifact(m.id, "caption").unwrap();
    assert_eq!(counts(&f.repo), after_review);
    let artifact = f
        .repo
        .list_artifacts()
        .unwrap()
        .into_iter()
        .find(|r| r.kind == "caption")
        .unwrap();
    assert!(artifact.reviewed);
    assert_eq!(artifact.state, "complete");
    assert_eq!(
        artifact.content.as_bytes(),
        fs_bytes(&m.path.with_extension("txt"))
    );

    let mut rules = f.repo.tag_rules().unwrap();
    rules.protected.insert("steady".into());
    f.repo.save_tag_rules(&rules).unwrap();
    let after_rules = counts(&f.repo);
    assert_eq!(after_rules, (after_review.0 + 1, after_review.1 + 1));
    f.repo.save_tag_rules(&rules).unwrap();
    assert_eq!(counts(&f.repo), after_rules);

    let details = crate::ai::AnnotationDetails {
        user_hint: Some("keep exact by revision".into()),
        ..Default::default()
    };
    f.repo.save_annotation_details(m.id, &details).unwrap();
    let after_details = counts(&f.repo);
    assert_eq!(after_details.0, after_rules.0 + 1);
    f.repo.save_annotation_details(m.id, &details).unwrap();
    assert_eq!(counts(&f.repo), after_details);

    assert_eq!(fs_bytes(&m.path), original);
}

fn fs_bytes(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap()
}

#[test]
fn real_review_transition_and_audit_roll_back_together() {
    let mut f = fixture();
    let m = import(&mut f);
    f.repo
        .write_artifact(
            &m,
            "caption",
            "An unchanged draft.",
            "manual:test",
            "needs_review",
        )
        .unwrap();
    f.repo
        .connection
        .execute_batch(
            "CREATE TEMP TRIGGER abort_review_audit BEFORE INSERT ON audit_log
         WHEN NEW.action='review_text' BEGIN SELECT RAISE(ABORT,'test write fault'); END;",
        )
        .unwrap();
    let before = counts(&f.repo);
    assert!(f.repo.review_artifact(m.id, "caption").is_err());
    assert_eq!(counts(&f.repo), before);
    let saved = f
        .repo
        .list_artifacts()
        .unwrap()
        .into_iter()
        .find(|r| r.kind == "caption")
        .unwrap();
    assert_eq!(saved.state, "needs_review");
    assert!(!saved.reviewed);
}

#[test]
#[ignore = "isolated disk-backed million-media write benchmark"]
fn unchanged_1000_review_requests_on_million_media() {
    const N: i64 = 1_000_000;
    let mut f = fixture();
    let m = import(&mut f);
    let baseline_id = m.id;
    let tx = f.repo.connection.transaction().unwrap();
    tx.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
         INSERT INTO media(id,md5,metadata,keep)
         SELECT i,printf('%032x',i),m.metadata,0 FROM n CROSS JOIN media m
         WHERE m.id=?2 AND i<>?2",
        params![N, baseline_id],
    )
    .unwrap();
    assert_eq!(
        tx.query_row("SELECT count(*) FROM media", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        N
    );
    tx.execute(
        "INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state,reviewed)
         SELECT id,'caption','Test text','hash','test','complete',1 FROM media WHERE id BETWEEN 2 AND 1001",
        [],
    ).unwrap();
    tx.commit().unwrap();

    // Compare the prior two-autocommit path against the actual public API
    // while holding the same database, SQLite build and feed safety settings.
    let mut times_ms = [Vec::new(), Vec::new()];
    for run in 0..6 {
        for old in if run % 2 == 0 {
            [true, false]
        } else {
            [false, true]
        } {
            let before = counts(&f.repo);
            let start = Instant::now();
            for id in 2..=1001 {
                if old {
                    f.repo
                        .connection
                        .execute(
                            "UPDATE text_artifacts SET reviewed=1,state='complete'
                         WHERE media_id=?1 AND kind='caption' AND is_current=1",
                            [id],
                        )
                        .unwrap();
                    f.repo
                        .audit("review_text", &format!("media={id} kind=caption"))
                        .unwrap();
                } else {
                    f.repo.review_artifact(id, "caption").unwrap();
                }
            }
            times_ms[usize::from(!old)].push(start.elapsed().as_secs_f64() * 1000.0);
            let after = counts(&f.repo);
            let delta = if old { 1_000 } else { 0 };
            assert_eq!(after, (before.0 + delta, before.1 + delta));
        }
    }
    for (i, sample) in times_ms.iter_mut().enumerate() {
        sample.sort_by(f64::total_cmp);
        println!(
            "million-media 1000 unchanged reviews {i}: samples_ms={sample:?} median_ms={:.3}",
            (sample[2] + sample[3]) / 2.0
        );
    }
}
