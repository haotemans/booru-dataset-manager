use std::{
    path::Path,
    process::{Command, Output},
};
fn command(root: &Path, operation: &str, writes: bool) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bdm"));
    cmd.arg(operation)
        .arg("--catalog")
        .arg(root.join("catalog.sqlite3"))
        .arg("--project-root")
        .arg(root)
        .arg("--library-root")
        .arg(root.join("library"));
    if writes {
        cmd.arg("--allow-writes");
    }
    cmd.output().unwrap()
}
#[test]
fn cli_help_init_readonly_errors_and_daemon_protocol_are_headless() {
    let help = Command::new(env!("CARGO_BIN_EXE_bdm"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8(help.stdout).unwrap().contains("No GUI"));
    let root = tempfile::Builder::new()
        .prefix("bdm cli ")
        .tempdir()
        .unwrap();
    std::fs::create_dir(root.path().join("library")).unwrap();
    assert!(!command(root.path(), "policy", false).status.success());
    assert!(!root.path().join("catalog.sqlite3").exists());
    assert!(command(root.path(), "init", true).status.success());
    let policy = command(root.path(), "policy", false);
    assert!(policy.status.success());
    let policy: serde_json::Value = serde_json::from_slice(&policy.stdout).unwrap();
    assert_eq!(policy["protocol"], "bdm-agent-v3");
    assert_eq!(policy["writes_enabled"], false);
    let denied = command(root.path(), "job_submit", false);
    assert!(!denied.status.success());
    let denied: serde_json::Value = serde_json::from_slice(&denied.stdout).unwrap();
    assert_eq!(denied["code"], "read_only");
}

struct ChildGuard(std::process::Child);

#[test]
fn composite_image_outputs_match_default_or_explicit_preview_format() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("library")).unwrap();
    assert!(command(root.path(), "init", true).status.success());
    for (index, preview, extension, expected) in [
        (0, None, "jpg", "read_only"),
        (1, None, "png", "cli_error"),
        (2, Some(serde_json::json!({})), "png", "read_only"),
        (
            3,
            Some(serde_json::json!({"format":"png"})),
            "jpg",
            "cli_error",
        ),
    ] {
        let mut input = serde_json::json!({"owner":"test","request_id":format!("claim-{index}")});
        if let Some(preview) = preview {
            input["preview"] = preview;
        }
        let input_path = root.path().join(format!("input-{index}.json"));
        std::fs::write(&input_path, input.to_string()).unwrap();
        let output_path = root.path().join(format!("preview-{index}.{extension}"));
        let response = Command::new(env!("CARGO_BIN_EXE_bdm"))
            .arg("work_next")
            .arg("--catalog")
            .arg(root.path().join("catalog.sqlite3"))
            .arg("--project-root")
            .arg(root.path())
            .arg("--library-root")
            .arg(root.path().join("library"))
            .arg("--input")
            .arg(input_path)
            .arg("--output")
            .arg(&output_path)
            .output()
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&response.stdout).unwrap();
        assert_eq!(
            body["code"].as_str().or(body["error"]["code"].as_str()),
            Some(expected)
        );
        assert!(!output_path.exists());
    }
}
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn x_links() -> serde_json::Value {
    serde_json::json!({
        "links": [
            "https://x.com/Artist/status/18446744073709551615/photo/2?s=secret",
            "https://twitter.com/old_name/status/18446744073709551615/photo/1",
            "https://x.com/i/web/status/5"
        ],
        "post_read_budget_microusd": 9999
    })
}

fn check_x_preview(body: &serde_json::Value) {
    assert_eq!(
        body["post_ids"],
        serde_json::json!(["18446744073709551615", "5"])
    );
    assert_eq!(body["references"][0]["photo_hint"], 2);
    assert_eq!(body["references"][1]["photo_hint"], 1);
    assert_eq!(body["post_read_estimate_microusd"], 10_000);
    assert_eq!(body["budget"], "estimate_exceeds_limit");
    assert_eq!(body["access"], "BLOCKED");
    assert!(body.get("download_id").is_none());
    assert!(!body.to_string().contains("secret"));
}

#[test]
fn x_preflight_cli_is_readonly_even_with_write_access() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("library")).unwrap();
    assert!(command(root, "init", true).status.success());
    let input = root.join("links.json");
    for writes in [false, true] {
        for invalid in [false, true] {
            let mut links = x_links();
            if invalid {
                links["allow_download"] = true.into();
                links["token"] = "secret".into();
            }
            std::fs::write(&input, links.to_string()).unwrap();
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_bdm"));
            cmd.arg("download_x_preflight")
                .arg("--catalog")
                .arg(root.join("catalog.sqlite3"))
                .arg("--project-root")
                .arg(root)
                .arg("--library-root")
                .arg(root.join("library"))
                .arg("--input")
                .arg(&input);
            if writes {
                cmd.arg("--allow-writes");
            }
            let result = cmd.output().unwrap();
            let body: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
            if invalid {
                assert_eq!(result.status.code(), Some(2));
                assert_eq!(body["code"], "invalid_arguments");
                assert!(!body.to_string().contains("secret"));
            } else {
                assert!(result.status.success(), "{body}");
                check_x_preview(&body);
            }
        }
    }
    assert_eq!(std::fs::read_dir(root.join("library")).unwrap().count(), 0);
}

#[test]
fn stdio_mcp_uses_the_same_headless_core_and_exposes_durable_tools() {
    use std::{
        io::{BufRead, BufReader, Write},
        process::Stdio,
        time::Duration,
    };
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("library")).unwrap();
    assert!(command(root.path(), "init", true).status.success());
    let child = Command::new(env!("CARGO_BIN_EXE_bdm"))
        .arg("mcp-serve")
        .arg("--catalog")
        .arg(root.path().join("catalog.sqlite3"))
        .arg("--project-root")
        .arg(root.path())
        .arg("--library-root")
        .arg(root.path().join("library"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut child = ChildGuard(child);
    let mut stdin = child.0.stdin.take().unwrap();
    let stdout = child.0.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    for message in [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"integration-test","version":"1"}}}),
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bdm_policy","arguments":{}}}),
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"bdm_job","arguments":{"operation":"job_plan","input":{"mode":"bucket","media_ids":[]}}}}),
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"bdm_work_annotate","arguments":{"work_id":1,"lease_token":"invalid-test-lease","generation":1,"expected_sha256":"invalid-test-sha","request_id":"invalid-test-request","payload":{"caption":"Do not save","overwrite":true,"reason":"test","model":"test"}}}}),
        serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"bdm_download","arguments":{"operation":"download_x_preflight","input":x_links()}}}),
    ] {
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }
    let mut listed = false;
    let mut policy = false;
    let mut typed_job = false;
    let mut invalid_payload_rejected = false;
    let mut x_preview = false;
    for _ in 0..8 {
        let line = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("MCP response timeout");
        let response: serde_json::Value = serde_json::from_str(&line).unwrap();
        if response["id"] == 2 {
            let tools = response["result"]["tools"].as_array().unwrap();
            let annotation = tools
                .iter()
                .find(|t| t["name"] == "bdm_work_annotate")
                .unwrap();
            let schema = annotation["inputSchema"].to_string();
            assert!(schema.contains("expression_sheet") && schema.contains("cropped_out"));
            listed = [
                "bdm_agent",
                "bdm_job",
                "bdm_download",
                "bdm_delete_rejected",
                "bdm_delete_media",
                "bdm_overwrite_media",
                "bdm_import_local",
                "bdm_work_claim",
                "bdm_work_view",
                "bdm_work_preview",
                "bdm_work_apply",
                "bdm_work_assess",
                "bdm_work_annotate",
                "bdm_work_control",
                "bdm_work_next",
                "bdm_work_apply_view",
                "bdm_work_finish",
            ]
            .into_iter()
            .all(|name| {
                tools
                    .iter()
                    .any(|t| t["name"] == name && t["inputSchema"]["type"] == "object")
            });
        }
        if response["id"] == 3 {
            let body: serde_json::Value =
                serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            policy = body["protocol"] == "bdm-agent-v3";
        }
        if response["id"] == 4 {
            let body: serde_json::Value =
                serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            typed_job = body["code"] == "invalid_scope";
        }
        if response["id"] == 5 {
            invalid_payload_rejected =
                response.get("error").is_some() || response["result"]["isError"] == true;
        }
        if response["id"] == 6 {
            let body =
                serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            check_x_preview(&body);
            x_preview = true;
        }
        if listed && policy && typed_job && invalid_payload_rejected && x_preview {
            break;
        }
    }
    assert!(listed && policy && typed_job && invalid_payload_rejected && x_preview);
    drop(stdin);
    drop(child);
    reader.join().unwrap();
}

#[test]
fn schema_discovery_needs_no_catalog_and_has_complete_lease_payload() {
    let root = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_bdm"))
        .args(["schema", "work_annotate"])
        .current_dir(root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let schema: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(schema["input_schema"]["type"], "object");
    assert!(schema["input_schema"]["required"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("lease_token")));
    let text = schema.to_string();
    assert!(
        text.contains("text_regions")
            && text.contains("visual_regions")
            && text.contains("expression_sheet")
            && text.contains("cropped_out")
            && text.contains("caption")
    );
    assert_eq!(
        std::fs::read_dir(root.path()).unwrap().count(),
        0,
        "schema lookup created files"
    );
    let bad = Command::new(env!("CARGO_BIN_EXE_bdm"))
        .args(["schema", "unknown-test-operation"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
}

fn start_daemon(root: &Path) -> ChildGuard {
    use std::{
        process::Stdio,
        time::{Duration, Instant},
    };
    let child = Command::new(env!("CARGO_BIN_EXE_bdm"))
        .arg("daemon-serve")
        .arg("--catalog")
        .arg(root.join("catalog.sqlite3"))
        .arg("--project-root")
        .arg(root)
        .arg("--library-root")
        .arg(root.join("library"))
        .arg("--allow-writes")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut child = ChildGuard(child);
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let status = command(root, "status", false);
        let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
        if status["daemon"]["alive"] == true && status["daemon"]["pid"] == child.0.id() {
            return child;
        }
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "Daemon quit before startup"
        );
        assert!(Instant::now() < deadline, "Daemon never became ready");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_drain(child: &mut ChildGuard) {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success(), "Daemon failed to exit cleanly: {status}");
            return;
        }
        assert!(Instant::now() < deadline, "Daemon failed to drain");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn cli_preserves_legacy_failure_exit_and_does_not_echo_unknown_flags() {
    let output = Command::new(env!("CARGO_BIN_EXE_bdm"))
        .args(["policy", "--unknown=private-value"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-value"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private-value"));
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["error"]["code"], "cli_error");
}

#[test]
fn daemon_ownership_is_exclusive_and_stop_drains_cleanly() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("library")).unwrap();
    assert!(command(root.path(), "init", true).status.success());
    let mut child = start_daemon(root.path());
    assert!(!command(root.path(), "daemon-serve", true).status.success());
    assert!(command(root.path(), "daemon_stop", true).status.success());
    wait_for_drain(&mut child);
}

#[test]
fn hard_kill_restart_and_pid_guard_are_shared_by_desktop_and_service() {
    use bdm_infrastructure::agent::{monitor, AgentService};
    use serde_json::json;
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let library = root.join("library");
    let db = root.join("catalog.sqlite3");
    std::fs::create_dir(&library).unwrap();
    assert!(command(root, "init", true).status.success());
    let service = AgentService::open(&db, root, &library, true).unwrap();
    let status = || {
        let result = service.execute("doctor", json!({}));
        assert!(!result.is_error);
        result.metadata["daemon"].clone()
    };
    assert!(status().is_null());
    assert!(!monitor::read(&db, None).unwrap().daemon);
    assert!(!db.with_extension("agent-daemon.lock").exists());
    let child = start_daemon(root);
    let old_pid = child.0.id();
    assert!(monitor::read(&db, None).unwrap().daemon);
    drop(child); // kill and reap, without a final SQLite heartbeat reset
    let stopped = status();
    assert_eq!(stopped["pid"], old_pid);
    assert_eq!(stopped["alive"], false);
    assert_eq!(stopped["owner_locked"], false);
    assert!(!monitor::read(&db, None).unwrap().daemon);
    let idle = service.execute("daemon_stop", json!({}));
    assert!(!idle.is_error);
    assert_eq!(idle.metadata["stop_requested"], false);

    let mut replacement = start_daemon(root);
    let pid = replacement.0.id();
    assert_eq!(status()["pid"], pid);
    assert!(monitor::read(&db, None).unwrap().daemon);
    let other = if pid == old_pid {
        pid.saturating_add(1)
    } else {
        old_pid
    };
    for invalid in [
        json!({"expected_pid":other}),
        json!({"expected_pid":0}),
        json!({"expected_pid":null}),
        json!({"expect_pid":pid}),
    ] {
        assert!(service.execute("daemon_stop", invalid).is_error);
        assert_eq!(status()["stop_requested"], false);
    }
    let ok = service.execute("daemon_stop", json!({"expected_pid":pid}));
    assert!(!ok.is_error);
    assert_eq!(ok.metadata["stop_requested"], true);
    wait_for_drain(&mut replacement);
    assert_eq!(status()["alive"], false);
    assert!(!monitor::read(&db, None).unwrap().daemon);
}

#[test]
fn mcp_stdio_profiles_change_real_preview_cache_and_reject_invalid_configuration() {
    use bdm_infrastructure::agent::AgentService;
    use serde_json::{json, Value};
    use std::{
        io::{BufRead, BufReader, Write},
        process::Stdio,
        time::Duration,
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let library = root.join("library");
    let db = root.join("catalog.sqlite3");
    std::fs::create_dir(&library).unwrap();
    assert!(command(root, "init", true).status.success());
    // Synthetic, 2 by 2 RGB PNG. Purely local, no provider or inference call.
    let input = root.join("fixture.png");
    std::fs::write(
        &input,
        [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 2,
            8, 2, 0, 0, 0, 253, 212, 154, 115, 0, 0, 0, 16, 73, 68, 65, 84, 120, 156, 99, 112, 237,
            56, 13, 68, 12, 16, 10, 0, 42, 150, 6, 97, 90, 27, 176, 1, 0, 0, 0, 0, 73, 69, 78, 68,
            174, 66, 96, 130,
        ],
    )
    .unwrap();
    let s = AgentService::open(&db, root, &library, true).unwrap();
    let imported = s.execute("import_local", json!({
        "paths":[input],"collection":"resource_fixture","minimum_short_side":1,"reason":"fixture","model":"test"
    }));
    assert!(!imported.is_error, "{}", imported.metadata);
    let media = imported.metadata["items"][0]["id"].as_i64().unwrap();
    let configured_command = |op: &str, mode: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bdm"));
        cmd.arg(op)
            .arg("--catalog")
            .arg(&db)
            .arg("--project-root")
            .arg(root)
            .arg("--library-root")
            .arg(&library)
            .env("BDM_AGENT_RESOURCE_PROFILE", mode)
            .env_remove("BDM_AGENT_WORK_SLOTS")
            .env_remove("BDM_AGENT_PREVIEW_CACHE_MIB")
            .env_remove("BDM_AGENT_PREVIEW_DISK_MIB");
        cmd
    };
    let request = root.join("view.json");
    std::fs::write(&request, json!({"media_id":media}).to_string()).unwrap();
    let view = |name: &str, write: bool| {
        let mut cmd = configured_command("view", "balanced");
        if write {
            cmd.arg("--allow-writes");
        }
        let result = cmd
            .env("BDM_AGENT_PREVIEW_DISK_MIB", "8")
            .arg("--input")
            .arg(&request)
            .arg("--output")
            .arg(root.join(name))
            .output()
            .unwrap();
        let response: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert!(result.status.success(), "{response}");
        response["display_preview"].clone()
    };
    assert_eq!(view("readonly.png", false)["cache_tier"], "render");
    assert!(!root.join(".bdm-preview-v1").exists());
    let cold = view("cold.png", true);
    let warm = view("restart.png", true);
    assert_eq!(cold["cache_tier"], "render");
    assert_eq!(warm["cache_tier"], "disk");
    assert_eq!(warm["cache_stats"]["renders"], 0);
    assert_eq!(cold["token"], warm["token"]);
    assert_eq!(
        std::fs::read(root.join("cold.png")).unwrap(),
        std::fs::read(root.join("restart.png")).unwrap()
    );
    let invalid = configured_command("mcp-serve", "invalid-secret-value")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert!(error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("BDM_AGENT_RESOURCE_PROFILE"));
    assert!(!error.to_string().contains("invalid-secret-value"));

    for (mode, custom, slots, cache_mib) in [
        ("eco", false, 1, 16),
        ("performance", true, 4, 0),
        ("balanced", true, 2, 32),
    ] {
        let mut cmd = configured_command("mcp-serve", mode);
        if mode == "balanced" {
            cmd.arg("--allow-writes")
                .env("BDM_AGENT_PREVIEW_DISK_MIB", "8");
        } else if custom {
            cmd.env("BDM_AGENT_WORK_SLOTS", "4")
                .env("BDM_AGENT_PREVIEW_CACHE_MIB", "0");
        }
        let mut child = ChildGuard(
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdout = child.0.stdout.take().unwrap();
        let mut stdin = child.0.stdin.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut send = |message: Value| {
            writeln!(stdin, "{message}").unwrap();
            stdin.flush().unwrap();
        };
        let receive = |id: i64| {
            let line = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("MCP response timeout");
            let response: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["id"], id);
            assert!(response.get("error").is_none(), "{response}");
            assert_ne!(response["result"]["isError"], true, "{response}");
            response
        };
        send(
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"integration-test","version":"1"}}}),
        );
        receive(1);
        send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        send(
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"bdm_policy","arguments":{}}}),
        );
        let policy: Value =
            serde_json::from_str(receive(2)["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(policy["agent_resources"]["profile"], mode);
        assert_eq!(policy["agent_resources"]["custom_overrides"], custom);
        assert_eq!(policy["agent_resources"]["memory_limit_enforced"], false);
        assert_eq!(policy["mcp_admission"]["work"], slots);
        assert_eq!(policy["mcp_admission"]["control"], 2);
        assert_eq!(
            policy["display_preview"]["memory_cache_max_bytes"],
            cache_mib * 1024 * 1024
        );
        assert_eq!(
            policy["display_preview"]["memory_cache_max_entries"],
            if cache_mib == 0 { 0 } else { 32 }
        );
        for id in [3, 4] {
            send(
                json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"bdm_view_image","arguments":{"media_id":media}}}),
            );
            let raw = receive(id);
            let content = raw["result"]["content"].as_array().unwrap();
            assert_eq!(content[1]["type"], "image");
            assert_eq!(content[1]["mimeType"], "image/png");
            let image_metadata: Value =
                serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(
                image_metadata["display_preview"]["cache_hit"],
                mode == "balanced" || (id == 4 && cache_mib > 0)
            );
            if mode == "balanced" {
                assert_eq!(
                    image_metadata["display_preview"]["cache_tier"],
                    if id == 3 { "disk" } else { "memory" }
                );
            }
        }
        drop(stdin);
        drop(child);
        reader.join().unwrap();
    }
}
