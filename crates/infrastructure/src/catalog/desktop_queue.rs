//! Local execution intent. The cursor, options and results live in the existing
//! job rows. Opening a copy of a catalog must never dispatch the original jobs.
use crate::agent::CatalogObserver;
use rusqlite::{params, Connection};
use std::path::Path;

pub struct DesktopQueue {
    db: Connection,
    identity: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Run,
    Pause,
    Cancel,
    Confirm,
}

impl Intent {
    fn name(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Pause => "pause",
            Self::Cancel => "cancel",
            Self::Confirm => "confirm",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub download: bool,
    pub id: i64,
    pub intent: Intent,
}

impl DesktopQueue {
    fn path(path: &Path) -> std::path::PathBuf {
        path.with_extension("desktop-queue")
    }

    pub fn exists(path: &Path) -> bool {
        Self::path(path).is_file()
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let identity =
            CatalogObserver::file_identity(path).ok_or("无法核实图库文件身份，未启动队列。")?;
        let db = Connection::open(Self::path(path)).map_err(|e| e.to_string())?;
        db.busy_timeout(std::time::Duration::from_millis(60))
            .map_err(|e| e.to_string())?;
        // The sole desktop dispatcher owns this separate file for its lifetime.
        // It never holds a transaction on the library while waiting for a worker.
        db.execute_batch(
            "PRAGMA locking_mode=EXCLUSIVE;
             PRAGMA synchronous=FULL;
             BEGIN EXCLUSIVE;
             CREATE TABLE IF NOT EXISTS tickets(
                seq INTEGER PRIMARY KEY AUTOINCREMENT, catalog TEXT NOT NULL,
                download INTEGER NOT NULL, id INTEGER NOT NULL, intent TEXT NOT NULL,
                UNIQUE(catalog,download,id));
             COMMIT;",
        )
        .map_err(|_| "队列文件繁忙或不可用。请检查是否已有窗口管理该图库。")?;
        Ok(Self {
            db,
            identity: serde_json::to_string(&identity).map_err(|e| e.to_string())?,
        })
    }

    pub fn list(&self) -> Result<Vec<Ticket>, String> {
        let mut q = self
            .db
            .prepare("SELECT download,id,intent FROM tickets WHERE catalog=?1 ORDER BY seq")
            .map_err(|e| e.to_string())?;
        let rows = q
            .query_map([&self.identity], |row| {
                Ok(Ticket {
                    download: row.get(0)?,
                    id: row.get(1)?,
                    intent: match row.get::<_, String>(2)?.as_str() {
                        "run" => Intent::Run,
                        "pause" => Intent::Pause,
                        "cancel" => Intent::Cancel,
                        _ => Intent::Confirm,
                    },
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
    }

    pub fn put(&self, download: bool, id: i64, intent: Intent) -> Result<(), String> {
        self.db
            .execute(
                "INSERT INTO tickets(catalog,download,id,intent) VALUES(?1,?2,?3,?4)
             ON CONFLICT(catalog,download,id) DO UPDATE SET intent=excluded.intent",
                params![self.identity, download, id, intent.name()],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn finish(&self, download: bool, id: i64) -> Result<(), String> {
        self.db
            .execute(
                "DELETE FROM tickets WHERE catalog=?1 AND download=?2 AND id=?3",
                params![self.identity, download, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_intent_survives_two_restarts_and_does_not_follow_a_copy() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("catalog.sqlite3");
        std::fs::write(&path, b"identity fixture").unwrap();
        {
            let q = DesktopQueue::open(&path).unwrap();
            for id in 1..=5 {
                q.put(true, id, Intent::Run).unwrap();
            }
            q.put(true, 3, Intent::Pause).unwrap();
            q.put(false, 3, Intent::Confirm).unwrap();
            assert!(DesktopQueue::open(&path).is_err());
        }
        for _ in 0..2 {
            let q = DesktopQueue::open(&path).unwrap();
            let rows = q.list().unwrap();
            let running: Vec<_> = rows
                .iter()
                .filter(|t| t.intent == Intent::Run)
                .map(|t| t.id)
                .collect();
            assert_eq!(running, [1, 2, 4, 5]);
            assert_eq!(rows[2].intent, Intent::Pause);
            assert_eq!(rows[5].intent, Intent::Confirm);
        }
        {
            let q = DesktopQueue::open(&path).unwrap();
            q.put(true, 3, Intent::Run).unwrap();
            q.put(true, 3, Intent::Run).unwrap();
            q.finish(false, 3).unwrap();
            assert_eq!(q.list().unwrap().len(), 5);
        }
        let copy = home.path().join("other.sqlite3");
        std::fs::copy(&path, &copy).unwrap();
        std::fs::copy(DesktopQueue::path(&path), DesktopQueue::path(&copy)).unwrap();
        assert!(DesktopQueue::open(&copy)
            .unwrap()
            .list()
            .unwrap()
            .is_empty());
    }
}
