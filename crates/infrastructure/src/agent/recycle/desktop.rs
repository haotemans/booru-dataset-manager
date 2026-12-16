//! Human-only entry. Neither an actor name nor any JSON parameter can grant
//! this permission in AgentService::execute, on the CLI or in MCP.
use super::{run, AgentService, Command, Result, ServiceReply};
use serde_json::{json, Value};

const POLICY: &str = "desktop-review-v1";

impl AgentService {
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
