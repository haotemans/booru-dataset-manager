//! Per-server stdio admission. Refuse overload before opening a catalog or
//! spawning a blocking worker; reserve control capacity for lease operations.
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(super) const CONTROL_LIMIT: usize = 2;

#[derive(Clone)]
pub(super) struct Admission {
    work: Arc<Semaphore>,
    control: Arc<Semaphore>,
}

impl Admission {
    pub(super) fn new(resources: bdm_config::AgentResources) -> Self {
        Self {
            work: Arc::new(Semaphore::new(resources.work_slots())),
            control: Arc::new(Semaphore::new(CONTROL_LIMIT)),
        }
    }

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
        let admission = Admission::new(bdm_config::AgentResources::default());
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
    fn configured_mcp_work_caps_return_busy_while_a_real_lease_can_renew() {
        use crate::agent::{
            tests::{fixture, start_work},
            AgentServer, WorkControlArgs, WorkViewArgs,
        };
        use rmcp::handler::server::wrapper::Parameters;
        use serde_json::{json, Value};

        let (f, _, m) = fixture();
        let (_service, work, _) = start_work(&f, m.id, "annotate");
        let path = f.directory.path();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for (mode, override_slots, capacity) in [
            ("eco", None, 1),
            ("balanced", None, 2),
            ("performance", None, 3),
            ("eco", Some("4"), 4),
        ] {
            let resources =
                bdm_config::AgentResources::parse(Some(mode), override_slots, None).unwrap();
            let server = AgentServer::open_with_resources(
                &path.join("catalog.sqlite3"),
                path,
                &path.join("library"),
                true,
                resources,
            )
            .unwrap();
            let permits = (0..capacity)
                .map(|_| server.admission.work().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                server.service.policy().metadata["mcp_admission"]["work"],
                capacity
            );
            let work_envelope = json!({
                "work_id":work["work_id"],
                "lease_token":work["lease_token"],
                "generation":work["generation"]
            });
            let args = serde_json::from_value::<WorkViewArgs>(work_envelope.clone()).unwrap();
            let blocked = rt.block_on(server.bdm_work_view(Parameters(args)));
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
            let mut heartbeat = work_envelope.clone();
            heartbeat["action"] = json!("heartbeat");
            let args = serde_json::from_value::<WorkControlArgs>(heartbeat).unwrap();
            let renewed = rt.block_on(server.bdm_work_control(Parameters(args)));
            assert_ne!(serde_json::to_value(renewed).unwrap()["isError"], true);
            drop(permits);
            let args = serde_json::from_value::<WorkViewArgs>(work_envelope).unwrap();
            let passed = rt.block_on(server.bdm_work_view(Parameters(args)));
            assert_ne!(serde_json::to_value(&passed).unwrap()["isError"], true);
            assert_eq!(passed.content.len(), 2, "real MCP image plus metadata");
        }
    }
}
