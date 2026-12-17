use crate::{
    agent::tests::{fixture, ok, service},
    editing::{crop_preview, hash},
    ingest::{large_png::full, large_webp::render},
};
use bdm_domain::editing::CropRect;
use image::GenericImageView;
use serde_json::json;
use std::{fs, sync::atomic::AtomicBool, time::Instant};

#[test]
fn vp8_checked_rgb_output_and_exact_odd_tile() {
    // 32x32, red on left and blue on right, encoded at quality 95.
    let bytes = b"\x52\x49\x46\x46\x60\x00\x00\x00\x57\x45\x42\x50\x56\x50\x38\x20\
        \x54\x00\x00\x00\x70\x04\x00\x9d\x01\x2a\x20\x00\x20\x00\x3e\x15\
        \x08\x83\x41\x21\x06\xfd\x00\x04\x00\x51\x2c\x80\x0e\xe0\xbe\x01\
        \xf8\x01\xfa\x81\xfd\x03\x90\x0b\xb0\x1f\xaa\xa0\x37\x4c\x4f\x80\
        \x00\xfe\xfc\xae\x51\xff\xff\x9d\x6c\xd9\x81\x52\xef\xff\xff\xa1\
        \x06\x5c\x1e\xfa\x2b\x7b\xff\x92\x9f\xc5\x03\x58\x1d\x78\xc7\xcb\
        \xf8\xb3\xd9\xf5\xe6\x00\x00\x00";
    let dims = (32, 32);
    let whole = render(bytes, dims, full(dims), 32).unwrap();
    let scaled = render(bytes, dims, full(dims), 16).unwrap();
    assert_eq!(scaled.dimensions(), (16, 16));
    assert!(scaled.get_pixel(0, 0)[0] > 200 && scaled.get_pixel(15, 15)[2] > 200);
    for (x, y, width, height) in [(9, 3, 11, 19), (13, 19, 19, 13), (31, 31, 1, 1)] {
        let rect = CropRect {
            x,
            y,
            width,
            height,
        };
        let tile = render(bytes, dims, rect, 32).unwrap();
        assert_eq!(
            tile.to_rgb8(),
            whole.crop_imm(x, y, width, height).to_rgb8()
        );
    }
    assert!(render(bytes, (31, 32), full((31, 32)), 16).is_err());
    assert!(render(&bytes[..94], dims, full(dims), 16).is_err());
    assert!(render(bytes, dims, full((33, 32)), 16).is_err());
    assert!(bdm_webp_preview::decode(bytes, dims, [1, 0, 10, 10], (10, 10)).is_none());
    assert!(bdm_webp_preview::decode(bytes, dims, [0, 0, 32, 32], (33, 32)).is_none());
    assert!(bdm_webp_preview::decode(bytes, dims, [u32::MAX - 1, 0, 32, 32], dims).is_none());
}

#[test]
#[ignore = "Set BDM_TEST_VP8 to the independent white/black 10001x9500 lossy fixture documented in INGEST_PIPELINE.md"]
fn oversized_vp8_import_view_quality_native_and_restore() {
    let (mut f, _, _) = fixture();
    let s = service(&f, true);
    let path = f.directory.path().join("large.webp");
    fs::copy(std::env::var_os("BDM_TEST_VP8").unwrap(), &path).unwrap();
    let digest = hash(&path).unwrap();
    let mut args = json!({"paths":[path],"collection_id":f.collection,"model":"test","reason":"VP8 synthetic","dry_run":true});
    let preflight = ok(&s, "import_local", args.clone());
    assert_eq!(preflight["can_import"], true);
    args["expected_plan_sha256"] = preflight["plan_sha256"].clone();
    args["dry_run"] = json!(false);
    let start = Instant::now();
    let loaded = ok(&s, "import_local", args);
    eprintln!("import {:?}", start.elapsed());
    let id = loaded["items"][0]["id"].as_i64().unwrap();
    let m = f.repo.media_by_id(id).unwrap().unwrap();
    assert_eq!(m.dimensions(), (10001, 9500));
    assert_eq!(hash(&m.path).unwrap(), digest);
    assert_eq!(image::image_dimensions(&m.thumbnail).unwrap(), (384, 365));
    for (edge, height) in [(1024, 973), (2048, 1945)] {
        let input = json!({"media_id":id,"preview":{"format":"jpeg","max_edge":edge}});
        for tier in ["render", "memory"] {
            let start = Instant::now();
            let view = s.execute("view", input.clone());
            eprintln!("view {edge} {tier} {:?}", start.elapsed());
            assert!(!view.is_error, "{}", view.metadata);
            assert_eq!(
                view.metadata["view_transform"]["decoder"],
                "webp_vp8_region"
            );
            assert_eq!(view.metadata["display_preview"]["cache_tier"], tier);
            let image = image::load_from_memory(&view.image.unwrap().bytes).unwrap();
            assert_eq!(image.dimensions(), (edge, height));
            assert!(image.get_pixel(50, 20)[0] > 210 && image.get_pixel(50, height - 2)[0] < 40);
        }
    }
    assert_eq!(
        ok(&s, "quality_scan", json!({"media_ids":[id]}))["passed_ids"],
        json!([id])
    );
    let stop = AtomicBool::new(false);
    assert!(crop_preview(&m, full(m.dimensions()), &stop).is_err());
    let rect = CropRect {
        x: 4321,
        y: 4371,
        width: 800,
        height: 800,
    };
    let preview = crop_preview(&m, rect, &stop).unwrap();
    let output = image::open(&preview.image).unwrap();
    assert_eq!(output.dimensions(), (800, 800));
    assert!(output.get_pixel(15, 378)[0] > 210 && output.get_pixel(15, 379)[0] < 40);
    let saved = f.repo.commit_repair(id, &preview).unwrap();
    assert_eq!(saved.dimensions(), (800, 800));
    assert_eq!(image::open(saved.path).unwrap().to_rgb8(), output.to_rgb8());
    let restored = f.repo.restore_downloaded_original(id).unwrap();
    assert_eq!(restored.dimensions(), m.dimensions());
    assert_eq!(hash(&restored.path).unwrap(), digest);
    assert_eq!(hash(&path).unwrap(), digest);
}
