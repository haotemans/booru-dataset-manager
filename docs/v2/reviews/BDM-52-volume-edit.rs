// Append only to a disposable copy of transaction_faults.rs.
#[cfg(unix)]
#[test]
fn check_independent_volume_import_copy() {
    use std::os::unix::fs::MetadataExt;
    let temp = sandbox();
    let dir = temp.path();
    let mut spec = source(dir, 39);
    let other =
        env::var_os("BDM_TEST_OTHER_VOLUME").expect("choose an isolated second scratch filesystem");
    let ext = tempfile::tempdir_in(other).unwrap();
    assert_ne!(
        dir.metadata().unwrap().dev(),
        ext.path().metadata().unwrap().dev()
    );
    let src = ext.path().join("合成 跨盘.png");
    fs::copy(&spec.path, &src).unwrap();
    spec.path = src;
    let source = fs::read(&spec.path).unwrap();
    let mut db = connect(dir);
    let root = dir.join("图库");
    let imported = db.import_local_file(&root, &spec).unwrap();
    assert!(imported.imported);
    assert_eq!(fs::read(&imported.media.path).unwrap(), source);
    assert_eq!(fs::read(&spec.path).unwrap(), source);
    assert!(!db.import_local_file(&root, &spec).unwrap().imported);
    assert_eq!(db.list_media().unwrap().len(), 1);
    fs::write(&spec.path, b"input changed after copy").unwrap();
    assert_eq!(fs::read(&imported.media.path).unwrap(), source);
    check_catalog(dir);
}

#[test]
fn check_nonowned_repair_file_preservation() {
    let temp = sandbox();
    let dir = temp.path();
    let media = import(dir, 15);
    let unrelated = media.path.with_file_name(".repair-output");
    let owner = dir.join("unrelated.txt");
    fs::write(&owner, b"synthetic unrelated prior material").unwrap();
    fs::hard_link(&owner, &unrelated).unwrap();
    let crop = bdm_domain::editing::CropRect {
        x: 0,
        y: 0,
        width: 64,
        height: 64,
    };
    let preview =
        bdm_infrastructure::editing::crop_preview(&media, crop, &AtomicBool::new(false)).unwrap();
    let mut db = connect(dir);
    let result = db.commit_repair(media.id, &preview);
    assert!(
        fs::read(&owner).unwrap() == b"synthetic unrelated prior material",
        "prior file changed during crop commit, returned success={}",
        result.is_ok()
    );
    assert!(
        fs::read(&unrelated).ok().as_deref()
            == Some(b"synthetic unrelated prior material".as_slice()),
        "prior file removed during crop commit, returned success={}",
        result.is_ok()
    );
    check_catalog(dir);
}
