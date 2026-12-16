//! Launch the actual GUI binary in the explicit headless mode. No HTTP, no
//! current account, no catalog fixtures outside this temporary directory.
use bdm_infrastructure::{
    agent::{AgentService, CatalogObserver},
    catalog::SqliteCatalog,
};
use serde_json::json;
use std::{
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
struct Worker(Child);
impl Drop for Worker {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

#[test]
fn explicit_desktop_worker_locks_its_catalog_and_accepts_pid_bound_stop() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let db = root.join("catalog.sqlite3");
    drop(SqliteCatalog::open(&db).unwrap());
    let identity = serde_json::to_string(&CatalogObserver::file_identity(&db).unwrap()).unwrap();
    let service = AgentService::open(&db, root, root, true).unwrap();
    let mut worker = Worker(
        Command::new(env!("CARGO_BIN_EXE_bdm-desktop"))
            .args([
                "--subscription-worker",
                "--allow-writes",
                "--enable-refresh-schedules",
            ])
            .arg(&db)
            .arg(root)
            .arg(identity)
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(worker.0.try_wait().unwrap().is_none());
        let page = service.execute("download_subscription", json!({"action":"dashboard"}));
        if page.metadata["daemon"]["alive"] == true {
            assert_eq!(page.metadata["daemon"]["pid"], worker.0.id());
            break;
        }
        assert!(Instant::now() < deadline, "daemon was not observable");
        std::thread::sleep(Duration::from_millis(60));
    }
    let stop = service.execute("daemon_stop", json!({"expected_pid":worker.0.id()}));
    assert_eq!(stop.metadata["stop_requested"], true, "{:?}", stop.metadata);
    loop {
        if let Some(status) = worker.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "daemon did not stop");
        std::thread::sleep(Duration::from_millis(60));
    }
    assert_eq!(
        service
            .execute("download_subscription", json!({"action":"dashboard"}))
            .metadata["daemon"]["alive"],
        false
    );
}
