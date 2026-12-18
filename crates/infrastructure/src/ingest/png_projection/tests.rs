use super::*;
use image::GenericImageView;
use std::fs;

fn fixture(w: u32, h: u32, color: ColorType, mut pixel: impl FnMut(u32) -> [u8; 4]) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut enc = png::Encoder::new(&mut buf, w, h);
    enc.set_color(color);
    enc.set_depth(BitDepth::Eight);
    let row: Vec<_> = (0..w)
        .flat_map(|x| pixel(x)[..color.samples()].to_vec())
        .collect();
    let mut writer = enc.write_header().unwrap();
    let mut stream = writer.stream_writer().unwrap();
    for _ in 0..h {
        stream.write_all(&row).unwrap();
    }
    stream.finish().unwrap();
    writer.finish().unwrap();
    buf
}

#[test]
fn full_wide_rgb_and_tall_rgba_preserve_files_and_verified_hashes() {
    for (dims, want, color) in [
        ([10_000, 3_000], [3739, 1121], ColorType::Rgb),
        ([3_000, 10_000], [1121, 3739], ColorType::Rgba),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("原图.png");
        let bytes = fixture(dims[0], dims[1], color, |x| {
            if x % 2 == 0 {
                [225, 11, 92, 0]
            } else {
                [40, 122, 198, 255]
            }
        });
        let source_hash = format!("{:x}", Sha256::digest(&bytes));
        fs::write(&path, &bytes).unwrap();
        let started = std::time::Instant::now();
        let result = with_png_projection(File::open(&path).unwrap(), |file, item| {
            let mut raw = Vec::new();
            file.read_to_end(&mut raw)?;
            assert_eq!(format!("{:x}", Sha256::digest(&raw)), item.sha256);
            assert_eq!(raw.len() as u64, item.bytes);
            let img = image::load_from_memory_with_format(&raw, image::ImageFormat::Png).unwrap();
            assert_eq!(img.dimensions(), (want[0], want[1]));
            assert_eq!(
                format!("{:x}", Sha256::digest(img.as_bytes())),
                item.pixel_sha256
            );
            if color == ColorType::Rgba {
                for pos in [0, 10, want[0] / 2, want[0] - 1] {
                    let p = img.get_pixel(pos, want[1] / 2).0;
                    assert_eq!(p[..3], [40, 122, 198]);
                    assert!(p[3] > 0 && p[3] < 255);
                }
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(result.source.sha256, source_hash);
        assert_eq!(result.source.dimensions, dims);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
        assert_eq!(fs::read(path).unwrap(), bytes);
        eprintln!(
            "elapsed_ms={} projection={result:?}",
            started.elapsed().as_millis()
        );
    }
}

#[test]
fn fractional_noninteger_box_coverage_uses_premultiplied_samples() {
    let src = fixture(3, 1, ColorType::Rgba, |x| {
        [[209, 51, 75, 0], [0, 0, 255, 255], [0, 255, 0, 255]][x as usize]
    });
    let mut projected = Vec::new();
    project(&src, [3, 1], [2, 1], ColorType::Rgba, &mut projected).unwrap();
    let image = image::load_from_memory(&projected).unwrap().to_rgba8();
    assert_eq!(image.get_pixel(0, 0).0, [0, 0, 255, 85]);
    assert_eq!(image.get_pixel(1, 0).0, [0, 170, 85, 255]);
}

#[test]
fn small_valid_source_kept_byte_for_byte_and_does_not_call_consumer() {
    let source = fixture(77, 35, ColorType::Rgba, |_| [123, 45, 67, 0]);
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&source).unwrap();
    let result = with_png_projection(file, |_, _| panic!("must not re-encode small PNG")).unwrap();
    assert_eq!(
        result.source.sha256,
        format!("{:x}", Sha256::digest(&source))
    );
    assert!(result.candidate.is_none());
}

#[test]
fn exclusions_corruption_and_trailing_bytes_never_publish_a_preview() {
    let src = fixture(11, 4, ColorType::Rgb, |_| [1, 2, 3, 255]);
    for sample in [b"icc profile".as_slice(), b"orientation", b"animation"] {
        let kind = if sample == b"icc profile" {
            b"iCCP"
        } else if sample == b"orientation" {
            b"eXIf"
        } else {
            b"acTL"
        };
        let mut data = src.clone();
        let index = if kind == b"acTL" { 33 } else { data.len() - 12 };
        let mut chunk = ((sample.len()) as u32).to_be_bytes().to_vec();
        chunk.extend_from_slice(kind);
        chunk.extend_from_slice(sample);
        chunk.extend_from_slice(&[0; 4]);
        data.splice(index..index, chunk);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&data).unwrap();
        assert!(matches!(
            with_png_projection(file, |_, _| panic!()),
            Err(PreviewError::Unsupported(_))
        ));
    }
    let mut broken_crc = src.clone();
    let idat = broken_crc.windows(4).position(|p| p == b"IDAT").unwrap();
    let len = u32::from_be_bytes(broken_crc[idat - 4..idat].try_into().unwrap()) as usize;
    broken_crc[idat + 4 + len] ^= 0x40;
    let mut junk = src.clone();
    junk.extend_from_slice(b"trailing");
    let mut too_big = src.clone();
    too_big[16..20].copy_from_slice(&40_001u32.to_be_bytes());
    for bytes in [&src[..src.len() - 2], &broken_crc, &junk, &too_big] {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        assert!(with_png_projection(file, |_, _| panic!()).is_err());
    }
}
