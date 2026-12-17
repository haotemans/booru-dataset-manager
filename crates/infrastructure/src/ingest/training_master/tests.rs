use super::*;
use crate::catalog::SqliteCatalog;
use crate::ingest::{LocalDisposition, LocalImportSpec};
use bdm_domain::sources::SourceProvider;
use bdm_ports::IngestRepository;
use md5::Md5;
use std::sync::atomic::AtomicBool;

fn image(width: u32, height: u32) -> Vec<u8> {
    let pixels = image::RgbImage::from_fn(width, height, |x, y| {
        let n = x.wrapping_mul(0xabb8ee4d).rotate_left(7) ^ y.wrapping_mul(0xa1d43d51);
        image::Rgb([n as u8, (n >> 8) as u8, (n >> 16) as u8])
    });
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(pixels)
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    bytes.into_inner()
}

fn fixture(width: u32, height: u32) -> crate::workflow_tests::Fixture {
    let mut f = crate::workflow_tests::fixture();
    f.provider.bytes = image(width, height);
    f.post.image_width = width;
    f.post.image_height = height;
    f.post.file_size = f.provider.bytes.len() as u64;
    f.post.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
    f
}

#[test]
fn dimensions_cover_wide_portrait_and_square_without_a_2048_edge_cap() {
    for (w, h) in [(10000, 3000), (3000, 10000), (6000, 4000), (4000, 4000)] {
        let [a, b] = size(w, h).unwrap();
        assert!(u64::from(a) * u64::from(b) <= PIXELS);
        assert!(a <= w && b <= h);
        assert!(
            (i64::from(a) * i64::from(h) - i64::from(b) * i64::from(w)).abs() < i64::from(w.max(h))
        );
    }
    assert!(size(10000, 3000).unwrap()[0] > 2048);
    assert!(size(3000, 10000).unwrap()[1] > 2048);
    assert_eq!(size(4000, 4000), Some([2048, 2048]));
    assert_eq!(size(2048, 2048), None);
    assert_eq!(size(1216, 832), None);
}

#[test]
fn archive_free_download_master_reuses_remote_only_and_can_restore_verified_download() {
    let mut f = fixture(2700, 1664);
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    assert!(f
        .repo
        .import_post_with_master(
            &f.post,
            &root,
            f.collection,
            1,
            false,
            &cancel,
            &f.provider,
            true
        )
        .unwrap());
    let m = f.repo.list_media().unwrap().remove(0);
    let observed = std::fs::metadata(&m.path).unwrap().len();
    let [a, b] = size(2700, 1664).unwrap();
    assert_eq!(m.dimensions(), (a, b));
    assert_eq!(image::image_dimensions(&m.path).unwrap(), (a, b));
    assert_eq!((m.post.image_width, m.post.image_height), (2700, 1664));
    assert_eq!(
        m.source_sha256,
        format!("{:x}", Sha256::digest(&f.provider.bytes))
    );
    assert_eq!(m.training_master.as_ref().unwrap().sha256, m.sha256);
    assert!(observed < m.post.file_size);
    assert!(!m.path.with_file_name("downloaded-original.png").exists());
    assert!(std::fs::read_dir(&root).unwrap().all(|d| !d
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".import-")));
    println!(
        "raw bytes={} master bytes={observed}, dimensions={a}x{b}",
        m.post.file_size
    );

    assert!(f.repo.has_source(&f.post, f.collection).unwrap());
    let mut mirror = f.post.clone();
    mirror.provider = SourceProvider::Gelbooru;
    mirror.id += 100;
    assert!(!f
        .repo
        .import_post_with_master(
            &mirror,
            &root,
            f.collection,
            1,
            false,
            &cancel,
            &f.provider,
            false
        )
        .unwrap());
    assert_eq!(f.repo.list_media().unwrap().len(), 1);
    assert!(f.repo.media_source_providers().unwrap()[&(m.id as usize)]
        .contains(&SourceProvider::Gelbooru));

    let local = f.directory.path().join("user-owned.png");
    std::fs::write(&local, &f.provider.bytes).unwrap();
    assert_eq!(
        f.repo
            .preview_local_files(&root, std::slice::from_ref(&local), 1)
            .unwrap()
            .items[0]
            .status,
        LocalDisposition::UnverifiedOriginal
    );
    let local_import = LocalImportSpec {
        path: local.clone(),
        collection_id: f.collection,
        artist: String::new(),
        character: String::new(),
        general_tags: String::new(),
        rating: "g".into(),
        keep: false,
        flatten_transparency: false,
        minimum_short_side: 1,
    };
    assert!(matches!(
        f.repo.import_local_file(&root, &local_import),
        Err(IngestError::Integrity)
    ));
    assert_eq!(std::fs::read(&local).unwrap(), f.provider.bytes);

    assert!(f.repo.restore_downloaded_original(m.id).is_err());
    let restored = f
        .repo
        .redownload_original(m.id, &f.provider, &cancel)
        .unwrap();
    assert!(restored.training_master.is_none());
    assert_eq!(restored.sha256, restored.source_sha256);
    assert_eq!(restored.dimensions(), (2700, 1664));
    assert_eq!(std::fs::read(restored.path).unwrap(), f.provider.bytes);
}

#[test]
fn noneligible_color_metadata_and_small_images_keep_the_original() {
    let mut f = fixture(32, 32);
    let dims = (2420, 1800);
    let mut tagged = Vec::new();
    {
        let mut codec = png::Encoder::new(&mut tagged, dims.0, dims.1);
        codec.set_color(png::ColorType::Rgb);
        codec.set_depth(png::BitDepth::Eight);
        codec.set_source_gamma(png::ScaledFloat::new(1.0));
        let mut writer = codec.write_header().unwrap();
        writer
            .write_image_data(&vec![82; (dims.0 * dims.1 * 3) as usize])
            .unwrap();
    }
    assert!(!simple_png(&tagged));
    f.post.image_width = dims.0;
    f.post.image_height = dims.1;
    let decoded = super::super::decode_static_image(&tagged, Some(ImageFormat::Png), 1)
        .unwrap()
        .1;
    assert!(prepare(&tagged, &f.post, &decoded, 1).unwrap().is_none());
    f.post.image_width = 32;
    f.post.image_height = 32;
    let small = super::super::decode_static_image(&f.provider.bytes, Some(ImageFormat::Png), 1)
        .unwrap()
        .1;
    assert!(prepare(&f.provider.bytes, &f.post, &small, 1)
        .unwrap()
        .is_none());
}

#[test]
fn unchanged_download_default_and_corrupted_master_fails_reuse() {
    let mut f = fixture(2600, 1700);
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    assert!(f
        .repo
        .import_post_with_master(
            &f.post,
            &root,
            f.collection,
            1,
            false,
            &cancel,
            &f.provider,
            false
        )
        .unwrap());
    let untouched = f.repo.list_media().unwrap().remove(0);
    assert_eq!(std::fs::read(untouched.path).unwrap(), f.provider.bytes);
    assert!(untouched.training_master.is_none());

    let mut f = fixture(2650, 1675);
    let root = f.directory.path().join("library");
    assert!(f
        .repo
        .import_post_with_master(
            &f.post,
            &root,
            f.collection,
            1,
            false,
            &cancel,
            &f.provider,
            true
        )
        .unwrap());
    let m = f.repo.list_media().unwrap().remove(0);
    assert!(m.training_master.is_some());
    std::fs::write(&m.path, b"damaged").unwrap();
    assert!(matches!(
        f.repo.has_source(&f.post, f.collection),
        Err(IngestError::Integrity)
    ));
    let catalog = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    assert_eq!(catalog.media_by_id(m.id).unwrap().unwrap().sha256, m.sha256);
}

#[test]
fn post_promotion_sql_failure_recovers_the_same_master_without_a_raw_archive() {
    let mut f = fixture(2690, 1638);
    let root = f.directory.path().join("library");
    let cancel = AtomicBool::new(false);
    f.repo.connection.execute_batch(
        "CREATE TEMP TRIGGER stop_media BEFORE INSERT ON media BEGIN SELECT RAISE(ABORT,'replace with a rolled-back catalog write'); END;",
    ).unwrap();
    assert!(f
        .repo
        .import_post_with_master(
            &f.post,
            &root,
            f.collection,
            1,
            false,
            &cancel,
            &f.provider,
            true,
        )
        .is_err());
    assert!(f.repo.list_media().unwrap().is_empty());
    let directory = root.join("originals").join(&f.post.md5);
    let published = std::fs::read(directory.join("original.png")).unwrap();
    assert!(!directory.join("downloaded-original.png").exists());
    f.repo
        .connection
        .execute_batch("DROP TRIGGER stop_media")
        .unwrap();
    drop(f.repo);
    let mut reopened = SqliteCatalog::open(&f.directory.path().join("catalog.sqlite3")).unwrap();
    reopened.recover_imports().unwrap();
    let media = reopened.list_media().unwrap().remove(0);
    assert!(media.training_master.is_some());
    assert_eq!(std::fs::read(media.path).unwrap(), published);
}

#[test]
fn registered_master_with_an_aliased_file_or_directory_cannot_reuse() {
    let mut f = fixture(2690, 1640);
    let root = f.directory.path().join("library");
    assert!(f
        .repo
        .import_post_with_master(
            &f.post,
            &root,
            f.collection,
            1,
            false,
            &AtomicBool::new(false),
            &f.provider,
            true,
        )
        .unwrap());
    let media = f.repo.list_media().unwrap().remove(0);
    assert!(f.repo.has_source(&f.post, f.collection).unwrap());
    let link = f.directory.path().join("other-name.png");
    std::fs::hard_link(&media.path, &link).unwrap();
    assert!(matches!(
        f.repo.has_source(&f.post, f.collection),
        Err(IngestError::Integrity)
    ));
    std::fs::remove_file(link).unwrap();

    #[cfg(unix)]
    {
        let original_directory = media.path.parent().unwrap();
        let moved = f.directory.path().join("outside");
        std::fs::rename(original_directory, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, original_directory).unwrap();
        assert!(matches!(
            f.repo.has_source(&f.post, f.collection),
            Err(IngestError::Integrity)
        ));
        assert_eq!(
            format!(
                "{:x}",
                Sha256::digest(std::fs::read(moved.join("original.png")).unwrap())
            ),
            media.sha256,
        );
    }
}
