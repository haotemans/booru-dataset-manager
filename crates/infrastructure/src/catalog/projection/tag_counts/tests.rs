use super::*;
use bdm_ports::IngestRepository;

#[test]
fn cooccurrence_uses_unique_images_and_comparison_pairs_only_current_aliases() {
    let mut index = TagIndex::default();
    for (id, words) in [
        (1, "old_tag solo solo"),
        (2, "new_tag solo"),
        (3, "old_tag sunset"),
        (4, "sunset"),
        (5, "old_tag solo"),
    ] {
        index.raw.add(id, words.split_whitespace());
    }
    index.raw.add(5, ["solo"].into_iter());
    index.optimized.add(1, ["new tag", "solo"].into_iter());
    index.optimized.add(2, ["new_tag", "NEW TAG"].into_iter());
    index.optimized.add(3, ["sunset"].into_iter());
    index.optimized.add(4, ["new_tag"].into_iter());
    index.optimized.add(6, ["new_tag"].into_iter());
    assert_eq!(index.raw.matches("old_tag"), &[1, 3, 5]);
    assert_eq!(
        index.raw.partners("old_tag", 2),
        vec![("solo".into(), 2), ("sunset".into(), 1)]
    );
    assert_eq!(index.optimized.matches("new_tag"), &[1, 2, 4, 6]);
    let mut rules = TagRules::default();
    rules.aliases.insert("old_tag".into(), "new_tag".into());
    for name in ["old_tag", "new_tag"] {
        assert_eq!(
            index.compare(name, &rules),
            Comparison {
                paired: 4,
                unchanged: 1,
                renamed: 1,
                removed: 1,
                added: 1,
            }
        );
    }
}

#[test]
fn statistics_scan_beyond_one_page_and_exclude_noncurrent_or_unreviewed_images() {
    let mut f = crate::workflow_tests::fixture();
    let library = f.directory.path().join("library");
    f.repo
        .import(
            &f.post,
            &library,
            f.collection,
            800,
            &std::sync::atomic::AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    // Leave the imported image unreviewed. Clone only metadata for a larger gallery.
    f.repo
        .connection
        .execute_batch(
            "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<603)
         INSERT INTO media(id,md5,metadata,keep)
         SELECT n+1000,printf('%032x',n),(SELECT metadata FROM media LIMIT 1),1 FROM seq;
         INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
         SELECT id,'tags','sky, sky, soft edges','test',
           CASE WHEN id=1002 THEN 'local-normalization-v1' ELSE 'test' END,
           CASE WHEN id=1003 THEN 'needs_review' ELSE 'complete' END
           FROM media WHERE id BETWEEN 1001 AND 1005;
         INSERT INTO media_quality(media_id,provenance) VALUES
           (1004,json_object('tags_image_sha256','old-crop')),
           (1005,json_object('review_reasons',json_array('conflict')));
         INSERT INTO agent_reviews(media_id,image_sha256,decision,report)
           SELECT id,json_extract(metadata,'$.sha256'),
             CASE WHEN id=1602 THEN 'reject' ELSE 'recycled' END,'{}'
           FROM media WHERE id IN (1602,1603);",
        )
        .unwrap();
    f.repo
        .connection
        .execute(
            "INSERT INTO collection_media(collection_id,media_id) VALUES(?1,1001), (?1,1602)",
            [f.collection],
        )
        .unwrap();
    let all = f.repo.tag_index(None, false, || false).unwrap();
    assert_eq!(all.kept, 601);
    assert_eq!(all.raw.matches("scenery").len(), 601);
    assert_eq!(all.optimized.matches("soft_edges"), &[1001]);
    assert_eq!(all.optimized.matches("sky"), &[1001]);
    assert!(all.optimized.matches("scenery").is_empty());
    let scope = BTreeSet::from([f.collection as usize]);
    let selected = f.repo.tag_index(Some(&scope), false, || false).unwrap();
    assert_eq!(selected.raw.matches("scenery"), &[1001]);
    assert_eq!(
        f.repo
            .tag_index(Some(&BTreeSet::new()), false, || false)
            .unwrap()
            .kept,
        0
    );
    assert!(f.repo.tag_index(None, false, || true).is_err());
    assert!(f.repo.connection.is_autocommit());
}
