//! Real clients, temporary catalog and a queued-only download. Never run a
//! daemon, fetch an image, or require credentials.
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
    invoke(command(root, op), op, input, writes, code)
}

fn invoke(mut cmd: Command, op: &str, input: Value, writes: bool, code: i32) -> Value {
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
    assert!(png.exists());
}

#[test]
fn finish_with_next_preflights_image_output_and_replays_one_handoff() {
    let dir = fixture();
    let root = dir.path();
    let mut files = Vec::new();
    for shade in [100u8, 200u8] {
        let file = root.join(format!("source-{shade}.jpg"));
        image::RgbImage::from_pixel(800, 800, image::Rgb([5, 20, shade]))
            .save_with_format(&file, image::ImageFormat::Jpeg)
            .unwrap();
        files.push(file);
    }
    let imported = call(
        root,
        "import_local",
        json!({"paths":files,"collection":"fixture",
        "minimum_short_side":1,"reason":"local fixture","model":"synthetic"}),
        true,
        0,
    );
    let ids: Vec<_> = imported["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids.len(), 2);
    let job = call(
        root,
        "job_submit",
        json!({"mode":"curate","request_id":"fixture-job",
        "media_ids":ids,"outputs":["caption"]}),
        true,
        0,
    )["job_id"]
        .clone();
    for _ in 0..3 {
        call(root, "jobs_tick", json!({}), true, 0);
    }
    let deliver = |op, args, out: &Path, code| {
        let mut cmd = command(root, op);
        cmd.arg("--output").arg(out);
        invoke(cmd, op, args, true, code)
    };
    let mut finish = deliver(
        "work_next",
        json!({"request_id":"first", "owner":"fixture","job_id":job}),
        &root.join("first.jpg"),
        0,
    )["work"]
        .clone();
    finish["request_id"] = json!("finish-and-continue");
    finish["payload"] = json!({"assessment":{"decision":"keep","style":"flat illustration","retained_elements":[],
        "reason":"synthetic current image","model":"test"},"annotation":{"caption":"A blue square with flat color.",
        "reason":"synthetic current image","model":"test"},"next_owner":"worker-two"});

    let status = || call(root, "job_status", json!({"job_id":job}), false, 0);
    let before = status();
    let previews = root.join("previews");
    std::fs::create_dir(&previews).unwrap();
    let occupied = previews.join("occupied.jpg");
    std::fs::write(&occupied, b"keep").unwrap();
    for bad in [
        previews.join("incorrect.png"),
        previews.join("NUl.jpg"),
        previews.join("invalid?.JPEG"),
        occupied.clone(),
        previews.join("absent").join("next.jpg"),
        root.join("library").join("inside.jpg"),
        root.join("ancestor.jpg"),
    ] {
        let refused = deliver("work_finish", finish.clone(), &bad, 2);
        assert_eq!(refused["error"]["code"], "cli_error", "{refused}");
        assert_eq!(
            status(),
            before,
            "invalid output changed the current write or subsequent claim"
        );
    }
    assert_eq!(std::fs::read(&occupied).unwrap(), b"keep");
    assert!(!previews.join("incorrect.png").exists());

    // No output is historically permitted for this optional handoff. The
    // receipt survives process exit; repeat EXACT input to retrieve the same
    // leased preview, never start a new claim to recover missing pixels.
    let saved = call(root, "work_finish", finish.clone(), true, 0);
    assert_eq!(saved["next_item_status"], "ready", "{saved}");
    assert_eq!(saved["image_output_required"], true);
    let next_work = &saved["next_item"]["work"];
    assert_ne!(next_work["work_id"], finish["work_id"]);
    let after = status();
    assert_eq!(after["progress"]["processed"], 1);
    let next = previews.join("next.JPEG");
    let replay = deliver("work_finish", finish, &next, 0);
    assert_eq!(replay["image_mime_type"], "image/jpeg");
    assert_eq!(&replay["next_item"]["work"], next_work);
    let pixels = std::fs::read(&next).unwrap();
    assert_eq!(
        image::guess_format(&pixels).unwrap(),
        image::ImageFormat::Jpeg
    );
    use sha2::{Digest, Sha256};
    assert_eq!(
        format!("{:x}", Sha256::digest(&pixels)),
        replay["next_item"]["display_preview"]["sha256"]
    );
    assert!(image::load_from_memory(&pixels).is_ok());
    let mut after_replay = status();
    // Reading the same preview renews its TTL. No other work field may change.
    for (current, prior) in after_replay["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(after["items"].as_array().unwrap())
    {
        if current["work_id"] == next_work["work_id"] {
            assert!(current["expires"].as_i64().unwrap() >= prior["expires"].as_i64().unwrap());
            current["expires"] = prior["expires"].clone();
        }
    }
    assert_eq!(after_replay, after);
}
