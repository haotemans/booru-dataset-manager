//! BDM-58 独立审查用例。只接入一次性检出副本；不使用外部数据、网络或模型。
use crate::workflow_tests::{fixture, Fixture};
use bdm_domain::ingest::StoredMedia;
use bdm_ports::IngestRepository;
use image::ImageEncoder;
use md5::{Digest, Md5};
use rusqlite::params;
use std::{collections::BTreeSet, fs, sync::atomic::AtomicBool};

fn pair() -> (Fixture, StoredMedia, StoredMedia) {
    let mut f = fixture();
    let dir = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(&f.post, &dir, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let a = f.repo.list_media().unwrap().remove(0);
    let image = image::load_from_memory(&f.provider.bytes)
        .unwrap()
        .to_rgb8();
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(
        &mut out,
        image::codecs::png::CompressionType::Best,
        image::codecs::png::FilterType::NoFilter,
    )
    .write_image(image.as_raw(), 800, 800, image::ExtendedColorType::Rgb8)
    .unwrap();
    f.provider.bytes = out;
    let mut next = f.post.clone();
    next.id += 1;
    next.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    next.file_size = f.provider.bytes.len() as u64;
    f.repo
        .import(&next, &dir, f.collection, 800, &cancel, &f.provider)
        .unwrap();
    let b = f
        .repo
        .list_media()
        .unwrap()
        .into_iter()
        .find(|m| m.id != a.id)
        .unwrap();
    assert_ne!(a.sha256, b.sha256);
    (f, a, b)
}

fn source_owner(f: &Fixture, m: &StoredMedia) -> i64 {
    f.repo
        .connection
        .query_row(
            "SELECT media_id FROM media_sources WHERE provider='danbooru' AND post_id=?1",
            [m.post.id],
            |r| r.get(0),
        )
        .unwrap()
}

fn legacy_remap(f: &mut Fixture, a: &StoredMedia, b: &StoredMedia) {
    // 仅构造旧版异常退出的起点。实际恢复、写入和解除挂起均调用业务接口。
    let tx = f.repo.connection.transaction().unwrap();
    tx.execute("INSERT OR IGNORE INTO collection_media SELECT collection_id,?2 FROM collection_media WHERE media_id=?1",params![a.id,b.id]).unwrap();
    tx.execute(
        "UPDATE media_sources SET media_id=?2 WHERE media_id=?1",
        params![a.id, b.id],
    )
    .unwrap();
    tx.execute(
        "UPDATE text_artifacts SET is_current=0,media_id=?2 WHERE media_id=?1",
        params![a.id, b.id],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO deletion_journal VALUES(?1,?2)",
        params![a.id, serde_json::to_string(a).unwrap()],
    )
    .unwrap();
    tx.commit().unwrap();
    f.repo.recover_deletions().unwrap();
    assert_eq!(f.repo.held_deletion_ids().unwrap(), vec![a.id]);
    assert_eq!(source_owner(f, a), b.id);
}

#[test]
fn dual_match_preserves_reviewed_captions_and_source_owners() {
    let (mut f, a, b) = pair();
    let mut v = [0f32; 384];
    v[0] = 1.;
    for (m, caption) in [(&a, "clouds over the lake"), (&b, "reflections after rain")] {
        f.repo
            .write_artifact(m, "caption", caption, "fixture", "complete")
            .unwrap();
        f.repo.review_artifact(m.id, "caption").unwrap();
        let hash = crate::workflows::phash(&m.path).unwrap();
        f.repo
            .connection
            .execute(
                "INSERT INTO visual_features VALUES(?1,?2,?3,?4)",
                params![
                    m.id,
                    crate::visual::VERSION,
                    format!("{hash:016x}"),
                    serde_json::to_string(&v[..]).unwrap()
                ],
            )
            .unwrap();
        f.repo
            .connection
            .execute(
                "INSERT INTO visual_buckets VALUES(?1,?2,?3)",
                params![m.id, crate::visual::VERSION, format!("sha256:{}", m.sha256)],
            )
            .unwrap();
    }
    let before = f.repo.list_media().unwrap();
    let texts: Vec<_> = [&a, &b]
        .map(|m| fs::read(m.path.with_extension("txt")).unwrap())
        .into();
    assert_ne!(texts[0], texts[1]);
    let mut job = f.repo.new_workflow("dedup-auto", vec![a.id, b.id]).unwrap();
    crate::visual::run(
        &mut f.repo,
        &mut job,
        &f.directory.path().join("no-model"),
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    let candidates = f.repo.list_candidates().unwrap();
    assert_eq!(candidates.len(), 1);
    assert!(candidates[0].dual_confirmed());
    assert_eq!(candidates[0].state, "pending");
    assert_eq!(f.repo.list_media().unwrap(), before);
    for (m, expected) in [a, b].into_iter().zip(texts) {
        assert_eq!(source_owner(&f, &m), m.id);
        assert_eq!(fs::read(m.path.with_extension("txt")).unwrap(), expected);
        let saved = f
            .repo
            .list_artifacts()
            .unwrap()
            .into_iter()
            .find(|x| x.media_id == m.id && x.kind == "caption")
            .unwrap();
        assert!(saved.reviewed);
        assert_eq!(saved.content.as_bytes(), expected);
    }
}

#[test]
fn manual_pair_must_not_drop_newer_sidecar() {
    let (mut f, a, b) = pair();
    let candidate = bdm_domain::dedup::DuplicateCandidate {
        first: a.id,
        second: b.id,
        phash_distance: Some(0),
        cosine: Some(1.0),
        model_version: Some("fixture".into()),
        state: "pending".into(),
    };
    f.repo.save_candidate(&candidate).unwrap();
    let hashes = [a.sha256.clone(), b.sha256.clone()];
    let caption = b.path.with_extension("txt");
    fs::write(&caption, b"only copy of human edit").unwrap();
    let result = f.repo.resolve_candidate(&candidate, &hashes, Some(a.id));
    assert!(
        result.is_err()
            && fs::read(&caption).is_ok_and(|c| c == b"only copy of human edit")
            && b.path.is_file(),
        "rejected={}, caption_exists={}, image_exists={}",
        result.is_err(),
        caption.exists(),
        b.path.exists()
    );
}

#[test]
fn held_tags_must_survive_normalization() {
    let (mut f, a, b) = pair();
    legacy_remap(&mut f, &a, &b);
    let tags = a.path.with_extension("tags.txt");
    fs::write(&tags, b"only copy of manual tags").unwrap();
    f.repo.recover_import_tags().unwrap();
    f.repo.materialize_artifacts().unwrap();
    assert_eq!(fs::read(&tags).unwrap(), b"only copy of manual tags");
    let _ = f.repo.normalize_media(&a);
    assert!(
        fs::read(&tags).is_ok_and(|t| t == b"only copy of manual tags"),
        "held manual tags changed"
    );
}

#[test]
fn legacy_remap_must_not_be_cleared_by_recreating_tags() {
    let (mut f, a, b) = pair();
    legacy_remap(&mut f, &a, &b);
    let _ = f.repo.normalize_media(&a);
    let result = f.repo.keep_interrupted_deletion(a.id, &a.sha256);
    assert_eq!(source_owner(&f, &a), b.id);
    let held = f.repo.held_deletion_ids().unwrap();
    assert!(
        result.is_err() && held.contains(&a.id),
        "released={}, held={held:?}, source still mapped to another image",
        result.is_ok()
    );
}

#[test]
fn late_commit_failure_must_not_orphan_media() {
    let (mut f, a, _b) = pair();
    // 隔离测试库：仅模拟一个在 COMMIT 阶段才生效的引用约束。
    f.repo.connection.execute_batch("CREATE TABLE qa58_ref(media_id INTEGER REFERENCES media(id) DEFERRABLE INITIALLY DEFERRED)").unwrap();
    f.repo
        .connection
        .execute("INSERT INTO qa58_ref VALUES(?1)", [a.id])
        .unwrap();
    let original = fs::read(&a.path).unwrap();
    let result = f
        .repo
        .delete_media(&BTreeSet::from([a.id]), None, "synthetic QA");
    assert!(result.is_err());
    assert!(f.repo.media_by_id(a.id).unwrap().is_some());
    f.repo.recover_deletions().unwrap();
    let held = f.repo.held_deletion_ids().unwrap();
    assert!(
        fs::read(&a.path).is_ok_and(|bytes| bytes == original),
        "database rolled back, held={held:?}, original_exists={}",
        a.path.exists()
    );
}
