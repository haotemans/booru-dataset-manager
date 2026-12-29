//! Durable, redacted journal for the local bridge. Neither writes here nor
//! successful response delivery grant approval to modify media. Record before
//! touching the pipe, then separately acknowledge delivery and the outcome.
use super::identifier;
use crate::agent::budget::{self, Dispatch};
use crate::{
    agent::{jobs::now, AgentService},
    ingest::storage,
};
use bdm_ports::IngestError;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Optional real observations, including reported spend on failed calls.
/// Do not keep arbitrary host messages, media, prompts or credentials in billing records.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VisionTelemetry {
    pub model: Option<String>,
    pub model_version: Option<String>,
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
    pub cached_input_tokens: Option<u32>,
    pub elapsed_ms: Option<u32>,
    pub cost_microusd: Option<u32>,
}

impl VisionTelemetry {
    fn sanitize(mut self) -> Self {
        for id in [&mut self.model, &mut self.model_version] {
            if id
                .as_ref()
                .is_some_and(|s| !identifier(s) || s.eq_ignore_ascii_case("unknown"))
            {
                *id = None;
            }
        }
        if self.model.is_none() {
            self.model_version = None;
        }
        if self
            .cached_input_tokens
            .is_some_and(|n| self.input_tokens.is_none_or(|total| n > total))
        {
            self.cached_input_tokens = None;
        }
        self
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VisionOutcome {
    Accepted,
    Partial,
    Rejected,
    HostTimeout,
    HostDenied,
    HostUnavailable,
    HostInvalidOutput,
    Deadline,
    Disconnected,
    ProtocolError,
}

impl AgentService {
    /// Reserve the cost and call together, before any request bytes are sent.
    pub fn prepare_vision_attempt(
        &self,
        work: &Value,
        header: &Value,
        preparation_ms: u64,
        ready_wait_ms: u64,
        approved_retries: &[String],
    ) -> Result<Dispatch, IngestError> {
        let mut repo = self.connection(false)?;
        let tx = storage(
            repo.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        let decision = Self::reserve_call(
            &tx,
            work,
            header,
            preparation_ms,
            ready_wait_ms,
            approved_retries,
            "bdm-vision-run",
        )?;
        storage(tx.commit())?;
        Ok(decision)
    }

    pub(in crate::agent) fn reserve_call(
        tx: &rusqlite::Transaction<'_>,
        work: &Value,
        header: &Value,
        preparation_ms: u64,
        ready_wait_ms: u64,
        approved_retries: &[String],
        owner: &str,
    ) -> Result<Dispatch, IngestError> {
        let job = header["job_id"].as_i64().ok_or(IngestError::Storage)?;
        let id = work["work_id"].as_i64().ok_or(IngestError::Storage)?;
        let ctx = &header["vision_context"];
        let stage = ctx["stage"].as_str().ok_or(IngestError::Storage)?;
        let task = header["task"]
            .as_str()
            .filter(|s| identifier(s))
            .ok_or(IngestError::Storage)?;
        let previous: Option<(String, String)> = storage(
            tx.query_row(
                "SELECT request_id,state FROM agent_vision_attempts
             WHERE job_id=?1 AND work_id=?2 AND stage=?3 ORDER BY generation DESC LIMIT 1",
                params![job, id, stage],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional(),
        )?;
        if previous.is_some_and(|(request, state)| {
            matches!(
                state.as_str(),
                "prepared" | "sent" | "unconfirmed" | "host_timeout"
            ) && !approved_retries.contains(&request)
        }) {
            return Ok(Dispatch::NeedsReview);
        }
        let quote = header["max_cost_microusd"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok());
        let decision = budget::check(tx, job, quote)?;
        if decision != Dispatch::Ready {
            return Ok(decision);
        }
        let inserted = storage(tx.execute(
            "INSERT INTO agent_vision_attempts
             (request_id,job_id,work_id,generation,stage,requested_model,task,prompt_version,
              preview_bytes,preparation_ms,ready_wait_ms,started_at,state)
             SELECT ?1,w.job_id,w.id,w.generation,w.stage,?2,?3,?4,?5,?6,?7,?8,'prepared'
             FROM agent_work w JOIN agent_jobs j ON j.id=w.job_id
             WHERE w.job_id=?9 AND w.id=?10 AND w.stage=?11 AND w.generation=?12
               AND w.lease=?13 AND w.viewed=w.sha AND w.sha=?14 AND w.expires>?8 AND w.busy=0
               AND w.owner=?15 AND j.state='running'
               AND NOT EXISTS(SELECT 1 FROM agent_handoffs WHERE job_id=w.job_id AND human=1)
               AND NOT EXISTS(SELECT 1 FROM agent_handoff_wait WHERE job_id=w.job_id)",
            params![
                    header["request_id"]
                        .as_str()
                        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())),
                    header["model"].as_str().filter(|s| identifier(s)),
                    task,
                    ctx["routes"][task]["prompt_version"]
                        .as_str()
                        .filter(|s| identifier(s)),
                    header["display_preview"]["byte_length"].as_u64(),
                    preparation_ms,
                    ready_wait_ms,
                    now(),
                    job,
                    id,
                    stage,
                    work["generation"].as_i64(),
                    work["lease_token"].as_str(),
                    work["expected_sha256"].as_str(),
                    owner
                ],
        ))?;
        if inserted != 1 {
            return Err(IngestError::Storage);
        }
        if let Some(maximum) = quote {
            storage(tx.execute(
                "INSERT INTO agent_vision_reservations(request_id,microusd) VALUES(?1,?2)",
                params![header["request_id"].as_str(), maximum],
            ))?;
        }
        Ok(Dispatch::Ready)
    }

    pub fn mark_vision_sent(&self, request: &str) -> Result<(), IngestError> {
        let n=storage(self.connection(false)?.connection.execute(
            "UPDATE agent_vision_attempts SET state='sent' WHERE request_id=?1 AND state='prepared'",
            [request]))?;
        if n != 1 {
            return Err(IngestError::Storage);
        }
        Ok(())
    }

    pub fn record_vision_outcome(
        &self,
        request: &str,
        outcome: VisionOutcome,
        usage: Option<VisionTelemetry>,
        response_ms: u64,
        write_ms: Option<u64>,
    ) -> Result<(), IngestError> {
        let state = match outcome {
            VisionOutcome::Accepted => "accepted",
            VisionOutcome::Partial => "partial",
            VisionOutcome::Rejected => "rejected",
            VisionOutcome::HostTimeout => "host_timeout",
            VisionOutcome::Deadline
            | VisionOutcome::Disconnected
            | VisionOutcome::ProtocolError => "unconfirmed",
            _ => "host_failed",
        };
        let record = json!({"outcome":outcome,"usage":usage.map(VisionTelemetry::sanitize),
                          "response_ms":response_ms,"write_ms":write_ms});
        let mut repo = self.connection(false)?;
        let tx = storage(
            repo.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        let job = storage(tx.query_row(
            "UPDATE agent_vision_attempts SET state=?2,outcome=?3 WHERE request_id=?1 AND state='sent' RETURNING job_id",
            params![request, state, record.to_string()],
            |row| row.get(0),
        ))?;
        crate::agent::jobs::handoff::settle(&tx, job)?;
        storage(tx.commit())
    }
}
