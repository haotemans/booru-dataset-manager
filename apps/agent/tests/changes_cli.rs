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
        let mut client = Self::open(command(root, "mcp-serve"));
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
        assert_eq!(next["events"], json!([event]));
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
