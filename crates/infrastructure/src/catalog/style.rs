//! A local style index is shared by the gallery, the model worker and the
//! Full planner. The source post and its original timestamp are immutable.
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct Group {
    pub year: Option<u16>,
    pub members: Vec<(usize, String)>,
    pub representatives: Vec<usize>,
    #[serde(default)]
    pub manual: bool,
}

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct Report {
    pub signature: String,
    pub groups: Vec<Group>,
}

pub fn path(db: &Path) -> PathBuf {
    db.with_extension("artist-index")
}

fn open(db: &Path) -> Result<Option<Connection>, String> {
    if !path(db).is_file() {
        return Ok(None);
    }
    Connection::open_with_flags(path(db), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map(Some)
        .map_err(|e| e.to_string())
}

pub fn get(db: &Path, artist: &str) -> Result<Option<Report>, String> {
    let Some(conn) = open(db)? else {
        return Ok(None);
    };
    let raw: Option<String> = conn
        .query_row(
            "SELECT report FROM timelines WHERE artist=?1",
            [artist],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    raw.map(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
        .transpose()
}

pub(crate) fn all(db: &Path) -> Result<BTreeMap<String, Report>, String> {
    let Some(conn) = open(db)? else {
        return Ok(Default::default());
    };
    let mut stmt = conn
        .prepare("SELECT artist,report FROM timelines")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (artist, raw) = row.map_err(|e| e.to_string())?;
        out.insert(
            artist,
            serde_json::from_str(&raw).map_err(|e| e.to_string())?,
        );
    }
    Ok(out)
}

pub fn set_year(
    db: &Path,
    artist: &str,
    expected: &Report,
    group: usize,
    year: Option<u16>,
) -> Result<Report, String> {
    if year.is_some_and(|year| !(1800..=2200).contains(&year)) {
        return Err("请检查画风年份。".into());
    }
    let mut conn = Connection::open_with_flags(path(db), OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| e.to_string())?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let raw: String = tx
        .query_row(
            "SELECT report FROM timelines WHERE artist=?1",
            [artist],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let mut current: Report = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let Some(g) = current.groups.get_mut(group) else {
        return Err("画风分组已变化，请刷新。".into());
    };
    if current.signature != expected.signature
        || !expected.groups.get(group).is_some_and(|prior| {
            prior.members == g.members && prior.year == g.year && prior.manual == g.manual
        })
    {
        return Err("画风分组已变化，请刷新后再修改。".into());
    }
    for (_, digest) in &g.members {
        tx.execute(
            "INSERT INTO corrections(artist,digest,year) VALUES(?1,?2,?3)
            ON CONFLICT(artist,digest) DO UPDATE SET year=excluded.year",
            params![artist, digest, year],
        )
        .map_err(|e| e.to_string())?;
    }
    g.year = year;
    g.manual = true;
    let json = serde_json::to_string(&current).map_err(|e| e.to_string())?;
    tx.execute(
        "UPDATE timelines SET report=?2 WHERE artist=?1",
        params![artist, json],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn corrections_survive_reopening_and_require_the_snapshot() {
        let home = tempfile::tempdir().unwrap();
        let db = home.path().join("catalog.sqlite3");
        let conn = Connection::open(path(&db)).unwrap();
        conn.execute_batch("CREATE TABLE timelines(artist TEXT PRIMARY KEY,report TEXT);
            CREATE TABLE corrections(artist TEXT,digest TEXT,year INTEGER,PRIMARY KEY(artist,digest));").unwrap();
        let first = Report {
            signature: "a".into(),
            groups: vec![Group {
                members: vec![(1, "v1".into()), (2, "v2".into())],
                year: Some(2026),
                ..Default::default()
            }],
        };
        conn.execute(
            "INSERT INTO timelines VALUES('artist',?1)",
            [serde_json::to_string(&first).unwrap()],
        )
        .unwrap();
        set_year(&db, "artist", &first, 0, Some(2022)).unwrap();
        let report = get(&db, "artist").unwrap().unwrap();
        assert_eq!(report.groups[0].year, Some(2022));
        assert!(report.groups[0].manual);
        assert!(set_year(&db, "artist", &first, 0, Some(2024)).is_err());
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM corrections WHERE year=2022",
                [],
                |r| r.get::<_, usize>(0)
            )
            .unwrap(),
            2
        );
    }
}
