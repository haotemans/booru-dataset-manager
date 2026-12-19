//! A JSON request can describe a deletion but cannot authorize one. A trusted
//! native host must present the plan and explicitly consume it after review.
use super::{guidance_error, media, provenance, result, writes};
use crate::{
    agent::{jobs, AgentService, DeleteMediaArgs, DeleteRejectedArgs, ServiceReply, Settings},
    catalog::SqliteCatalog,
    ingest::storage,
};
use bdm_ports::IngestError;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

mod cleanup;
pub(in crate::agent) use cleanup::dispatch as approved_cleanup;
pub use cleanup::CleanupReview;

const APPROVAL_TTL: Duration = Duration::from_secs(300);
const DENIED: &str =
    "Permanent deletion requires a local human review. Neither confirm nor write access is approval.";

fn denied() -> IngestError {
    guidance_error(
        "permission_denied",
        DENIED,
        json!({"action":"request_local_review","level":"L4"}),
    )
}

/// A non-serializable, non-cloneable local review. The request cannot be
/// amended when approving; a fresh session or changed scope requires review.
pub struct DeletionReview {
    session: Weak<Settings>,
    created: Instant,
    request: Request,
    scope: Value,
}

impl DeletionReview {
    /// Only local IDs, hashes and impact information; never source URLs or text.
    pub fn impact(&self) -> &Value {
        &self.scope
    }
}

enum Request {
    Direct(DeleteMediaArgs),
    Rejected(DeleteRejectedArgs),
}

impl Request {
    fn operation(&self) -> &'static str {
        match self {
            Self::Direct(_) => "delete_media",
            Self::Rejected(_) => "delete_rejected",
        }
    }

    fn ids(&self) -> &[i64] {
        match self {
            Self::Direct(a) => &a.media_ids,
            Self::Rejected(a) => &a.media_ids,
        }
    }

    fn validate(&self, settings: &Settings) -> Result<(), IngestError> {
        writes(settings)?;
        let (confirm, model, reason) = match self {
            Self::Direct(a) => (a.confirm, &a.model, &a.reason),
            Self::Rejected(a) => (a.confirm, &a.model, &a.reason),
        };
        provenance(reason, model)?;
        if !confirm {
            return Err(guidance_error(
                "confirmation_required",
                "An explicit request and a separate trusted local approval are required.",
                json!({"action":"request_local_review"}),
            ));
        }
        let ids = self.ids();
        if !(1..=64).contains(&ids.len())
            || ids.iter().any(|id| *id <= 0)
            || ids.iter().collect::<BTreeSet<_>>().len() != ids.len()
        {
            return Err(guidance_error(
                "invalid_arguments",
                "Supply 1 to 64 distinct positive media IDs.",
                json!({"action":"correct_request","fields":["media_ids"]}),
            ));
        }
        if let Self::Direct(a) = self {
            if a.expected_sha256
                .as_ref()
                .is_some_and(|hashes| hashes.len() != ids.len())
                || a.survivor_id.is_some_and(|id| id <= 0 || ids.contains(&id))
            {
                return Err(guidance_error(
                    "invalid_arguments",
                    "Check survivor_id and supply one expected hash per target if provided.",
                    json!({"action":"correct_request","fields":["expected_sha256","survivor_id"]}),
                ));
            }
        }
        Ok(())
    }

    /// Called under the existing cross-process media lock, at planning and
    /// immediately before execution. Do not let recovery drain an old journal.
    fn snapshot(&self, repo: &SqliteCatalog, settings: &Settings) -> Result<Value, IngestError> {
        let pending: bool = storage(repo.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM deletion_journal)",
            [],
            |row| row.get(0),
        ))?;
        if pending {
            return Err(guidance_error(
                "recovery_required",
                "An interrupted deletion must be reviewed first.",
                json!({"action":"request_local_review"}),
            ));
        }
        let mut targets = BTreeMap::new();
        let mut survivors: BTreeMap<i64, Value> = BTreeMap::new();
        for (index, &id) in self.ids().iter().enumerate() {
            let (expected, survivor, survivor_sha) = match self {
                Self::Direct(a) => (
                    a.expected_sha256
                        .as_ref()
                        .map(|hashes| hashes[index].clone()),
                    a.survivor_id,
                    None,
                ),
                Self::Rejected(_) => {
                    let row: Option<(String, Option<i64>, Option<String>)> = storage(
                        repo.connection
                            .query_row(
                                "SELECT image_sha256,survivor_id,survivor_sha256 FROM agent_reviews
                         WHERE media_id=?1 AND decision='reject'",
                                [id],
                                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                            )
                            .optional(),
                    )?;
                    let (sha, keep, keep_sha) = row.ok_or(IngestError::Integrity)?;
                    if keep.is_some() != keep_sha.is_some() {
                        return Err(IngestError::Integrity);
                    }
                    (Some(sha), keep, keep_sha)
                }
            };
            let mut target = impact(repo, settings, id, expected.as_deref())?;
            target["survivor_id"] = json!(survivor);
            targets.insert(id, target);
            if let Some(keep) = survivor {
                if keep <= 0 || self.ids().contains(&keep) {
                    return Err(IngestError::Integrity);
                }
                if let Some(retained) = survivors.get(&keep) {
                    if survivor_sha
                        .as_deref()
                        .is_some_and(|sha| retained["sha256"] != sha)
                    {
                        return Err(IngestError::Integrity);
                    }
                } else {
                    survivors.insert(keep, impact(repo, settings, keep, survivor_sha.as_deref())?);
                }
            }
        }
        Ok(json!({"operation":self.operation(),"targets":targets,"survivors":survivors}))
    }
}

fn impact(
    repo: &SqliteCatalog,
    settings: &Settings,
    id: i64,
    expected: Option<&str>,
) -> Result<Value, IngestError> {
    // Even when a legacy request omits the digest, enforce active leases and
    // bind the approval to pixels read from the managed library.
    let item = repo.media_by_id(id)?.ok_or(IngestError::InvalidMedia)?;
    let item = media(repo, settings, id, Some(expected.unwrap_or(&item.sha256)))?;
    let mut query = storage(repo.connection.prepare(
        "SELECT provider,post_id FROM media_sources WHERE media_id=?1 ORDER BY provider,post_id LIMIT 257"
    ))?;
    let sources = storage(
        query
            .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>()),
    )?;
    if sources.len() > 256 {
        return Err(IngestError::Integrity);
    }
    Ok(
        json!({"sha256":item.sha256,"original_sha256":item.source_sha256,
        "keep":item.keep,"collections":item.collections,"sources":sources,
        "annotation_revision":jobs::annotation_revision(repo,&item)?,
        "metadata_revision":jobs::digest(&json!(item))}),
    )
}

impl AgentService {
    /// Trusted native UI only. Never register these functions as JSON tools.
    pub fn review_deletion(
        &self,
        operation: &str,
        input: Value,
    ) -> Result<DeletionReview, IngestError> {
        let request = match operation {
            "delete_media" => Request::Direct(
                serde_json::from_value(input).map_err(|_| IngestError::InvalidMedia)?,
            ),
            "delete_rejected" => Request::Rejected(
                serde_json::from_value(input).map_err(|_| IngestError::InvalidMedia)?,
            ),
            _ => return Err(denied()),
        };
        request.validate(&self.settings)?;
        let repo = self.connection(true)?;
        let _guard = repo.media_lock.lock().map_err(|_| IngestError::Storage)?;
        let scope = request.snapshot(&repo, &self.settings)?;
        Ok(DeletionReview {
            session: Arc::downgrade(&self.settings),
            created: Instant::now(),
            request,
            scope,
        })
    }

    /// A host consumes the exact plan by value after explicit confirmation.
    /// Never run this automatically in response to a tool request.
    pub fn approve_deletion(&self, review: DeletionReview) -> Result<ServiceReply, IngestError> {
        if !Weak::ptr_eq(&review.session, &Arc::downgrade(&self.settings))
            || review.created.elapsed() >= APPROVAL_TTL
        {
            return Err(denied());
        }
        let mut repo = self.connection(false)?;
        let lock = repo.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        let request = review.request;
        let current = request.snapshot(&repo, &self.settings)?;
        if current != review.scope || review.created.elapsed() >= APPROVAL_TTL {
            return Err(denied());
        }
        let ids = request.ids().iter().copied().collect::<BTreeSet<_>>();
        let mut receipt =
            json!({"deleted_ids":ids,"deleted_count":ids.len(),"files_deleted":ids.len()});
        let audit = json!({"actor":"local_host","level":"L4","operation":request.operation(),
            "media_ids":ids,"approval_scope_sha256":jobs::digest(&current)});
        repo.audit("agent_delete_approval_intent", &audit.to_string())?;
        let action = match request {
            Request::Direct(a) => {
                repo.delete_media_locked(
                    &ids,
                    a.survivor_id,
                    "local host approved explicit scope",
                )?;
                receipt["survivor_id"] = json!(a.survivor_id);
                "agent_delete_media"
            }
            Request::Rejected(_) => {
                repo.delete_review_scope_locked(&ids)?;
                "agent_delete_rejected"
            }
        };
        repo.audit(action, &audit.to_string())?;
        Ok(result(receipt))
    }
}

// Do not query image IDs on untrusted requests, even if the client claims
// authorization. Standalone CLI and MCP never receive the native capability.
fn reject(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    request: Request,
) -> Result<ServiceReply, IngestError> {
    request.validate(settings)?;
    let tx = storage(repo.connection.transaction())?;
    let record = json!({"actor":"agent","level":"L4","operation":request.operation(),
        "count":request.ids().len(),"result":"permission_denied"});
    storage(tx.execute(
        "INSERT INTO audit_log(action,metadata) VALUES('agent_delete_denied',?1)",
        [record.to_string()],
    ))?;
    // One new record, at most one eviction. The id lookup does not delete or
    // rescan unrelated history at the start of the table on every denial.
    storage(tx.execute(
        "DELETE FROM audit_log WHERE id = (
            SELECT id FROM audit_log WHERE action='agent_delete_denied'
            ORDER BY id DESC LIMIT 1 OFFSET 128
        )",
        [],
    ))?;
    storage(tx.commit())?;
    Err(denied())
}

pub(in crate::agent) fn delete_rejected(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: DeleteRejectedArgs,
) -> Result<ServiceReply, IngestError> {
    reject(repo, settings, Request::Rejected(args))
}
pub(in crate::agent) fn delete_media(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: DeleteMediaArgs,
) -> Result<ServiceReply, IngestError> {
    reject(repo, settings, Request::Direct(args))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tests::{fixture, service, start_work};
    use std::fs;

    fn direct(id: i64) -> Value {
        json!({"confirm":true,"media_ids":[id],"reason":"private note","model":"private actor"})
    }

    #[test]
    fn native_confirmation_is_session_bound_and_rechecks_exact_scope() {
        let (f, _, m) = fixture();
        let s = service(&f, true);
        let plan = || s.review_deletion("delete_media", direct(m.id)).unwrap();
        let before = fs::read(&m.path).unwrap();
        assert!(service(&f, false)
            .review_deletion("delete_media", direct(m.id))
            .is_err());
        assert!(s.review_deletion("delete_rejected", direct(m.id)).is_err());
        let mut stale = direct(m.id);
        stale["expected_sha256"] = json!(["out-of-date"]);
        assert!(s.review_deletion("delete_media", stale).is_err());
        let mut duplicate = direct(m.id);
        duplicate["media_ids"] = json!([m.id, m.id]);
        assert!(s.review_deletion("delete_media", duplicate).is_err());
        let other = service(&f, true);
        assert!(other.approve_deletion(plan()).is_err());
        let mut expired = plan();
        expired.created -= APPROVAL_TTL;
        assert!(s.approve_deletion(expired).is_err());
        let reviewed = plan();
        assert!(!reviewed.impact().to_string().contains("private"));
        assert_eq!(
            reviewed.impact()["targets"][m.id.to_string()]["sha256"],
            m.sha256
        );
        fs::write(m.path.with_extension("txt"), b"human changed the caption").unwrap();
        assert!(s.approve_deletion(reviewed).is_err());
        let reviewed = plan();
        f.repo.connection.execute(
            "INSERT INTO media_sources(provider,post_id,media_id,metadata) VALUES('pixiv',?1,?2,'{}')",
            [m.post.id,m.id],
        ).unwrap();
        assert!(s.approve_deletion(reviewed).is_err());
        let reviewed = plan();
        f.repo
            .connection
            .execute("DELETE FROM collection_media WHERE media_id=?1", [m.id])
            .unwrap();
        assert!(s.approve_deletion(reviewed).is_err());
        assert_eq!(fs::read(&m.path).unwrap(), before);
        assert_eq!(
            fs::read(m.path.with_extension("txt")).unwrap(),
            b"human changed the caption"
        );
        assert!(f.repo.media_by_id(m.id).unwrap().is_some());
    }

    #[test]
    fn activation_of_a_lease_or_cancelled_rejection_invalidates_review() {
        let (mut f, _, m) = fixture();
        let host = service(&f, true);
        crate::agent::state::save_review(&f.repo, m.id, &m.sha256, "reject", &json!({}), None)
            .unwrap();
        let rejected = host
            .review_deletion("delete_rejected", direct(m.id))
            .unwrap();
        f.repo
            .clear_agent_rejections(&BTreeSet::from([m.id]))
            .unwrap();
        assert!(host.approve_deletion(rejected).is_err());
        let pending = host.review_deletion("delete_media", direct(m.id)).unwrap();
        let _lease = start_work(&f, m.id, "annotate");
        assert!(host.approve_deletion(pending).is_err());
        assert!(host.review_deletion("delete_media", direct(m.id)).is_err());
        assert!(m.path.is_file());
    }

    #[test]
    fn permission_audit_is_bounded_and_never_clears_unrelated_history() {
        let (mut f, settings, m) = fixture();
        f.repo.audit("qa_unrelated", "must_survive").unwrap();
        for _ in 0..131 {
            let args = serde_json::from_value(direct(m.id)).unwrap();
            assert!(delete_media(&mut f.repo, &settings, args).is_err());
        }
        let counts: (i64, i64) = f
            .repo
            .connection
            .query_row(
                "SELECT sum(action='agent_delete_denied'),sum(action='qa_unrelated')
             FROM audit_log",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(counts, (128, 1));
        assert!(m.path.is_file());
    }

    #[test]
    fn cli_core_and_typed_mcp_cannot_grant_themselves_deletion() {
        use crate::agent::AgentServer;
        use rmcp::handler::server::wrapper::Parameters;
        let (f, _, m) = fixture();
        let server = AgentServer::open(
            &f.directory.path().join("catalog.sqlite3"),
            f.directory.path(),
            &f.directory.path().join("library"),
            true,
        )
        .unwrap();
        crate::agent::state::save_review(&f.repo, m.id, &m.sha256, "reject", &json!({}), None)
            .unwrap();
        let before = fs::read(&m.path).unwrap();
        let request = direct(m.id);
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(async {
            let direct = server
                .bdm_delete_media(Parameters(serde_json::from_value(request.clone()).unwrap()))
                .await;
            let rejected = server
                .bdm_delete_rejected(Parameters(serde_json::from_value(request.clone()).unwrap()))
                .await;
            for reply in [direct, rejected] {
                let json = serde_json::to_value(reply).unwrap();
                assert_eq!(json["isError"], true);
                let metadata: Value =
                    serde_json::from_str(json["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(metadata["code"], "permission_denied");
            }
        });
        for op in ["delete_media", "delete_rejected"] {
            let mut forged = request.clone();
            forged["approval"] = json!(true);
            assert!(server.service.execute(op, forged).is_error);
            let denial = server.service.execute(op, request.clone());
            assert!(denial.is_error);
            assert_eq!(denial.metadata["code"], "permission_denied");
        }
        assert_eq!(fs::read(&m.path).unwrap(), before);
        assert!(f.repo.media_by_id(m.id).unwrap().is_some());
        let (denied,raw):(i64,String)=f.repo.connection.query_row(
            "SELECT count(*),group_concat(metadata) FROM audit_log WHERE action='agent_delete_denied'",
            [], |r|Ok((r.get(0)?,r.get(1)?))
        ).unwrap();
        assert_eq!(denied, 4);
        assert!(!raw.contains("private"));
    }
}
