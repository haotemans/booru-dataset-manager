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
    Ok(report)
}
