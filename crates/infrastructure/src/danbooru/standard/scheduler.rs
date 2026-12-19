//! Persist opt-in and clocks in the validated public dictionary, never a gallery.
use super::*;
use std::{
    fs::{File, OpenOptions},
    io,
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const STEPS: usize = 8;
const INTER_BATCH: i64 = 60;
const MAX_RETRIES: i64 = 4;
const DAY: i64 = 86_400;
const LOCK_NAME: &str = ".danbooru-standard-sync.lock";
const TABLE: &str = "CREATE TABLE IF NOT EXISTS sync_schedule (
    id INTEGER PRIMARY KEY CHECK(id=1), generation INTEGER NOT NULL,
    enabled INTEGER NOT NULL CHECK(enabled IN (0,1)), days INTEGER NOT NULL CHECK(days IN (1,7,30)),
    due INTEGER NOT NULL, failures INTEGER NOT NULL, status INTEGER NOT NULL
); INSERT OR IGNORE INTO sync_schedule VALUES (1,0,0,7,0,0,0);";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    generation: i64,
    pub enabled: bool,
    pub days: i64,
    pub due_utc: i64,
    pub failures: i64,
    status: i64,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            generation: 0,
            enabled: false,
            days: 7,
            due_utc: 0,
            failures: 0,
            status: 0,
        }
    }
}

impl Schedule {
    pub fn is_due(self, now_utc: i64) -> bool {
        self.enabled && now_utc >= self.due_utc
    }

    pub fn summary(self) -> &'static str {
        match self.status {
            1 => "自动同步已启用；按保存的检查点分批运行。",
            2 => "词库已发布；下次按选定周期检查更新。",
            3 => "暂时无法连接或请求受限；退避期间不会联网。",
            4 => "自动同步已停止：请检查站点访问和本地词库状态。",
            5 => "自动重试已用完；请检查网络后重新启用。",
            _ => "自动同步未启用，不会在后台请求 Danbooru。",
        }
    }
}

fn read_schedule(c: &Connection) -> Result<Schedule> {
    let exists: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='sync_schedule')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(Schedule::default());
    }
    let p = c.query_row(
        "SELECT generation,enabled,days,due,failures,status FROM sync_schedule WHERE id=1",
        [],
        |r| {
            Ok(Schedule {
                generation: r.get(0)?,
                enabled: r.get(1)?,
                days: r.get(2)?,
                due_utc: r.get(3)?,
                failures: r.get(4)?,
                status: r.get(5)?,
            })
        },
    )?;
    if p.generation < 0
        || !matches!(p.days, 1 | 7 | 30)
        || p.due_utc < 0
        || !(0..=MAX_RETRIES).contains(&p.failures)
        || !matches!(p.status, 0..=5)
        || (p.enabled && p.generation == 0)
        || p.enabled != matches!(p.status, 1..=3)
    {
        return invalid("自动同步配置损坏，拒绝发起请求。");
    }
    Ok(p)
}

pub fn now_utc() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or_default()
}

pub(super) fn sync_lock(root: &Path) -> Result<File> {
    let err = |_| Error::Invalid("无法锁定标准词库同步目录。");
    let lock_path = root.canonicalize().map_err(err)?.join(LOCK_NAME);
    match std::fs::symlink_metadata(&lock_path) {
        Ok(meta) if !meta.is_file() => return invalid("标准词库同步锁不是普通文件。"),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(err(e)),
        _ => {}
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .map_err(err)?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| Error::SyncBusy)?;
    Ok(file)
}

impl Dictionary {
    /// Peek at an old or absent installation without creating or changing anything.
    pub fn read_schedule(root: &Path) -> Result<Schedule> {
        match std::fs::symlink_metadata(root.join(FILE)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Schedule::default()),
            _ => Self::open(root, false).and_then(|d| read_schedule(&d.db)),
        }
    }

    /// GUI calls only after explicit grant or revoke; old installs default OFF.
    pub fn set_auto_sync(&mut self, enabled: bool, days: i64, now: i64) -> Result<Schedule> {
        if !matches!(days, 1 | 7 | 30) || now <= 0 {
            return invalid("请选择有效的更新周期。");
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(TABLE)?;
        tx.execute(
            "UPDATE sync_schedule SET generation=generation+1,enabled=?,days=?,due=?,failures=0,status=? WHERE id=1",
            params![enabled, days, now, i64::from(enabled)],
        )?;
        let p = read_schedule(&tx)?;
        tx.commit()?;
        Ok(p)
    }

    /// One finite batch, never a daemon. No provider is constructed without current consent.
    pub fn auto_batch(&mut self, stop: &AtomicBool) -> Result<Progress> {
        let now = now_utc();
        if stop.load(Ordering::Acquire) || !read_schedule(&self.db)?.is_due(now) || now <= 0 {
            return self.progress();
        }
        self.auto_batch_with(now_utc, stop, || Ok(Official(DanbooruProvider::new(None)?)))
    }

    fn auto_batch_with<F: Feed>(
        &mut self,
        clock: impl Fn() -> i64,
        stop: &AtomicBool,
        feed: impl FnOnce() -> Result<F>,
    ) -> Result<Progress> {
        let _lock = sync_lock(&self.root)?;
        let now = clock();
        // Reserve the next time before I/O so a crash in the worker doesn't hot-loop.
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let policy = read_schedule(&tx)?;
        if stop.load(Ordering::Acquire) || !policy.is_due(now) || now <= 0 {
            drop(tx);
            return self.progress();
        }
        tx.execute(
            "UPDATE sync_schedule SET due=?,status=1 WHERE id=1",
            [now.saturating_add(INTER_BATCH)],
        )?;
        tx.commit()?;

        let fence = |c: &Connection| {
            let p = read_schedule(c)?;
            if stop.load(Ordering::Acquire) || !p.enabled || p.generation != policy.generation {
                Err(Error::SyncStopped)
            } else {
                Ok(())
            }
        };
        // Publication and the next interval are written in the same SQLite transaction.
        let publication = |c: &Connection| {
            c.execute(
                "UPDATE sync_schedule SET due=?,failures=0,status=2 WHERE id=1",
                [clock().max(now).saturating_add(policy.days * DAY)],
            )?;
            Ok(())
        };
        fence(&self.db)?;
        let result =
            feed().and_then(|mut src| self.run_guarded(STEPS, false, &mut src, fence, publication));
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let latest = read_schedule(&tx)?;
        if latest.enabled && latest.generation == policy.generation {
            match &result {
                Ok(_) if latest.status != 2 => {
                    tx.execute(
                        "UPDATE sync_schedule SET due=?,failures=0 WHERE id=1",
                        [clock().max(now).saturating_add(INTER_BATCH)],
                    )?;
                }
                Err(Error::SyncStopped) => {}
                Err(e) => {
                    let failures = latest.failures + 1;
                    if let Some(delay) = retry_delay(e, failures) {
                        tx.execute(
                            "UPDATE sync_schedule SET due=?,failures=?,status=3 WHERE id=1",
                            params![clock().max(now).saturating_add(delay), failures],
                        )?;
                    } else {
                        let status = if failures > MAX_RETRIES { 5 } else { 4 };
                        tx.execute("UPDATE sync_schedule SET enabled=0,generation=generation+1,status=? WHERE id=1", [status])?;
                    }
                }
                _ => {}
            }
        }
        tx.commit()?;
        match result {
            Err(Error::SyncStopped) => self.progress(),
            other => other,
        }
    }
}

fn retry_delay(e: &Error, failures: i64) -> Option<i64> {
    if !(1..=MAX_RETRIES).contains(&failures) {
        return None;
    }
    // Retry only known transient conditions; malformed replies, 401, 403 and
    // challenge pages require explicit re-enable. Respect any longer server wait.
    let retry_after = match e {
        Error::RetryAfter(delay) if *delay <= DAY => *delay,
        Error::Source(CatalogError::Network | CatalogError::Timeout) => 0,
        _ => return None,
    };
    Some((INTER_BATCH << (failures - 1)).max(retry_after))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::danbooru::standard::tests::{Mock, NOW};
    use std::cell::RefCell;

    struct Borrowed<'a>(&'a RefCell<Mock>);
    impl Feed for Borrowed<'_> {
        fn page(&mut self, s: usize, b: i64, t: i64) -> Result<(i64, Vec<u8>)> {
            self.0.borrow_mut().page(s, b, t)
        }
    }

    #[test]
    fn opt_in_persists_and_multibatch_reopens_then_cycles() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(
            Dictionary::read_schedule(t.path()).unwrap(),
            Schedule::default()
        );
        assert!(!t.path().join(FILE).exists());
        let mut d = Dictionary::open(t.path(), true).unwrap();
        let stop = AtomicBool::new(false);
        d.auto_batch_with(
            || NOW,
            &stop,
            || -> Result<Borrowed<'_>> { panic!("no consent") },
        )
        .unwrap();
        let src = RefCell::new(Mock::default());
        let base = src.borrow().data[0][0].clone();
        src.borrow_mut().data[0] = (10_i64..30)
            .rev()
            .map(|id| {
                let mut row = base.clone();
                row["id"] = id.into();
                row["name"] = format!("tag_{id}").into();
                row
            })
            .collect();
        // The other streams are small enough to finish within the next tick.
        d.set_auto_sync(true, 7, NOW).unwrap();
        let p = d
            .auto_batch_with(|| NOW, &stop, || Ok(Borrowed(&src)))
            .unwrap();
        assert_eq!(src.borrow().calls.len(), STEPS);
        assert_eq!(p.stream, 0);
        assert_eq!(p.before_id, 14);
        assert!(d.lookup("tag_29").is_err());
        drop(d);
        let mut d = Dictionary::open(t.path(), true).unwrap();
        d.auto_batch_with(
            || NOW + INTER_BATCH - 1,
            &stop,
            || -> Result<Borrowed<'_>> { panic!("not due") },
        )
        .unwrap();
        d.auto_batch_with(|| NOW + INTER_BATCH, &stop, || Ok(Borrowed(&src)))
            .unwrap();
        assert_eq!(src.borrow().calls[STEPS], (0, 14, 0));
        let state = Dictionary::read_schedule(t.path()).unwrap();
        assert_eq!(state.status, 2);
        assert_eq!(state.due_utc, NOW + INTER_BATCH + 7 * DAY);
        assert_eq!(d.lookup("tag_29").unwrap().record.unwrap().tag_id, 29);
        let n = src.borrow().calls.len();
        d.auto_batch_with(|| state.due_utc, &stop, || Ok(Borrowed(&src)))
            .unwrap();
        assert!(src.borrow().calls[n..]
            .iter()
            .all(|call| call.2 == NOW - 300));
    }

    #[test]
    fn transient_retries_are_bounded_and_hard_errors_are_not_retried() {
        let t = tempfile::tempdir().unwrap();
        let mut d = Dictionary::open(t.path(), true).unwrap();
        let stop = AtomicBool::new(false);
        d.set_auto_sync(true, 1, NOW).unwrap();
        let mut clock = NOW;
        for count in 1..=MAX_RETRIES + 1 {
            assert!(d
                .auto_batch_with(
                    || clock,
                    &stop,
                    || -> Result<Borrowed<'_>> { Err(Error::RetryAfter(95)) }
                )
                .is_err());
            let state = Dictionary::read_schedule(t.path()).unwrap();
            if count <= MAX_RETRIES {
                assert_eq!(state.failures, count);
                assert_eq!(state.due_utc, clock + (INTER_BATCH << (count - 1)).max(95));
                clock = state.due_utc;
            } else {
                assert!(!state.enabled);
                assert_eq!(state.status, 5);
            }
        }
        d.auto_batch_with(
            || clock,
            &stop,
            || -> Result<Borrowed<'_>> { panic!("retry budget exhausted") },
        )
        .unwrap();
        d.set_auto_sync(true, 30, clock).unwrap();
        let src = RefCell::new(Mock {
            block: true,
            ..Mock::default()
        });
        assert!(d
            .auto_batch_with(|| clock, &stop, || Ok(Borrowed(&src)))
            .is_err());
        assert_eq!(src.borrow().calls.len(), 1);
        let state = Dictionary::read_schedule(t.path()).unwrap();
        assert!(!state.enabled);
        assert_eq!(state.status, 4);
        assert_eq!(d.progress().unwrap().staged_rows, 0);
        d.auto_batch_with(
            || clock + DAY,
            &stop,
            || -> Result<Borrowed<'_>> { panic!("hard error") },
        )
        .unwrap();
    }

    #[test]
    fn another_process_cannot_fetch_and_revocation_fences_an_inflight_page() {
        struct Revoke<'a>(&'a Path, Mock, usize);
        impl Feed for Revoke<'_> {
            fn page(&mut self, s: usize, b: i64, t: i64) -> Result<(i64, Vec<u8>)> {
                let mut other = Dictionary::open(self.0, true)?;
                assert!(matches!(other.sync(1, false), Err(Error::SyncBusy)));
                other.set_auto_sync(false, 7, NOW)?;
                self.2 += 1;
                assert_eq!(self.2, 1);
                self.1.page(s, b, t)
            }
        }
        let t = tempfile::tempdir().unwrap();
        let mut d = Dictionary::open(t.path(), true).unwrap();
        let stop = AtomicBool::new(false);
        d.set_auto_sync(true, 7, NOW).unwrap();
        let before = d.progress().unwrap();
        let p = d
            .auto_batch_with(|| NOW, &stop, || Ok(Revoke(t.path(), Mock::default(), 0)))
            .unwrap();
        assert_eq!(p, before);
        assert!(!Dictionary::read_schedule(t.path()).unwrap().enabled);
        d.auto_batch_with(
            || NOW + DAY,
            &stop,
            || -> Result<Borrowed<'_>> { panic!("revoked") },
        )
        .unwrap();
    }
}
