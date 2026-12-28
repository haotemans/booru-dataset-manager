//! A desktop pixel editor reserves one image, never the catalog or an entire
//! job. A closed editor releases its row. A crashed desktop cannot strand it.
use super::{recycle, tools::guidance_error};
use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_domain::ingest::StoredMedia;
use bdm_ports::IngestError;
use rusqlite::{params, TransactionBehavior};
use serde_json::json;
use std::{path::Path, time::Instant};

pub struct DesktopEdit {
    db: rusqlite::Connection,
    id: i64,
    owner: String,
    renewed: Instant,
}

impl DesktopEdit {
    pub fn acquire(path: &Path, id: i64, sha: &str) -> Result<Self, String> {
        let mut repo =
            SqliteCatalog::connect_existing_metadata(path, false).map_err(|e| e.to_string())?;
        // Serialize only the handoff with an Agent already publishing pixels.
        let _lock = repo.media_lock.lock().map_err(|_| "图片暂时不可用。")?;
        let db = &mut repo.connection;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| "正在更新图片，请稍后重试。")?;
        recycle::require_active(&tx, id).map_err(|e| e.to_string())?;
        let owner: String = tx
            .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))
            .map_err(|_| "无法启动编辑保护。")?;
        let inserted = tx
            .execute(
                "INSERT INTO desktop_edit_guard(media_id,owner,expires)
             SELECT id,?2,unixepoch()+90 FROM media
             WHERE id=?1 AND json_extract(metadata,'$.sha256')=?3
             ON CONFLICT(media_id) DO UPDATE SET owner=excluded.owner,expires=excluded.expires
             WHERE desktop_edit_guard.expires<=unixepoch()",
                params![id, owner, sha],
            )
            .map_err(|_| "无法保护当前图片，请稍后重试。")?;
        if inserted != 1 {
            return Err("图片版本已变化或正在另一窗口中编辑。请刷新后重试。".into());
        }
        tx.commit().map_err(|_| "启动编辑保护失败。")?;
        Ok(Self {
            db: repo.connection,
            id,
            owner,
            renewed: Instant::now(),
        })
    }

    pub fn renew(&mut self) -> bool {
        if self.renewed.elapsed().as_secs() < 20 {
            return true;
        }
        match self.db.execute(
            "UPDATE desktop_edit_guard SET expires=unixepoch()+90 WHERE media_id=?1 AND owner=?2",
            params![self.id, self.owner],
        ) {
            Ok(1) => {
                self.renewed = Instant::now();
                true
            }
            Err(_) => self.renewed.elapsed().as_secs() < 80,
            _ => false,
        }
    }
}

impl Drop for DesktopEdit {
    fn drop(&mut self) {
        let _ = self.db.execute(
            "DELETE FROM desktop_edit_guard WHERE media_id=?1 AND owner=?2",
            params![self.id, self.owner],
        );
    }
}

impl SqliteCatalog {
    pub(crate) fn require_unedited(&self, id: i64) -> Result<(), IngestError> {
        let locked: bool = storage(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM desktop_edit_guard WHERE media_id=?1 AND expires>unixepoch())",
            [id],
            |row| row.get(0),
        ))?;
        if locked {
            return Err(guidance_error(
                "media_leased",
                "Desktop editing in progress. Leave this image unchanged and continue other work.",
                json!({"action":"release_and_continue"}),
            ));
        }
        Ok(())
    }

    pub(crate) fn require_agent_crop(&self, media: &StoredMedia) -> Result<(), IngestError> {
        self.require_unedited(media.id)?;
        let rejected: bool = storage(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_reviews
             WHERE media_id=?1 AND image_sha256=?2 AND decision='reject')",
            params![media.id, media.sha256],
            |row| row.get(0),
        ))?;
        if rejected
            || media
                .edit
                .as_ref()
                .is_some_and(|edit| edit.protect_framing())
        {
            return Err(guidance_error(
                "human_review_required",
                "Preserve a hand-framed or rejected image. Do not crop it automatically.",
                json!({"action":"preserve_current_framing"}),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{
        jobs,
        tests::{fixture, ok, service},
    };

    #[test]
    fn a_desktop_edit_blocks_new_claims_and_old_pixel_writes_until_release() {
        let (f, _, m) = fixture();
        let s = service(&f, true);
        let job = ok(
            &s,
            "job_submit",
            json!({"mode":"curate","media_ids":[m.id],"request_id":"guard"}),
        )["job_id"]
            .clone();
        ok(&s, "jobs_tick", json!({}));
        let fence = f.repo.agent_pixel_fence(&m).unwrap();
        let claim = || {
            ok(
                &s,
                "work_claim",
                json!({"job_id":job,"owner":"editor-test"}),
            )
        };
        let mut guard = DesktopEdit::acquire(&s.catalog, m.id, &m.sha256).unwrap();
        assert!(guard.renew());
        assert!(DesktopEdit::acquire(&s.catalog, m.id, &m.sha256).is_err());
        assert!(claim()["items"].as_array().unwrap().is_empty());
        assert!(f.repo.check_pixel_fence(&m, Some(&fence)).is_err());
        drop(guard);
        assert!(f.repo.check_pixel_fence(&m, Some(&fence)).is_ok());
        assert_eq!(claim()["items"][0]["media_id"], m.id);
        assert!(DesktopEdit::acquire(&s.catalog, m.id, "old").is_err());
        assert!(jobs::status(&f.repo, job.as_i64().unwrap()).is_ok());
    }
}
