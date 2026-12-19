//! Human-only entry. Neither an actor name nor any JSON parameter can grant
//! this permission in AgentService::execute, on the CLI or in MCP.
use super::{run, AgentService, Command, Result, ServiceReply};
use serde_json::{json, Value};

const POLICY: &str = "desktop-review-v1";

impl crate::catalog::SqliteCatalog {
    /// Record a human decision without moving files or authorizing a purge.
    /// Preserve prior review evidence on the same media revision.
    pub fn reject_from_desktop(&self, id: i64, expected_sha: &str) -> Result<()> {
        use super::{feedback, storage, IngestError};
        use rusqlite::{OptionalExtension, Transaction, TransactionBehavior};
        let _guard = self.media_lock.lock().map_err(|_| IngestError::Storage)?;
        let tx = storage(Transaction::new_unchecked(
            &self.connection,
            TransactionBehavior::Immediate,
        ))?;
        super::require_active(&tx, id)?;
        super::check_scope(&tx, &[id], false)?;
        let media = self.media_by_id(id)?.ok_or_else(super::conflict)?;
        if media.sha256 != expected_sha {
            return Err(feedback(
                "stale_image",
                "图片版本已改变，请刷新后再审核。",
                None,
            ));
        }
        let prior:Option<(String,String,bool)>=storage(tx.query_row(
            "SELECT image_sha256,report,survivor_id IS NOT NULL OR survivor_sha256 IS NOT NULL FROM agent_reviews WHERE media_id=?1",
            [id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional())?;
        let mut report = human_rejection(id, expected_sha);
        if let Some((sha, raw, linked)) = prior {
            if linked {
                return Err(feedback(
                    "linked_review",
                    "请先在相似复核中处理配对关系。",
                    None,
                ));
            }
            if sha != expected_sha {
                return Err(feedback(
                    "stale_image",
                    "图片已更改，请先复核旧审核记录。",
                    None,
                ));
            }
            let previous: Value = storage(serde_json::from_str(&raw))?;
            if human_report(&previous) {
                if let Some(old) = previous.get("previous_review") {
                    report["previous_review"] = old.clone();
                }
            } else {
                report["previous_review"] = previous;
            }
        }
        storage(tx.execute("UPDATE media SET keep=0 WHERE id=?1 AND keep<>0", [id]))?;
        super::super::state::save_review(self, id, expected_sha, "reject", &report, None)?;
        self.audit("desktop_reject", &id.to_string())?;
        storage(tx.commit())
    }
}

impl AgentService {
    /// Read only. The plan binds only eligible rows; submitting any other
    /// scope (including a newly eligible row) fails the normal atomic commit.
    pub fn preview_desktop_recycle(&self, images: &[(i64, String)]) -> Result<ServiceReply> {
        run(
            self,
            Command::Stage {
                media_ids: images.iter().map(|i| i.0).collect(),
                actor: "desktop-human".into(),
                policy_version: POLICY.into(),
                expected_plan_sha256: None,
            },
            Some(images),
            true,
        )
    }

    /// Local gallery-only workflow. Preview the exact displayed IDs and SHA256s,
    /// then confirm the returned plan explicitly. Normal Agent rejects retain
    /// their reports and enter the same guarded transaction as the CLI.
    pub fn desktop_recycle_review(
        &self,
        images: &[(i64, String)],
        expected_plan_sha256: Option<String>,
    ) -> Result<ServiceReply> {
        run(
            self,
            Command::Stage {
                media_ids: images.iter().map(|(id, _)| *id).collect(),
                actor: "desktop-human".into(),
                policy_version: POLICY.into(),
                expected_plan_sha256,
            },
            Some(images),
            false,
        )
    }
}

pub(super) fn human_rejection(id: i64, sha: &str) -> Value {
    json!({
        "media_id":id,
        "expected_sha256":sha,
        "stage":"final",
        "decision":"reject",
        "proposed_decision":"reject",
        "crop_candidate":false,
        "review_origin":POLICY,
        "reason":"人工审核淘汰",
        "model":null
    })
}

pub(super) fn human_report(report: &Value) -> bool {
    report["review_origin"] == POLICY
        && report["model"].is_null()
        && report["curation"].is_null()
        && report["human_override"].is_null()
        && (report["recycle"].is_null()
            || (report["recycle"]["policy_version"] == POLICY
                && report["recycle"]["actor"] == "desktop-human"))
}

pub(super) fn restored(report: &Value) -> bool {
    human_report(report)
        && report["decision"] == "defer"
        && report["recycle"]["restored_at"].is_number()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{
        recycle::tests::{preview, reject, stage},
        tests::{fixture, ok, service},
    };
    use std::fs;

    #[test]
    fn desktop_confirmation_is_reversible_and_cannot_be_claimed_by_a_host() {
        let (mut f, _, m) = fixture();
        let writer = service(&f, true);
        let reader = service(&f, false);
        let images = [(m.id, m.sha256.clone())];
        let files = [
            m.path.clone(),
            m.path.with_extension("tags.txt"),
            m.path.with_extension("txt"),
            m.thumbnail.clone(),
        ];
        let bytes = || {
            files
                .iter()
                .map(|p| fs::read(p).unwrap())
                .collect::<Vec<_>>()
        };
        let before = bytes();
        assert!(writer.execute("recycle",json!({"action":"stage","media_ids":[m.id],"actor":"desktop-human","policy_version":POLICY})).is_error);
        assert!(writer
            .desktop_recycle_review(&[(m.id, "stale".to_owned())], None)
            .is_err());
        for _ in 0..2 {
            let plan = reader
                .desktop_recycle_review(&images, None)
                .unwrap()
                .metadata;
            let sha = plan["plan_sha256"].as_str().unwrap().to_string();
            assert_eq!(plan["applied"], false);
            assert!(reader
                .desktop_recycle_review(&images, Some(sha.clone()))
                .is_err());
            assert!(writer
                .desktop_recycle_review(&images, Some("stale".into()))
                .is_err());
            let held = writer
                .desktop_recycle_review(&images, Some(sha.clone()))
                .unwrap()
                .metadata;
            assert_eq!(held["applied"], true);
            assert_eq!(held["files_deleted"], 0);
            assert!(held["items"][0]["model"].is_null());
            assert!(writer.desktop_recycle_review(&images, Some(sha)).is_err());
            assert!(f
                .repo
                .delete_review_scope(&[m.id].into_iter().collect())
                .is_err());
            assert!(reader.execute("recycle", stage(&[m.id])).is_error);
            let restore = preview(
                &reader,
                json!({"action":"restore","actor":"check","batch_id":held["batch_id"]}),
            );
            let reopened = service(&f, true);
            assert_eq!(
                ok(&reopened, "recycle", restore)["items"][0]["decision"],
                "defer"
            );
            assert_eq!(f.repo.media_by_id(m.id).unwrap().unwrap(), m);
            assert_eq!(bytes(), before);
        }
    }

    #[test]
    fn intervening_agent_review_or_protected_edits_invalidate_human_confirmation() {
        let (mut f, _, m) = fixture();
        let writer = service(&f, true);
        let images = [(m.id, m.sha256.clone())];
        let prepared = writer
            .desktop_recycle_review(&images, None)
            .unwrap()
            .metadata;
        reject(&writer, &m);
        assert!(writer
            .desktop_recycle_review(
                &images,
                Some(prepared["plan_sha256"].as_str().unwrap().to_string())
            )
            .is_err());
        let protected = writer
            .desktop_recycle_review(&images, None)
            .unwrap()
            .metadata;
        assert_eq!(protected["items"][0]["model"], "unit-test");
        f.repo.review_artifact(m.id, "tags").unwrap();
        assert!(writer
            .desktop_recycle_review(
                &images,
                Some(protected["plan_sha256"].as_str().unwrap().to_string())
            )
            .is_err());
        assert!(writer.desktop_recycle_review(&images, None).is_err());
        assert_eq!(
            f.repo.agent_review_value(m.id).unwrap().unwrap()["decision"],
            "reject"
        );
    }
}
