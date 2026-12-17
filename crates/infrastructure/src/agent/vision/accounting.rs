//! Optional job_status projection. Stream the small usage subdocuments rather
//! than loading readbacks, retained captions or images for a whole job.
use crate::ingest::storage;
use bdm_ports::IngestError;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const MAX_GROUPS: usize = 128;

#[derive(Default)]
struct Counter {
    reports: u64,
    sum: u64,
}

impl Counter {
    fn add(&mut self, value: &Value) {
        if let Some(n) = value.as_u64() {
            self.reports += 1;
            self.sum += n;
        }
    }

    fn total(&self) -> Option<u64> {
        (self.reports > 0).then_some(self.sum)
    }
}

#[derive(Default)]
struct Metrics {
    reports: u64,
    input: Counter,
    output: Counter,
    cached: Counter,
    elapsed: Counter,
    cost: Counter,
    hits: u64,
}

impl Metrics {
    fn add(&mut self, report: &Value) {
        self.reports += 1;
        self.input.add(&report["input_tokens"]);
        self.output.add(&report["output_tokens"]);
        self.cached.add(&report["cached_input_tokens"]);
        self.elapsed.add(&report["elapsed_ms"]);
        self.cost.add(&report["cost_microusd"]);
        if report["cached_input_tokens"]
            .as_u64()
            .is_some_and(|v| v > 0)
        {
            self.hits += 1;
        }
    }

    fn report(&self) -> Value {
        json!({
            "reports":self.reports,
            "input_reports":self.input.reports,"input_tokens":self.input.total(),
            "output_reports":self.output.reports,"output_tokens":self.output.total(),
            "cache_reports":self.cached.reports,"cached_input_tokens":self.cached.total(),
            "cache_hits":self.cached.total().map(|_| self.hits),
            "cache_hit_rate":self.cached.total().map(|_| self.hits as f64 / self.cached.reports as f64),
            "elapsed_reports":self.elapsed.reports,
            "average_elapsed_ms":self.elapsed.total().map(|ms| ms as f64 / self.elapsed.reports as f64),
            "cost_reports":self.cost.reports,"cost_microusd":self.cost.total()
        })
    }
}

/// Successful child receipts only. Compound parents keep the child response
/// nested, so neither finish nor a receipt replay can inflate these counters.
pub(crate) fn usage(db: &rusqlite::Connection, job: i64) -> Result<Value, IngestError> {
    let mut q = storage(db.prepare(
        "SELECT json_extract(r.response,'$.host_usage')
         FROM agent_work w JOIN agent_receipts r ON r.work_id=w.id
         WHERE w.job_id=?1 AND r.state='complete'
           AND json_type(r.response,'$.host_usage')='object'
         ORDER BY w.id,r.request_id",
    ))?;
    let mut rows = storage(q.query([job]))?;
    let mut total = Metrics::default();
    let mut groups = BTreeMap::new();
    let mut omitted = 0;
    while let Some(row) = storage(rows.next())? {
        let raw: String = storage(row.get(0))?;
        let entry: Value = storage(serde_json::from_str(&raw))?;
        total.add(&entry);
        let mut key = [String::new(), String::new(), String::new(), String::new()];
        for (out, field) in key
            .iter_mut()
            .zip(["model", "model_version", "task", "prompt_version"])
        {
            *out = entry[field]
                .as_str()
                .ok_or(IngestError::Storage)?
                .to_owned();
        }
        if groups.len() >= MAX_GROUPS && !groups.contains_key(&key) {
            omitted += 1;
        } else {
            groups
                .entry(key)
                .or_insert_with(Metrics::default)
                .add(&entry);
        }
    }
    let mut report = total.report();
    report["source"] = json!("successful_write_host_reports");
    report["by_model_task"] = Value::Array(
        groups
            .into_iter()
            .map(|([model, version, task, prompt], metrics)| {
                json!({"model":model,"model_version":version,"task":task,"prompt_version":prompt,
            "metrics":metrics.report()})
            })
            .collect(),
    );
    report["ungrouped_reports"] = json!(omitted);
    if let Some(dispatches) = dispatches(db, job)? {
        report["dispatches"] = dispatches;
    }
    Ok(report)
}

#[derive(Default)]
struct Attempts {
    attempts: u64,
    dispatched: u64,
    unconfirmed: u64,
    accepted: u64,
    partial: u64,
    rejected: u64,
    host_failed: u64,
    timeouts: u64,
    preview_bytes: u64,
    preparation_ms: u64,
    ready_wait_ms: u64,
    response_ms: Counter,
    write_ms: Counter,
    usage: Metrics,
}

impl Attempts {
    fn add(&mut self, state: &str, outcome: &Value, timing: [u64; 3]) {
        self.attempts += 1;
        if state != "prepared" {
            self.dispatched += 1;
            self.preview_bytes += timing[0];
        }
        self.preparation_ms += timing[1];
        self.ready_wait_ms += timing[2];
        self.response_ms.add(&outcome["response_ms"]);
        self.write_ms.add(&outcome["write_ms"]);
        match state {
            "accepted" => self.accepted += 1,
            "partial" => self.partial += 1,
            "rejected" => self.rejected += 1,
            "host_failed" | "host_timeout" => self.host_failed += 1,
            _ => self.unconfirmed += 1,
        }
        if state == "host_timeout" || outcome["outcome"] == "deadline" {
            self.timeouts += 1;
        }
        if outcome["usage"].is_object() {
            self.usage.add(&outcome["usage"]);
        }
    }

    fn report(&self) -> Value {
        json!({"attempts":self.attempts,"dispatched":self.dispatched,
               "unconfirmed":self.unconfirmed,"accepted":self.accepted,"partial":self.partial,
               "rejected":self.rejected,"host_failed":self.host_failed,"timeouts":self.timeouts,
               "preview_bytes":self.preview_bytes,"preparation_ms":self.preparation_ms,
               "ready_wait_ms":self.ready_wait_ms,"response_ms":self.response_ms.total(),
               "write_ms":self.write_ms.total(),"metrics":self.usage.report()})
    }
}

fn dispatches(db: &rusqlite::Connection, job: i64) -> Result<Option<Value>, IngestError> {
    // Historical catalogs opened read-only do not yet contain this additive table.
    let installed:bool=storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='agent_vision_attempts' AND type='table')",
        [],|r|r.get(0)))?;
    if !installed {
        return Ok(None);
    }
    let mut q = storage(db.prepare(
        "SELECT work_id,stage,requested_model,task,prompt_version,state,outcome,
                preview_bytes,preparation_ms,ready_wait_ms,request_id,started_at
         FROM agent_vision_attempts WHERE job_id=?1 ORDER BY work_id,stage,generation DESC",
    ))?;
    let mut rows = storage(q.query([job]))?;
    let mut total = Attempts::default();
    let mut groups = BTreeMap::new();
    let mut omitted = 0;
    let mut pending = Vec::new();
    let mut previous = None;
    while let Some(row) = storage(rows.next())? {
        let work: i64 = storage(row.get(0))?;
        let stage: String = storage(row.get(1))?;
        let model: String = storage(row.get(2))?;
        let task: String = storage(row.get(3))?;
        let prompt: String = storage(row.get(4))?;
        let state: String = storage(row.get(5))?;
        let raw: Option<String> = storage(row.get(6))?;
        let outcome: Value = storage(serde_json::from_str(raw.as_deref().unwrap_or("null")))?;
        let timing = [
            storage(row.get(7))?,
            storage(row.get(8))?,
            storage(row.get(9))?,
        ];
        let current = (work, stage.clone());
        if previous.as_ref() != Some(&current)
            && pending.len() < 64
            && matches!(
                state.as_str(),
                "sent" | "prepared" | "unconfirmed" | "host_timeout"
            )
        {
            pending.push(json!({"work_id":work,"stage":stage,"state":state,
                     "request_id":storage(row.get::<_,String>(10))?,"started_at":storage(row.get::<_,i64>(11))?,
                     "reason":outcome["outcome"]}));
        }
        previous = Some(current);
        total.add(&state, &outcome, timing);
        let actual = |key: &str| outcome["usage"][key].as_str().map(String::from);
        let key = (
            stage,
            model,
            task,
            prompt,
            actual("model"),
            actual("model_version"),
        );
        if groups.len() >= MAX_GROUPS && !groups.contains_key(&key) {
            omitted += 1;
        } else {
            groups
                .entry(key)
                .or_insert_with(Attempts::default)
                .add(&state, &outcome, timing);
        }
    }
    if total.attempts == 0 {
        return Ok(None);
    }
    let mut result = total.report();
    result["source"] = json!("vision_run_journal_includes_successful_receipts_do_not_add");
    result["ungrouped_attempts"] = json!(omitted);
    result["pending_sample"] = json!(pending);
    result["by_stage"] = Value::Array(
        groups
            .into_iter()
            .map(|((stage, model, task, prompt, actual, version), a)| {
                let mut row = a.report();
                row["stage"] = json!(stage);
                row["requested_model"] = json!(model);
                row["task"] = json!(task);
                row["prompt_version"] = json!(prompt);
                row["model"] = json!(actual);
                row["model_version"] = json!(version);
                row
            })
            .collect(),
    );
    Ok(Some(result))
}
