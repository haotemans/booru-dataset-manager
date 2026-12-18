use super::*;
use image::GenericImageView;
use std::{fs, path::Path};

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
        let result = with_png_projection(
            File::open(&path).unwrap(),
            &ProjectionStaging::open(temp.path()).unwrap(),
            |file, item| {
                let mut raw = Vec::new();
                file.read_to_end(&mut raw)?;
                assert_eq!(format!("{:x}", Sha256::digest(&raw)), item.sha256);
                assert_eq!(raw.len() as u64, item.bytes);
                let img =
                    image::load_from_memory_with_format(&raw, image::ImageFormat::Png).unwrap();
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
            },
        )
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
    let temp = tempfile::tempdir().unwrap();
    let source = fixture(77, 35, ColorType::Rgba, |_| [123, 45, 67, 0]);
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&source).unwrap();
    let result = with_png_projection(
        file,
        &ProjectionStaging::open(temp.path()).unwrap(),
        |_, _| panic!("must not re-encode small PNG"),
    )
    .unwrap();
    assert_eq!(
        result.source.sha256,
        format!("{:x}", Sha256::digest(&source))
    );
    assert!(result.candidate.is_none());
}

#[test]
fn exclusions_corruption_and_trailing_bytes_never_publish_a_preview() {
    let temp = tempfile::tempdir().unwrap();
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
            with_png_projection(
                file,
                &ProjectionStaging::open(temp.path()).unwrap(),
                |_, _| panic!()
            ),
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
        assert!(with_png_projection(
            file,
            &ProjectionStaging::open(temp.path()).unwrap(),
            |_, _| panic!()
        )
        .is_err());
    }
}

#[test]
fn capped_writer_does_not_write_one_byte_past_the_claim() {
    let mut bytes = Vec::new();
    let mut bounded = CappedWriter::new(&mut bytes, 4);
    bounded.write_all(&[1, 2]).unwrap();
    assert_eq!(
        bounded.write(&[3, 4, 5]).unwrap_err().kind(),
        io::ErrorKind::StorageFull
    );
    bounded.write_all(&[3, 4]).unwrap();
    assert_eq!(
        bounded.write(&[5]).unwrap_err().kind(),
        io::ErrorKind::StorageFull
    );
    assert_eq!(bytes, [1, 2, 3, 4]);
}

#[test]
fn overlapping_callbacks_keep_separate_volume_claims_until_close_even_on_error() {
    use crate::volume_budget::{reserve_for_test, RECOVERY_FLOOR};
    use std::{sync::mpsc, thread, time::Duration};

    let temp = tempfile::tempdir().unwrap();
    let stage = temp.path().join("stage");
    fs::create_dir(&stage).unwrap();
    let staging = ProjectionStaging::open(&stage).unwrap();
    let registry = temp.path().join("test-ledger");
    let source = temp.path().join("source.png");
    let bytes = fixture(2049, 2048, ColorType::Rgb, |_| [1, 2, 3, 255]);
    fs::write(&source, &bytes).unwrap();
    let catalog = temp.path().join("catalog.sqlite3");
    drop(crate::catalog::SqliteCatalog::open(&catalog).unwrap());
    let catalog_before = fs::read(&catalog).unwrap();
    let target = master_downscale_projection([2049, 2048]).unwrap();
    let (_, peak) = reservation(target, ColorType::Rgb);
    // Real locks/claims and SQLite transactions, two independent OS threads,
    // with a synthetic free-space observation. We never fill a physical disk.
    let admit = |staging: &ProjectionStaging, n: u64| {
        assert_eq!(n, peak);
        reserve_for_test(&registry, staging.path(), n, RECOVERY_FLOOR + 2 * peak)
    };
    let read = || File::open(&source).unwrap();
    let timeout = Duration::from_secs(120);
    thread::scope(|scope| {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release1, rx1) = mpsc::channel();
        let (release2, rx2) = mpsc::channel();
        let first = scope.spawn({
            let ready_tx = ready_tx.clone();
            let staging = &staging;
            move || {
                with_admission(read(), staging, admit, |r, _| {
                    let mut signature = [0u8; 8];
                    r.read_exact(&mut signature)?;
                    assert_eq!(&signature, b"\x89PNG\r\n\x1a\n");
                    ready_tx.send(1).unwrap();
                    rx1.recv_timeout(timeout).unwrap();
                    Err(io::ErrorKind::Interrupted.into())
                })
            }
        });
        assert_eq!(ready_rx.recv_timeout(timeout).unwrap(), 1);
        let second = scope.spawn({
            let staging = &staging;
            move || {
                with_admission(read(), staging, admit, |_, _| {
                    ready_tx.send(2).unwrap();
                    rx2.recv_timeout(timeout).unwrap();
                    Ok(())
                })
            }
        });
        assert_eq!(ready_rx.recv_timeout(timeout).unwrap(), 2);
        // This call must get the CPU permit while *both* callbacks still hold their outputs.
        let denied = with_admission(read(), &staging, admit, |_, _| {
            panic!("denied output exposed")
        });
        assert!(matches!(denied, Err(PreviewError::Io(e)) if e.kind()==io::ErrorKind::StorageFull));
        release1.send(()).unwrap();
        assert!(
            matches!(first.join().unwrap(), Err(PreviewError::Io(e)) if e.kind()==io::ErrorKind::Interrupted)
        );
        // One slot was returned on early callback error, the second is still busy.
        let replacement = admit(&staging, peak).unwrap();
        assert_eq!(
            admit(&staging, peak).unwrap_err().kind(),
            io::ErrorKind::StorageFull
        );
        drop(replacement);
        release2.send(()).unwrap();
        assert!(second.join().unwrap().unwrap().candidate.is_some());
    });
    // Both claims reusable without polling or TTL after the callbacks exited.
    let one = admit(&staging, peak).unwrap();
    let two = admit(&staging, peak).unwrap();
    drop((one, two));
    assert_eq!(fs::read_dir(&stage).unwrap().count(), 0);
    assert_eq!(fs::read(source).unwrap(), bytes);
    assert_eq!(fs::read(catalog).unwrap(), catalog_before);
}

#[test]
fn denied_admission_creates_no_output_or_catalog_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let stage = tmp.path().join("stage");
    fs::create_dir(&stage).unwrap();
    let approved = ProjectionStaging::open(&stage).unwrap();
    let source = tmp.path().join("image.png");
    let bytes = fixture(2049, 2048, ColorType::Rgb, |_| [1, 2, 3, 255]);
    fs::write(&source, &bytes).unwrap();
    let catalog = tmp.path().join("catalog.sqlite3");
    drop(crate::catalog::SqliteCatalog::open(&catalog).unwrap());
    let before = fs::read(&catalog).unwrap();
    let result = with_admission(
        File::open(&source).unwrap(),
        &approved,
        |staging, peak| {
            crate::volume_budget::reserve_for_test(
                &tmp.path().join("registry"),
                staging.path(),
                peak,
                crate::volume_budget::RECOVERY_FLOOR + peak - 1,
            )
        },
        |_, _| panic!("consumer must not run"),
    );
    assert!(matches!(result, Err(PreviewError::Io(e)) if e.kind()==io::ErrorKind::StorageFull));
    assert_eq!(fs::read_dir(stage).unwrap().count(), 0);
    assert_eq!(fs::read(source).unwrap(), bytes);
    assert_eq!(fs::read(catalog).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn replaced_directory_and_symlink_are_refused_without_writing_the_new_target() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("selected");
    fs::create_dir(&dir).unwrap();
    let stage = ProjectionStaging::open(&dir).unwrap();
    fs::rename(&dir, tmp.path().join("moved")).unwrap();
    fs::create_dir(&dir).unwrap();
    let lease = crate::volume_budget::reserve_existing(&dir, 65536).unwrap();
    assert!(stage.create(&lease).is_err());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    let alias = tmp.path().join("alias");
    std::os::unix::fs::symlink(&dir, &alias).unwrap();
    assert!(ProjectionStaging::open(&alias).is_err());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires two explicitly selected writable mounts with distinct device IDs"]
fn real_separate_linux_mounts_stage_on_selected_device_without_source_cleanup() {
    use std::os::unix::fs::MetadataExt;
    let src =
        tempfile::tempdir_in(std::env::var_os("BDM_TEST_PNG_SOURCE_VOLUME").unwrap()).unwrap();
    let dst = tempfile::tempdir_in(std::env::var_os("BDM_TEST_PNG_STAGE_VOLUME").unwrap()).unwrap();
    let device = |p: &Path| fs::metadata(p).unwrap().dev();
    assert_ne!(device(src.path()), device(dst.path()));
    let stage = ProjectionStaging::open(dst.path()).unwrap();
    let lease = stage.reserve(1 << 20).unwrap();
    let candidate = stage.create(&lease).unwrap();
    assert_eq!(candidate.metadata().unwrap().dev(), device(dst.path()));
    assert_eq!(candidate.metadata().unwrap().nlink(), 0);
    drop(candidate);
    drop(lease);
    let path = src.path().join("synthetic.png");
    let bytes = fixture(2049, 2048, ColorType::Rgb, |_| [10, 20, 30, 255]);
    fs::write(&path, &bytes).unwrap();
    let p = with_png_projection(File::open(&path).unwrap(), &stage, |r, info| {
        assert_eq!(io::copy(r, &mut io::sink())?, info.bytes);
        Ok(())
    })
    .unwrap();
    assert!(p.candidate.is_some());
    assert_eq!(p.source.sha256, format!("{:x}", Sha256::digest(&bytes)));
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(fs::read_dir(src.path()).unwrap().count(), 1);
    assert_eq!(fs::read_dir(dst.path()).unwrap().count(), 0);
    eprintln!(
        "source_st_dev={} candidate_st_dev={}",
        device(src.path()),
        device(dst.path())
    );
}
