//! Logical quarantine. No file moves, no purging, no new path supplied by callers.
//! An ordinary final reject is still just a review proposal until explicitly staged.
mod desktop;
pub(super) use desktop::human_report as desktop_verdict;
mod verdict;
pub use verdict::DesktopDecision;
mod guard;
pub(crate) mod purge;
use super::{contract::feedback, jobs, AgentService, ServiceReply};
use crate::{catalog::SqliteCatalog, ingest::storage, workflows};
use bdm_ports::IngestError;
use rmcp::schemars;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeSet, fs, path::Path};

type Result<T> = std::result::Result<T, IngestError>;
const MAX: usize = 64;

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(extend("type" = "object"))]
pub(super) enum Command {
    /// Keyset pagination over currently held images, optionally within one batch.
    List {
        #[serde(default)]
        after_id: i64,
        limit: Option<usize>,
        batch_id: Option<String>,
    },
    /// Preview up to 64 ordinary final rejects. Echo the exact plan SHA to commit.
    Stage {
        media_ids: Vec<i64>,
        actor: String,
        policy_version: String,
        expected_plan_sha256: Option<String>,
    },
    /// Supply either media_ids or batch_id. Restores to defer, never to approved.
    Restore {
        media_ids: Option<Vec<i64>>,
        batch_id: Option<String>,
        actor: String,
        expected_plan_sha256: Option<String>,
    },
}

fn conflict() -> IngestError {
    feedback(
        "invalid_transition",
        "审核状态或关联已改变，请刷新并重新审核。",
        None,
    )
}

fn invalid() -> IngestError {
    feedback("invalid_arguments","Use 1..64 distinct positive IDs or one restore batch, a named actor and a policy version for stage.",None)
}

pub(crate) fn require_active(db: &Connection, id: i64) -> Result<()> {
    // A deletion hold is independent of reversible review quarantine. Both
    // checks use primary keys and one SQLite snapshot, including old intents
    // not yet converted to ReviewRequiredV1 by startup recovery.
    let (recycled, interrupted): (bool, bool) = storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_reviews WHERE media_id=?1 AND decision='recycled'),
                EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=?1)",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ))?;
    if interrupted {
        return Err(feedback(
            "recovery_required",
            "图片有中断的删除记录。请先核对原图、来源和文本，再解除挂起。",
            Some(json!({"reason":"deletion_review_required"})),
        ));
    }
    if recycled {
        return Err(feedback(
            "invalid_transition",
            "Restore the recycled image before editing, queuing or deleting it.",
            Some(json!({"operation":"recycle","action":"list"})),
        ));
    }
    Ok(())
}

fn batch_valid(batch: &str) -> bool {
    batch.len() == 32
        && batch
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn named(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 128
        && text.trim() == text
        && !text.chars().any(char::is_control)
}

fn held_page(
    db: &Connection,
    after: i64,
    batch: Option<&str>,
    limit: usize,
) -> Result<Vec<(i64, Value)>> {
    if after < 0 || !(1..=MAX).contains(&limit) || batch.is_some_and(|b| !batch_valid(b)) {
        return Err(invalid());
    }
    let mut query = storage(db.prepare(
        "SELECT media_id, report FROM agent_reviews
         WHERE decision='recycled' AND media_id>?1
           AND (?2 IS NULL OR json_extract(report,'$.recycle.batch_id')=?2)
         ORDER BY media_id LIMIT ?3",
    ))?;
    let mut rows = storage(query.query(params![after, batch, limit + 1]))?;
    let mut result = Vec::new();
    while let Some(row) = storage(rows.next())? {
        let report: String = storage(row.get(1))?;
        result.push((
            storage(row.get(0))?,
            storage(serde_json::from_str(&report))?,
        ));
    }
    Ok(result)
}

fn summary(id: i64, report: &Value) -> Value {
    json!({"media_id":id,"image_sha256":report["expected_sha256"],"decision":report["decision"],"reason":report["reason"],"model":report["model"],"recycle":report["recycle"]})
}

fn validate_ids(ids: &[i64], max: usize) -> Result<()> {
    if ids.is_empty()
        || ids.len() > max
        || ids.iter().any(|&id| id <= 0)
        || ids.iter().collect::<BTreeSet<_>>().len() != ids.len()
    {
        return Err(invalid());
    }
    Ok(())
}
/// Keep the common case to a bounded set query. A person's own scope settles
/// its pair relations when it commits instead of being sent back for review.
fn check_scope(db: &Connection, ids: &[i64], stage: bool, human: bool) -> Result<()> {
    validate_ids(ids, MAX)?;
    let ids = storage(serde_json::to_string(ids))?;
    let active:bool=storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_work WHERE media_id IN (SELECT value FROM json_each(?1))
          AND (busy<>0 OR lease IS NOT NULL OR stage NOT IN ('completed','review','deferred','cancelled')))",
        [&ids], |r|r.get(0)))?;
    if active {
        return Err(feedback(
            "media_leased",
            "任务占用中，请等待任务结束或解除占用。",
            None,
        ));
    }
    if stage {
        if !human {
            let linked:bool=storage(db.query_row(
                "WITH scope AS (SELECT value FROM json_each(?1))
             SELECT EXISTS(SELECT 1 FROM duplicate_candidates WHERE first_id IN scope OR second_id IN scope)
             OR EXISTS(SELECT 1 FROM agent_reviews WHERE survivor_id IN scope)",
                [&ids],|r|r.get(0)))?;
            if linked {
                return Err(feedback(
                    "invalid_transition",
                    "存在相似图或保留图关联，请先复核配对。",
                    None,
                ));
            }
        }
        let datasets:bool=storage(db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='virtual_dataset_members')",[],|r|r.get(0)))?;
        if datasets && storage(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM virtual_dataset_members WHERE media_id IN (SELECT value FROM json_each(?1)))",
            [&ids], |r|r.get::<_,bool>(0)))? {
            return Err(feedback("invalid_transition","已加入数据集，请先移出数据集。",None));
        }
    }
    Ok(())
}

/// An ordinary final rejection that needs no person to vouch for it.
fn final_reject(report: &Value, id: i64, sha: &str) -> bool {
    report["media_id"] == id
        && report["stage"] == "final"
        && report["decision"] == "reject"
        && report["proposed_decision"] == "reject"
        && report["expected_sha256"] == sha
        && report["crop_candidate"] == false
        && report["model"].is_string()
        && report["human_override"].is_null()
        && report["reason"].is_string()
}

fn inspect(
    repo: &SqliteCatalog,
    root: &Path,
    id: i64,
    stage: bool,
    desktop_sha: Option<&str>,
) -> Result<(Value, String)> {
    let db = &repo.connection;
    let human = desktop_sha.is_some();
    let decision = if stage { "reject" } else { "recycled" };
    let media = repo.media_by_id(id)?.ok_or_else(conflict)?;
    if desktop_sha.is_some_and(|s| s != media.sha256) {
        return Err(if human {
            feedback("stale_image", "图片版本已改变，请刷新后重试。", None)
        } else {
            conflict()
        });
    }
    if storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=?1)",
        [id],
        |r| r.get::<_, bool>(0),
    ))? {
        return Err(if human {
            feedback(
                "recovery_required",
                "图片有中断的删除记录，请先处理挂起。",
                None,
            )
        } else {
            conflict()
        });
    }
    // A batch never touches what its owner approved.
    if human && media.keep {
        return Err(feedback("approved", "已通过，未改动。", None));
    }
    let record: Option<(String, String, String, bool)> = storage(
        db.query_row(
            "SELECT image_sha256,report,decision,survivor_id IS NOT NULL OR survivor_sha256 IS NOT NULL
             FROM agent_reviews WHERE media_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional(),
    )?;
    let (sha, report) = match record {
        Some((sha, raw, current, linked)) => {
            let previous: Value = storage(serde_json::from_str(&raw))?;
            let mut report = previous.clone();
            // A person's rejection is final for anything they have not approved:
            // pair choices, deferrals and other conclusions all yield to it.
            let ordinary =
                !linked && (desktop::human_report(&report) || final_reject(&report, id, &sha));
            if human && stage && current != "recycled" && !(current == decision && ordinary) {
                let mut own = desktop::human_rejection(id, &media.sha256);
                desktop::carry_previous(&mut own, &previous);
                (media.sha256.clone(), own)
            } else if current != decision || linked {
                // The human may reconsider their own earlier restoration. Never
                // relabel an Agent defer, special-use or identity conflict.
                if !stage
                    || desktop_sha.is_none()
                    || current != "defer"
                    || !desktop::restored(&report)
                {
                    return Err(conflict());
                }
                report["decision"] = json!("reject");
                (sha, report)
            } else {
                (sha, report)
            }
        }
        None if stage && human => (
            media.sha256.clone(),
            desktop::human_rejection(id, &media.sha256),
        ),
        _ => return Err(conflict()),
    };
    if media.keep
        || report["media_id"] != id
        || report["stage"] != "final"
        || report["decision"] != decision
        || report["proposed_decision"] != "reject"
        || report["expected_sha256"] != sha
        || report["crop_candidate"] != false
        || !(report["model"].is_string()
            || ((!stage || desktop_sha.is_some()) && desktop::human_report(&report)))
        || (stage && report["human_override"].is_object())
        || !report["reason"].is_string()
        || (!stage
            && !report["recycle"]["batch_id"]
                .as_str()
                .is_some_and(batch_valid))
    {
        return Err(conflict());
    }
    // A person decides by looking at the image, so an edit or an annotation is
    // never a reason to refuse them. The external flow still protects them.
    if stage && !human && (media.edit.is_some() || !media.character_override.is_empty() || storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM text_artifacts WHERE media_id=?1 AND is_current=1
            AND (reviewed=1 OR provenance!='local-normalization-v1'))
         OR EXISTS(SELECT 1 FROM media_quality WHERE media_id=?1 AND coalesce(provenance,'{}')!='{}')",
        [id],|r|r.get::<_,bool>(0)))?) {
        return Err(feedback("invalid_transition","有人工编辑或标注，请先打开图片按 S 确认拒绝。",None));
    }
    if desktop_sha.is_some() && !media.path.is_file() {
        return Err(feedback(
            "missing_image",
            "原图不可用，请检查磁盘及文件位置。",
            None,
        ));
    }
    if media.sha256 != sha
        || !storage(media.path.canonicalize())?.starts_with(root)
        || !workflows::matches_working_file(&media)
    {
        return Err(feedback(
            "stale_image",
            "图片内容或路径发生变化，请刷新核对。",
            None,
        ));
    }
    for ext in ["txt", "tags.txt"] {
        if !fs::symlink_metadata(media.path.with_extension(ext))
            .is_ok_and(|m| m.is_file() && m.len() <= 65536)
        {
            return Err(if desktop_sha.is_some() {
                feedback(
                    "sidecar_unavailable",
                    if ext == "txt" {
                        "TXT 缺失、非普通文件或超过 64 KiB，请检查。"
                    } else {
                        "tags.txt 缺失、非普通文件或超过 64 KiB，请检查。"
                    },
                    None,
                )
            } else {
                conflict()
            });
        }
    }
    workflows::verify_delete_text(db, &media)?;
    let mut sources=storage(db.prepare("SELECT provider,post_id FROM media_sources WHERE media_id=?1 ORDER BY provider,post_id LIMIT 257"))?;
    let keys: Vec<(String, i64)> = storage(
        sources
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .and_then(|rows| rows.collect()),
    )?;
    if keys.len() > 256 {
        return Err(conflict());
    }
    let revision = jobs::digest(&json!([
        media,
        keys,
        report,
        jobs::annotation_revision(repo, &media)?
    ]));
    Ok((report, revision))
}

pub(super) fn dispatch(service: &AgentService, command: Command) -> Result<ServiceReply> {
    run(service, command, None, false)
}

fn run(
    service: &AgentService,
    command: Command,
    desktop: Option<&[(i64, String)]>,
    explain: bool,
) -> Result<ServiceReply> {
    let (media_ids, batch, actor, policy, expected) = match command {
        Command::List {
            after_id,
            limit,
            batch_id,
        } => {
            let repo = service.connection(true)?;
            let limit = limit.unwrap_or(24);
            let rows = held_page(&repo.connection, after_id, batch_id.as_deref(), limit)?;
            let items = rows
                .iter()
                .take(limit)
                .map(|(id, r)| summary(*id, r))
                .collect::<Vec<_>>();
            let next = (rows.len() > limit).then(|| rows[limit - 1].0);
            return Ok(ServiceReply::success(
                json!({"items":items,"next_after_id":next}),
            ));
        }
        Command::Stage {
            media_ids,
            actor,
            policy_version,
            expected_plan_sha256,
        } => (
            Some(media_ids),
            None,
            actor,
            Some(policy_version),
            expected_plan_sha256,
        ),
        Command::Restore {
            media_ids,
            batch_id,
            actor,
            expected_plan_sha256,
        } => (media_ids, batch_id, actor, None, expected_plan_sha256),
    };
    if !named(&actor)
        || policy.as_deref().is_some_and(|v| !named(v))
        || media_ids.is_some() == batch.is_some()
    {
        return Err(invalid());
    }
    let stage = policy.is_some();
    let write = expected.is_some();
    if write && !service.settings.writes {
        return Err(feedback(
            "read_only",
            "Recycle changes require a write-enabled host.",
            None,
        ));
    }
    let repo = service.connection(!write)?;
    let _guard = if write {
        Some(repo.media_lock.lock().map_err(|_| IngestError::Storage)?)
    } else {
        None
    };
    let tx = storage(Transaction::new_unchecked(
        &repo.connection,
        if write {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        },
    ))?;
    let ids = match media_ids {
        Some(ids) => ids,
        None => held_page(&tx, 0, batch.as_deref(), MAX)?
            .into_iter()
            .map(|(id, _)| id)
            .collect(),
    };
    let partial = explain && !write && stage && desktop.is_some();
    let human = desktop.is_some();
    let scope = check_scope(&tx, &ids, stage, human);
    let individual = partial
        && matches!(
            &scope,
            Err(IngestError::Feedback {
                code: "media_leased" | "invalid_transition",
                ..
            })
        );
    if !individual {
        scope?;
    }
    let mut evidence = Vec::new();
    let mut rows = Vec::new();
    let mut blocked = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        let desktop_sha = desktop.map(|items| items[index].1.as_str());
        let item = (|| {
            if individual {
                check_scope(&tx, &[*id], stage, human)?;
            }
            inspect(
                &repo,
                &service.settings.library_root,
                *id,
                stage,
                desktop_sha,
            )
        })();
        match item {
            Ok((report, revision)) => {
                evidence.push(revision);
                rows.push((*id, report));
            }
            Err(e) if partial => {
                let (code, message) = match e {
                    IngestError::Feedback { code, message, .. } => (code, message),
                    IngestError::Integrity => ("integrity", "文件校验失败，请核对原图和 TXT。"),
                    other => return Err(other),
                };
                blocked.push(json!({"media_id":id,"code":code,"message":message}));
            }
            Err(e) => return Err(e),
        }
    }
    let ids = rows.iter().map(|(id, _)| *id).collect::<Vec<_>>();
    let action = if stage {
        "recycle_stage"
    } else {
        "recycle_restore"
    };
    let plan = jobs::digest(&json!([
        "logical-recycle-v1",
        action,
        batch,
        actor,
        policy,
        ids,
        evidence
    ]));
    let mut batch_id = batch;
    if let Some(expected) = expected {
        if expected != plan {
            return Err(feedback(
                "annotation_conflict",
                "The recycle plan changed. Preview this scope again.",
                None,
            ));
        }
        if stage {
            batch_id = Some(storage(tx.query_row(
                "SELECT lower(hex(randomblob(16)))",
                [],
                |r| r.get(0),
            ))?);
        }
        let restore_sql = guard::before(&tx, stage)?;
        if stage && human {
            // A person's rejection settles its relations. Nothing may point at
            // a held image, and no pair of theirs waits for a decision.
            for (id, _) in &rows {
                storage(tx.execute(
                    "DELETE FROM duplicate_candidates WHERE first_id=?1 OR second_id=?1",
                    [id],
                ))?;
                storage(tx.execute(
                    "UPDATE agent_reviews SET survivor_id=NULL,survivor_sha256=NULL
                     WHERE survivor_id=?1 AND decision<>'recycled'",
                    [id],
                ))?;
            }
        }
        let now = jobs::now();
        for (id, report) in &mut rows {
            if stage {
                report["decision"] = json!("recycled");
                report["recycle"] = json!({"batch_id":batch_id,"actor":actor,"policy_version":policy,"staged_at":now});
            } else {
                report["decision"] = json!("defer");
                report["recycle"]["restored_by"] = json!(actor);
                report["recycle"]["restored_at"] = json!(now);
            }
            if stage && desktop.is_some() && desktop::human_report(report) {
                // No intermediate "reject" is visible or actionable to other clients.
                let sha = report["expected_sha256"].as_str().ok_or_else(conflict)?;
                super::state::save_review(&repo, *id, sha, "recycled", report, None)?;
                continue;
            }
            if storage(tx.execute(
                "UPDATE agent_reviews SET decision=?2,report=?3 WHERE media_id=?1 AND decision=?4",
                params![
                    *id,
                    report["decision"].as_str(),
                    report.to_string(),
                    if stage { "reject" } else { "recycled" }
                ],
            ))? != 1
            {
                return Err(conflict());
            }
        }
        guard::after(&tx, restore_sql)?;
    }
    let items = rows
        .iter()
        .map(|(id, r)| summary(*id, r))
        .collect::<Vec<_>>();
    let mut reply = json!({"applied":write,"action":action,"plan_sha256":plan,"batch_id":batch_id,"actor":actor,"items":items,"files_deleted":0});
    if partial {
        reply["blocked"] = json!(blocked);
    }
    if write {
        repo.audit(action, &reply.to_string())?;
    }
    storage(tx.commit())?;
    Ok(ServiceReply::success(reply))
}

#[cfg(test)]
mod tests;
