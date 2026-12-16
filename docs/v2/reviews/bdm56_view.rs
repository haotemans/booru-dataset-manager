use bdm_infrastructure::catalog::SqliteCatalog;
use std::fs;

#[test]
fn foreign_v0_view_is_not_an_empty_catalog() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("non-bdm.sqlite3");
    let input = rusqlite::Connection::open(&path).unwrap();
    input
        .execute_batch("CREATE VIEW SQLiteUserView AS SELECT 17 AS value")
        .unwrap();
    drop(input);
    let before = fs::read(&path).unwrap();
    let result = SqliteCatalog::open(&path);
    assert!(matches!(result, Err(bdm_ports::CatalogError::Schema)));
    assert_eq!(before, fs::read(&path).unwrap());
}
