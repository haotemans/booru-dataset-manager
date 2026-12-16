use super::*;
use crate::{
    agent::AgentService,
    workflow_tests::{fixture, Fixture},
};
use bdm_ports::CollectionRepository;
use serde_json::{json, Value};

fn host(f: &Fixture, writes: bool) -> AgentService {
    let root = f.directory.path();
    let library = root.join("library");
    fs::create_dir_all(&library).unwrap();
    AgentService::open(&root.join("catalog.sqlite3"), root, &library, writes).unwrap()
}

fn preflight(host: &AgentService, collection: i64, paths: &[&Path]) -> Value {
    let input = json!({"collection_id":collection,"paths":paths,"reason":"review","model":"test",
        "minimum_short_side":1, "dry_run":true});
    let reply = host.execute("import_local", input);
    assert!(!reply.is_error, "{}", reply.metadata);
    reply.metadata
}

fn write_image(path: &Path, alpha: u8) {
    image::RgbaImage::from_pixel(40, 38, image::Rgba([0, 10, 30, alpha]))
        .save(path)
        .unwrap();
}

fn spec(path: &Path, collection_id: i64) -> LocalImportSpec {
    LocalImportSpec {
        path: path.to_owned(),
        collection_id,
        minimum_short_side: 1,
        flatten_transparency: true,
        keep: false,
        artist: String::new(),
        character: String::new(),
        general_tags: String::new(),
        rating: "g".into(),
    }
}

#[test]
fn preview_groups_explicit_paths_and_copy_binds_content_without_touching_sources() {
    let f = fixture();
    let root = f.directory.path();
    let host = host(&f, true);
    let first = root.join("测试 图片.png");
    let text = first.with_extension("txt");
    let second = root.join("不同名.png");
    write_image(&first, 255);
    fs::write(&text, b"private manual tags").unwrap();
    fs::copy(&first, &second).unwrap();
    let before = fs::read(&first).unwrap();
    let data_version = || {
        f.repo
            .connection
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let version_before = data_version();
    let preview = preflight(&host, f.collection, &[&first, &second]);
    assert_eq!(
        version_before,
        data_version(),
        "preflight wrote to the catalog"
    );
    assert_eq!(preview["plan"]["new_count"], 1);
    assert_eq!(preview["plan"]["duplicate_count"], 1);
    assert_eq!(preview["plan"]["items"][0]["txt_present"], true);
    assert_eq!(preview["plan"]["items"][1]["txt_present"], false);
    assert_eq!(preview["plan"]["items"][1]["duplicate_of_index"], 0);
    assert_eq!(preview["plan"]["new_source_bytes"], before.len());
    assert!(!preview.to_string().contains("private manual tags"));
    assert_eq!(preview["source_cleanup"], "disabled");
    assert!(f.repo.list_media().unwrap().is_empty());
    assert!(!root.join("library/originals").exists());
    let input = json!({"paths":[first,second],"minimum_short_side":1,"collection_id":f.collection,
        "reason":"review","model":"test","expected_plan_sha256":preview["plan_sha256"]});
    let reply = host.execute("import_local", input.clone());
    assert!(!reply.is_error, "{}", reply.metadata);
    assert_eq!(reply.metadata["imported_count"], 1);
    assert_eq!(reply.metadata["duplicate_count"], 1);
    assert_eq!(
        reply.metadata["items"][0]["id"],
        reply.metadata["items"][1]["id"]
    );
    assert_eq!(fs::read(&first).unwrap(), before);
    assert_eq!(fs::read(&second).unwrap(), before);
    assert_eq!(fs::read(&text).unwrap(), b"private manual tags");
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
    assert_eq!(
        host.execute("import_local", input).metadata["code"],
        "stale_import_plan"
    );
    assert_eq!(
        preflight(&host, f.collection, &[&first])["plan"]["items"][0]["status"],
        "managed_duplicate"
    );
}

#[test]
fn refuses_invalid_changed_or_retargeted_input_before_first_write() {
    let mut f = fixture();
    let root = f.directory.path();
    let cli = host(&f, true);
    let first = root.join("one.png");
    let second = root.join("two.png");
    write_image(&first, 255);
    fs::write(&second, b"broken png").unwrap();
    let invalid = preflight(&cli, f.collection, &[&first, &second]);
    assert_eq!(invalid["can_import"], false);
    assert_eq!(invalid["plan"]["blocked_count"], 1);
    assert!(invalid["plan_sha256"].is_null());
    let blocked = json!({"paths":[first,second],"minimum_short_side":1,"collection_id":f.collection,
        "reason":"review","model":"test","expected_plan_sha256":invalid["plan_sha256"]});
    assert_eq!(
        cli.execute("import_local", blocked).metadata["code"],
        "invalid_arguments"
    );
    assert!(f.repo.list_media().unwrap().is_empty());
    write_image(&second, 12);
    let preview = preflight(&cli, f.collection, &[&first, &second]);
    let input = json!({"paths":[first,second],"minimum_short_side":1,"collection_id":f.collection,
        "reason":"review","model":"test","expected_plan_sha256":preview["plan_sha256"]});
    let mut retarget = input.clone();
    retarget["collection_id"] = json!(f.repo.add_query("unrelated").unwrap().record.id);
    assert_eq!(
        cli.execute("import_local", retarget).metadata["code"],
        "stale_import_plan"
    );
    let mut changed = input.clone();
    changed["artist"] = json!("changed_subject");
    assert_eq!(
        cli.execute("import_local", changed).metadata["code"],
        "stale_import_plan"
    );
    write_image(&second, 15);
    assert_eq!(
        cli.execute("import_local", input).metadata["code"],
        "stale_import_plan"
    );
    let guarded = f.repo.import_local_file_checked(
        &root.join("library"),
        &spec(&second, f.collection),
        preview["plan"]["items"][1]["source_sha256"].as_str(),
    );
    assert!(matches!(guarded, Err(IngestError::Integrity)));
    assert!(f.repo.list_media().unwrap().is_empty());
    assert!(!root.join("library/originals").exists());
    assert!(first.exists() && second.exists());
}

#[test]
fn no_widening_of_read_access_or_implicit_collection_creation() {
    let f = fixture();
    let first = f.directory.path().join("one.png");
    write_image(&first, 255);
    let writer = host(&f, true);
    let reader = host(&f, false);
    let input = json!({"paths":[first],"minimum_short_side":1,"collection":"avoid_creation",
        "reason":"review","model":"test","dry_run":true});
    assert_eq!(
        reader.execute("import_local", input.clone()).metadata["code"],
        "read_only"
    );
    assert_eq!(
        writer.execute("import_local", input).metadata["code"],
        "invalid_arguments"
    );
    let count: i64 = f
        .repo
        .connection
        .query_row("SELECT count(*) FROM collections", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
    assert!(f.repo.list_media().unwrap().is_empty());
}

#[test]
fn stale_normalized_archive_or_working_image_cannot_be_reused() {
    let mut f = fixture();
    let cli = host(&f, true);
    let library = f.directory.path().join("library");
    let first = f.directory.path().join("alpha.png");
    write_image(&first, 17);
    let original = f
        .repo
        .import_local_file(&library, &spec(&first, f.collection))
        .unwrap()
        .media;
    let other = f.repo.add_query("other").unwrap().record.id;
    let archive = original
        .path
        .parent()
        .unwrap()
        .join("downloaded-original.png");
    for path in [&archive, &original.path] {
        let saved = fs::read(path).unwrap();
        fs::write(path, b"not the original").unwrap();
        let preview = preflight(&cli, other, &[&first]);
        assert_eq!(preview["plan"]["items"][0]["status"], "unverified_original");
        assert!(f
            .repo
            .import_local_file(&library, &spec(&first, other))
            .is_err());
        assert!(!f
            .repo
            .media_by_id(original.id)
            .unwrap()
            .unwrap()
            .collections
            .contains(&other));
        assert_eq!(fs::read(path).unwrap(), b"not the original");
        fs::write(path, &saved).unwrap();
    }
    assert!(
        !f.repo
            .import_local_file(&library, &spec(&first, other))
            .unwrap()
            .imported
    );
}

#[test]
fn second_provider_does_not_get_a_source_binding_for_absent_managed_bytes() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    assert!(f
        .repo
        .import(&f.post, &root, f.collection, 800, &cancel, &f.provider)
        .unwrap());
    let media = f.repo.list_media().unwrap().remove(0);
    let aside = media.path.with_extension("held");
    fs::rename(&media.path, &aside).unwrap();
    let mut next = f.post.clone();
    next.provider = bdm_domain::sources::SourceProvider::Gelbooru;
    let other = f.repo.add_query("unchanged").unwrap().record.id;
    assert!(f
        .repo
        .import(&next, &root, other, 800, &cancel, &f.provider)
        .is_err());
    let count: i64 = f
        .repo
        .connection
        .query_row(
            "SELECT count(*) FROM media_sources WHERE provider='gelbooru' AND post_id=?1",
            [next.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    assert_eq!(fs::read(&aside).unwrap(), f.provider.bytes);
    assert!(!f
        .repo
        .media_by_id(media.id)
        .unwrap()
        .unwrap()
        .collections
        .contains(&other));

    // Restoring exactly the same bytes should permit linking the second source
    // to the original media without needing to store a second copy.
    fs::rename(&aside, &media.path).unwrap();
    assert!(!f
        .repo
        .import(&next, &root, other, 800, &cancel, &f.provider)
        .unwrap());
    let rows = f.repo.list_media().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, media.id);
    assert!(rows[0].collections.contains(&other));
    let bindings: i64 = f
        .repo
        .connection
        .query_row(
            "SELECT count(*) FROM media_sources WHERE media_id=?1",
            [media.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bindings, 2);
    assert_eq!(fs::read(&media.path).unwrap(), f.provider.bytes);
    assert_eq!(fs::read_dir(root.join("originals")).unwrap().count(), 1);
}
