use super::*;
use std::{
    thread,
    time::{Duration, Instant},
};

/// One bounded worker per host. Database leases also serialize separate hosts.
/// HTTP waits never run on the desktop or daemon heartbeat thread.
#[derive(Default)]
pub struct Worker {
    thread: Option<thread::JoinHandle<()>>,
    next: Option<Instant>,
}
impl Worker {
    pub fn poll_desktop(&mut self, catalog: &Path, root: &Path, library: &Path) -> bool {
        if self.next.is_some_and(|t| t > Instant::now())
            || self.thread.as_ref().is_some_and(|h| !h.is_finished())
        {
            return true;
        }
        self.next = Some(Instant::now() + Duration::from_secs(3));
        if !root.join("data/standby").is_dir() {
            return false;
        }
        let catalog = catalog.to_owned();
        let root = root.to_owned();
        let library = library.to_owned();
        self.thread = thread::Builder::new()
            .name("bdm-standby".into())
            .spawn(move || {
                let Ok(db) = SqliteCatalog::connect_existing_metadata(&catalog, true) else {
                    return;
                };
                let ready = db.connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM agent_standby WHERE policy IS NOT NULL OR phase<>'agent')
                     OR EXISTS(SELECT 1 FROM agent_provider_receipts WHERE due>0 AND due<=unixepoch())",
                    [],
                    |r| r.get::<_, bool>(0),
                );
                if !matches!(ready, Ok(true)) {
                    return;
                }
                drop(db);
                if let Ok(service) = AgentService::open(&catalog, &root, &library, true) {
                    let _ = run_once(&service);
                }
            })
            .ok();
        true
    }

    pub fn poll(&mut self, service: &AgentService) {
        if !service.settings.writes
            || self.next.is_some_and(|t| t > Instant::now())
            || self.thread.as_ref().is_some_and(|h| !h.is_finished())
        {
            return;
        }
        self.next = Some(Instant::now() + Duration::from_secs(3));
        if !service.settings.project_root.join("data/standby").is_dir() {
            return;
        }
        let svc = service.clone();
        self.thread = thread::Builder::new()
            .name("bdm-standby".into())
            .spawn(move || {
                let _ = run_once(&svc);
            })
            .ok();
    }
}
pub fn run_once(service: &AgentService) -> Result<bool> {
    step(service, None)
}

pub(super) struct Lease {
    pub job: i64,
    pub item: Value,
    pub stage: String,
    pub revision: String,
    pub locks: String,
    pub policy_revision: u64,
    pub outputs: Value,
    pub proposal: Option<Value>,
}
fn locks(db: &Connection, id: i64) -> Result<String> {
    let mut q = storage(db.prepare(
        "SELECT field,locked,revision FROM annotation_locks WHERE media_id=?1 ORDER BY field",
    ))?;
    let rows: Vec<(String, bool, i64)> = storage(
        q.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .and_then(|r| r.collect()),
    )?;
    Ok(jobs::digest(&json!(rows)))
}
fn scope(phase: &str, p: &Policy, stage: &str, correct: bool) -> bool {
    if phase != "standby" && phase != "cooperate" {
        return false;
    }
    match stage {
        "annotation" => {
            if correct {
                p.correct
            } else {
                p.annotate
            }
        }
        "crop" => phase == "standby" && p.crop,
        "triage" | "final" => phase == "standby" && p.review,
        _ => false,
    }
}
impl Lease {
    fn media(&self) -> i64 {
        self.item["media_id"].as_i64().unwrap_or_default()
    }
    pub fn operation(&self) -> &'static str {
        match self.stage.as_str() {
            "annotation" => "work_annotate",
            "crop" if self.proposal.is_some() => "work_compare",
            "crop" => "work_preview",
            _ => "work_assess",
        }
    }
    pub fn authorized(&self, db: &Connection, s: &State) -> Result<bool> {
        let Some(p) = s.policy.as_ref() else {
            return Ok(false);
        };
        let Some((raw,eligible))=storage(db.query_row(
          "SELECT j.options, (w.stage<>'annotation' OR (m.keep=1 AND NOT EXISTS(
              SELECT 1 FROM agent_reviews r WHERE r.media_id=m.id AND r.image_sha256=w.sha AND r.decision<>'keep')))
           FROM agent_work w JOIN agent_jobs j ON j.id=w.job_id JOIN media m ON w.media_id=m.id
           WHERE w.id=?1 AND w.job_id=?2 AND w.generation=?3 AND w.lease=?4 AND w.owner=?5 AND w.stage=?6
           AND w.revision=?7 AND w.sha=?8 AND json_extract(m.metadata,'$.sha256')=w.sha AND w.busy=0
           AND w.expires>unixepoch() AND j.state='running' AND w.media_id=?9
           AND NOT EXISTS(SELECT 1 FROM desktop_edit_guard g WHERE g.media_id=m.id AND g.expires>unixepoch())
           AND NOT EXISTS(SELECT 1 FROM agent_handoffs h WHERE h.job_id=w.job_id AND h.human=1)
           AND NOT EXISTS(SELECT 1 FROM agent_handoff_wait h WHERE h.job_id=w.job_id AND (h.human=0 OR h.finish_inflight=0))",
          params![self.item["work_id"].as_i64(),self.job,self.item["generation"].as_i64(),self.item["lease_token"].as_str(),OWNER,self.stage,self.revision,self.item["expected_sha256"].as_str(),self.media()],
          |r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?))).optional())? else{return Ok(false);};
        let plan: Value = storage(serde_json::from_str(&raw))?;
        // Only an already dispatched request may drain across the return fence.
        // reserve() always requires the exact grant revision.
        let to_human = s.phase == "agent" && s.cause=="interrupted" && storage(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_handoff_wait WHERE job_id=?1 AND human=1 AND finish_inflight=1)",
            [self.job],|r|r.get::<_,bool>(0)))?;
        let draining = (to_human || matches!(s.phase.as_str(), "to_agent" | "to_cooperate"))
            && self.policy_revision.checked_add(1) == Some(s.revision);
        Ok(eligible
            && (draining || self.policy_revision == s.revision)
            && scope(
                if draining { "standby" } else { &s.phase },
                p,
                &self.stage,
                plan["overwrite"] == true,
            )
            && locks(db, self.media())? == self.locks
            && super::super::collection_scope::still_member(db, &plan, self.media())?)
    }
    fn fresh(&self, repo: &SqliteCatalog) -> Result<bool> {
        let Some(m) = repo.media_by_id(self.media())? else {
            return Ok(false);
        };
        Ok(m.sha256 == self.item["expected_sha256"]
            && jobs::annotation_revision(repo, &m)? == self.revision
            && crate::workflows::matches_working_file(&m)
            && !(self.stage == "crop" && m.edit.as_ref().is_some_and(|e| e.protect_framing())))
    }
    pub(super) fn submit(
        &self,
        svc: &AgentService,
        op: &str,
        id: &str,
        payload: Value,
    ) -> ServiceReply {
        let mut input = self.item.clone();
        if !id.is_empty() {
            input["request_id"] = json!(id);
        }
        input["payload"] = payload;
        svc.execute(op, input)
    }
    fn release(&self, svc: &AgentService) {
        let _ = self.submit(svc, "work_release", "", json!({}));
        let _ = self.finish_handoff(svc);
    }
    fn finish_handoff(&self, svc: &AgentService) -> Result<()> {
        let mut repo = svc.scoped_recipe_connection(false)?;
        let tx = storage(
            repo.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        settle(&tx, self.job)?;
        jobs::handoff::settle(&tx, self.job)?;
        storage(tx.commit())
    }
}

fn acquire(
    repo: &mut SqliteCatalog,
    job: i64,
    expected: u64,
    recovery: Option<&str>,
) -> Result<Option<Lease>> {
    let tx = storage(Transaction::new_unchecked(
        &repo.connection,
        TransactionBehavior::Immediate,
    ))?;
    let s = state(&tx, job)?;
    let Some(p) = s.policy.as_ref() else {
        return Ok(None);
    };
    if s.revision != expected || !matches!(s.phase.as_str(), "standby" | "cooperate") {
        return Ok(None);
    }
    let Some(options)=storage(tx.query_row("SELECT options FROM agent_jobs j WHERE id=?1 AND state='running'
      AND NOT EXISTS(SELECT 1 FROM agent_handoffs WHERE job_id=j.id AND human=1)
      AND NOT EXISTS(SELECT 1 FROM agent_handoff_wait WHERE job_id=j.id)
      AND (SELECT count(*) FROM agent_work w WHERE job_id=j.id AND lease IS NOT NULL AND expires>unixepoch()
           AND NOT EXISTS(SELECT 1 FROM agent_vision_attempts a WHERE a.request_id=?2 AND a.job_id=j.id
                  AND a.work_id=w.id AND a.generation=w.generation AND w.owner='bdm-standby'))
            < coalesce(json_extract(options,'$.vision_agent.max_in_flight'),1)",
        params![job,recovery],|r|r.get::<_,String>(0)).optional())? else{return Ok(None);};
    let plan: Value = storage(serde_json::from_str(&options))?;
    let correct = plan["overwrite"] == true;
    let mut q=storage(tx.prepare(
        "SELECT w.id,w.media_id,w.sha,w.stage,w.revision,w.generation FROM agent_work w JOIN media m ON w.media_id=m.id
         WHERE w.job_id=?1 AND w.busy=0 AND (w.lease IS NULL OR w.expires<=unixepoch() OR (?5 IS NOT NULL AND w.owner='bdm-standby'))
         AND json_extract(m.metadata,'$.sha256')=w.sha
         AND ((?2 AND w.stage='annotation' AND m.keep=1 AND NOT EXISTS(
             SELECT 1 FROM agent_reviews r WHERE r.media_id=m.id AND r.image_sha256=w.sha AND r.decision<>'keep'))
          OR (?3 AND w.stage IN ('triage','final')) OR (?4 AND w.stage='crop'))
         AND NOT EXISTS(SELECT 1 FROM desktop_edit_guard g WHERE g.media_id=w.media_id AND g.expires>unixepoch())
         AND NOT EXISTS(SELECT 1 FROM agent_work busy WHERE busy.id<>w.id AND busy.media_id=w.media_id AND busy.lease IS NOT NULL)
         AND NOT EXISTS(SELECT 1 FROM annotation_locks l WHERE l.media_id=w.media_id AND l.locked=1
             AND (w.stage='crop' OR (w.stage IN ('triage','final') AND l.field='aesthetic')))
         AND NOT EXISTS(SELECT 1 FROM agent_receipts r WHERE r.work_id=w.id AND r.state='intent')
         AND NOT EXISTS(SELECT 1 FROM agent_vision_attempts a LEFT JOIN agent_provider_receipts r ON r.request_id=a.request_id
           WHERE a.work_id=w.id AND a.job_id=w.job_id AND a.stage=w.stage AND a.request_id IS NOT ?5
            AND (a.state IN ('sent','prepared','host_timeout','unconfirmed') OR
             r.status IN ('checking','retrieving','pending','lost','invalid','stale','stopped','partial','declined') OR
             (r.status='retry' AND r.due>unixepoch())))
         AND (?5 IS NULL OR EXISTS(SELECT 1 FROM agent_vision_attempts a JOIN agent_provider_receipts r ON r.request_id=a.request_id
            WHERE a.request_id=?5 AND a.work_id=w.id AND a.job_id=w.job_id AND a.stage=w.stage AND r.status='retrieving'
              AND a.generation=w.generation AND r.sha=w.sha AND r.revision=w.revision AND r.policy_revision=?6))
         ORDER BY w.id"))?;
    let mut rows = storage(q.query(params![
        job,
        scope(&s.phase, p, "annotation", correct),
        scope(&s.phase, p, "triage", false),
        scope(&s.phase, p, "crop", false),
        recovery,
        s.revision
    ]))?;
    let mut candidate = None;
    while let Some(row) = storage(rows.next())? {
        let id: i64 = storage(row.get(0))?;
        let media: i64 = storage(row.get(1))?;
        let sha: String = storage(row.get(2))?;
        let stage: String = storage(row.get(3))?;
        let revision: String = storage(row.get(4))?;
        let generation: i64 = storage(row.get(5))?;
        if !super::super::collection_scope::still_member(&tx, &plan, media)? {
            continue;
        }
        let Some(m) = repo.media_by_id(media)? else {
            continue;
        };
        if jobs::annotation_revision(repo, &m)? != revision
            || (stage == "crop" && m.edit.as_ref().is_some_and(|e| e.protect_framing()))
        {
            continue;
        }
        let guard = locks(&tx, media)?;
        if let Some(request) = recovery {
            let original: String = storage(tx.query_row(
                "SELECT locks FROM agent_provider_receipts WHERE request_id=?1",
                [request],
                |r| r.get(0),
            ))?;
            if original != guard {
                continue;
            }
        }
        let mut outputs = Vec::new();
        for out in plan["outputs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if stage == "annotation" {
                let locked:bool=storage(tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM annotation_locks WHERE media_id=?1 AND locked=1 AND
                      (field=?2 OR (?2='regions' AND field NOT IN ('aesthetic','tags','caption'))))",
                     params![media,out],|r|r.get(0)))?;
                if locked {
                    continue;
                }
            }
            if stage == "annotation" && out != "regions" {
                let reviewed:bool=storage(tx.query_row("SELECT EXISTS(SELECT 1 FROM text_artifacts WHERE media_id=?1 AND is_current=1 AND kind=?2 AND reviewed=1)",params![media,out],|r|r.get(0)))?;
                if reviewed || (!correct && jobs::output_complete(repo, &m, out)?) {
                    continue;
                }
            }
            outputs.push(out);
        }
        if stage == "annotation" && outputs.is_empty() {
            continue;
        }
        let proposal = if stage == "crop" {
            let saved: Option<String> = storage(tx.query_row(
                "SELECT json_extract(a.outcome,'$.proposal') FROM agent_vision_attempts a JOIN agent_provider_receipts r
                 ON r.request_id=a.request_id WHERE a.job_id=?1 AND a.work_id=?2 AND a.stage='crop' AND r.sha=?3
                   AND r.revision=?4 AND r.locks=?5 AND r.policy_revision=?6 AND r.binding=?7 AND r.status='proposed'
                 ORDER BY a.generation DESC LIMIT 1",
                params![job,id,sha,revision,guard,s.revision,p.binding],|r|r.get(0)).optional())?;
            saved
                .map(|raw| storage(serde_json::from_str(&raw)))
                .transpose()?
        } else {
            None
        };
        let item = json!({"work_id":id,"job_id":job,"media_id":media,"expected_sha256":sha,"stage":stage,"generation":generation+1});
        candidate = Some(Lease {
            job,
            item,
            stage,
            revision,
            locks: guard,
            policy_revision: s.revision,
            outputs: json!(outputs),
            proposal,
        });
        break;
    }
    drop(rows);
    drop(q);
    if let Some(l) = candidate.as_mut() {
        let token:String=storage(tx.query_row("UPDATE agent_work SET owner=?2,lease=lower(hex(randomblob(32))),generation=generation+1,
           expires=?3,viewed=NULL,preview=NULL WHERE id=?1 RETURNING lease",params![l.item["work_id"].as_i64(),OWNER,jobs::now()+600],|r|r.get(0)))?;
        l.item["lease_token"] = json!(token);
    }
    storage(tx.commit())?;
    Ok(candidate)
}

pub(super) fn accept(
    service: &AgentService,
    p: &Profile,
    l: &Lease,
    id: &str,
    mut payload: Value,
) -> Result<&'static str> {
    let repo = service.scoped_recipe_connection(false)?;
    let s = read(&repo, l.job)?;
    if !l.authorized(&repo.connection, &s)? || !l.fresh(&repo)? {
        return Ok("stale");
    }
    let Some(fields) = payload.as_object_mut() else {
        return Ok("invalid");
    };
    for key in [
        "media_id",
        "expected_sha256",
        "model",
        "overwrite",
        "require_final_assessment",
        "apply",
        "stage",
        "overwrite_original",
    ] {
        fields.remove(key);
    }
    if fields.keys().any(|k| {
        matches!(
            k.as_str(),
            "host_usage"
                | "usage"
                | "cost_microusd"
                | "instance_patch"
                | "review_reasons"
                | "expected_annotation_revision"
        )
    }) {
        return Ok("invalid");
    }
    payload["model"] = json!(p.model);
    let mut op = l.operation();
    if l.stage == "annotation" {
        for (key, out) in [
            ("caption", "caption"),
            ("tags", "tags"),
            ("visual_regions", "regions"),
            ("text_regions", "regions"),
            ("special_elements", "regions"),
            ("training", "regions"),
        ] {
            if !payload[key].is_null()
                && !l
                    .outputs
                    .as_array()
                    .is_some_and(|a| a.contains(&json!(out)))
            {
                return Ok("invalid");
            }
        }
        if !payload["training"].is_null()
            && !l
                .outputs
                .as_array()
                .is_some_and(|a| a.contains(&json!("caption")))
        {
            return Ok("invalid");
        }
    }
    if l.stage == "crop" {
        let Some(proposal) = &l.proposal else {
            return super::crop::propose(service, &repo, l, id, payload);
        };
        if payload["improved"] != true {
            return Ok("declined");
        }
        let Some(reason) = payload["reason"].as_str().filter(|s| !s.trim().is_empty()) else {
            return Ok("invalid");
        };
        payload = json!({"model":p.model,"reason":reason,"ratio":proposal["ratio"],
                         "bbox_1000_xyxy":proposal["bbox_1000_xyxy"],"preview_sha256":proposal["preview_sha256"]});
        op = "work_apply";
    }
    let reply = l.submit(service, op, id, payload);
    if reply.is_error {
        return Ok("invalid");
    }
    if reply.metadata["next_stage"] == l.stage {
        return Ok("partial");
    }
    Ok("saved")
}

pub(super) fn recover(
    service: &AgentService,
    p: &Profile,
    job: i64,
    id: &str,
    payload: Value,
) -> Result<&'static str> {
    let mut repo = service.scoped_recipe_connection(false)?;
    let revision = read(&repo, job)?.revision;
    let Some(l) = acquire(&mut repo, job, revision, Some(id))? else {
        return Ok("stale");
    };
    let view = l.submit(service, "work_view", "", json!({}));
    let result = if view.is_error || super::crop::replay(service, p, &l).is_err() {
        Ok("stale")
    } else {
        accept(service, p, &l, id, payload)
    };
    l.release(service);
    result
}

fn message(repo: &SqliteCatalog, job: i64, revision: u64, text: &str) -> Result<()> {
    storage(repo.connection.execute("UPDATE agent_standby SET message=?3,updated=?4 WHERE job_id=?1 AND revision=?2 AND message<>?3",params![job,revision,text,jobs::now()]))?;
    Ok(())
}
fn run(service: &AgentService, repo: &SqliteCatalog, l: &Lease, p: &Profile) -> Result<bool> {
    if !l.fresh(repo)? {
        return Err(IngestError::Integrity);
    }
    let view = l.submit(service, "work_view", "", json!({}));
    if view.is_error || view.image.is_none() {
        return Err(IngestError::InvalidMedia);
    }
    let id = jobs::digest(&json!([
        "standby-v1",
        l.item["lease_token"],
        l.item["work_id"],
        l.item["generation"],
        l.stage,
        p.binding()
    ]));
    let preview = super::crop::replay(service, p, l)?;
    let call = provider::Call::prepare(
        service,
        p,
        &id,
        &view,
        l.operation(),
        &l.outputs,
        preview.as_ref(),
    )?;
    let status = ledger::reserve(service, l, p, &id, &view)?;
    if status != budget::Dispatch::Ready {
        let note = match status {
            budget::Dispatch::CallLimit => "调用次数已用完",
            budget::Dispatch::CostLimit => "剩余金额不足",
            budget::Dispatch::NoQuote => "费用上限无法核实",
            _ => "原请求需先核对",
        };
        message(repo, l.job, l.policy_revision, note)?;
        return Ok(false);
    }
    let answer = call.send();
    ledger::finish(service, l.job, &id, p, answer, Some(l))?;
    message(repo, l.job, l.policy_revision, "")?;
    Ok(true)
}
pub(super) fn step(service: &AgentService, job: Option<i64>) -> Result<bool> {
    if !service.settings.writes {
        return Err(fail("read_only", "Writes disabled"));
    }
    let mut repo = service.scoped_recipe_connection(false)?;
    if !installed(&repo.connection)? {
        return Ok(false);
    }
    if let Some((batch, id)) = ledger::due(&repo, job)? {
        ledger::check(service, batch, &id, true)?;
        return Ok(true);
    }
    let ids: Vec<i64> = {
        let mut q=storage(repo.connection.prepare("SELECT s.job_id FROM agent_standby s JOIN agent_jobs j ON j.id=s.job_id WHERE j.state='running' AND (?1 IS NULL OR j.id=?1) AND (s.phase<>'agent' OR (s.policy IS NOT NULL AND EXISTS(SELECT 1 FROM agent_work w WHERE w.job_id=j.id AND w.lease IS NOT NULL AND w.expires<=unixepoch() AND w.owner<>'bdm-standby'))) ORDER BY s.updated,j.id"))?;
        let rows = storage(q.query_map([job], |r| r.get(0)))?;
        storage(rows.collect())?
    };
    for id in ids {
        let tx = storage(
            repo.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        super::expired(&tx, id)?;
        settle(&tx, id)?;
        let s = state(&tx, id)?;
        storage(tx.commit())?;
        if !matches!(s.phase.as_str(), "standby" | "cooperate") {
            continue;
        }
        let Some(policy) = s.policy else {
            continue;
        };
        let Ok(model) = provider::resolve(
            &service.settings.project_root,
            &policy.profile,
            &policy.binding,
        ) else {
            message(&repo, id, s.revision, "模型配置已更改，请交还后重新授权")?;
            continue;
        };
        let bill = budget::read(&repo.connection, id)?;
        if bill
            .limits
            .calls
            .is_some_and(|n| bill.attempts >= n as usize)
        {
            message(&repo, id, s.revision, "调用次数已用完")?;
            continue;
        }
        if bill
            .remaining()
            .zip(model.max_cost_microusd)
            .is_some_and(|(left, max)| left < u64::from(max))
        {
            message(&repo, id, s.revision, "剩余金额不足")?;
            continue;
        }
        let Some(l) = acquire(&mut repo, id, s.revision, None)? else {
            message(&repo, id, s.revision, "暂无符合授权和前置条件的图片")?;
            continue;
        };
        let result = run(service, &repo, &l, &model);
        l.release(service);
        match result {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(_) => {
                message(
                    &repo,
                    id,
                    s.revision,
                    "无法发送或保存，请检查模型配置、图片版本与回执",
                )?;
            }
        }
    }
    Ok(false)
}
