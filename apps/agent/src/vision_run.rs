//! Opt-in local host bridge. The host controls actual model execution;
//! only BDM can hold the lease, choose the operation or submit a write.
mod pipe;
use bdm_infrastructure::agent::{
    budget::Dispatch, operation_schema, AgentService, ServiceReply, VisionOutcome, VisionTelemetry,
};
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
    #[serde(default)]
    joint_finish: bool,
    #[serde(default)]
    retry_unconfirmed_request_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    prefix_sha256: String,
    available_models: Vec<String>,
    #[serde(default)]
    max_cost_microusd_by_model: BTreeMap<String, u32>,
    #[serde(default)]
    joint_finish: bool,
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
    annotation: Option<Value>,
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
    usage: Option<VisionTelemetry>,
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
    joint: Vec<String>,
}

impl Answer {
    fn telemetry(&self) -> VisionTelemetry {
        VisionTelemetry {
            model: Some(self.model.clone()),
            model_version: Some(self.model_version.clone()),
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cached_input_tokens: self.cached_input_tokens,
            elapsed_ms: self.elapsed_ms,
            cost_microusd: self.cost_microusd,
        }
    }
}

fn inject_model(payload: &mut Value, model: &str) -> Result<(), &'static str> {
    let payload = payload.as_object_mut().ok_or("invalid_payload")?;
    // The actual host may never supply application-owned authority, usage
    // fields or a next-item claim inside either child of a compound request.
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
        "next_owner",
    ] {
        if payload.contains_key(key) {
            return Err("reserved_payload_field");
        }
    }
    payload.insert("model".into(), json!(model));
    Ok(())
}

impl Work {
    fn commit(mut self, service: &AgentService, mut reply: Answer) -> Result<Value, &'static str> {
        if reply.inspected_preview_sha256 != self.preview_sha
            || reply.model != self.model
            || reply.model.eq_ignore_ascii_case("unknown")
            || reply.model_version.eq_ignore_ascii_case("unknown")
        {
            return Err("inspection_or_model_mismatch");
        }
        inject_model(&mut reply.payload, &reply.model)?;
        let combine = !self.joint.is_empty()
            && reply.payload["decision"] == "keep"
            && reply.payload["crop_candidate"] != true;
        if combine != reply.annotation.is_some() {
            return Err("invalid_joint_annotation");
        }
        if let Some(annotation) = &mut reply.annotation {
            inject_model(annotation, &reply.model)?;
            self.covered.extend(self.joint);
        }
        reply.payload["host_usage"] = json!({
            "task":self.task,"model_version":reply.model_version,"covered_tasks":self.covered,
            "input_tokens":reply.input_tokens,"output_tokens":reply.output_tokens,
            "cached_input_tokens":reply.cached_input_tokens,"cost_microusd":reply.cost_microusd,
            "elapsed_ms":reply.elapsed_ms
        });
        let mut input = self.envelope.clone();
        input["request_id"] = json!(self.request_id);
        let op = if let Some(annotation) = reply.annotation {
            // Billing belongs to the assessment child ONCE, even if validation
            // defers the image or the annotation requires a correction.
            input["payload"] = json!({"assessment":reply.payload,"annotation":annotation});
            "work_finish"
        } else {
            input["payload"] = reply.payload;
            self.operation
        };
        let mut saved = service.execute(op, input);
        if saved.is_error {
            return Err(if saved.metadata["assessment_saved"] == true {
                "assessment_saved_annotation_rejected"
            } else {
                "service_rejected_result"
            });
        }
        if combine {
            saved.metadata["host_usage"] = saved.metadata["assessment"]["host_usage"].take();
            for key in ["saved", "preserved"] {
                saved.metadata[key] = saved.metadata["annotation"][key].clone();
            }
        }
        let next = &saved.metadata["next_stage"];
        if (next == "annotation" || next == "crop")
            && service.execute("work_release", self.envelope).is_error
        {
            return Err("write_saved_check_job_status");
        }
        Ok(saved.metadata)
    }
}

struct Ready {
    view: ServiceReply,
    prepared_ms: u64,
    ready_at: Instant,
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
    ) -> Result<Option<Ready>, &'static str> {
        let start = Instant::now();
        let view = self.service.execute("work_next",json!({
            "job_id":self.config.job_id,"owner":"bdm-vision-run",
            "request_id":format!("vision:{}:{}:{sequence}",self.config.job_id,self.config.run_id)
        }));
        let prepared_ms = start.elapsed().as_millis() as u64;
        stats.prepared_ms += u128::from(prepared_ms);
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
        Ok(Some(Ready {
            view,
            prepared_ms,
            ready_at: Instant::now(),
        }))
    }

    fn offer(&self, ready: &mut Ready, stats: &mut Counters) -> Result<Work, &'static str> {
        let view = &mut ready.view;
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
        let mut joint = Vec::new();
        if self.config.joint_finish && self.host.joint_finish && operation == "work_assess" {
            let candidate =
                json!({"stage":"annotation","routes":context["joint_annotation_routes"]});
            if self
                .route(&candidate)
                .is_ok_and(|(_, _, chosen)| chosen == model)
            {
                joint = candidate["routes"]
                    .as_object()
                    .ok_or("missing_route")?
                    .keys()
                    .filter(|k| *k != "review")
                    .cloned()
                    .collect();
            }
        }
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
                    joint,
                    model
                ])
                .to_string()
            )
        );
        let tag_vocabulary = self
            .service
            .vision_host_tag_vocabulary(view)
            .map_err(|_| "private_vocabulary_unavailable")?;
        // Particularly important after waiting in the ready slot: a pause,
        // human handoff or revoked scope must prevent a new dispatch.
        if self
            .service
            .execute("work_heartbeat", envelope.clone())
            .is_error
        {
            return Err("lease_lost");
        }
        let mut header = json!({"event":"infer","request_id":request_id,"operation":operation,
            "task":task,"covered_tasks":covered,"model":model,"vision_context":context,
            "joint_finish":!joint.is_empty(),"joint_annotation_tasks":joint,
            "job_id":self.config.job_id,"work_id":envelope["work_id"],"generation":envelope["generation"],
            "media_id":m["id"],"dimensions":m["dimensions"],"view_transform":m["view_transform"],
            "display_preview":m["display_preview"],"display_dimensions":m["display_dimensions"],
            "tag_vocabulary":tag_vocabulary,"characters":m["characters"],
            "character_hierarchy":m["character_hierarchy"],"illustration_filter":m["illustration_filter"],
            "remaining_calls_after_dispatch":self.config.max_calls-stats.offered-1});
        // The intent must commit before the host sees even the first byte.
        let retry = &self.config.retry_unconfirmed_request_ids;
        if let Some(quote) = self.host.max_cost_microusd_by_model.get(&model) {
            header["max_cost_microusd"] = json!(quote);
        }
        let frame = Pipe::encode(header, Some(image))?;
        match self
            .service
            .prepare_vision_attempt(
                &envelope,
                &frame.0,
                ready.prepared_ms,
                ready.ready_at.elapsed().as_millis() as u64,
                retry,
            )
            .map_err(|_| "dispatch_journal_failed")?
        {
            Dispatch::Ready => {}
            Dispatch::NeedsReview => return Err("unconfirmed_dispatch_requires_review"),
            Dispatch::CallLimit => return Err("job_call_limit"),
            Dispatch::CostLimit => return Err("job_cost_limit"),
            Dispatch::NoQuote => return Err("job_cost_unverifiable"),
        }
        self.pipe.write_encoded(frame.1)?;
        self.service
            .mark_vision_sent(&request_id)
            .map_err(|_| "dispatch_confirmation_failed")?;
        stats.offered += 1;
        Ok(Work {
            envelope,
            operation,
            request_id,
            preview_sha,
            model,
            task,
            covered,
            joint,
        })
    }

    fn pump(&self, stats: &mut Counters) -> Result<&'static str, &'static str> {
        let mut pending = BTreeMap::new();
        let mut ready: Option<Ready> = None;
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
                    Err(e @ ("pipe_write_error" | "dispatch_confirmation_failed")) => {
                        ready = None; // Possibly sent. Do not release to a new claimant.
                        return Err(e);
                    }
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
            let oldest = pending.values().map(|(t, _)| *t).min().unwrap();
            let response: Response = self.pipe.read_until(oldest + deadline)?;
            let id = match &response {
                Response::Executed(a) => &a.request_id,
                Response::Failed(f) => &f.request_id,
            };
            let (sent, work) = pending.remove(id).ok_or("unknown_or_duplicate_response")?;
            // Drain requests that were already dispatched on an ordinary
            // workflow stop. Never infer automatically after a host error.
            let response_ms = sent.elapsed().as_millis() as u64;
            let journal_id = id.clone();
            let record = |state, usage, write_ms| {
                self.service
                    .record_vision_outcome(&journal_id, state, usage, response_ms, write_ms)
                    .map_err(|_| "dispatch_journal_failed")
            };
            let answer = match response {
                Response::Executed(a) => a,
                Response::Failed(f) => {
                    stats.host_failed += 1;
                    let (reason, state) = match f.error {
                        FailureKind::Unavailable => {
                            ("host_unavailable", VisionOutcome::HostUnavailable)
                        }
                        FailureKind::Timeout => ("host_timeout", VisionOutcome::HostTimeout),
                        FailureKind::Denied => ("host_denied", VisionOutcome::HostDenied),
                        FailureKind::InvalidOutput => {
                            ("host_invalid_output", VisionOutcome::HostInvalidOutput)
                        }
                    };
                    record(state, f.usage, None)?;
                    stop = Some(reason);
                    continue;
                }
            };
            let operation = work.operation;
            let request_id = work.request_id.clone();
            let combined = answer.annotation.is_some();
            let reported = answer.telemetry();
            let start = Instant::now();
            let result = work.commit(self.service, answer);
            let write_ms = Some(start.elapsed().as_millis() as u64);
            let result = match result {
                Ok(saved) => {
                    let state = if (operation == "work_annotate" || combined)
                        && saved["next_stage"] == "annotation"
                    {
                        VisionOutcome::Partial
                    } else {
                        VisionOutcome::Accepted
                    };
                    record(state, Some(reported), write_ms)?;
                    saved
                }
                Err(e) => {
                    stats.rejected += 1;
                    let state = if matches!(
                        e,
                        "assessment_saved_annotation_rejected" | "write_saved_check_job_status"
                    ) {
                        VisionOutcome::Partial
                    } else {
                        VisionOutcome::Rejected
                    };
                    record(state, Some(reported), write_ms)?;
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
                "stage":result["next_stage"],"joint_finish":combined,
                "assessment_saved":result["assessment_saved"],"annotation_attempted":result["annotation_attempted"],"host_usage":result["host_usage"],
                "saved":result["saved"],"preserved":result["preserved"]}),
                None,
            )?;
            if (operation == "work_annotate" || combined) && result["next_stage"] == "annotation" {
                stop = Some("annotation_correction_required");
            }
            if result["next_stage"] == "crop" {
                stop = Some("crop_inspection_required");
            }
        })();
        // No automatic retries. A disconnected host may already have spent
        // budget; only an undispatched ready item can be released safely.
        for (id, (sent, _)) in pending {
            let state = match result {
                Err("host_timeout") => VisionOutcome::Deadline,
                Err("host_disconnected" | "pipe_write_error") => VisionOutcome::Disconnected,
                _ => VisionOutcome::ProtocolError,
            };
            // Failure to update is conservative: the existing 'sent' row is
            // already an unresolved, retry-blocking attempt.
            let _ = self.service.record_vision_outcome(
                &id,
                state,
                None,
                sent.elapsed().as_millis() as u64,
                None,
            );
        }
        if let Some(Ready { view, .. }) = ready {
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
        || config.retry_unconfirmed_request_ids.len() > 64
        || config
            .retry_unconfirmed_request_ids
            .iter()
            .any(|id| id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()))
        || !(1..=10_000).contains(&config.max_calls)
        || !(1..=8).contains(&config.workers)
        || !(1..=300).contains(&config.timeout_seconds)
    {
        return Err("Invalid scope, workers, budget, timeout or local host approval".into());
    }
    let status = service.execute("job_status", json!({"job_id":config.job_id,"limit":1}));
    if status.is_error
        || status.metadata["handoff"] != "agent"
        || !status.metadata["handoff_pending"].is_null()
        || status.metadata["state"] != "running"
        || !matches!(
            status.metadata["plan"]["mode"].as_str(),
            Some("curate" | "annotate")
        )
    {
        return Err("A running, Agent-owned curate or annotate job is required".into());
    }
    let policy = service.policy().metadata;
    let pipe = Pipe::new(config.workers);
    if pipe.write(json!({"event":"policy","schema":"bdm-vision-host-v1",
        "instructions":policy["instructions"],"prefix_sha256":policy["vision_agent"]["prefix_sha256"],
        "joint_finish":config.joint_finish,
        "work_assess":operation_schema("work_assess"),"work_annotate":operation_schema("work_annotate")
    }),None).is_err() {return Ok(false);}
    let host: Hello = pipe.read_until(Instant::now() + Duration::from_secs(30))?;
    if host.prefix_sha256 != policy["vision_agent"]["prefix_sha256"]
        || !(1..=32).contains(&host.available_models.len())
        || host
            .max_cost_microusd_by_model
            .keys()
            .any(|model| !host.available_models.contains(model))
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
        "host_failure_rate":(reported>0).then_some(stats.host_failed as f64 / reported as f64),
        "unconfirmed":stats.offered-stats.accepted-stats.host_failed-stats.rejected,"prefetched":stats.prefetched,
        "peak_in_flight":stats.in_flight_peak,"preparation_ms":stats.prepared_ms,
        "wall_ms":wall.as_millis(),"accepted_steps_per_hour":(stats.accepted>0 && !wall.is_zero()).then_some(stats.accepted as f64*3600.0/wall.as_secs_f64()),
        "average_response_and_write_ms":(stats.accepted>0).then_some(stats.round_trip_ms as f64/stats.accepted as f64)});
    Ok(runner.pipe.write(summary, None).is_ok() && ok)
}
