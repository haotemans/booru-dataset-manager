use super::*;
use crate::{
    agent::{
        tests::{fixture, ok, service},
        AgentService,
    },
    editing::hash,
    ingest::{large_jpeg, large_png},
};
use std::{fs, path::Path, time::Instant};

// A generated view feeds the JPEG encoder a block at a time; no native
// 303MP RGB input buffer is allocated even by the benchmark generator.
struct TwoTone(u32, u32);
impl GenericImageView for TwoTone {
    type Pixel = image::Rgb<u8>;
    fn dimensions(&self) -> (u32, u32) {
        (self.0, self.1)
    }
    fn get_pixel(&self, _: u32, y: u32) -> Self::Pixel {
        image::Rgb(if y < self.1 / 2 {
            [240, 32, 20]
        } else {
            [36, 24, 221]
        })
    }
}

fn generate(path: &Path, w: u32, h: u32) {
    let file = std::io::BufWriter::new(fs::File::create(path).unwrap());
    image::codecs::jpeg::JpegEncoder::new_with_quality(file, 92)
        .encode_image(&TwoTone(w, h))
        .unwrap();
}

#[test]
fn sequential_jpeg_preserves_original_but_never_exports_a_reduced_native_crop() {
    let (f, _, _) = fixture();
    let s = service(&f, true);
    let path = f.directory.path().join("long.jpg");
    generate(&path, 96, 20_000);
    let digest = hash(&path).unwrap();
    let mut args = json!({"paths":[path],"collection_id":f.collection,"minimum_short_side":96,"model":"test","reason":"Synthetic sequential JPEG","dry_run":true});
    let planned = ok(&s, "import_local", args.clone());
    assert_eq!(planned["can_import"], true);
    args["dry_run"] = json!(false);
    args["expected_plan_sha256"] = planned["plan_sha256"].clone();
    let imported = ok(&s, "import_local", args);
    let id = imported["items"][0]["id"].as_i64().unwrap();
    let media = f.repo.media_by_id(id).unwrap().unwrap();
    assert_eq!(media.dimensions(), (96, 20_000));
    assert_eq!(image::image_dimensions(&media.thumbnail).unwrap(), (2, 384));
    assert_eq!(hash(&media.path).unwrap(), digest);
    let view = s.execute("view", json!({"media_id":id}));
    assert_eq!(
        view.metadata["view_transform"]["decoder"],
        "jpeg_scaled_idct"
    );
    let display = image::load_from_memory(&view.image.unwrap().bytes).unwrap();
    assert_eq!(display.dimensions(), (5, 1024));
    assert!(display.get_pixel(1, 0)[0] > 200 && display.get_pixel(1, 1023)[2] > 200);
    assert_eq!(
        ok(
            &s,
            "quality_scan",
            json!({"media_ids":[id],"minimum_short_side":96})
        )["passed_ids"],
        json!([id])
    );
    let tile = s.execute(
        "view",
        json!({"media_id":id,"bbox_1000_xyxy":[0,0,500,500]}),
    );
    assert_eq!(tile.metadata["code"], "preview_decode_limit");
    assert!(tile.image.is_none());
    let denied = crate::editing::crop_preview(
        &media,
        large_png::full(media.dimensions()),
        &std::sync::atomic::AtomicBool::new(false),
    );
    assert!(denied.is_err());
    assert_eq!(hash(&media.path).unwrap(), digest);
    let mut bytes = fs::read(path).unwrap();
    assert!(large_jpeg::render(&bytes, (95, 20_000), 768).is_err());
    assert!(large_jpeg::render(&bytes[..bytes.len() - 2], (96, 20_000), 768).is_err());
    let pos = bytes.windows(2).position(|s| s == [255, 192]).unwrap();
    bytes[pos + 1] = 194; // progressive SOF, must reject before reading coefficients
    assert!(large_jpeg::render(&bytes, (96, 20_000), 768).is_err());
}

fn solid_webp(size: u32) -> Vec<u8> {
    // Lossless VP8L. Each of the five trees contains only a single symbol;
    // no transforms, color cache, meta-codes or per-pixel bits are needed.
    let mut data = b"RIFF\x16\x00\x00\x00WEBPVP8L\x09\x00\x00\x00\x2f".to_vec();
    data.extend(((size - 1) | ((size - 1) << 14)).to_le_bytes());
    let symbols = (1u32 << 3) | (1 << 7) | (1 << 11) | (5 << 15) | (255 << 18) | (1 << 26);
    data.extend(symbols.to_le_bytes());
    data.push(0);
    data
}

#[test]
fn oversized_lossless_webp_is_denied_before_pixel_allocation_but_normal_webp_works() {
    let (f, settings, _) = fixture();
    let s = service(&f, true);
    let path = f.directory.path().join("solid.webp");
    let small = solid_webp(64);
    let valid = image::load_from_memory(&small).unwrap();
    assert_eq!(valid.dimensions(), (64, 64));
    assert_eq!(valid.get_pixel(63, 63), image::Rgba([0, 0, 0, 255]));
    fs::write(&path, &small).unwrap();
    let args = json!({"paths":[path],"collection_id":f.collection,"minimum_short_side":1,"model":"test","reason":"Local WebP limits"});
    let imported = ok(&s, "import_local", args.clone());
    let id = imported["items"][0]["id"].as_i64().unwrap();
    assert_eq!(
        ok(&s, "view", json!({"media_id":id}))["display_dimensions"],
        json!([64, 64])
    );
    let large = solid_webp(16_000);
    fs::write(&path, &large).unwrap();
    let dims = image::image_dimensions(&path).unwrap();
    assert_eq!(dims, (16_000, 16_000));
    assert!(s.execute("import_local", args).is_error);
    let result = prepare_view(
        &settings,
        "unsupported-webp",
        &PreviewOptions::default(),
        &path,
        &hash(&path).unwrap(),
        dims,
        large_png::full(dims),
    );
    assert!(
        matches!(result,Err(e) if crate::agent::contract::public_error(&e)["code"]=="preview_decode_limit")
    );
    assert_eq!(fs::read(path).unwrap(), large);
}

fn cache_client(root: &Path) -> AgentService {
    AgentService::open_with_resources(
        &root.join("catalog.sqlite3"),
        root,
        &root.join("library"),
        true,
        bdm_config::AgentResources::default()
            .with_preview_disk("16")
            .unwrap(),
    )
    .unwrap()
}

#[test]
#[ignore = "Explicit 303MP sequential JPEG, real import/view/cache test"]
fn extreme_sequential_jpeg_10000_by_30300() {
    let (f, _, _) = fixture();
    let root = f.directory.path();
    let s = cache_client(root);
    let path = root.join("extreme.jpg");
    generate(&path, 10_000, 30_300);
    let source = hash(&path).unwrap();
    let start = Instant::now();
    let imported = ok(
        &s,
        "import_local",
        json!({"paths":[path],"collection_id":f.collection,"model":"test","reason":"303MP synthetic JPEG"}),
    );
    let id = imported["items"][0]["id"].as_i64().unwrap();
    let media = f.repo.media_by_id(id).unwrap().unwrap();
    assert_eq!(hash(&media.path).unwrap(), source);
    eprintln!(
        "import {:?}, source {} bytes",
        start.elapsed(),
        fs::metadata(path).unwrap().len()
    );
    for (edge, width) in [(1024, 338), (2048, 676)] {
        let request = json!({"media_id":id,"preview":{"max_edge":edge,"format":"jpeg"}});
        let restarted = cache_client(root);
        for (client, tier) in [(&s, "render"), (&s, "memory"), (&restarted, "disk")] {
            let start = Instant::now();
            let view = client.execute("view", request.clone());
            let elapsed = start.elapsed();
            assert!(!view.is_error, "{}", view.metadata);
            assert_eq!(
                view.metadata["view_transform"]["full_decode_bytes"],
                909_000_000u64
            );
            assert_eq!(view.metadata["display_preview"]["cache_tier"], tier);
            let bytes = view.image.unwrap().bytes;
            let display = image::load_from_memory(&bytes).unwrap();
            assert_eq!(display.dimensions(), (width, edge));
            assert!(display.get_pixel(10, 0)[0] > 200 && display.get_pixel(10, edge - 1)[2] > 200);
            eprintln!(
                "{}x{} {} {:?}, JPEG {} bytes",
                width,
                edge,
                tier,
                elapsed,
                bytes.len()
            );
        }
    }
    assert_eq!(hash(&media.path).unwrap(), source);
}
