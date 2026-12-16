use bdm_infrastructure::catalog::SqliteCatalog;
use bdm_ports::CatalogError;
use rusqlite::Connection;

#[test]
fn unversioned_user_table_with_sqlite_prefix_is_not_an_empty_database() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("legacy.sqlite3");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(
        "CREATE TABLE SQLiteData (v TEXT); INSERT INTO SQLiteData VALUES ('must not touch');",
    )
    .unwrap();
    drop(raw);
    let before = std::fs::read(&path).unwrap();
    let result = SqliteCatalog::open(&path);
    let after: i64 = Connection::open(&path)
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert!(
        matches!(result, Err(CatalogError::Schema)),
        "unexpected user_version after open: {after}"
    );
    assert_eq!(before, std::fs::read(&path).unwrap());
}
