use super::*;
use crate::{ingest::LocalImportSpec, workflow_tests::fixture};
use bdm_ports::IngestRepository;
use md5::Md5;
use std::{fs, path::Path, sync::atomic::AtomicBool};

fn source(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::NoCompression);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&vec![137; (w * h * 3) as usize])
        .unwrap();
    out
}
fn spec(path: &Path, collection_id: i64) -> LocalImportSpec {
    LocalImportSpec {
        path: path.to_owned(),
        collection_id,
        minimum_short_side: 1,
        flatten_transparency: false,
        keep: false,
        artist: "artist".into(),
        character: String::new(),
        general_tags: "sky".into(),
        rating: "g".into(),
    }
}

#[test]
fn small_bytes_are_not_transcoded_and_geometry_is_area_not_longest_edge() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    fs::create_dir_all(&root).unwrap();
    let src = f.directory.path().join("input.png");
    let bytes = source(3000, 64);
    fs::write(&src, &bytes).unwrap();
    let m = f
        .repo
        .import_local_training_master(&root, &spec(&src, f.collection), None)
        .unwrap()
        .media;
    assert!(m.training_master.is_none());
    assert_eq!(m.dimensions(), (3000, 64));
    assert_eq!(fs::read(&m.path).unwrap(), bytes);
    assert_eq!(fs::read(&src).unwrap(), bytes);
}

#[test]
fn provider_port_publishes_only_actual_jpeg_and_validated_origin_survives_restart() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    let bytes = source(2304, 2048);
    f.post.image_width = 2304;
    f.post.image_height = 2048;
    f.post.md5 = format!("{:x}", Md5::digest(&bytes));
    f.post.file_size = bytes.len() as u64;
    f.provider.bytes = bytes;
    assert!(f
        .repo
        .import_training_master(
            &f.post,
            &root,
            f.collection,
            1,
            &AtomicBool::new(false),
            &f.provider
        )
        .unwrap());
    assert_eq!(f.provider.calls.get(), 1);
    let m = f.repo.list_media().unwrap().remove(0);
    let r = m.training_master.as_ref().unwrap();
    let dir = m.path.parent().unwrap();
    assert!(r.valid_for(&m));
    assert_eq!(r.retention, MasterRetention::RemoteSourceNotArchived);
    assert_eq!(
        r.source_sha256,
        format!("{:x}", Sha256::digest(&f.provider.bytes))
    );
    assert_eq!(
        r.master_sha256,
        format!("{:x}", Sha256::digest(fs::read(&m.path).unwrap()))
    );
    assert_eq!(image::image_dimensions(&m.path).unwrap(), m.dimensions());
    assert!(r.master_bytes < r.source_bytes);
    assert!(r.master_dimensions[0] > 2048);
    assert!(!dir.join("original.png").exists());
    assert!(!dir.join("downloaded-original.png").exists());
    let catalog = f.directory.path().join("catalog.sqlite3");
    drop(f.repo);
    let mut db = crate::catalog::SqliteCatalog::open(&catalog).unwrap();
    assert_eq!(db.media_by_id(m.id).unwrap().unwrap(), m);
    assert!(!db
        .import_training_master(
            &f.post,
            &root,
            f.collection,
            1,
            &AtomicBool::new(false),
            &f.provider
        )
        .unwrap());
    assert_eq!(db.list_media().unwrap().len(), 1);
    assert!(db
        .connection
        .execute(
            "UPDATE media SET metadata=json_remove(metadata,'$.training_master') WHERE id=?1",
            [m.id]
        )
        .is_err());
    db.set_media_keep(m.id, true).unwrap();
    db.write_artifact(
        &m,
        "caption",
        "synthetic caption",
        "synthetic-test",
        "complete",
    )
    .unwrap();
    let out = f.directory.path().join("out");
    let mut job = db.new_workflow("export", vec![m.id]).unwrap();
    job.mode = "caption".into();
    job.export_layout = "flat".into();
    crate::export::run(&mut db, &mut job, &out, &AtomicBool::new(false), |_| {}).unwrap();
    let shipped = out.join(format!("media_{}.jpg", m.id));
    assert_eq!(fs::read(&shipped).unwrap(), fs::read(&m.path).unwrap());
    assert_eq!(image::image_dimensions(shipped).unwrap(), m.dimensions());
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(out.join(format!(".bdm-manifests/media_{}.json", m.id))).unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["current_dimensions"],
        serde_json::json!(r.master_dimensions)
    );
    assert_eq!(manifest["source"]["image_width"], 2304);
    fs::write(&m.path, b"replaced").unwrap();
    assert!(db
        .import_training_master(
            &f.post,
            &root,
            f.collection,
            1,
            &AtomicBool::new(false),
            &f.provider
        )
        .is_err());
}

#[test]
fn jpeg_rgb_only_without_extra_frame_text_icc_or_exif() {
    let mut encoded = Vec::new();
    JpegEncoder::new_with_quality(&mut encoded, QUALITY)
        .encode_image(&image::RgbImage::new(64, 48))
        .unwrap();
    assert!(plain_jpeg(&encoded));
    for marker in [0xe1, 0xe2, 0xfe] {
        let mut framed = encoded.clone();
        framed.splice(2..2, [0xff, marker, 0, 4, 0, 0]);
        assert!(!plain_jpeg(&framed));
    }
    assert!(!plain_jpeg(
        &[encoded.as_slice(), encoded.as_slice()].concat()
    ));
    let png = source(4, 3);
    assert!(plain_png(&png));
    let mut alpha = png.clone();
    alpha[25] = 6;
    assert!(!plain_png(&alpha));
    for marker in [b"iCCP", b"eXIf", b"acTL", b"tRNS", b"tEXt"] {
        let mut framed = png.clone();
        framed.splice(33..33, [&[0u8; 4][..], &marker[..], &[0u8; 4][..]].concat());
        assert!(!plain_png(&framed));
    }
}

#[test]
fn legacy_deletion_receipt_is_rejected_before_managed_bytes_move() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    fs::create_dir(&root).unwrap();
    let src = f.directory.path().join("owned-outside.png");
    let bytes = source(2304, 2048);
    fs::write(&src, &bytes).unwrap();
    let spec = spec(&src, f.collection);
    let m = f
        .repo
        .import_local_training_master(&root, &spec, None)
        .unwrap()
        .media;
    assert_eq!(fs::read(&src).unwrap(), bytes);
    // Ordinary copy mode requires a real original. A master cannot pass as one.
    assert!(f
        .repo
        .import_local_file_checked(&root, &spec, None)
        .is_err());
    let mut legacy = serde_json::to_value(&m).unwrap();
    legacy.as_object_mut().unwrap().remove("training_master");
    let lease = serde_json::json!({"StagedV2":[legacy,"0".repeat(32)]}).to_string();
    assert!(f
        .repo
        .connection
        .execute(
            "INSERT INTO deletion_journal VALUES(?1,?2)",
            rusqlite::params![m.id, lease]
        )
        .is_err());
    assert!(f
        .repo
        .connection
        .execute("DELETE FROM media WHERE id=?1", [m.id])
        .is_err());
    assert!(m.path.is_file());
    f.repo
        .delete_media(&[m.id].into(), None, "delete this synthetic gallery master")
        .unwrap();
    assert!(!m.path.exists());
    assert_eq!(fs::read(src).unwrap(), bytes);
}
