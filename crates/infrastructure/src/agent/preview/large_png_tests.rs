use crate::agent::tests::{fixture, ok, service};
use crate::editing::hash;
use crate::ingest::large_png::{full, render};
use image::GenericImageView;
use image::{Rgba, RgbaImage};
use serde_json::json;
use std::io::Cursor;
use std::{fs, io::Write, path::Path, time::Instant};

fn synthetic(path: &Path, w: u32, h: u32) {
    let mut encoder = png::Encoder::new(fs::File::create(path).unwrap(), w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::Filter::Sub);
    let mut output = encoder
        .write_header()
        .unwrap()
        .into_stream_writer()
        .unwrap();
    let upper = [253, 55, 23, 255].repeat(w as usize);
    let lower = [31, 80, 249, 255].repeat(w as usize);
    for row in 0..h {
        output
            .write_all(if row < h / 2 { &upper } else { &lower })
            .unwrap();
    }
    output.finish().unwrap();
}

#[test]
fn source_pixels_survive_checked_import_view_tiles_and_reuse() {
    let (f, _, _) = fixture();
    let s = service(&f, true);
    let path = f.directory.path().join("long.png");
    synthetic(&path, 128, 20_000);
    let sha = hash(&path).unwrap();
    let mut args = json!({"paths":[path],"collection_id":f.collection,"minimum_short_side":64,"reason":"Synthetic import","model":"test","dry_run":true});
    let planned = ok(&s, "import_local", args.clone());
    assert_eq!(planned["can_import"], true);
    args["dry_run"] = json!(false);
    args["expected_plan_sha256"] = planned["plan_sha256"].clone();
    let imported = ok(&s, "import_local", args);
    let id = imported["items"][0]["id"].as_i64().unwrap();
    let m = f.repo.media_by_id(id).unwrap().unwrap();
    assert_eq!(m.dimensions(), (128, 20_000));
    assert_eq!(hash(&m.path).unwrap(), sha);
    assert_eq!(image::image_dimensions(m.thumbnail).unwrap(), (2, 384));
    let whole = s.execute("view", json!({"media_id":id}));
    assert_eq!(whole.metadata["display_dimensions"], json!([7, 1024]));
    assert_eq!(
        whole.metadata["native_view_dimensions"],
        json!([128, 20_000])
    );
    assert_eq!(whole.metadata["view_transform"]["decoder"], "png_rows");
    let data = image::load_from_memory(&whole.image.unwrap().bytes).unwrap();
    assert_eq!(data.get_pixel(0, 0), Rgba([253, 55, 23, 255]));
    assert_eq!(data.get_pixel(6, 1023), Rgba([31, 80, 249, 255]));
    let args = json!({"media_id":id,"bbox_1000_xyxy":[250,495,750,505]});
    let tile = s.execute("view", args.clone());
    assert_eq!(
        tile.metadata["view_transform"]["native_selection"],
        json!({"x":32,"y":9900,"width":64,"height":200})
    );
    let pixels = image::load_from_memory(&tile.image.unwrap().bytes).unwrap();
    assert_eq!(pixels.dimensions(), (64, 200));
    assert_eq!(pixels.get_pixel(63, 99), Rgba([253, 55, 23, 255]));
    assert_eq!(pixels.get_pixel(63, 100), Rgba([31, 80, 249, 255]));
    let second = ok(&s, "view", args);
    assert_eq!(second["display_preview"]["cache_hit"], true);
    assert_eq!(second["view_transform"], tile.metadata["view_transform"]);
    assert_eq!(hash(&m.path).unwrap(), sha);
}

#[test]
fn invalid_source_or_unsupported_normalization_never_publishes_a_thumbnail_as_original() {
    let (f, _, _) = fixture();
    let s = service(&f, true);
    let path = f.directory.path().join("alpha.png");
    let mut alpha = RgbaImage::from_pixel(16_385, 8, Rgba([255, 0, 0, 255]));
    alpha.put_pixel(16_384, 7, Rgba([0, 255, 0, 1]));
    alpha.save(&path).unwrap();
    let mut args = json!({"paths":[path],"collection_id":f.collection,"minimum_short_side":1,"reason":"Synthetic import","model":"test","dry_run":true});
    assert_eq!(ok(&s, "import_local", args.clone())["can_import"], false);
    args["flatten_transparency"] = json!(false);
    assert_eq!(ok(&s, "import_local", args.clone())["can_import"], true);
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, &bytes[..bytes.len() - 12]).unwrap();
    assert_eq!(ok(&s, "import_local", args.clone())["can_import"], false);
    args["dry_run"] = json!(false);
    assert!(s.execute("import_local", args).is_error);
    let dimensions = (32_768, 32_768);
    assert!(render(
        Cursor::new(bytes),
        dimensions,
        full(dimensions),
        1024,
        false
    )
    .is_err());
}

#[test]
#[ignore = "explicit 303 MP synthetic streaming benchmark; run with --ignored --nocapture"]
fn extreme_portrait_10000_by_30300() {
    let (f, _, _) = fixture();
    let s = service(&f, true);
    let path = f.directory.path().join("extreme.png");
    synthetic(&path, 10_000, 30_300);
    eprintln!(
        "benchmark PNG encoded {} bytes",
        fs::metadata(&path).unwrap().len()
    );
    assert!(fs::metadata(&path).unwrap().len() <= 64 * 1024 * 1024);
    let source = hash(&path).unwrap();
    let start = Instant::now();
    let imported = ok(
        &s,
        "import_local",
        json!({"paths":[path],"collection_id":f.collection,"model":"test","reason":"303 MP synthetic benchmark"}),
    );
    let id = imported["items"][0]["id"].as_i64().unwrap();
    let m = f.repo.media_by_id(id).unwrap().unwrap();
    assert_eq!(hash(&m.path).unwrap(), source);
    eprintln!(
        "import {:?}, encoded {} bytes",
        start.elapsed(),
        fs::metadata(&path).unwrap().len()
    );
    for (edge, width) in [(1024, 338), (2048, 676)] {
        let start = Instant::now();
        let view = s.execute(
            "view",
            json!({"media_id":id,"preview":{"max_edge":edge,"format":"jpeg"}}),
        );
        assert!(!view.is_error, "{}", view.metadata);
        assert_eq!(
            view.metadata["view_transform"]["full_decode_bytes"],
            1_212_000_000u64
        );
        let bytes = view.image.unwrap().bytes;
        let display = image::load_from_memory(&bytes).unwrap();
        assert_eq!(display.dimensions(), (width, edge));
        assert!(display.get_pixel(10, 0)[0] > 240 && display.get_pixel(10, edge - 1)[2] > 240);
        eprintln!(
            "{}x{} {:?}, JPEG {} bytes",
            width,
            edge,
            start.elapsed(),
            bytes.len()
        );
    }
    assert_eq!(hash(&m.path).unwrap(), source);
}
