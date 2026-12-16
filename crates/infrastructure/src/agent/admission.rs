//! Per-server stdio admission. Refuse overload before opening a catalog or
//! spawning a blocking worker; reserve control capacity for lease operations.
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(super) const WORK_LIMIT: usize = 2;
pub(super) const CONTROL_LIMIT: usize = 2;

#[derive(Clone)]
pub(super) struct Admission {
    work: Arc<Semaphore>,
    control: Arc<Semaphore>,
}

impl Default for Admission {
    fn default() -> Self {
        Self {
            work: Arc::new(Semaphore::new(WORK_LIMIT)),
            control: Arc::new(Semaphore::new(CONTROL_LIMIT)),
        }
    }
}

impl Admission {
    pub(super) fn work(&self) -> Option<OwnedSemaphorePermit> {
        self.work.clone().try_acquire_owned().ok()
    }

    pub(super) fn operation(&self, operation: &str) -> Option<OwnedSemaphorePermit> {
        // These are small persisted state transitions. Keep queries and any
        // step that may decode pixels, run providers or commit an output in
        // the work lane. Unknown operations never get reserved capacity.
        if matches!(operation, "work_heartbeat" | "work_release" | "job_control") {
            self.control.clone().try_acquire_owned().ok()
        } else {
            self.work()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_clones_share_work_cap_and_reserved_control_is_independent() {
        let admission = Admission::default();
        let another_client = admission.clone();
        let image = admission.work().unwrap();
        let crop = another_client.operation("work_apply_view").unwrap();
        assert!(admission.work().is_none());
        assert!(another_client.operation("jobs_tick").is_none());
        let heartbeat = another_client.operation("work_heartbeat").unwrap();
        let release = admission.operation("work_release").unwrap();
        assert!(another_client.operation("job_control").is_none());
        drop(heartbeat);
        assert!(another_client.operation("job_control").is_some());
        drop(crop);
        assert!(admission.operation("work_preview").is_some());
        drop((image, release));
    }

    #[test]
    fn saturated_mcp_work_returns_busy_while_a_real_lease_can_renew() {
        use crate::agent::{
            tests::{fixture, start_work},
            AgentServer,
        };
        use serde_json::{json, Value};

        let (f, _, m) = fixture();
        let (_service, work, _) = start_work(&f, m.id, "annotate");
        let path = f.directory.path();
        let server = AgentServer::open(
            &path.join("catalog.sqlite3"),
            path,
            &path.join("library"),
            true,
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let first = server.admission.work().unwrap();
        let second = server.admission.work().unwrap();
        let work_envelope = json!({
            "work_id":work["work_id"],
            "lease_token":work["lease_token"],
            "generation":work["generation"]
        });
        let blocked =
            rt.block_on(server.execute_operation("work_view".into(), work_envelope.clone()));
        let body: Value =
            serde_json::from_str(&blocked.content[0].as_text().unwrap().text).unwrap();
        assert_eq!(body["error"]["code"], "server_busy");
        assert_eq!(body["error"]["retryable"], true);
        let standalone = rt.block_on(server.task(true, |_, _| {
            panic!("Overloaded adapter must not start its task");
        }));
        let body: Value =
            serde_json::from_str(&standalone.content[0].as_text().unwrap().text).unwrap();
        assert_eq!(body["error"]["code"], "server_busy");
        let renewed = rt.block_on(server.execute_operation("work_heartbeat".into(), work_envelope));
        assert_ne!(serde_json::to_value(renewed).unwrap()["isError"], true);
        drop((first, second));
        let passed = rt.block_on(server.execute_operation("jobs_list".into(), json!({})));
        assert_ne!(serde_json::to_value(passed).unwrap()["isError"], true);
    }
}
