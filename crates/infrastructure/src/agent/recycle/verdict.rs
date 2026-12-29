//! Desktop-only, reversible review. The undo receipt is opaque to the UI and
//! never serializable as a CLI or MCP request. No file operations occur here.
use super::{desktop, feedback, storage, Connection, Result, SqliteCatalog};
use rusqlite::{params, Transaction, TransactionBehavior};
use serde_json::json;

#[derive(PartialEq)]
struct Report {
    sha: String,
    decision: String,
    body: String,
    survivor: Option<i64>,
    survivor_sha: Option<String>,
}

#[derive(PartialEq)]
struct Evidence {
    sha: String,
    keep: bool,
    report: Option<Report>,
}

impl Evidence {
    fn rejected(&self) -> bool {
        self.report
            .as_ref()
            .is_some_and(|r| r.sha == self.sha && r.decision == "reject")
    }
}

pub struct DesktopDecision {
    id: i64,
    before: Evidence,
    after: Evidence,
}

fn conflict() -> bdm_ports::IngestError {
    feedback(
        "stale_image",
        "图片版本或审核结果已变化，请刷新后重新核对。",
        None,
    )
}

fn read(db: &Connection, id: i64) -> Result<Evidence> {
    super::require_active(db, id)?;
    storage(db.query_row(
        "SELECT json_extract(m.metadata,'$.sha256'),m.keep,r.image_sha256,r.decision,r.report,
                r.survivor_id,r.survivor_sha256
         FROM media m LEFT JOIN agent_reviews r ON r.media_id=m.id WHERE m.id=?1",
        [id],
        |row| {
            let report = if let Some(sha) = row.get::<_, Option<String>>(2)? {
                Some(Report {
                    sha,
                    decision: row.get(3)?,
                    body: row.get(4)?,
                    survivor: row.get(5)?,
                    survivor_sha: row.get(6)?,
                })
            } else {
                None
            };
            Ok(Evidence {
                sha: row.get(0)?,
                keep: row.get(1)?,
                report,
            })
        },
    ))
}

impl SqliteCatalog {
    /// Preserve intent, never copy pixel-specific AI scores, region coordinates,
    /// survivor links or an authorization to delete to a new image version.
    pub(crate) fn carry_desktop_verdict(
        tx: &Transaction<'_>,
        id: i64,
        parent: &str,
        current: &str,
    ) -> Result<()> {
        let state = read(tx, id)?;
        let Some(prior) = state.report.filter(|r| r.sha == parent) else {
            return Ok(());
        };
        let old: serde_json::Value = storage(serde_json::from_str(&prior.body))?;
        let report = if !state.keep && prior.decision == "reject" && desktop::human_report(&old) {
            desktop::human_rejection(id, current)
        } else if state.keep
            && prior.decision == "keep"
            && old["human_override"]["human_decision"] == "keep"
        {
            json!({
                "media_id":id,"expected_sha256":current,"stage":"final","decision":"keep",
                "human_override":{"human_decision":"keep","at":super::jobs::now(),"revision":1}
            })
        } else {
            return Ok(());
        };
        storage(tx.execute(
            "UPDATE agent_reviews SET image_sha256=?3,report=?4,survivor_id=NULL,survivor_sha256=NULL
             WHERE media_id=?1 AND image_sha256=?2",
            params![id, parent, current, report.to_string()],
        ))?;
        Ok(())
    }

    pub fn review_from_desktop(
        &self,
        id: i64,
        displayed_sha: &str,
        was_kept: bool,
        was_rejected: bool,
        keep: bool,
    ) -> Result<DesktopDecision> {
        let _guard = self
            .media_lock
            .lock()
            .map_err(|_| bdm_ports::IngestError::Storage)?;
        let tx = storage(Transaction::new_unchecked(
            &self.connection,
            TransactionBehavior::Immediate,
        ))?;
        let result =
            self.review_in_transaction(&tx, id, displayed_sha, was_kept, was_rejected, Some(keep))?;
        storage(tx.commit())?;
        Ok(result)
    }

    /// One atomic verdict and one receipt set. No image is moved or unlinked.
    pub fn batch_desktop_review(
        &self,
        ids: &[(usize, u64, bool, bool)],
        decision: Option<bool>,
    ) -> Result<Vec<DesktopDecision>> {
        let _guard = self
            .media_lock
            .lock()
            .map_err(|_| bdm_ports::IngestError::Storage)?;
        let tx = storage(Transaction::new_unchecked(
            &self.connection,
            TransactionBehavior::Immediate,
        ))?;
        let mut receipts = Vec::with_capacity(ids.len());
        for &(key, stamp, keep, rejected) in ids {
            let id = key as i64;
            let current = read(&tx, id)?;
            if current
                .sha
                .get(..16)
                .and_then(|s| u64::from_str_radix(s, 16).ok())
                != Some(stamp)
            {
                return Err(conflict());
            }
            receipts.push(self.review_in_transaction(
                &tx,
                id,
                &current.sha,
                keep,
                rejected,
                decision,
            )?);
        }
        storage(tx.commit())?;
        Ok(receipts)
    }
    fn review_in_transaction(
        &self,
        tx: &Transaction<'_>,
        id: i64,
        displayed_sha: &str,
        was_kept: bool,
        was_rejected: bool,
        decision: Option<bool>,
    ) -> Result<DesktopDecision> {
        let before = read(tx, id)?;
        if before.sha != displayed_sha
            || before.keep != was_kept
            || before.rejected() != was_rejected
        {
            return Err(conflict());
        }
        let Some(keep) = decision else {
            super::check_scope(tx, &[id], false, true)?;
            storage(tx.execute("UPDATE media SET keep=0 WHERE id=?1", [id]))?;
            storage(tx.execute("DELETE FROM agent_reviews WHERE media_id=?1 AND image_sha256=?2 AND decision IN ('keep','reject')",params![id,displayed_sha]))?;
            self.audit("desktop_review_reset", &id.to_string())?;
            return Ok(DesktopDecision {
                id,
                before,
                after: read(tx, id)?,
            });
        };
        if !keep {
            super::jobs::defer_rejected(tx, id)?;
            super::check_scope(tx, &[id], false, true)?;
        }
        storage(tx.execute(
            "UPDATE media SET keep=?2 WHERE id=?1 AND keep<>?2",
            params![id, keep],
        ))?;
        if keep {
            if !Self::record_curation_override(tx, id, "keep")? {
                let mut report = before
                    .report
                    .as_ref()
                    .filter(|r| r.sha == displayed_sha)
                    .map(|r| storage(serde_json::from_str::<serde_json::Value>(&r.body)))
                    .transpose()?
                    .unwrap_or_else(|| json!({"media_id":id,"stage":"final","decision":"keep"}));
                if !report.is_object() {
                    return Err(conflict());
                }
                report["human_override"] = json!({
                    "human_decision":"keep",
                    "at":super::jobs::now(),
                    "revision":report["human_override"]["revision"].as_u64().unwrap_or(0).saturating_add(1),
                });
                crate::agent::state::save_review(self, id, displayed_sha, "keep", &report, None)?;
            }
            self.audit("desktop_keep", &id.to_string())?;
        } else {
            let mut report = desktop::human_rejection(id, displayed_sha);
            if let Some(prior) = &before.report {
                desktop::carry_previous(&mut report, &storage(serde_json::from_str(&prior.body))?);
            }
            crate::agent::state::save_review(self, id, displayed_sha, "reject", &report, None)?;
            self.audit("desktop_reject", &id.to_string())?;
        }
        let after = read(tx, id)?;
        Ok(DesktopDecision { id, before, after })
    }

    pub fn undo_desktop_review(&self, change: &DesktopDecision) -> Result<()> {
        let _guard = self
            .media_lock
            .lock()
            .map_err(|_| bdm_ports::IngestError::Storage)?;
        let tx = storage(Transaction::new_unchecked(
            &self.connection,
            TransactionBehavior::Immediate,
        ))?;
        self.restore_receipt(&tx, change)?;
        storage(tx.commit())
    }

    pub fn undo_desktop_batch(&self, changes: &[DesktopDecision]) -> Result<()> {
        let _guard = self
            .media_lock
            .lock()
            .map_err(|_| bdm_ports::IngestError::Storage)?;
        let tx = storage(Transaction::new_unchecked(
            &self.connection,
            TransactionBehavior::Immediate,
        ))?;
        for change in changes.iter().rev() {
            self.restore_receipt(&tx, change)?;
        }
        storage(tx.commit())
    }

    fn restore_receipt(&self, tx: &Transaction<'_>, change: &DesktopDecision) -> Result<()> {
        let id = change.id;
        if read(tx, id)? != change.after {
            return Err(conflict());
        }
        if change.before.rejected() {
            super::jobs::defer_rejected(tx, id)?;
            super::check_scope(tx, &[id], false, true)?;
        }
        storage(tx.execute(
            "UPDATE media SET keep=?2 WHERE id=?1 AND keep<>?2",
            params![id, change.before.keep],
        ))?;
        if let Some(r) = &change.before.report {
            storage(tx.execute(
                "INSERT INTO agent_reviews(media_id,image_sha256,decision,report,survivor_id,survivor_sha256)
                 VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(media_id) DO UPDATE SET
                 image_sha256=excluded.image_sha256,decision=excluded.decision,report=excluded.report,
                 survivor_id=excluded.survivor_id,survivor_sha256=excluded.survivor_sha256",
                params![id, r.sha, r.decision, r.body, r.survivor, r.survivor_sha],
            ))?;
        } else {
            storage(tx.execute("DELETE FROM agent_reviews WHERE media_id=?1", [id]))?;
        }
        self.audit("desktop_review_undo", &id.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tests::fixture;

    #[test]
    fn multiple_changes_restore_the_exact_question_and_do_not_touch_files() {
        let (f, _, m) = fixture();
        let repo = &f.repo;
        let reason = json!({"stage":"final","decision":"defer","reason":"Check the corner"});
        crate::agent::state::save_review(repo, m.id, &m.sha256, "defer", &reason, None).unwrap();
        let before = read(&repo.connection, m.id).unwrap();
        let reject = repo
            .review_from_desktop(m.id, &m.sha256, m.keep, false, false)
            .unwrap();
        let keep = repo
            .review_from_desktop(m.id, &m.sha256, false, true, true)
            .unwrap();
        assert!(repo.undo_desktop_review(&reject).is_err());
        repo.undo_desktop_review(&keep).unwrap();
        assert!(read(&repo.connection, m.id).unwrap().rejected());
        repo.undo_desktop_review(&reject).unwrap();
        assert!(read(&repo.connection, m.id).unwrap() == before);
        assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
        assert!(repo
            .review_from_desktop(m.id, "old", m.keep, false, true)
            .is_err());
    }

    #[test]
    fn batch_is_atomic_and_reset_and_undo_never_remove_files() {
        let (f, _, m) = fixture();
        let db = &f.repo;
        let before = read(&db.connection, m.id).unwrap();
        let stamp = u64::from_str_radix(&m.sha256[..16], 16).unwrap();
        let one = (m.id as usize, stamp, m.keep, false);
        assert!(db
            .batch_desktop_review(&[one, (m.id as usize, stamp ^ 1, false, true)], Some(false))
            .is_err());
        assert!(read(&db.connection, m.id).unwrap() == before);
        let proposed = db.batch_desktop_review(&[one], Some(false)).unwrap();
        assert!(read(&db.connection, m.id).unwrap().rejected());
        let reset = db
            .batch_desktop_review(&[(m.id as usize, stamp, false, true)], None)
            .unwrap();
        assert!(!read(&db.connection, m.id).unwrap().rejected());
        db.undo_desktop_batch(&reset).unwrap();
        assert!(read(&db.connection, m.id).unwrap().rejected());
        db.undo_desktop_batch(&proposed).unwrap();
        assert!(read(&db.connection, m.id).unwrap() == before);
        assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
    }

    #[test]
    fn human_undo_never_overwrites_a_new_report_on_the_same_pixels() {
        let (f, _, m) = fixture();
        let change = f
            .repo
            .review_from_desktop(m.id, &m.sha256, m.keep, false, true)
            .unwrap();
        let edited = json!({"reason":"Changed by another reviewer"});
        crate::agent::state::save_review(&f.repo, m.id, &m.sha256, "keep", &edited, None).unwrap();
        assert!(f.repo.undo_desktop_review(&change).is_err());
        assert_eq!(
            f.repo.agent_review_value(m.id).unwrap().unwrap()["report"],
            edited
        );
    }
}
