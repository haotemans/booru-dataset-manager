//! App-managed public metadata. No media, gallery connection, credentials, or arbitrary origin.
use super::{status_error, CatalogError, DanbooruProvider};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
use thiserror::Error;
mod display_names;
mod lookup;
mod scheduler;
pub(crate) use lookup::ExactVisual;
pub use lookup::{Lookup, PrefixSuggestions, Record, Suggestion};
pub use scheduler::{now_utc, Schedule};
#[cfg(test)]
mod tests;

pub const FILE: &str = "danbooru-standard-v1.sqlite3";
const FIRST: i64 = 2_147_483_648;
const PAGE: usize = 100;
const BYTE_CAP: u64 = 256 * 1024;
const MAX_STEPS: usize = 32;
const APP_ID: i64 = 1111772465;
#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Source(#[from] CatalogError),
    #[error("标准词库不可用（检查磁盘空间、文件锁及写权限）：{0}")]
    Db(#[from] rusqlite::Error),
    #[error("{0}")]
    Invalid(&'static str),
    #[error("另一窗口或进程正在同步标准词库。")]
    SyncBusy,
    #[error("自动同步授权已暂停。")]
    SyncStopped,
    #[error("来源暂时不可用或限流，请稍后再试。")]
    RetryAfter(i64),
}
type Result<T> = std::result::Result<T, Error>;
fn invalid<T>(why: &'static str) -> Result<T> {
    Err(Error::Invalid(why))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Progress {
    pub revision: i64,
    pub published_slot: i64,
    pub published_since_utc: i64,
    pub stream: usize,
    pub before_id: i64,
    pub started_utc: i64,
    pub full_scan: bool,
    pub staged_rows: i64,
}
fn progress(c: &Connection) -> Result<Progress> {
    let p = c.query_row(
        "SELECT rev,active,watermark,stream,before_id,cutoff,mode,staged FROM sync WHERE id=1",
        [],
        |r| {
            Ok(Progress {
                revision: r.get(0)?,
                published_slot: r.get(1)?,
                published_since_utc: r.get(2)?,
                stream: r.get(3)?,
                before_id: r.get(4)?,
                started_utc: r.get(5)?,
                full_scan: r.get::<_, i64>(6)? != 0,
                staged_rows: r.get(7)?,
            })
        },
    )?;
    if p.stream > 4
        || !matches!(p.published_slot, 0 | 1)
        || !(1..=FIRST).contains(&p.before_id)
        || p.revision < 0
        || p.published_since_utc < 0
        || p.started_utc < 0
        || p.staged_rows < 0
    {
        return invalid("词库同步检查点损坏，拒绝自动更改。");
    }
    Ok(p)
}
pub struct Dictionary {
    db: Connection,
    root: PathBuf,
}
impl Dictionary {
    /// Root must already exist. Refuse unrelated SQLite files (in particular gallery databases).
    pub fn open(root: &Path, writable: bool) -> Result<Self> {
        let path = root.join(FILE);
        let flags = if writable {
            OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let mut db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        db.busy_timeout(Duration::from_millis(250))?;
        db.execute_batch("PRAGMA trusted_schema=off; PRAGMA temp_store=file;")?;
        if writable {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let id: i64 = tx.query_row("PRAGMA application_id", [], |r| r.get(0))?;
            let v: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if id == 0
                && v == 0
                && !tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                    r.get::<_, bool>(0)
                })?
            {
                tx.execute_batch(include_str!("schema.sql"))?;
            } else if id != APP_ID || v != 1 {
                return invalid("文件不是兼容的 BDM 标准词库。");
            }
            tx.commit()?;
            // Bounded database footprint (2 GiB at the default 4 KiB). Journal overhead is extra.
            let ps: i64 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
            let cap = (2_i64 << 30) / ps;
            let actual: i64 =
                db.pragma_update_and_check(None, "max_page_count", cap, |r| r.get(0))?;
            if actual > cap {
                return invalid("词库已超出 2 GiB 上限，拒绝继续扩容。");
            }
        } else if db.query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))? != APP_ID
            || db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? != 1
        {
            return invalid("文件不是兼容的 BDM 标准词库。");
        }
        Ok(Self {
            db,
            root: root.to_owned(),
        })
    }
    pub fn progress(&self) -> Result<Progress> {
        progress(&self.db)
    }
    /// Poll a bounded number of pages; returns immediately on denial (no fallback or automatic retry).
    pub fn sync(&mut self, pages: usize, full: bool) -> Result<Progress> {
        let _lock = scheduler::sync_lock(&self.root)?;
        self.run(pages, full, &mut Official(DanbooruProvider::new(None)?))
    }
    /// GUI-only user-started session; no daemon, auto-start or unbounded loop. Pause after the in-flight request.
    pub fn sync_session(
        &mut self,
        steps: usize,
        full: bool,
        stop: &std::sync::atomic::AtomicBool,
        progress_cb: impl FnMut(Progress),
    ) -> Result<Progress> {
        if !(1..=1024).contains(&steps) {
            return invalid("单次同步限 1–1024 步。");
        }
        let _lock = scheduler::sync_lock(&self.root)?;
        self.sync_session_with_feed(
            steps,
            full,
            stop,
            &mut Official(DanbooruProvider::new(None)?),
            progress_cb,
        )
    }
    fn sync_session_with_feed(
        &mut self,
        steps: usize,
        full: bool,
        stop: &std::sync::atomic::AtomicBool,
        source: &mut impl Feed,
        mut progress_cb: impl FnMut(Progress),
    ) -> Result<Progress> {
        let mut p = self.progress()?;
        for i in 0..steps {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            if i > 0 {
                source.pause();
                // The user may press Pause while pacing, with no page in flight.
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
            }
            p = self.run(1, full, source)?;
            progress_cb(p);
            if p.stream == 3 {
                break;
            }
        }
        Ok(p)
    }
    fn run(&mut self, pages: usize, full: bool, source: &mut impl Feed) -> Result<Progress> {
        self.run_guarded(pages, full, source, |_| Ok(()), |_| Ok(()))
    }
    fn run_guarded(
        &mut self,
        pages: usize,
        full: bool,
        source: &mut impl Feed,
        fence: impl Fn(&Connection) -> Result<()>,
        on_publish: impl Fn(&Connection) -> Result<()>,
    ) -> Result<Progress> {
        if !(1..=MAX_STEPS).contains(&pages) {
            return invalid("每批限 1–32 页。");
        }
        for step in 0..pages {
            fence(&self.db)?;
            let prev = self.progress()?;
            let idle = prev.stream >= 3;
            if full && prev.stream != 3 && !prev.full_scan {
                return invalid("增量同步进行中；请先完成或放弃未发布的进度。");
            }
            let is_full = if prev.stream == 3 {
                full || prev.published_since_utc == 0
            } else {
                prev.full_scan
            };
            let stream = if idle { 0 } else { prev.stream };
            let before = if idle { FIRST } else { prev.before_id };
            let since = if is_full { 0 } else { prev.published_since_utc };
            let stage = 1 - prev.published_slot;
            // A previous full generation is kept until the next authorized round.
            // Reclaim in small transactions rather than deleting a million rows at once.
            if idle && self.prune(&prev, stage, is_full, &fence)? {
                continue;
            }
            if step > 0 {
                source.pause();
            }
            fence(&self.db)?;
            let (server_time, bytes) = source.page(stream, before, since)?;
            if server_time <= 300 || server_time < prev.published_since_utc {
                return invalid("来源时间不可用或早于已发布水位。");
            }
            let rows = parse(&bytes, stream, before, since)?;
            let tx = self
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            fence(&tx)?;
            if progress(&tx)? != prev {
                return invalid("另一进程已更新词库，请刷新后继续。");
            }
            let start = if idle { server_time } else { prev.started_utc };
            let mut last = before;
            let mut write = tx.prepare_cached("INSERT INTO entries VALUES(?,?,?,?,?,?,?,?,?,?)")?;
            for r in &rows {
                last = r.id;
                write.execute(params![
                    stage,
                    stream,
                    r.id,
                    r.name,
                    r.target,
                    r.category,
                    r.posts,
                    r.status,
                    r.deprecated,
                    r.modified
                ])?;
            }
            drop(write);
            let total = prev.staged_rows + rows.len() as i64;
            if !is_full && total > 100_000 {
                return invalid("增量超过上限，请放弃未发布进度后运行全量重校。");
            }
            // Require an explicit empty page, not a short response; servers may clamp limits.
            let next = if rows.is_empty() { stream + 1 } else { stream };
            if rows.is_empty() && before == FIRST && is_full {
                return invalid("来源全量数据流为空，拒绝发布。");
            }
            if next == 3 {
                // Full: O(1) generation switch. Delta: replace by stable upstream ID, never by name.
                let active = if is_full {
                    stage
                } else {
                    tx.execute("DELETE FROM entries WHERE slot=? AND (stream,remote_id) IN (SELECT stream,remote_id FROM entries WHERE slot=?)",params![prev.published_slot,stage])?;
                    tx.execute(
                        "UPDATE entries SET slot=? WHERE slot=?",
                        params![prev.published_slot, stage],
                    )?;
                    prev.published_slot
                };
                tx.execute("UPDATE sync SET rev=rev+1,active=?,watermark=?,stream=3,before_id=?,cutoff=0,mode=0,staged=0 WHERE id=1",params![active,(start-300).max(prev.published_since_utc),FIRST])?;
                on_publish(&tx)?;
            } else {
                tx.execute("UPDATE sync SET rev=rev+1,stream=?,before_id=?,cutoff=?,mode=?,staged=? WHERE id=1",params![next,if next!=stream {FIRST}else{last},start,is_full,total])?;
            }
            tx.commit()?;
            if next == 3 {
                break;
            }
        }
        self.progress()
    }
    fn prune(
        &mut self,
        prev: &Progress,
        stage: i64,
        full: bool,
        fence: impl Fn(&Connection) -> Result<()>,
    ) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        fence(&tx)?;
        if progress(&tx)? != *prev {
            return invalid("另一进程已更新词库，请重新读取进度。");
        }
        let n=tx.execute("DELETE FROM entries WHERE slot=? AND (stream,remote_id) IN (SELECT stream,remote_id FROM entries WHERE slot=? LIMIT 8192)",params![stage,stage])?;
        if n > 0 {
            tx.execute(
                "UPDATE sync SET rev=rev+1,stream=4,mode=? WHERE id=1",
                [full],
            )?;
        }
        tx.commit()?;
        Ok(n > 0)
    }
    /// Discard ONLY staging logically; reclamation is bounded on subsequent sync.
    pub fn abandon_staging(&mut self) -> Result<()> {
        let _lock = scheduler::sync_lock(&self.root)?;
        self.db.execute("UPDATE sync SET rev=rev+1,stream=3,before_id=?,cutoff=0,mode=0,staged=0 WHERE id=1 AND stream<>3",[FIRST])?;
        Ok(())
    }
}
const PATHS: [&str; 3] = ["tags.json", "tag_aliases.json", "tag_implications.json"];
const FIELDS: [&str; 3] = [
    "id,name,category,post_count,is_deprecated,updated_at",
    "id,antecedent_name,consequent_name,status,updated_at",
    "id,antecedent_name,consequent_name,status,updated_at",
];
trait Feed {
    fn page(&mut self, stream: usize, before: i64, since: i64) -> Result<(i64, Vec<u8>)>;
    fn pause(&self) {}
}
struct Official(DanbooruProvider);
impl Official {
    // There is deliberately no query term, private overlay, arbitrary URL, or account parameter here.
    fn request(
        &self,
        stream: usize,
        before: i64,
        since: i64,
    ) -> Result<reqwest::blocking::RequestBuilder> {
        let mut req = self.0.request(PATHS[stream]).query(&[
            ("limit", PAGE.to_string()),
            (
                "page",
                if before == FIRST {
                    "1".to_owned()
                } else {
                    format!("b{before}")
                },
            ),
            ("only", FIELDS[stream].to_owned()),
        ]);
        if since > 0 {
            let time = DateTime::<Utc>::from_timestamp(since, 0)
                .ok_or(Error::Invalid("无效同步水位。"))?;
            req = req.query(&[("search[updated_at]", format!(">={}", time.to_rfc3339()))]);
        }
        Ok(req)
    }
}
impl Feed for Official {
    fn pause(&self) {
        std::thread::sleep(Duration::from_millis(500))
    }
    fn page(&mut self, stream: usize, before: i64, since: i64) -> Result<(i64, Vec<u8>)> {
        let req = self.request(stream, before, since)?;
        let resp = req.send().map_err(|e| {
            if e.is_timeout() {
                CatalogError::Timeout
            } else {
                CatalogError::Network
            }
        })?;
        let status = resp.status().as_u16();
        match status_error(status, resp.headers()) {
            Err(CatalogError::RateLimited) | Err(CatalogError::Service)
                if matches!(status, 429 | 500 | 502 | 503 | 504) =>
            {
                let value = resp.headers().get("retry-after");
                let delay = match value {
                    None => 0,
                    Some(value) => value
                        .to_str()
                        .ok()
                        .and_then(|text| {
                            text.parse::<u64>()
                                .ok()
                                .and_then(|n| i64::try_from(n).ok())
                                .or_else(|| {
                                    DateTime::parse_from_rfc2822(text)
                                        .ok()
                                        .map(|t| t.timestamp().saturating_sub(now_utc()).max(0))
                                })
                        })
                        .unwrap_or(i64::MAX),
                };
                return Err(Error::RetryAfter(delay));
            }
            other => other?,
        }
        if resp.content_length().is_some_and(|n| n > BYTE_CAP) {
            return Err(CatalogError::InvalidResponse.into());
        }
        let date = resp
            .headers()
            .get("date")
            .and_then(|d| d.to_str().ok())
            .and_then(|d| DateTime::parse_from_rfc2822(d).ok())
            .ok_or(CatalogError::InvalidResponse)?
            .timestamp();
        let mut body = Vec::new();
        resp.take(BYTE_CAP + 1)
            .read_to_end(&mut body)
            .map_err(|_| CatalogError::Network)?;
        Ok((date, body))
    }
}
#[derive(Deserialize)]
struct Wire {
    id: i64,
    name: Option<String>,
    category: Option<u8>,
    post_count: Option<i64>,
    is_deprecated: Option<bool>,
    antecedent_name: Option<String>,
    consequent_name: Option<String>,
    status: Option<String>,
    updated_at: String,
}
struct Row {
    id: i64,
    name: String,
    category: Option<u8>,
    posts: Option<i64>,
    deprecated: Option<bool>,
    target: Option<String>,
    status: Option<String>,
    modified: String,
}
fn name_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 1024 && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}
fn parse(body: &[u8], stream: usize, before: i64, since: i64) -> Result<Vec<Row>> {
    let bad = CatalogError::InvalidResponse;
    if body.len() as u64 > BYTE_CAP {
        return Err(bad.into());
    }
    let wires: Vec<Wire> = serde_json::from_slice(body).map_err(|_| bad)?;
    if wires.len() > PAGE {
        return Err(bad.into());
    }
    let mut last = before;
    wires
        .into_iter()
        .map(|w| {
            let date = DateTime::parse_from_rfc3339(&w.updated_at)
                .map_err(|_| bad)?
                .timestamp();
            if w.id < 1 || w.id >= last || date < since {
                return Err(bad.into());
            }
            last = w.id;
            if stream == 0 {
                let name = w.name.ok_or(bad)?;
                if !name_ok(&name)
                    || !matches!(w.category, Some(0 | 1 | 3 | 4 | 5))
                    || w.post_count.is_none_or(|n| n < 0)
                    || w.is_deprecated.is_none()
                {
                    return Err(bad.into());
                }
                Ok(Row {
                    id: w.id,
                    name,
                    category: w.category,
                    posts: w.post_count,
                    deprecated: w.is_deprecated,
                    target: None,
                    status: None,
                    modified: w.updated_at,
                })
            } else {
                let name = w.antecedent_name.ok_or(bad)?;
                let target = w.consequent_name.ok_or(bad)?;
                let status = w.status.ok_or(bad)?;
                if !name_ok(&name)
                    || !name_ok(&target)
                    || !matches!(status.as_str(), "active" | "retired" | "deleted")
                {
                    return Err(bad.into());
                }
                Ok(Row {
                    id: w.id,
                    name,
                    category: None,
                    posts: None,
                    deprecated: None,
                    target: Some(target),
                    status: Some(status),
                    modified: w.updated_at,
                })
            }
        })
        .collect()
}
