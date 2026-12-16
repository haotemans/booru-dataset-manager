//! Even a writable headless transport is not a human approval authority.
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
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
        .arg(root.join("library"))
        .arg("--allow-writes");
    cmd
}
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn cli_and_stdio_deny_self_confirmed_deletion_even_with_write_access() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    std::fs::create_dir(root.join("library")).unwrap();
    assert!(command(root, "init").output().unwrap().status.success());
    let args =
        json!({"media_ids":[1],"confirm":true,"reason":"private note","model":"private model"});
    let input = root.join("input.json");
    std::fs::write(&input, args.to_string()).unwrap();

    // No media lookup before the denial, not even an existence oracle.
    for operation in ["delete_media", "delete_rejected"] {
        let reply = command(root, operation)
            .arg("--input")
            .arg(&input)
            .output()
            .unwrap();
        assert_eq!(reply.status.code(), Some(2));
        let body: Value = serde_json::from_slice(&reply.stdout).unwrap();
        assert_eq!(body["code"], "permission_denied");
        assert_eq!(body["next"]["action"], "request_local_review");
        assert!(!body.to_string().contains("private"));
    }

    let mut process = Process(
        command(root, "mcp-serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = process.0.stdin.take().unwrap();
    let stdout = process.0.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    for message in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"delete-gate","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"bdm_delete_media","arguments":args}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bdm_delete_rejected","arguments":args}}),
    ] {
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }
    let mut waiting = std::collections::BTreeSet::from([2, 3]);
    for _ in 0..8 {
        let response: Value = serde_json::from_str(
            &rx.recv_timeout(Duration::from_secs(8))
                .expect("MCP response timeout"),
        )
        .unwrap();
        if response["id"]
            .as_i64()
            .is_some_and(|id| waiting.remove(&id))
        {
            assert_eq!(response["result"]["isError"], true);
            let body: Value =
                serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(body["code"], "permission_denied");
            assert_eq!(body["next"]["action"], "request_local_review");
            assert!(!body.to_string().contains("private"));
        }
        if waiting.is_empty() {
            break;
        }
    }
    assert!(waiting.is_empty());
    drop(stdin);
    drop(process);
    reader.join().unwrap();
}
