//! Real clients, temporary catalog and a queued-only download. Never run a
//! daemon, fetch an image, or require credentials.
#[path = "changes_cli/member_caption_handoff.rs"]
mod member_caption_handoff;

use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{sync_channel, Receiver},
    time::Duration,
};

fn command(root: &Path, operation: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bdm"));
    cmd.arg(operation)
        .arg("--catalog")
        .arg(root.join("catalog.sqlite3"))
        .arg("--project-root")
        .arg(root)
        .arg("--library-root")
        .arg(root.join("library"));
    cmd
}

fn call(root: &Path, op: &str, input: Value, writes: bool, code: i32) -> Value {
    let mut cmd = command(root, op);
    if writes {
        cmd.arg("--allow-writes");
    }
    let mut child = cmd
        .args(["--input", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{input}").unwrap();
    let reply = child.wait_with_output().unwrap();
    let result = serde_json::from_slice(&reply.stdout).unwrap();
    assert_eq!(reply.status.code(), Some(code), "{op}: {result}");
    result
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("library")).unwrap();
    assert!(command(dir.path(), "init")
        .arg("--allow-writes")
        .output()
        .unwrap()
        .status
        .success());
    dir
}

struct Client {
    child: Child,
    lines: Receiver<String>,
}

impl Client {
    fn open(mut cmd: Command) -> Self {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = sync_channel(8);
        std::thread::spawn(move || {
            for line in reader.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self { child, lines }
    }

    fn read(&self) -> Value {
        let line = self.lines.recv_timeout(Duration::from_secs(10)).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn send(&mut self, message: Value) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{message}").unwrap();
        input.flush().unwrap();
    }

    fn mcp(root: &Path) -> Self {
        Self::connect(command(root, "mcp-serve"))
    }

    fn connect(cmd: Command) -> Self {
        let mut client = Self::open(cmd);
        client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2024-11-05","capabilities":{},
            "clientInfo":{"name":"change-feed-test","version":"1"}}}));
        assert_eq!(client.read()["id"], 1);
        client.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        client
    }

    fn changes(&mut self, id: i64, args: Value, legacy: bool) -> Value {
        let params = if legacy {
            json!({"name":"bdm_agent","arguments":{"operation":"changes","input":args}})
        } else {
            json!({"name":"bdm_changes","arguments":args})
        };
        self.send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":params}));
        let reply = self.read();
        assert_eq!(reply["id"], id, "{reply}");
        assert_ne!(reply["result"]["isError"], true, "{reply}");
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    fn watch(root: &Path, after: i64) -> Self {
        let mut cmd = command(root, "watch");
        cmd.args(["--input", "-"]);
        let mut client = Self::open(cmd);
        client.send(json!({"after":after,"limit":1}));
        drop(client.child.stdin.take());
        client
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn selected_gallery_caption_job_survives_stdio_mcp_and_cli_restart() {
    use bdm_infrastructure::agent::{jobs::desktop_caption::Proposal, CatalogObserver};
    let temp = fixture();
    let root = temp.path();
    let png = root.join("one.jpg");
    image::RgbImage::from_pixel(800, 800, image::Rgb([4, 50, 123]))
        .save(&png)
        .unwrap();
    let media=call(root,"import_local",json!({"paths":[png],"collection":"selected","minimum_short_side":1,"reason":"offline","model":"test"}),true,0)["items"][0]["id"].as_i64().unwrap();
    let db = root.join("catalog.sqlite3");
    let prepared =
        Proposal::inspect(&db, CatalogObserver::file_identity(&db).unwrap(), &[media]).unwrap();
    let job = prepared.confirm().unwrap();
    let status = call(root, "job_status", json!({"job_id":job}), false, 0);
    let mut mcp = Client::mcp(root);
    mcp.send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"bdm_job","arguments":{"operation":"job_status","input":{"job_id":job}}}}));
    let wire = mcp.read();
    assert_eq!(wire["id"], 2);
    assert_ne!(wire["result"]["isError"], true);
    let observed: Value =
        serde_json::from_str(wire["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(observed, status);
    assert_eq!(status["items"][0]["stage"], "local");
    assert_eq!(status["items"][0]["media_id"], media);
    assert_eq!(status["plan"]["outputs"], json!(["caption"]));
    assert_eq!(status["plan"]["overwrite"], false);
    assert_eq!(prepared.confirm().unwrap(), job);
    drop(mcp);
    // Explicit test operator, not the GUI: now allow a local synthetic worker
    // to pick up the exact job. It may not broaden Caption to Tag edits.
    assert_eq!(
        call(root, "jobs_tick", json!({}), true, 0)["stage"],
        "annotation"
    );
    let mut command = command(root, "mcp-serve");
    command.arg("--allow-writes");
    let mut worker = Client::connect(command);
    let mut invoke = |id: usize, name: &str, arguments: Value, failed: bool| {
        worker.send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}}));
        let response = worker.read();
        assert_eq!(response["id"], id);
        let result = &response["result"];
        assert_eq!(result["isError"] == true, failed, "{response}");
        if name == "bdm_work_next" {
            assert_eq!(result["content"][1]["type"], "image");
        }
        serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let peek = invoke(
        2,
        "bdm_work_next",
        json!({"job_id":job,"owner":"local-fixture","request_id":"claim-from-gui"}),
        false,
    );
    let work = &peek["work"];
    let item = &peek["claim"]["items"][0];
    assert_eq!(item["job_id"], job);
    assert_eq!(item["media_id"], media);
    assert_eq!(item["work_id"], status["items"][0]["work_id"]);
    assert_eq!(work["work_id"], item["work_id"]);
    assert_eq!(work["expected_sha256"], status["items"][0]["sha256"]);
    let mut write = work.clone();
    write["request_id"] = json!("outside-approved-outputs");
    write["payload"] = json!({"tags":["blue"],"model":"fixture","reason":"scope negative"});
    assert_eq!(
        invoke(3, "bdm_work_annotate", write.clone(), true)["code"],
        "output_not_requested"
    );
    write["request_id"] = json!("approved-caption");
    write["payload"] = json!({"caption":"A blue square with flat color.","model":"fixture","reason":"local synthetic image"});
    let saved = invoke(4, "bdm_work_annotate", write, false);
    assert_eq!(saved["next_stage"], "completed");
    assert_eq!(saved["checkpoint"]["stage"], "annotation");
    drop(worker);
    assert_eq!(
        call(root, "job_status", json!({"job_id":job}), false, 0)["items"][0]["result"]
            ["checkpoint"],
        saved["checkpoint"]
    );
}

#[test]
fn watch_and_mcp_replay_only_committed_pages_and_resume_across_clients() {
    let dir = fixture();
    let root = dir.path();
    let mut mcp = Client::mcp(root);
    let watch = Client::watch(root, 0);
    let empty = watch.read();
    assert_eq!(empty["events"], json!([]));
    assert_eq!(empty["next_cursor"], 0);
    assert_eq!(mcp.changes(2, json!({}), false), empty);

    let submit = json!({"request_id":"test-private-request","query":"private_fixture_query",
        "source":"safebooru"});
    let job = call(root, "download_query_submit", submit.clone(), true, 0);
    let page = call(root, "changes", json!({}), false, 0);
    let events = page["events"].as_array().unwrap();
    assert!(events.len() > 1);
    assert!(!page.to_string().contains("private"));
    assert_eq!(mcp.changes(3, json!({}), false), page);
    assert_eq!(mcp.changes(4, json!({}), true), page);

    // A page might have a different current head if the watcher woke between
    // collection creation and the queued download transaction.
    for event in events {
        let next = watch.read();
        assert_eq!(next["events"], json!([event]), "watch returned: {next}");
        assert_eq!(next["next_cursor"], event["id"]);
    }
    drop(watch);
    let cursor = page["next_cursor"].as_i64().unwrap();
    let _ = call(root, "download_query_submit", submit, true, 0);
    let idle = mcp.changes(5, json!({"after":cursor}), false);
    assert_eq!(idle["events"], json!([]));
    assert_eq!(idle["head"], cursor);

    let _ = call(
        root,
        "download_control",
        json!({"action":"pause","download_id":job["download_id"]}),
        true,
        0,
    );
    let resumed = Client::watch(root, cursor);
    let expected = mcp.changes(6, json!({"after":cursor,"limit":1}), false);
    assert_eq!(resumed.read(), expected);
    assert_eq!(expected["events"][0]["topic"], "download");
    assert_eq!(expected["events"][0]["entity_id"], job["download_id"]);
    assert_eq!(expected["next_cursor"], cursor + 1);
    assert_eq!(
        call(
            root,
            "download_status",
            json!({"download_id":job["download_id"]}),
            false,
            0
        )["state"],
        "paused"
    );
}

#[test]
fn invalid_or_lost_cursor_cannot_silently_skip_changes() {
    let dir = fixture();
    let root = dir.path();
    for args in [
        json!({"after":-1}),
        json!({"limit":0}),
        json!({"limit":257}),
        json!({"after":"0"}),
        json!({"cursor":2}),
    ] {
        let error = call(root, "changes", args, false, 2);
        assert_eq!(error["code"], "invalid_arguments", "{error}");
    }
    let missing = call(root, "changes", json!({"after":1}), true, 0);
    assert_eq!(
        missing,
        json!({"head":0,"next_cursor":0,"snapshot_required":true,"events":[]})
    );
    let mut watch = Client::watch(root, 1);
    assert_eq!(watch.read(), missing);
    // Timeout rather than hanging the suite if the gap didn't stop watch.
    assert!(matches!(
        watch.lines.recv_timeout(Duration::from_secs(5)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    ));
    assert_eq!(watch.child.wait().unwrap().code(), Some(2));
    let schema = Command::new(env!("CARGO_BIN_EXE_bdm"))
        .args(["schema", "changes"])
        .output()
        .unwrap();
    assert!(schema.status.success());
    let body: Value = serde_json::from_slice(&schema.stdout).unwrap();
    let limit = &body["input_schema"]["properties"]["limit"];
    assert_eq!(limit["maximum"].as_f64(), Some(256.0));
    assert_eq!(limit["default"], 64);
}

#[test]
fn curation_from_cli_lease_to_typed_mcp_and_read_only_cli_queue() {
    let dir = fixture();
    let root = dir.path();
    let png = root.join("input.png");
    // Synthetic 800x800 monochrome PNG clears native-pixel preflight.
    // Host observations below test only routing; no classifier is run.
    std::fs::write(
        &png,
        [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 3, 32, 0, 0, 3, 32,
            1, 0, 0, 0, 0, 243, 11, 59, 197, 0, 0, 0, 101, 73, 68, 65, 84, 120, 218, 237, 193, 49,
            1, 0, 0, 0, 194, 160, 245, 79, 109, 6, 127, 160, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 120, 12, 59, 175, 0, 1, 118, 3, 119, 216, 0, 0, 0, 0, 73, 69, 78,
            68, 174, 66, 96, 130,
        ],
    )
    .unwrap();
    let imported = call(
        root,
        "import_local",
        json!({"paths":[png],"collection":"curation_test","minimum_short_side":1,"reason":"test fixture","model":"synthetic"}),
        true,
        0,
    );
    let id = &imported["items"][0]["id"];
    let job = call(
        root,
        "job_submit",
        json!({"mode":"curate","request_id":"test-job","media_ids":[id],"outputs":["caption"]}),
        true,
        0,
    );
    assert_eq!(
        call(root, "jobs_tick", json!({}), true, 0)["stage"],
        "triage"
    );
    let mut cmd = command(root, "mcp-serve");
    cmd.arg("--allow-writes");
    let mut mcp = Client::connect(cmd);
    let mut invoke = |n: u64, name: &str, args: Value| {
        mcp.send(json!({"jsonrpc":"2.0","id":n,"method":"tools/call","params":{"name":name,"arguments":args}}));
        let response = mcp.read();
        assert_eq!(response["id"], n, "{response}");
        let result = &response["result"];
        assert_ne!(result["isError"], true, "{response}");
        if name == "bdm_work_next" {
            assert_eq!(result["content"][1]["type"], "image");
        }
        serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let claim = invoke(
        2,
        "bdm_work_next",
        json!({"owner":"synthetic-test","job_id":job["job_id"],"request_id":"claim"}),
    );
    let mut input = claim["work"].clone();
    input["request_id"] = json!("assess");
    input["payload"] = json!({"model":"synthetic","reason":"Synthetic special-use example","decision":"keep","style":"comic","retained_elements":[],
        "curation":{"artwork_type":"expression_sheet","suitable_for":["contact_sheet"],"watermarks":[],
            "strengths":["separate expressions"],"defects":[],"confidence":0.98,"scores":{"completion":84}}});
    let result = invoke(3, "bdm_work_assess", input);
    assert_eq!(result["decision"], "defer");
    assert_eq!(result["next_stage"], "deferred");
    assert_eq!(result["image_sha256"], imported["items"][0]["sha256"]);
    let query = json!({"curation_queue":"special_use"});
    let queue = call(root, "list", query.clone(), false, 0);
    assert_eq!(queue, invoke(4, "bdm_list_media", query));
    assert_eq!(queue["images"][0]["id"], *id);
    assert_eq!(
        queue["images"][0]["curation_route"]["eligible_for"],
        json!(["contact_sheet"])
    );
    // A second, read-only MCP process and a fresh CLI see exactly what the
    // workbench projection reads after a process exit; no worker claim needed.
    drop(mcp);
    let mut observer = Client::mcp(root);
    let status_args = json!({"job_id":job["job_id"]});
    observer.send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
        "params":{"name":"bdm_job","arguments":{"operation":"job_status","input":status_args}}}));
    let response = observer.read();
    assert_eq!(response["id"], 2);
    assert_ne!(response["result"]["isError"], true, "{response}");
    let mcp_status: Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let cli_status = call(root, "job_status", status_args, false, 0);
    assert_eq!(cli_status, mcp_status);
    let expected = json!({"work_id":claim["work"]["work_id"],
        "generation":claim["work"]["generation"],"actor":"agent","stage":"triage"});
    assert_eq!(result["checkpoint"], expected);
    assert_eq!(cli_status["items"][0]["result"]["checkpoint"], expected);
    assert_eq!(cli_status["items"][0]["stage"], "deferred");
    assert!(png.exists());
}

#[test]
fn sidecar_budget_cli_and_mcp_reject_before_submission_or_worker_overwrite() {
    use bdm_infrastructure::catalog::SqliteCatalog;
    let temp = fixture();
    let root = temp.path();
    let source = root.join("fixture.jpg");
    image::RgbImage::from_pixel(800, 800, image::Rgb([77, 24, 32]))
        .save(&source)
        .unwrap();
    let media = call(root, "import_local", json!({"paths":[source],"collection":"local","minimum_short_side":1,"reason":"fixture","model":"synthetic"}), true, 0)["items"][0]["id"].as_i64().unwrap();
    let db = root.join("catalog.sqlite3");
    let repo = SqliteCatalog::connect_existing_metadata(&db, true).unwrap();
    let file = repo
        .media_by_id(media)
        .unwrap()
        .unwrap()
        .path
        .with_extension("txt");
    let input =
        json!({"mode":"annotate","outputs":["caption"],"media_ids":[media],"overwrite":false});
    let mut request = input.clone();
    request["request_id"] = json!("existing-caption-job");
    let id = call(root, "job_submit", request, true, 0)["job_id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        call(root, "jobs_tick", json!({}), true, 0)["stage"],
        "annotation"
    );
    let mut cmd = command(root, "mcp-serve");
    cmd.arg("--allow-writes");
    let mut mcp = Client::connect(cmd);
    let mut invoke = |n: u64, name: &str, args: Value, fails: bool| {
        mcp.send(json!({"jsonrpc":"2.0","id":n,"method":"tools/call","params":{"name":name,"arguments":args}}));
        let reply = mcp.read();
        assert_eq!(reply["id"], n);
        assert_eq!(reply["result"]["isError"] == true, fails, "{reply}");
        if name == "bdm_work_next" {
            assert_eq!(reply["result"]["content"][1]["type"], "image");
        }
        serde_json::from_str::<Value>(reply["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    };
    let claim = invoke(
        2,
        "bdm_work_next",
        json!({"job_id":id,"owner":"local","request_id":"claim"}),
        false,
    );
    assert_eq!(claim["claim"]["items"][0]["media_id"], media);
    let oversized = vec![b'h'; 65537];
    std::fs::write(&file, &oversized).unwrap();
    let cli = call(root, "job_plan", input.clone(), false, 2);
    assert_eq!(cli["code"], "sidecar_too_large");
    let mcp_plan = invoke(
        3,
        "bdm_job",
        json!({"operation":"job_plan","input":input}),
        true,
    );
    assert_eq!(mcp_plan, cli);
    let mut new_job = input;
    new_job["request_id"] = json!("not-approved");
    assert_eq!(
        call(root, "job_submit", new_job, true, 2)["code"],
        "sidecar_too_large"
    );
    let mut write = claim["work"].clone();
    write["request_id"] = json!("old-scope");
    write["payload"] = json!({"caption":"An image.","model":"synthetic","reason":"test"});
    assert_eq!(
        invoke(4, "bdm_work_annotate", write, true)["code"],
        "sidecar_too_large"
    );
    assert_eq!(
        repo.list_workflows()
            .unwrap()
            .iter()
            .filter(|w| w.kind == "agent-curation")
            .count(),
        1
    );
    assert_eq!(std::fs::read(&file).unwrap(), oversized);
    let status = call(root, "job_status", json!({"job_id":id}), false, 0);
    assert_ne!(status["items"][0]["stage"], "completed");
    assert!(status["items"][0]["result"]["checkpoint"].is_null());
}
