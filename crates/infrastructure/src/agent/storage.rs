//! Explicit read-only diagnostic; never enumerate images or access stored paths.
use crate::catalog::SqliteCatalog;
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub struct Report {
    pub library_free: Option<u64>,
    pub project_free: Option<u64>,
    pub database: Option<u64>,
    pub wal: Option<u64>,
    pub previews: Option<(u64, u64)>,
    pub sources: Option<Sources>,
}

pub struct Sources {
    pub total: u64,
    pub known: u64,
    pub bytes: u64,
    pub held: u64,
    pub held_bytes: u64,
}

fn available(dir: &Path) -> Option<u64> {
    let path = dir.canonicalize().ok()?;
    path.is_dir()
        .then(|| fs2::available_space(path).ok())
        .flatten()
}

fn sources(path: &Path) -> Option<Sources> {
    let repo = SqliteCatalog::connect_existing(path, true).ok()?;
    let end = Instant::now() + Duration::from_secs(15);
    repo.connection
        .progress_handler(10_000, Some(move || Instant::now() >= end));
    repo.connection.query_row(
        "WITH source AS (
            SELECT id,CASE WHEN json_valid(metadata) THEN json_extract(metadata,'$.post.file_size') END AS n FROM media
         ), sizes AS (
            SELECT CASE WHEN typeof(n)='integer' AND n>0 THEN n END AS bytes, r.decision='recycled' AS held
            FROM source s LEFT JOIN agent_reviews r ON r.media_id=s.id
         )
         SELECT count(*),count(bytes),coalesce(sum(bytes),0),count(*) FILTER(WHERE held),
                coalesce(sum(bytes) FILTER(WHERE held),0) FROM sizes",[],
         |row| Ok(Sources{total:row.get(0)?,known:row.get(1)?,bytes:row.get(2)?,held:row.get(3)?,held_bytes:row.get(4)?})
    ).ok()
}

/// File lengths, not allocated blocks. Source lengths are catalog declarations,
/// never a measurement of current, cropped, deduplicated or reversible bytes.
pub fn measure(project: &Path, library: &Path, catalog: &Path) -> Report {
    let mut wal = catalog.as_os_str().to_owned();
    wal.push("-wal");
    let database = catalog
        .symlink_metadata()
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len());
    let wal = match Path::new(&wal).symlink_metadata() {
        Ok(meta) if meta.is_file() => Some(meta.len()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && database.is_some() => Some(0),
        _ => None,
    };
    Report {
        library_free: available(library),
        project_free: available(project),
        database,
        wal,
        previews: super::preview::disk::sizes(project, library),
        sources: database.and_then(|_| sources(catalog)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn bounded_diagnostics_separate_declared_sources_from_files_and_do_not_clean() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let library = path.join("library");
        fs::create_dir(&library).unwrap();
        let db = path.join("data.db");
        let repo = SqliteCatalog::open(&db).unwrap();
        repo.connection.execute_batch(r#"INSERT INTO media(id,md5,metadata) VALUES
            (1,'a','{"post":{"file_size":3000}}'),(2,'b','{"post":{"file_size":2500}}'),
            (3,'c','{"post":{"file_size":0}}'),(4,'d','unknown');
            INSERT INTO agent_reviews(media_id,image_sha256,decision,report) VALUES (2,'sha','recycled','{}');"#).unwrap();
        drop(repo);
        let cache = path.join(".bdm-preview-v1");
        let report = measure(path, &library, &db);
        assert!(report.library_free.is_some());
        assert_eq!(report.database, Some(db.metadata().unwrap().len()));
        assert_eq!(report.previews, Some((0, 0)));
        assert!(!cache.exists());
        let src = report.sources.unwrap();
        assert_eq!(
            (src.total, src.known, src.bytes, src.held, src.held_bytes),
            (4, 2, 5500, 1, 2500)
        );
        fs::create_dir(&cache).unwrap();
        fs::write(cache.join("pending.bdm-tmp"), b"tmp").unwrap();
        fs::write(cache.join("untouched.bdmv"), b"other").unwrap();
        fs::write(cache.join(format!("{}.bdmv", "a".repeat(64))), b"view").unwrap();
        assert!(measure(path, &library, &db).previews.is_none());
        fs::write(cache.join("owner.bdm"), b"BDM-VIEW-1\0").unwrap();
        assert_eq!(measure(path, &library, &db).previews, Some((4, 3)));
        assert_eq!(fs::read(cache.join("pending.bdm-tmp")).unwrap(), b"tmp");
        assert_eq!(fs::read(cache.join("untouched.bdmv")).unwrap(), b"other");
        assert!(measure(path, &db, &db).library_free.is_none());
        assert!(measure(path, &library, &path.join("missing.db"))
            .database
            .is_none());
    }
}
