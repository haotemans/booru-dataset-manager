use bdm_infrastructure::{agent::AgentService, catalog::SqliteCatalog};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Output, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn invoke(root: &Path, writes: bool, request: Value) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bdm"));
    cmd.arg("approved_cleanup")
        .arg("--catalog")
        .arg(root.join("catalog.sqlite3"))
        .arg("--project-root")
        .arg(root)
        .arg("--library-root")
        .arg(root.join("library"))
        .args(["--input", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if writes {
        cmd.arg("--allow-writes");
    }
    let mut child = cmd.spawn().unwrap();
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    child.wait_with_output().unwrap()
}
fn reply(command: Output, success: bool) -> Value {
    assert_eq!(
        command.status.success(),
        success,
        "{}\n{}",
        String::from_utf8_lossy(&command.stdout),
        String::from_utf8_lossy(&command.stderr)
    );
    serde_json::from_slice(&command.stdout).unwrap()
}
fn ok(service: &AgentService, op: &str, input: Value) -> Value {
    let r = service.execute(op, input);
    assert!(!r.is_error, "{op}: {}", r.metadata);
    r.metadata
}
fn local(
    service: &AgentService,
    root: &Path,
    file: &str,
    tint: [u8; 3],
) -> (i64, std::path::PathBuf) {
    let path = root.join(file);
    image::RgbImage::from_pixel(800, 800, image::Rgb(tint))
        .save(&path)
        .unwrap();
    let result = ok(
        service,
        "import_local",
        json!({"paths":[&path],
        "collection":"synthetic-cleanup","minimum_short_side":1,"reason":"fixture","model":"offline"}),
    );
    (result["items"][0]["id"].as_i64().unwrap(), path)
}
fn reject(service: &AgentService, id: i64, sha: &str) {
    ok(service, "view", json!({"media_id":id}));
    ok(
        service,
        "assess",
        json!({"media_id":id,"expected_sha256":sha,"decision":"reject","stage":"final",
        "style":"illustration","reason":"synthetic final rejection","model":"offline","retained_elements":[]}),
    );
}
fn approve(service: &AgentService, ids: Vec<i64>) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let review = service.review_rejected_cleanup(ids, now + 600).unwrap();
    service.approve_rejected_cleanup(review).unwrap()["capability"]
        .as_str()
        .unwrap()
        .to_owned()
}

struct McpProcess(Child);
impl Drop for McpProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn stdio_advance(root: &Path, cap: &str, success: bool) -> Value {
    let mut process = McpProcess(
        Command::new(env!("CARGO_BIN_EXE_bdm"))
            .arg("mcp-serve")
            .arg("--catalog")
            .arg(root.join("catalog.sqlite3"))
            .arg("--project-root")
            .arg(root)
            .arg("--library-root")
            .arg(root.join("library"))
            .arg("--allow-writes")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut input = process.0.stdin.take().unwrap();
    let output = process.0.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    for message in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"cleanup-stdio-fixture","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"bdm_approved_cleanup","arguments":{"action":"advance","capability":cap}}}),
    ] {
        writeln!(input, "{message}").unwrap();
        input.flush().unwrap();
    }
    let mut result = None;
    for _ in 0..8 {
        let response: Value = serde_json::from_str(
            &rx.recv_timeout(Duration::from_secs(8))
                .expect("MCP response timeout"),
        )
        .unwrap();
        if response["id"] == 2 {
            assert_eq!(
                response["result"]["isError"] == true,
                !success,
                "{response}"
            );
            result = Some(
                serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap(),
            );
            break;
        }
    }
    drop(input);
    drop(process);
    reader.join().unwrap();
    result.expect("missing scoped cleanup response")
}

#[test]
fn ordinary_cli_and_stdio_cleanup_cannot_advance_despite_write_permission() {
    assert!(!AgentService::rejected_cleanup_enabled());
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let db = root.join("catalog.sqlite3");
    let library = root.join("library");
    fs::create_dir(&library).unwrap();
    let repo = SqliteCatalog::open(&db).unwrap();
    let s = AgentService::open(&db, root, &library, true).unwrap();
    let (id, source) = local(&s, root, "synthetic.jpg", [23, 45, 67]);
    let m = repo.media_by_id(id).unwrap().unwrap();
    reject(&s, id, &m.sha256);
    let before = fs::read(&m.path).unwrap();
    let source_before = fs::read(source).unwrap();
    let cap = "0".repeat(64);
    let blocked = reply(
        invoke(root, true, json!({"action":"advance","capability":cap})),
        false,
    );
    assert_eq!(blocked["code"], "cleanup_disabled");
    assert_eq!(stdio_advance(root, &cap, false)["code"], "cleanup_disabled");
    assert!(s.latest_rejected_cleanup().unwrap().is_none());
    assert_eq!(repo.media_by_id(id).unwrap().unwrap().sha256, m.sha256);
    assert!(repo.held_deletion_ids().unwrap().is_empty());
    assert_eq!(fs::read(&m.path).unwrap(), before);
    assert_eq!(fs::read(root.join("synthetic.jpg")).unwrap(), source_before);
}

#[test]
#[ignore = "explicit synthetic-only dependency feature; see AGENT_DELETE_APPROVAL.md"]
fn cli_and_real_stdio_follow_one_native_grant_without_touching_external_sources() {
    assert!(AgentService::rejected_cleanup_enabled());
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let db = root.join("catalog.sqlite3");
    let library = root.join("library");
    fs::create_dir(&library).unwrap();
    let repo = SqliteCatalog::open(&db).unwrap();
    let s = AgentService::open(&db, root, &library, true).unwrap();
    let (id, source) = local(&s, root, "synthetic.jpg", [23, 45, 67]);
    let (id2, source2) = local(&s, root, "synthetic-2.jpg", [77, 45, 32]);
    let m = repo.media_by_id(id).unwrap().unwrap();
    let m2 = repo.media_by_id(id2).unwrap().unwrap();
    reject(&s, id, &m.sha256);
    reject(&s, id2, &m2.sha256);
    let before = fs::read(&source).unwrap();
    let before2 = fs::read(&source2).unwrap();
    let cap = approve(&s, vec![id, id2]);
    drop(s);
    assert_eq!(
        reply(
            invoke(
                root,
                true,
                json!({"action":"advance","capability":"0".repeat(64)})
            ),
            false
        )["code"],
        "permission_denied"
    );
    assert_eq!(
        reply(
            invoke(root, false, json!({"action":"advance","capability":cap})),
            false
        )["code"],
        "read_only"
    );
    let status = reply(
        invoke(root, false, json!({"action":"status","capability":cap})),
        true,
    );
    assert_eq!(status["completed"], 0);
    assert!(!status.to_string().contains(&cap));
    assert!(m.path.exists());
    let done = reply(
        invoke(root, true, json!({"action":"advance","capability":cap})),
        true,
    );
    assert_eq!(done["completed"], 1);
    assert!(!m.path.exists() && m2.path.exists());
    assert!(repo.media_by_id(id).unwrap().is_none());
    let done = stdio_advance(root, &cap, true);
    assert_eq!(done["completed"], 2);
    assert_eq!(done["state"], "completed");
    assert!(!m2.path.exists());
    assert_eq!(fs::read(&source).unwrap(), before);
    assert_eq!(fs::read(&source2).unwrap(), before2);
}

#[test]
#[ignore = "explicit synthetic-only dependency feature; see AGENT_DELETE_APPROVAL.md"]
fn new_cli_route_leaves_unrelated_real_interrupted_overwrite_untouched() {
    assert!(AgentService::rejected_cleanup_enabled());
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let db = root.join("catalog.sqlite3");
    let library = root.join("library");
    fs::create_dir(&library).unwrap();
    let mut repo = SqliteCatalog::open(&db).unwrap();
    let s = AgentService::open(&db, root, &library, true).unwrap();
    let (id, _) = local(&s, root, "candidate.jpg", [88, 22, 90]);
    let (other, _) = local(&s, root, "other.jpg", [45, 67, 89]);
    let m = repo.media_by_id(id).unwrap().unwrap();
    let held = repo.media_by_id(other).unwrap().unwrap();
    reject(&s, id, &m.sha256);
    let cap = approve(&s, vec![id]);
    let replacement = root.join("replacement.jpg");
    image::RgbImage::from_pixel(800, 800, image::Rgb([10, 101, 11]))
        .save(&replacement)
        .unwrap();
    fs::remove_file(&held.thumbnail).unwrap();
    fs::create_dir(&held.thumbnail).unwrap();
    assert!(repo
        .overwrite_media_from_file(other, &held.sha256, &replacement, 1, false)
        .is_err());
    fs::remove_dir(&held.thumbnail).unwrap();
    drop(repo);
    assert!(SqliteCatalog::connect_existing(&db, true).is_err());
    let pending_bytes = fs::read(&held.path).unwrap();
    let candidate_bytes = fs::read(&m.path).unwrap();
    let catalog = fs::read(&db).unwrap();

    assert!(
        !invoke(root, true, json!({"action":"advance","capability":&cap}))
            .status
            .success()
    );
    assert!(!invoke(root, true, json!({"action":"mint"}))
        .status
        .success());
    assert!(!held.thumbnail.exists());
    assert_eq!(fs::read(&held.path).unwrap(), pending_bytes);
    assert_eq!(fs::read(&m.path).unwrap(), candidate_bytes);
    assert_eq!(fs::read(&db).unwrap(), catalog);
    assert!(SqliteCatalog::connect_existing(&db, true).is_err());
}
