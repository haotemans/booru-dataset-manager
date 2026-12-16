// Append to an isolated copy of transaction_faults.rs on BDM-05.
#[test]
fn normalized_import_requires_the_archived_original() {
    verify_archive(false);
}

#[test]
fn legacy_normalized_import_requires_the_archived_original() {
    verify_archive(true);
}

fn verify_archive(legacy: bool) {
    let temp = sandbox();
    let dir = temp.path();
    let mut spec = source(dir, 18);
    spec.flatten_transparency = true;
    image::RgbaImage::from_pixel(96, 96, image::Rgba([77, 55, 22, 120]))
        .save(&spec.path)
        .unwrap();
    let original = fs::read(&spec.path).unwrap();
    let md5 = format!("{:x}", Md5::digest(&original));
    let conn = Connection::open(dir.join(CATALOG)).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER hold_import AFTER INSERT ON media
           BEGIN SELECT RAISE(ABORT,'synthetic commit failure'); END;",
    )
    .unwrap();
    let root = dir.join("图库");
    assert!(connect(dir).import_local_file(&root, &spec).is_err());
    conn.execute_batch("DROP TRIGGER hold_import;").unwrap();
    if legacy {
        // Simulate v7 journal encoding only, preserving the real package and payload.
        assert_eq!(conn.execute(
            "UPDATE import_journal SET metadata=json_extract(metadata,'$.PublishV1.media') WHERE md5=?1",
            [&md5],
        ).unwrap(), 1);
    }
    let directory = root.join("originals").join(&md5);
    let archive = directory.join("downloaded-original.png");
    let working = directory.join("original.png");
    let flattened = fs::read(&working).unwrap();
    assert_ne!(flattened, original);
    assert_eq!(fs::read(&archive).unwrap(), original);
    fs::write(&archive, b"unverified replacement").unwrap();
    let mut db = SqliteCatalog::open(&dir.join(CATALOG)).unwrap();
    assert_eq!(
        db.recover_imports(),
        Err(IngestError::Integrity),
        "a flattened image cannot attest to the archived original"
    );
    assert!(db.list_media().unwrap().is_empty());
    assert_eq!(fs::read(&archive).unwrap(), b"unverified replacement");
    assert_eq!(fs::read(&spec.path).unwrap(), original);
    assert_eq!(fs::read(&working).unwrap(), flattened);
    fs::write(&archive, &original).unwrap();
    db.recover_imports().unwrap();
    db.recover_imports().unwrap();
    let saved = db.list_media().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(
        saved[0].source_sha256,
        format!("{:x}", Sha256::digest(&original))
    );
    assert_eq!(saved[0].sha256, format!("{:x}", Sha256::digest(&flattened)));
    check_catalog(dir);
}
