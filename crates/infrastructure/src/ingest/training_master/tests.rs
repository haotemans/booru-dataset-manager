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
    assert_eq!(plain_jpeg(&encoded), Some([64, 48]));
    for marker in [0xe1, 0xe2, 0xfe] {
        let mut framed = encoded.clone();
        framed.splice(2..2, [0xff, marker, 0, 4, 0, 0]);
        assert!(plain_jpeg(&framed).is_none());
    }
    assert!(plain_jpeg(&[encoded.as_slice(), encoded.as_slice()].concat()).is_none());
    let png = source(4, 3);
    assert_eq!(plain_png(&png), Some([4, 3]));
    let mut alpha = png.clone();
    alpha[25] = 6;
    assert!(plain_png(&alpha).is_none());
    for marker in [b"iCCP", b"eXIf", b"acTL", b"tRNS", b"tEXt"] {
        let mut framed = png.clone();
        framed.splice(33..33, [&[0u8; 4][..], &marker[..], &[0u8; 4][..]].concat());
        assert!(plain_png(&framed).is_none());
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

// Real, nonconstant pixels without owning a large source raster on the test
// side. Gradients and distinct quadrants expose swapped/cropped axes.
struct Chart(u32, u32);
impl image::GenericImageView for Chart {
    type Pixel = image::Rgb<u8>;
    fn dimensions(&self) -> (u32, u32) {
        (self.0, self.1)
    }
    fn get_pixel(&self, x: u32, y: u32) -> Self::Pixel {
        let tint = ((x + 3 * y) % 23) as u8;
        image::Rgb([
            if x < self.0 / 2 {
                32 + tint
            } else {
                188 + tint
            },
            if y < self.1 / 2 {
                45 + tint
            } else {
                156 + tint
            },
            85 + tint,
        ])
    }
}

fn write_chart(path: &Path, chart: &Chart, jpeg: bool) {
    if jpeg {
        let output = std::io::BufWriter::new(fs::File::create(path).unwrap());
        JpegEncoder::new_with_quality(output, 98)
            .encode_image(chart)
            .unwrap();
    } else {
        // Keep Chart pixels and all dimensions identical. The rectangles
        // use ordinary fast PNG with the standard Sub predictor (~37 MB),
        // while the larger square uses LZ77 (~2 MB) to stay under 64 MiB.
        // Avoid relying on the small, codec-dependent savings margin of an
        // already compact Level(1) unfiltered source for these rectangles.
        if chart.0 == chart.1 {
            write_png_chart(path, chart, png::DeflateCompression::Level(1));
        } else {
            write_png_chart_filtered(
                path,
                chart,
                png::DeflateCompression::FdeflateUltraFast,
                png::Filter::Sub,
            );
        }
    }
}

fn write_png_chart(path: &Path, chart: &Chart, compression: png::DeflateCompression) {
    write_png_chart_filtered(path, chart, compression, png::Filter::NoFilter);
}

fn write_png_chart_filtered(
    path: &Path,
    chart: &Chart,
    compression: png::DeflateCompression,
    filter: png::Filter,
) {
    use image::GenericImageView;
    use std::io::Write;
    let output = std::io::BufWriter::new(fs::File::create(path).unwrap());
    let mut encoder = png::Encoder::new(output, chart.0, chart.1);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_deflate_compression(compression);
    encoder.set_filter(filter);
    let mut writer = encoder.write_header().unwrap();
    let mut pixels = writer.stream_writer().unwrap();
    let mut row = Vec::with_capacity(chart.0 as usize * 3);
    for y in 0..chart.1 {
        row.clear();
        for x in 0..chart.0 {
            row.extend_from_slice(&chart.get_pixel(x, y).0);
        }
        pixels.write_all(&row).unwrap();
    }
    pixels.finish().unwrap();
    writer.finish().unwrap();
}

fn file_sha(path: &Path) -> (String, u64) {
    let mut hash = Sha256::new();
    let count = std::io::copy(&mut fs::File::open(path).unwrap(), &mut hash).unwrap();
    (format!("{:x}", hash.finalize()), count)
}

#[test]
fn large_png_and_jpeg_masters_preserve_geometry_pixels_and_source_bytes() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    fs::create_dir(&root).unwrap();
    for (w, h) in [(10_000, 3_000), (3_000, 10_000), (8_192, 8_192)] {
        for ext in ["jpg", "png"] {
            let src = f.directory.path().join(format!("chart-{w}x{h}.{ext}"));
            write_chart(&src, &Chart(w, h), ext == "jpg");
            let (sha, len) = file_sha(&src);
            assert!(
                (1..=(64 << 20)).contains(&len),
                "{w}×{h} {ext} fixture encoded to {len} bytes, outside the production input bound"
            );
            assert_eq!(image::image_dimensions(&src).unwrap(), (w, h));
            let dry = f
                .repo
                .preview_local_training_masters(&root, std::slice::from_ref(&src), 768)
                .unwrap();
            assert_eq!(dry.new_count, 1, "{w}×{h} {ext}: {:?}", dry.items);
            assert_eq!(dry.items[0].dimensions, Some([w, h]));
            assert_eq!(dry.items[0].source_sha256.as_deref(), Some(sha.as_str()));
            assert!(f
                .repo
                .list_media()
                .unwrap()
                .iter()
                .all(|m| m.source_sha256 != sha));
            let mut args = spec(&src, f.collection);
            args.minimum_short_side = 768;
            let media = f
                .repo
                .import_local_training_master(&root, &args, dry.items[0].source_sha256.as_deref())
                .unwrap_or_else(|e| panic!("{w}×{h} {ext}, {len} source bytes: {e:?}"))
                .media;
            let receipt = media.training_master.as_ref().unwrap();
            let out = master_downscale_projection([w, h]).unwrap();
            assert_eq!(media.dimensions(), (out[0], out[1]));
            assert_eq!(receipt.source_dimensions, [w, h]);
            assert_eq!(receipt.master_dimensions, out);
            assert_eq!(receipt.source_sha256, sha);
            assert_eq!(receipt.source_bytes, len);
            assert_eq!(receipt.retention, MasterRetention::LocalSourceUntouched);
            assert_eq!(media.path.extension().unwrap(), "jpg");
            assert_eq!(file_sha(&src), (sha.clone(), len));
            assert_eq!(
                file_sha(&media.path),
                (receipt.master_sha256.clone(), receipt.master_bytes)
            );
            assert!(receipt.master_bytes < len);
            assert!(receipt.valid_for(&media));
            assert!(!media
                .path
                .with_file_name(format!("downloaded-original.{ext}"))
                .exists());
            let rgb = image::open(&media.path).unwrap().into_rgb8();
            for (x, y, bright_r, bright_g) in [
                (out[0] / 4, out[1] / 4, false, false),
                (out[0] * 3 / 4, out[1] / 4, true, false),
                (out[0] / 4, out[1] * 3 / 4, false, true),
                (out[0] * 3 / 4, out[1] * 3 / 4, true, true),
            ] {
                let [r, g, b] = rgb.get_pixel(x, y).0;
                assert!(
                    (r > 120) == bright_r && (g > 120) == bright_g && (65..125).contains(&b),
                    "{w}×{h} {ext}, ({x}, {y}): {r},{g},{b}"
                );
            }
            eprintln!(
                "master {ext} {w}x{h} {len} bytes -> {}x{} {} bytes; source retained",
                out[0], out[1], receipt.master_bytes
            );
        }
    }
    assert_eq!(f.repo.list_media().unwrap().len(), 6);
}

#[test]
fn real_large_png_above_encoded_input_cap_is_not_imported() {
    let f = fixture();
    let root = f.directory.path().join("library");
    fs::create_dir(&root).unwrap();
    let src = f.directory.path().join("same-raster-over-cap.png");
    write_png_chart(
        &src,
        &Chart(10_000, 3_000),
        png::DeflateCompression::FdeflateUltraFast,
    );
    let size = fs::metadata(&src).unwrap().len();
    assert_eq!(image::image_dimensions(&src).unwrap(), (10_000, 3_000));
    assert!(size > 64 << 20, "negative fixture encoded to {size} bytes");
    eprintln!("unchanged 10000x3000 PNG raster encoded above cap: {size} bytes");
    let preview = f
        .repo
        .preview_local_training_masters(&root, std::slice::from_ref(&src), 768)
        .unwrap();
    assert_eq!(preview.blocked_count, 1);
    assert_eq!(
        preview.items[0].status,
        crate::ingest::LocalDisposition::InvalidImage
    );
    assert!(preview.items[0].source_sha256.is_none());
    assert_eq!(fs::metadata(&src).unwrap().len(), size);
    assert!(!root.join("originals").exists());
    assert!(f.repo.list_media().unwrap().is_empty());
}

#[test]
fn compact_large_png_with_no_master_savings_stays_available_for_ordinary_import() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    fs::create_dir(&root).unwrap();
    let src = f.directory.path().join("same-raster-compact.png");
    // Keep the exact nonconstant raster from the 10000×3000 matrix. A
    // compact valid source can be much smaller than a Q92 JPEG of it.
    write_png_chart(
        &src,
        &Chart(10_000, 3_000),
        png::DeflateCompression::Level(6),
    );
    let (sha, len) = file_sha(&src);
    assert!((1..=(64 << 20)).contains(&len));
    let preview = f
        .repo
        .preview_local_training_masters(&root, std::slice::from_ref(&src), 768)
        .unwrap();
    assert_eq!(preview.new_count, 1);
    assert_eq!(preview.items[0].dimensions, Some([10_000, 3_000]));
    assert_eq!(
        preview.items[0].source_sha256.as_deref(),
        Some(sha.as_str())
    );
    let mut args = spec(&src, f.collection);
    args.minimum_short_side = 768;
    let failure = f
        .repo
        .import_local_training_master(&root, &args, Some(&sha));
    assert!(
        matches!(
            failure,
            Err(IngestError::Feedback {
                code: "training_master_no_savings",
                ..
            })
        ),
        "expected no-savings refusal for compact {len}-byte PNG"
    );
    assert!(f.repo.list_media().unwrap().is_empty());
    assert!(fs::read_dir(root.join("originals"))
        .unwrap()
        .next()
        .is_none());
    assert_eq!(file_sha(&src), (sha.clone(), len));
    let ordinary = f
        .repo
        .import_local_file_checked(&root, &args, Some(&sha))
        .unwrap();
    assert!(ordinary.imported);
    assert_eq!(ordinary.media.dimensions(), (10_000, 3_000));
    assert!(ordinary.media.training_master.is_none());
    assert_eq!(file_sha(&ordinary.media.path), (sha.clone(), len));
    assert_eq!(file_sha(&src), (sha, len));
}

#[test]
fn invalid_png_idat_and_out_of_budget_master_cannot_publish_or_touch_source() {
    let mut f = fixture();
    let root = f.directory.path().join("library");
    fs::create_dir(&root).unwrap();
    let png = f.directory.path().join("damaged.png");
    write_chart(&png, &Chart(2500, 2000), false);
    let mut data = fs::read(&png).unwrap();
    // Keep the PNG chunk header valid, but corrupt the first IDAT CRC; a
    // structure-only preflight would accept this file.
    let len = u32::from_be_bytes(data[33..37].try_into().unwrap()) as usize;
    assert_eq!(&data[37..41], b"IDAT");
    data[41 + len] ^= 0x80;
    assert!(plain_png(&data).is_some());
    fs::write(&png, &data).unwrap();
    let (sha, count) = file_sha(&png);
    let plan = f
        .repo
        .preview_local_training_masters(&root, std::slice::from_ref(&png), 1)
        .unwrap();
    assert_eq!(plan.blocked_count, 1);
    assert!(f
        .repo
        .import_local_training_master(&root, &spec(&png, f.collection), Some(&sha))
        .is_err());
    assert!(f.repo.list_media().unwrap().is_empty());
    assert_eq!(file_sha(&png), (sha, count));

    // No huge test raster required to prove rejection before codec allocation.
    let mut input = source(2, 2);
    input[16..20].copy_from_slice(&8193u32.to_be_bytes());
    input[20..24].copy_from_slice(&8193u32.to_be_bytes());
    assert!(matches!(
        render(&input, [8193, 8193], 1, ImageFormat::Png),
        Err(IngestError::Feedback {
            code: "training_master_unsupported",
            ..
        })
    ));
}
