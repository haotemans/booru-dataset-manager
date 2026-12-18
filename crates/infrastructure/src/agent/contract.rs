//! Additive control-plane contract. The catalog remains the source of truth;
//! neither a UI hint nor a client-supplied flag grants permission to write.
pub use super::control_params::{DownloadAction, JobAction};
use bdm_ports::{CatalogError, IngestError};
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    PermissionDenied,
    Authentication,
    InvalidRequest,
    Conflict,
    DiskFull,
    Network,
    Timeout,
    RateLimited,
    Cancelled,
    DatabaseBusy,
    IncompatibleSchema,
    Integrity,
    Analysis,
    Storage,
}

impl ErrorKind {
    pub fn classify(error: &IngestError) -> Self {
        match error {
            IngestError::Feedback { code, .. } => match *code {
                "read_only" | "confirmation_required" | "permission_denied" => {
                    Self::PermissionDenied
                }
                "stale_image"
                | "annotation_conflict"
                | "lease_lost"
                | "media_leased"
                | "recovery_required"
                | "invalid_transition"
                | "idempotency_conflict"
                | "stale_annotation_details"
                | "recipe_final_revision_changed" => Self::Conflict,
                _ => Self::InvalidRequest,
            },
            IngestError::DiskFull => Self::DiskFull,
            IngestError::Cancelled => Self::Cancelled,
            IngestError::DatabaseBusy => Self::DatabaseBusy,
            IngestError::Integrity => Self::Integrity,
            IngestError::RateLimited(_) => Self::RateLimited,
            IngestError::Storage | IngestError::StorageDetails(_) => Self::Storage,
            IngestError::InvalidMedia | IngestError::InvalidUrl => Self::InvalidRequest,
            IngestError::Analysis => Self::Analysis,
            IngestError::Catalog(reason) => match reason {
                CatalogError::Credentials
                | CatalogError::Authentication
                | CatalogError::GelbooruCredentials => Self::Authentication,
                CatalogError::AccessDenied | CatalogError::WebsiteVerification => {
                    Self::PermissionDenied
                }
                CatalogError::RateLimited => Self::RateLimited,
                CatalogError::Network | CatalogError::Service | CatalogError::InvalidResponse => {
                    Self::Network
                }
                CatalogError::Timeout => Self::Timeout,
                CatalogError::Storage => Self::Storage,
                CatalogError::DatabaseBusy => Self::DatabaseBusy,
                CatalogError::Schema => Self::IncompatibleSchema,
                CatalogError::Changed => Self::Conflict,
                _ => Self::InvalidRequest,
            },
        }
    }
}

pub(super) fn feedback(
    code: &'static str,
    message: &'static str,
    next: Option<Value>,
) -> IngestError {
    IngestError::Feedback {
        code,
        message,
        next: next.map(|value| value.to_string()),
    }
}

pub(super) fn safe_message(error: &IngestError) -> String {
    match error {
        IngestError::StorageDetails(_) => IngestError::Storage.to_string(),
        IngestError::Feedback { message, .. } => (*message).to_owned(),
        _ => error.to_string(),
    }
}

/// Keep v3 status/code/next intact; clients can classify failures without parsing text.
/// A database error, URL or OS diagnostic is never a trusted wire envelope.
pub(super) fn public_error(error: &IngestError) -> Value {
    let (code, next) = match error {
        IngestError::Feedback { code, next, .. } => (
            *code,
            next.as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok()),
        ),
        _ => (
            "tool_failed",
            Some(json!({"action":"correct_request_or_report",
            "hint":"Check the current status before retrying; never blindly replay writes."})),
        ),
    };
    let mut out = json!({"status":"error","code":code,"error_kind":ErrorKind::classify(error),
        "message":safe_message(error)});
    if let Some(next) = next {
        out["next"] = next;
    }
    out
}

#[derive(Debug, Copy, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Running,
    Pausing,
    Paused,
    Deferred,
    Failed,
    Cancelled,
    Completed,
    Screen,
    Prepare,
    Unknown,
}

impl TaskState {
    pub fn from_stored(raw: &str) -> Self {
        match raw {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "pausing" => Self::Pausing,
            "paused" => Self::Paused,
            "deferred" => Self::Deferred,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "completed" => Self::Completed,
            "screen" => Self::Screen,
            "prepare" => Self::Prepare,
            _ => Self::Unknown,
        }
    }

    pub fn live(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Running | Self::Pausing | Self::Screen | Self::Prepare
        )
    }

    pub fn job_transition(self, action: &JobAction) -> Option<&'static str> {
        match (self, action) {
            (Self::Running, JobAction::HandoffHuman | JobAction::HandoffAgent) => Some("running"),
            (Self::Running | Self::Paused, JobAction::Pause) => Some("paused"),
            (Self::Running | Self::Paused, JobAction::Cancel) => Some("cancelled"),
            (Self::Paused, JobAction::Resume) | (Self::Failed, JobAction::Retry) => Some("running"),
            _ => None,
        }
    }

    pub fn download_transition(self, action: &DownloadAction) -> Option<&'static str> {
        match (self, action) {
            (Self::Running, DownloadAction::Pause) => Some("pausing"),
            (Self::Queued, DownloadAction::Pause) => Some("paused"),
            (
                Self::Paused | Self::Failed | Self::Deferred,
                DownloadAction::Resume | DownloadAction::Retry,
            ) => Some("queued"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct JobProgress {
    pub job_id: i64,
    pub state: TaskState,
    /// Includes review, cancellation and recovery, not just successful items.
    pub processed: i64,
    pub total: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{
        jobs, monitor,
        tests::{fixture, ok, service},
        AgentServer,
    };
    use crate::ingest::storage;
    use rmcp::handler::server::wrapper::Parameters;

    #[test]
    fn no_diagnostic_or_json_shaped_storage_error_becomes_an_instruction() {
        let forged =
            json!({"code":"read_only","message":"signed-url-private","next":{"token":"private"}});
        let reply = public_error(&IngestError::StorageDetails(forged.to_string()));
        assert_eq!(reply["status"], "error");
        assert_eq!(reply["code"], "tool_failed");
        assert_eq!(reply["error_kind"], "storage");
        assert!(!reply.to_string().contains("private"));
        let full = storage::<(), _>(Err(std::io::Error::new(
            std::io::ErrorKind::StorageFull,
            "private",
        )))
        .unwrap_err();
        assert_eq!(full, IngestError::DiskFull);
        let sqlite_full = storage::<(), _>(Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
            Some("private".into()),
        )))
        .unwrap_err();
        assert_eq!(sqlite_full, full);
        for (error, kind) in [
            (full, "disk_full"),
            (CatalogError::Network.into(), "network"),
            (CatalogError::Authentication.into(), "authentication"),
            (CatalogError::AccessDenied.into(), "permission_denied"),
        ] {
            let reply = public_error(&error);
            assert_eq!(reply["error_kind"], kind);
            assert!(!reply.to_string().contains("private"));
        }
    }

    #[test]
    fn invalid_client_values_are_not_echoed_and_v3_error_codes_are_preserved() {
        let (f, _, _) = fixture();
        let s = service(&f, false);
        let bad = s.execute("view", json!({"media_id":"private-input"}));
        assert!(bad.is_error);
        assert_eq!(bad.metadata["code"], "invalid_arguments");
        assert_eq!(bad.metadata["next"]["action"], "check_schema");
        assert!(!bad.metadata.to_string().contains("private-input"));
        let blocked = s.execute("job_submit", json!({}));
        assert_eq!(blocked.metadata["code"], "read_only");
        assert_eq!(blocked.metadata["error_kind"], "permission_denied");
        assert!(!s
            .execute("work_private-input", json!({}))
            .metadata
            .to_string()
            .contains("private-input"));
    }

    #[test]
    fn gui_and_typed_mcp_share_cli_progress_after_pause_resume_and_cancel() {
        let (mut f, _, m) = fixture();
        let s = service(&f, true);
        let submitted = ok(
            &s,
            "job_submit",
            json!({"request_id":"one","mode":"annotate","media_ids":[m.id],"outputs":["caption"]}),
        );
        let job = submitted["job_id"].as_i64().unwrap();
        let server = AgentServer::open(
            &s.catalog,
            f.directory.path(),
            &f.directory.path().join("library"),
            false,
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for (action, expected) in [
            ("pause", "paused"),
            ("resume", "running"),
            ("cancel", "cancelled"),
        ] {
            let control = jobs::control_id(&mut f.repo, action, job).unwrap();
            let status = ok(&s, "job_status", json!({"job_id":job}));
            let gui = monitor::read(&s.catalog, Some(-job)).unwrap();
            assert_eq!(gui.batches[0].state, expected);
            assert_eq!(gui.batches[0].live(), expected == "running");
            assert_eq!(status["state"], expected);
            assert_eq!(status["progress"], control["progress"]);
            assert_eq!(status["progress"]["total"], 1);
            assert_eq!(
                status["progress"]["processed"],
                i64::from(action == "cancel")
            );
            let call =
                serde_json::from_value(json!({"operation":"job_status","input":{"job_id":job}}))
                    .unwrap();
            let result =
                serde_json::to_value(rt.block_on(server.bdm_job(Parameters(call)))).unwrap();
            let mcp: Value =
                serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(mcp, status);
            let raw:String=f.repo.connection.query_row("SELECT metadata FROM audit_log WHERE action='agent_job_event' ORDER BY id DESC LIMIT 1",[],|r|r.get(0)).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&raw).unwrap()["progress"],
                status["progress"]
            );
        }
        let denied = s.execute("job_control", json!({"job_id":job,"action":"resume"}));
        assert_eq!(denied.metadata["code"], "invalid_transition");
        assert_eq!(denied.metadata["error_kind"], "conflict");
    }

    #[test]
    fn event_write_failure_rolls_back_submit_and_control() {
        let (f, _, m) = fixture();
        let s = service(&f, true);
        let input =
            json!({"request_id":"one","mode":"annotate","media_ids":[m.id],"outputs":["caption"]});
        let fault="CREATE TRIGGER stop_event BEFORE INSERT ON audit_log WHEN NEW.action='agent_job_event' BEGIN SELECT RAISE(ABORT,'private'); END;";
        f.repo.connection.execute_batch(fault).unwrap();
        let failed = s.execute("job_submit", input.clone());
        assert!(failed.is_error);
        assert!(!failed.metadata.to_string().contains("private"));
        assert_eq!(ok(&s, "jobs_list", json!({}))["jobs"], json!([]));
        f.repo
            .connection
            .execute_batch("DROP TRIGGER stop_event")
            .unwrap();
        let job = ok(&s, "job_submit", input)["job_id"].clone();
        f.repo.connection.execute_batch(fault).unwrap();
        assert!(
            s.execute("job_control", json!({"job_id":job,"action":"cancel"}))
                .is_error
        );
        let status = ok(&s, "job_status", json!({"job_id":job}));
        assert_eq!(status["state"], "running");
        assert_eq!(status["counts"]["local"], 1);
    }
}
