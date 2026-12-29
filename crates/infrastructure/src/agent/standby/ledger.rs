//! The reservation, immutable input fingerprints and request id are committed
//! together before transmission. GET settlement never constructs a new inference.
use super::*;
use provider::Answer;
use runner::Lease;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub request_id: String,
    pub media: Option<i64>,
    pub model: String,
    pub stage: String,
    pub status: String,
    pub due: i64,
    pub updated: i64,
    pub checks: u32,
    pub reserved: Option<u64>,
    pub paid: Option<u64>,
}
impl Receipt {
    pub fn label(&self) -> &'static str {
        match self.status.as_str() {
            "sent" => "请求处理中",
            "pending" if self.paid.is_some() => "已结算，结果待找回",
            "pending" => "扣费待核对",
            "checking" => "正在查账",
            "retrieving" => "核验成图与版本",
            "lost" => "已扣费，结果丢失",
            "saved" => "已保存",
            "proposed" => "待对比裁剪预览",
            "declined" => "裁剪未通过，保留当前构图",
            "reapproved" => "已同意重新调用",
            "stale" => "版本已变更，未写入",
            "invalid" => "结果需复核",
            "retry" => "未执行，等待重试",
            "stopped" => "重试已用完",
            "partial" => "已保存部分结果",
            "released" => "预留已释放",
            _ => "待核对",
        }
    }
}
pub fn receipts(repo: &SqliteCatalog, job: i64) -> Result<Vec<Receipt>> {
    if !installed(&repo.connection)? {
        return Ok(Vec::new());
    }
    let mut q=storage(repo.connection.prepare(
        "SELECT p.request_id,w.media_id,a.requested_model,a.stage,p.status,p.due,p.updated,p.checks,
         r.microusd,json_extract(a.outcome,'$.usage.cost_microusd')
         FROM agent_vision_attempts a JOIN agent_provider_receipts p ON p.request_id=a.request_id
         LEFT JOIN agent_vision_reservations r ON r.request_id=a.request_id
         LEFT JOIN agent_work w ON w.id=a.work_id AND w.job_id=a.job_id WHERE a.job_id=?1
         ORDER BY p.status IN ('pending','checking','lost','stale','invalid','stopped','retrieving') DESC,p.updated DESC,p.request_id"))?;
    let rows = storage(q.query_map([job], |r| {
        Ok(Receipt {
            request_id: r.get(0)?,
            media: r.get(1)?,
            model: r.get(2)?,
            stage: r.get(3)?,
            status: r.get(4)?,
            due: r.get(5)?,
            updated: r.get(6)?,
            checks: r.get(7)?,
            reserved: r.get(8)?,
            paid: r.get(9)?,
        })
    }))?;
    storage(rows.collect())
}

pub(super) fn reserve(
    service: &AgentService,
    l: &Lease,
    p: &Profile,
    id: &str,
    view: &ServiceReply,
) -> Result<budget::Dispatch> {
    let mut repo = service.scoped_recipe_connection(false)?;
    let tx = storage(
        repo.connection
            .transaction_with_behavior(TransactionBehavior::Immediate),
    )?;
    let s = state(&tx, l.job)?;
    if s.revision != l.policy_revision
        || !l.authorized(&tx, &s)?
        || provider::resolve(&service.settings.project_root, &p.id, &p.binding())? != *p
    {
        return Err(fail(
            "authorization_changed",
            "Batch, scope or profile changed before sending",
        ));
    }
    let caps = budget::read(&tx, l.job)?.limits;
    if !p.is_local() && caps.calls.is_none() && caps.microusd.is_none() {
        return Ok(budget::Dispatch::NoQuote);
    }
    let ctx = &view.metadata["vision_context"];
    let task = match l.stage.as_str() {
        "crop" => "crop",
        "triage" | "final" => "screening",
        _ => ["caption", "tags", "bbox", "review"]
            .into_iter()
            .find(|k| ctx["routes"][k].is_object())
            .ok_or(IngestError::Integrity)?,
    };
    let header = json!({"job_id":l.job,"request_id":id,"task":task,"model":p.model,"vision_context":ctx,
        "display_preview":{"byte_length":view.image.as_ref().ok_or(IngestError::InvalidMedia)?.bytes.len()},"max_cost_microusd":p.max_cost_microusd});
    let result = AgentService::reserve_call(&tx, &l.item, &header, 0, 0, &[], OWNER)?;
    if result != budget::Dispatch::Ready {
        return Ok(result);
    }
    let now = jobs::now();
    storage(tx.execute(
        "INSERT INTO agent_provider_receipts(request_id,profile,binding,sha,revision,locks,status,due,updated,operation,policy_revision)
         VALUES(?1,?2,?3,?4,?5,?6,'sent',?7,?8,?9,?10)",
        params![id,p.id,p.binding(),l.item["expected_sha256"].as_str(),l.revision,l.locks,now+i64::from(p.timeout_seconds)+60,now,l.operation(),s.revision]))?;
    storage(tx.execute(
        "UPDATE agent_vision_attempts SET state='sent' WHERE request_id=?1 AND state='prepared'",
        [id],
    ))?;
    storage(tx.commit())?;
    Ok(result)
}

pub(super) fn due(repo: &SqliteCatalog, job: Option<i64>) -> Result<Option<(i64, String)>> {
    storage(repo.connection.query_row(
        "SELECT a.job_id,p.request_id FROM agent_provider_receipts p JOIN agent_vision_attempts a ON a.request_id=p.request_id
         JOIN agent_jobs j ON j.id=a.job_id
         WHERE p.status IN ('sent','pending','checking','retrieving') AND p.due>0 AND p.due<=?1
          AND (?2 IS NULL OR a.job_id=?2) AND j.state NOT IN ('paused','cancelled')
         ORDER BY p.due LIMIT 1",params![jobs::now(),job],|r|Ok((r.get(0)?,r.get(1)?))).optional())
}

pub(super) fn check(service: &AgentService, job: i64, id: &str, automatic: bool) -> Result<()> {
    let mut repo = service.scoped_recipe_connection(false)?;
    let tx = storage(
        repo.connection
            .transaction_with_behavior(TransactionBehavior::Immediate),
    )?;
    let now = jobs::now();
    let target=storage(tx.query_row(
       "SELECT p.profile,p.binding,p.status,p.due FROM agent_provider_receipts p
        JOIN agent_vision_attempts a ON a.request_id=p.request_id WHERE p.request_id=?1 AND a.job_id=?2",
        params![id,job],|r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?))).optional())?;
    let Some((profile, binding, status, due)) = target else {
        return Err(fail(
            "unknown_receipt",
            "No matching original provider request",
        ));
    };
    if !matches!(
        status.as_str(),
        "pending" | "checking" | "sent" | "retrieving"
    ) || ((automatic || status != "pending") && (due == 0 || due > now))
    {
        return Ok(());
    }
    storage(tx.execute("UPDATE agent_provider_receipts SET status='checking',checks=checks+1,due=?2,updated=?3 WHERE request_id=?1",params![id,now+90,now]))?;
    storage(tx.execute("UPDATE agent_vision_attempts SET state='unconfirmed' WHERE request_id=?1 AND state IN ('sent','prepared')",[id]))?;
    storage(tx.commit())?;
    let p = provider::resolve(&service.settings.project_root, &profile, &binding);
    let result = p.as_ref().ok().and_then(|m| provider::lookup(m, id).ok());
    if let (Ok(model), Some(answer)) = (p, result) {
        finish(service, job, id, &model, answer, None)?;
    } else {
        pending(service, id, false)?;
        if !automatic {
            return Err(fail("lookup_unavailable","Verify the original provider, credentials and receipt route. No new inference sent."));
        }
    }
    Ok(())
}

fn pending(service: &AgentService, id: &str, again: bool) -> Result<()> {
    let mut repo = service.scoped_recipe_connection(false)?;
    let tx = storage(
        repo.connection
            .transaction_with_behavior(TransactionBehavior::Immediate),
    )?;
    storage(tx.execute(
       "UPDATE agent_provider_receipts SET status='pending',updated=?2,
        due=CASE WHEN NOT ?3 OR checks>=3 THEN 0 ELSE ?2+CASE checks WHEN 0 THEN 15 WHEN 1 THEN 60 ELSE 300 END END
        WHERE request_id=?1 AND status IN ('checking','retrieving','sent')",params![id,jobs::now(),again]))?;
    storage(tx.execute(
        "UPDATE agent_vision_attempts SET state='unconfirmed' WHERE request_id=?1 AND state IN ('sent','settled')
         AND EXISTS(SELECT 1 FROM agent_provider_receipts WHERE request_id=?1 AND status='pending')",
        [id],
    ))?;
    storage(tx.commit())
}

pub(super) fn finish(
    service: &AgentService,
    job: i64,
    id: &str,
    p: &Profile,
    answer: Answer,
    lease: Option<&Lease>,
) -> Result<()> {
    let mut repo = service.scoped_recipe_connection(false)?;
    let tx = storage(
        repo.connection
            .transaction_with_behavior(TransactionBehavior::Immediate),
    )?;
    let expected = if lease.is_some() { "sent" } else { "checking" };
    let row=storage(tx.query_row(
        "SELECT a.work_id,a.stage,json_extract(a.outcome,'$.usage.cost_microusd'),
         EXISTS(SELECT 1 FROM agent_receipts r WHERE r.work_id=a.work_id AND r.request_id=a.request_id AND r.state='complete'
            AND json_valid(r.response) AND json_extract(r.response,'$.error') IS NULL AND coalesce(json_extract(r.response,'$.status'),'')<>'error'),
         json_extract(a.outcome,'$.proposal') IS NOT NULL
         FROM agent_vision_attempts a JOIN agent_provider_receipts p ON p.request_id=a.request_id
         WHERE a.request_id=?1 AND a.job_id=?2 AND p.binding=?3 AND p.status=?4",
        params![id,job,p.binding(),expected],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<u32>>(2)?,r.get::<_,bool>(3)?,r.get::<_,bool>(4)?))).optional())?;
    let Some((work, stage, prior, already_saved, proposed)) = row else {
        return Ok(());
    };
    let now = jobs::now();
    let cost = answer.cost.or(prior);
    if answer.not_executed {
        if already_saved || proposed || prior.is_some() {
            drop(tx);
            return pending(service, id, false);
        }
        let prior_retries:i64=storage(tx.query_row("SELECT COUNT(*) FROM agent_vision_attempts WHERE job_id=?1 AND work_id=?2 AND stage=?3 AND state='not_executed'",params![job,work,stage],|r|r.get(0)))?;
        let (status, due) = match prior_retries {
            0 => ("retry", now + 15),
            1 => ("retry", now + 60),
            _ => ("stopped", 0),
        };
        storage(tx.execute(
            "UPDATE agent_vision_attempts SET state='not_executed',outcome=?2 WHERE request_id=?1",
            params![id, json!({"usage":{"cost_microusd":0}}).to_string()],
        ))?;
        storage(tx.execute(
            "UPDATE agent_provider_receipts SET status=?2,due=?3,updated=?4 WHERE request_id=?1",
            params![id, status, due, now],
        ))?;
        storage(tx.commit())?;
        return Ok(());
    }
    if let Some(paid) = cost {
        if prior.is_some_and(|v| v != paid) {
            drop(tx);
            return pending(service, id, false);
        }
        storage(tx.execute(
            "UPDATE agent_vision_attempts SET state='settled',outcome=json_patch(coalesce(outcome,'{}'),?2) WHERE request_id=?1",
            params![id,json!({"usage":{"cost_microusd":paid},"source":if lease.is_some(){"response"}else{"lookup"}}).to_string()]))?;
    }
    if answer.payload.is_none()
        && (answer.cost.is_none() || (lease.is_some() && !p.ledger_path.is_empty()))
    {
        storage(tx.commit())?;
        return pending(service, id, !p.ledger_path.is_empty());
    }
    storage(tx.execute("UPDATE agent_provider_receipts SET status='retrieving',due=?2+180,updated=?2 WHERE request_id=?1",params![id,now]))?;
    storage(tx.commit())?;
    let status = if already_saved {
        "saved"
    } else if proposed {
        "proposed"
    } else if let Some(payload) = answer.payload {
        if let Some(l) = lease {
            runner::accept(service, p, l, id, payload).unwrap_or("stale")
        } else {
            runner::recover(service, p, job, id, payload).unwrap_or("stale")
        }
    } else {
        "lost"
    };
    if cost.is_none() {
        return pending(service, id, !p.ledger_path.is_empty());
    }
    let tx = storage(
        repo.connection
            .transaction_with_behavior(TransactionBehavior::Immediate),
    )?;
    let journal = match status {
        "saved" | "proposed" => "accepted",
        "partial" => "partial",
        "lost" => "charged_lost",
        _ => "rejected",
    };
    storage(tx.execute("UPDATE agent_provider_receipts SET status=?2,updated=?3,due=0 WHERE request_id=?1 AND status='retrieving'",params![id,status,jobs::now()]))?;
    storage(tx.execute(
        "UPDATE agent_vision_attempts SET state=?2 WHERE request_id=?1 AND state='settled'",
        params![id, journal],
    ))?;
    jobs::handoff::settle(&tx, job)?;
    storage(tx.commit())
}
