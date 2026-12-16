//! Opt-in local host bridge. The host controls actual model execution;
//! only BDM can hold the lease, choose the operation or submit a write.
mod pipe;
use bdm_infrastructure::agent::{operation_schema, AgentService, ServiceReply};
use pipe::Pipe;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::IsTerminal,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    job_id: i64,
    run_id: String,
    allow_local_host: bool,
    max_calls: usize,
    workers: usize,
    timeout_seconds: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    prefix_sha256: String,
    available_models: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    request_id: String,
    inspected_preview_sha256: String,
    model: String,
    model_version: String,
    input_tokens: Option<u32>,
    output_tokens: Option<u32>,
    cached_input_tokens: Option<u32>,
    elapsed_ms: Option<u32>,
    cost_microusd: Option<u32>,
    payload: Value,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Response {
    Executed(Answer),
    Failed(Failure),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Failure {
    request_id: String,
    error: FailureKind,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FailureKind {
    Unavailable,
    Timeout,
    Denied,
    InvalidOutput,
}

struct Runner<'a> {
    service: &'a AgentService,
    config: Config,
    pipe: Pipe,
    plan: Value,
    host: Hello,
}

struct Work {
    envelope: Value,
    operation: &'static str,
    request_id: String,
    preview_sha: String,
    model: String,
    task: &'static str,
    covered: Vec<String>,
}

impl Work {
    fn commit(self, service: &AgentService, mut reply: Answer) -> Result<Value, &'static str> {
        if reply.inspected_preview_sha256 != self.preview_sha
            || reply.model != self.model
            || reply.model.eq_ignore_ascii_case("unknown")
            || reply.model_version.eq_ignore_ascii_case("unknown")
        {
            return Err("inspection_or_model_mismatch");
        }
        let payload = reply.payload.as_object_mut().ok_or("invalid_payload")?;
        // Do not let a host provide standalone-only flags, the write envelope
        // or usage fields independently of the checked model response.
        for key in [
            "model",
            "host_usage",
            "stage",
            "media_id",
            "expected_sha256",
            "expected_annotation_revision",
            "overwrite",
            "require_final_assessment",
            "review_reasons",
        ] {
            if payload.contains_key(key) {
                return Err("reserved_payload_field");
            }
        }
        payload.insert("model".into(), json!(reply.model));
        payload.insert(
            "host_usage".into(),
            json!({
                "task": self.task,"model_version":reply.model_version, "covered_tasks":self.covered,
                "input_tokens":reply.input_tokens,"output_tokens":reply.output_tokens,
                "cached_input_tokens":reply.cached_input_tokens,
                "cost_microusd":reply.cost_microusd,"elapsed_ms":reply.elapsed_ms
            }),
        );
        let mut input = self.envelope.clone();
        input["request_id"] = json!(self.request_id);
        input["payload"] = reply.payload;
        let saved = service.execute(self.operation, input);
        if saved.is_error {
            return Err("service_rejected_result");
        }
        let next = &saved.metadata["next_stage"];
        if next == "annotation" || next == "crop" {
            // Never apply a crop or assume the next stage has inspected the
            // image. A new lease must receive its own complete preview.
            if service.execute("work_release", self.envelope).is_error {
                return Err("write_saved_check_job_status");
            }
        }
        Ok(saved.metadata)
    }
}

#[derive(Default)]
struct Counters {
    offered: usize,
    accepted: usize,
    completed: usize,
    host_failed: usize,
    rejected: usize,
    prefetched: usize,
    in_flight_peak: usize,
    prepared_ms: u128,
    round_trip_ms: u128,
}

impl Runner<'_> {
    fn route(&self, context: &Value) -> Result<(&'static str, &'static str, String), &'static str> {
        let routes = &context["routes"];
        let (op, task) = match context["stage"].as_str() {
            Some("triage" | "final") => ("work_assess", "screening"),
            Some("annotation") if routes.get("caption").is_some() => ("work_annotate", "caption"),
            Some("annotation") if routes.get("tags").is_some() => ("work_annotate", "tags"),
            Some("annotation") => ("work_annotate", "bbox"),
            Some("crop") => return Err("crop_inspection_required"),
            _ => return Err("unsupported_stage"),
        };
        let select = |route: &Value| -> Result<String, &'static str> {
            let policy = &self.plan["vision_agent"];
            let preferred = route["preferred_model"].as_str().ok_or("missing_route")?;
            let allowed = |model: &str| {
                self.host.available_models.iter().any(|v| v == model)
                    && policy["available_models"]
                        .as_array()
                        .is_none_or(|ids| ids.iter().any(|v| v == model))
            };
            if allowed(preferred) {
                return Ok(preferred.to_owned());
            }
            if policy["automatic_fallback"] == true {
                if let Some(model) = policy["fallback_model"].as_str().filter(|s| allowed(s)) {
                    return Ok(model.to_owned());
                }
            }
            Err("model_unavailable")
        };
        let model = select(&routes[task])?;
        // The bridge accepts ONE joint inference per step. Do not silently
        // substitute that model for a separately configured output.
        for (kind, route) in routes.as_object().ok_or("missing_route")? {
            if kind != "review" && select(route)? != model {
                return Err("split_model_step_requires_mcp");
            }
        }
        Ok((op, task, model))
    }

    fn prepare(
        &self,
        sequence: usize,
        stats: &mut Counters,
    ) -> Result<Option<ServiceReply>, &'static str> {
        let start = Instant::now();
        let view = self.service.execute("work_next",json!({
            "job_id":self.config.job_id,"owner":"bdm-vision-run",
            "request_id":format!("vision:{}:{}:{sequence}",self.config.job_id,self.config.run_id)
        }));
        stats.prepared_ms += start.elapsed().as_millis();
        if view.metadata["claim"]["replayed"] == true || view.metadata["replayed"] == true {
            return Err("run_id_reused");
        }
        if view.is_error {
            if view.metadata["work"].is_object() {
                self.service
                    .execute("work_release", view.metadata["work"].clone());
            }
            return Err("claim_or_view_failed");
        }
        if view.metadata["items"].as_array().is_some_and(Vec::is_empty) {
            return Ok(None);
        }
        Ok(Some(view))
    }

    fn offer(&self, view: &mut ServiceReply, stats: &mut Counters) -> Result<Work, &'static str> {
        let m = &view.metadata;
        let envelope = m["work"].clone();
        let context = &m["vision_context"];
        let (operation, task, model) = self.route(context)?;
        let covered: Vec<String> = context["routes"]
            .as_object()
            .ok_or("missing_route")?
            .keys()
            .filter(|key| *key != "review")
            .cloned()
            .collect();
        let image = view.image.take().ok_or("missing_preview")?;
        let preview_sha = format!("{:x}", Sha256::digest(&image.bytes));
        if context["prefix_sha256"] != self.host.prefix_sha256
            || m["sha256"] != envelope["expected_sha256"]
            || context["current_sha256"] != m["sha256"]
            || m["display_preview"]["sha256"] != preview_sha
            || m["view"] != "current"
            || !m["tile_bbox_1000_xyxy"].is_null()
        {
            return Err("unexpected_preview");
        }
        let request_id = format!(
            "{:x}",
            Sha256::digest(
                json!([
                    self.config.job_id,
                    envelope["work_id"],
                    envelope["generation"],
                    envelope["lease_token"], // inside the digest only; bind across independent catalogs
                    context,
                    preview_sha,
                    model
                ])
                .to_string()
            )
        );
        // Particularly important after waiting in the ready slot: a pause,
        // human handoff or revoked scope must prevent a new dispatch.
        if self
            .service
            .execute("work_heartbeat", envelope.clone())
            .is_error
        {
            return Err("lease_lost");
        }
        let header = json!({"event":"infer","request_id":request_id,"operation":operation,
            "task":task,"covered_tasks":covered,"model":model,"vision_context":context,
            "job_id":self.config.job_id,"work_id":envelope["work_id"],"generation":envelope["generation"],
            "media_id":m["id"],"dimensions":m["dimensions"],"view_transform":m["view_transform"],
            "display_preview":m["display_preview"],"display_dimensions":m["display_dimensions"],
            "tag_vocabulary":m["tag_vocabulary"],"characters":m["characters"],
            "character_hierarchy":m["character_hierarchy"],"illustration_filter":m["illustration_filter"],
            "remaining_calls_after_dispatch":self.config.max_calls-stats.offered-1});
        self.pipe.write(header, Some(image))?;
        stats.offered += 1;
        Ok(Work {
            envelope,
            operation,
            request_id,
            preview_sha,
            model,
            task,
            covered,
        })
    }

    fn pump(&self, stats: &mut Counters) -> Result<&'static str, &'static str> {
        let mut pending = BTreeMap::new();
        let mut ready: Option<ServiceReply> = None;
        let mut sequence = 0;
        let deadline = Duration::from_secs(self.config.timeout_seconds);
        let cap = self.plan["vision_agent"]["max_in_flight"]
            .as_u64()
            .unwrap_or(2) as usize;
        let workers = self.config.workers.min(cap);
        let mut stop = None;
        let result = (|| loop {
            // Serial decode (including all prefetch) is independent of host
            // concurrency. Keep a single extra encoded image at most.
            while stop.is_none() && stats.offered < self.config.max_calls && pending.len() < cap {
                if ready.is_none() {
                    sequence += 1;
                    ready = match self.prepare(sequence, stats) {
                        Ok(v) => v,
                        Err(e) => {
                            stop = Some(e);
                            break;
                        }
                    };
                    if pending.len() == workers && ready.is_some() {
                        stats.prefetched += 1;
                    }
                }
                let Some(view) = ready.as_mut() else { break };
                if pending.len() == workers {
                    break;
                }
                match self.offer(view, stats) {
                    Ok(work) => {
                        pending.insert(work.request_id.clone(), (Instant::now(), work));
                        stats.in_flight_peak = stats.in_flight_peak.max(pending.len());
                        ready = None;
                    }
                    Err("pipe_write_error") => return Err("pipe_write_error"),
                    Err(e) => {
                        stop = Some(e);
                        break;
                    }
                }
            }
            if pending.is_empty() {
                if let Some(reason) = stop {
                    return Err(reason);
                }
                return Ok(if stats.offered == self.config.max_calls {
                    "budget_reached"
                } else {
                    "no_ready_work"
                });
            }
            let oldest = pending.values().map(|(t, _)| t.elapsed()).max().unwrap();
            let response: Response = self
                .pipe
                .read(deadline.checked_sub(oldest).ok_or("host_timeout")?)?;
            let id = match &response {
                Response::Executed(a) => &a.request_id,
                Response::Failed(f) => &f.request_id,
            };
            let (sent, work) = pending.remove(id).ok_or("unknown_or_duplicate_response")?;
            // Drain requests that were already dispatched on an ordinary
            // workflow stop. Never infer automatically after a host error.
            let answer = match response {
                Response::Executed(a) => a,
                Response::Failed(f) => {
                    stats.host_failed += 1;
                    stop = Some(match f.error {
                        FailureKind::Unavailable => "host_unavailable",
                        FailureKind::Timeout => "host_timeout",
                        FailureKind::Denied => "host_denied",
                        FailureKind::InvalidOutput => "host_invalid_output",
                    });
                    continue;
                }
            };
            let operation = work.operation;
            let request_id = work.request_id.clone();
            let result = match work.commit(self.service, answer) {
                Ok(saved) => saved,
                Err(e) => {
                    stats.rejected += 1;
                    stop = Some(e);
                    continue;
                }
            };
            stats.round_trip_ms += sent.elapsed().as_millis();
            stats.accepted += 1;
            if result["next_stage"] == "completed" {
                stats.completed += 1;
            }
            self.pipe.write(
                json!({"event":"receipt","request_id":request_id,"work_id":result["work_id"],
                "stage":result["next_stage"],"host_usage":result["host_usage"],
                "saved":result["saved"],"preserved":result["preserved"]}),
                None,
            )?;
            if operation == "work_annotate" && result["next_stage"] == "annotation" {
                stop = Some("annotation_correction_required");
            }
            if result["next_stage"] == "crop" {
                stop = Some("crop_inspection_required");
            }
        })();
        // No automatic retries. A disconnected host may already have spent
        // budget; only an undispatched ready item can be released safely.
        if let Some(view) = ready.filter(|_| result != Err("pipe_write_error")) {
            self.service
                .execute("work_release", view.metadata["work"].clone());
        }
        result
    }
}

pub(super) fn run(
    service: &AgentService,
    input: Value,
) -> Result<bool, Box<dyn std::error::Error>> {
    let config: Config =
        serde_json::from_value(input).map_err(|_| "Invalid local vision host configuration")?;
    if std::io::stdout().is_terminal() || std::io::stdin().is_terminal() {
        return Err("Use a trusted application host with private standard pipes".into());
    }
    if !config.allow_local_host
        || config.job_id <= 0
        || !(1..=64).contains(&config.run_id.len())
        || !config
            .run_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        || !(1..=10_000).contains(&config.max_calls)
        || !(1..=8).contains(&config.workers)
        || !(1..=300).contains(&config.timeout_seconds)
    {
        return Err("Invalid scope, workers, budget, timeout or local host approval".into());
    }
    let status = service.execute("job_status", json!({"job_id":config.job_id,"limit":1}));
    if status.is_error
        || status.metadata["handoff"] != "agent"
        || status.metadata["state"] != "running"
        || !matches!(
            status.metadata["plan"]["mode"].as_str(),
            Some("curate" | "annotate")
        )
    {
        return Err("A running, Agent-owned curate or annotate job is required".into());
    }
    let policy = service.policy().metadata;
    let pipe = Pipe::new();
    if pipe.write(json!({"event":"policy","schema":"bdm-vision-host-v1",
        "instructions":policy["instructions"],"prefix_sha256":policy["vision_agent"]["prefix_sha256"],
        "work_assess":operation_schema("work_assess"),"work_annotate":operation_schema("work_annotate")
    }),None).is_err() {return Ok(false);}
    let host: Hello = pipe.read(Duration::from_secs(30))?;
    if host.prefix_sha256 != policy["vision_agent"]["prefix_sha256"]
        || !(1..=32).contains(&host.available_models.len())
        || host
            .available_models
            .iter()
            .any(|m| m.is_empty() || m.len() > 96)
    {
        return Err("Check host capabilities and policy digest".into());
    }
    let runner = Runner {
        service,
        config,
        pipe,
        plan: status.metadata["plan"].clone(),
        host,
    };
    let mut stats = Counters::default();
    let start = Instant::now();
    let outcome = runner.pump(&mut stats);
    let wall = start.elapsed();
    if outcome == Err("pipe_write_error") {
        return Ok(false);
    }
    let reason = outcome.unwrap_or_else(|e| e);
    let ok = outcome.is_ok();
    let reported = stats.host_failed + stats.accepted + stats.rejected;
    let summary = json!({"event":"summary","ok":ok,"reason":reason,"source":"local_bridge",
        "dispatched":stats.offered,"accepted_receipts":stats.accepted,
        "completed_items":stats.completed,"host_failures":stats.host_failed,"rejected_responses":stats.rejected,
        "host_failure_rate":(reported>0).then(||stats.host_failed as f64 / reported as f64),
        "unconfirmed":stats.offered-stats.accepted-stats.host_failed-stats.rejected,"prefetched":stats.prefetched,
        "peak_in_flight":stats.in_flight_peak,"preparation_ms":stats.prepared_ms,
        "wall_ms":wall.as_millis(),"accepted_steps_per_hour":(stats.accepted>0 && !wall.is_zero()).then(||stats.accepted as f64*3600.0/wall.as_secs_f64()),
        "average_response_and_write_ms":(stats.accepted>0).then(||stats.round_trip_ms as f64/stats.accepted as f64)});
    Ok(runner.pipe.write(summary, None).is_ok() && ok)
}
