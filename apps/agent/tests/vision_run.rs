//! Actual BDM subprocess / synthetic PNGs / local protocol test double.
//! No external model, account, user gallery or claimed inference timing.
use bdm_infrastructure::{agent::AgentService, catalog::SqliteCatalog};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{sync_channel, Receiver},
    time::Duration,
};

struct Fixture {
    root: tempfile::TempDir,
    service: AgentService,
    job: i64,
}

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

impl Fixture {
    fn new(mode: &str, count: usize, cap: u8) -> Self {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("catalog.sqlite3");
        let library = root.path().join("library");
        std::fs::create_dir(&library).unwrap();
        drop(SqliteCatalog::open(&db).unwrap());
        let service = AgentService::open(&db, root.path(), &library, true).unwrap();
        // Solid 768px black square for curation (native crop size gate);
        // two distinct tiny static PNGs for independent annotation requests.
        let mut black=bytes("89504e470d0a1a0a0000000d49484452000003000000030008020000001ce397d9000006ca49444154789cedc13101000000c2a0f54f6d0b2fa0");
        black.resize(black.len() + 1715, 0);
        black.extend(bytes("78180495000133b9a8ee0000000049454e44ae426082"));
        let images=[black,
            bytes("89504e470d0a1a0a0000000d4948445200000002000000020802000000fdd49a730000001049444154789c6370dbb91c88182014002cb2069941f8e1960000000049454e44ae426082"),
            bytes("89504e470d0a1a0a0000000d4948445200000002000000020802000000fdd49a730000001049444154789c63f83fdf078818201400387207a9e63b5e7a0000000049454e44ae426082")
        ];
        let mut ids = Vec::new();
        for (i, image) in images.iter().take(count).enumerate() {
            let input = root.path().join(format!("fixture{i}.png"));
            std::fs::write(&input, image).unwrap();
            let imported = service.execute(
                "import_local",
                json!({"paths":[input],"collection":"host_test",
                "minimum_short_side":1,"reason":"synthetic","model":"test"}),
            );
            assert!(!imported.is_error, "{}", imported.metadata);
            ids.push(imported.metadata["items"][0]["id"].clone());
        }
        let submitted = service.execute(
            "job_submit",
            json!({"request_id":"vision-fixture","mode":mode,
            "media_ids":ids,"outputs":["caption"],"vision_agent":{"max_in_flight":cap,
            "fallback_model":"test-host","automatic_fallback":true}}),
        );
        assert!(!submitted.is_error, "{}", submitted.metadata);
        for _ in 0..count {
            let tick = service.execute("jobs_tick", json!({}));
            assert!(!tick.is_error, "{}", tick.metadata);
        }
        Self {
            root,
            service,
            job: submitted.metadata["job_id"].as_i64().unwrap(),
        }
    }

    fn cmd(&self, budget: usize, workers: usize) -> Command {
        let root = self.root.path();
        let config = root.join("config.json");
        std::fs::write(
            &config,
            json!({"job_id":self.job,"run_id":"test-run","allow_local_host":true,
            "max_calls":budget,"workers":workers,"timeout_seconds":10})
            .to_string(),
        )
        .unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_bdm"));
        command
            .arg("vision-run")
            .arg("--catalog")
            .arg(root.join("catalog.sqlite3"))
            .arg("--project-root")
            .arg(root)
            .arg("--library-root")
            .arg(root.join("library"))
            .arg("--input")
            .arg(config);
        command
    }

    fn status(&self) -> Value {
        self.service
            .execute(
                "job_status",
                json!({"job_id":self.job,"include_usage":true}),
            )
            .metadata
    }
}

struct Host {
    child: Child,
    frames: Receiver<Value>,
}
impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Host {
    fn start(f: &Fixture, budget: usize, workers: usize) -> Self {
        let mut child = f
            .cmd(budget, workers)
            .arg("--allow-writes")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stream = BufReader::new(child.stdout.take().unwrap());
        let (tx, frames) = sync_channel(4);
        std::thread::spawn(move || {
            let mut line = String::new();
            while stream.read_line(&mut line).unwrap_or(0) > 0 {
                let header: Value = serde_json::from_str(&line).unwrap();
                // The stable policy and the public schemas name the field;
                // never send an actual lease or include it in a dynamic frame.
                assert!(!line.contains(r#""lease_token":""#));
                if header["event"] != "policy" {
                    assert!(!line.contains("lease_token"));
                }
                if header["event"] == "infer" {
                    let preview = &header["display_preview"];
                    let mut data = vec![0; preview["byte_length"].as_u64().unwrap() as usize];
                    stream.read_exact(&mut data).unwrap();
                    assert!(data.starts_with(&[0xff, 0xd8]));
                    assert_eq!(preview["sha256"], format!("{:x}", Sha256::digest(data)));
                    assert_eq!(header["model"], "test-host");
                    assert_eq!(
                        header["vision_context"]["routes"][header["task"].as_str().unwrap()]
                            ["preferred_model"],
                        "Hydrogen"
                    );
                }
                if tx.send(header).is_err() {
                    return;
                }
                line.clear();
            }
        });
        let mut host = Host { child, frames };
        let policy = host.get("policy");
        let prefix = format!(
            "{:x}",
            Sha256::digest(policy["instructions"].as_str().unwrap().as_bytes())
        );
        assert_eq!(prefix, policy["prefix_sha256"]);
        assert!(policy["work_annotate"].is_object());
        host.send(json!({"prefix_sha256":prefix,"available_models":["test-host"]}));
        host
    }
    fn get(&self, event: &str) -> Value {
        let frame = self.frames.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(frame["event"], event, "{frame}");
        frame
    }
    fn send(&mut self, value: Value) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{value}").unwrap();
        input.flush().unwrap();
    }
    fn answer(header: &Value, payload: Value) -> Value {
        json!({"request_id":header["request_id"],"inspected_preview_sha256":header["display_preview"]["sha256"],
            "model":"test-host","model_version":"fixture-1","payload":payload})
    }
    fn caption(header: &Value) -> Value {
        Self::answer(
            header,
            json!({"caption":"A solid square with a flat fill.","reason":"synthetic test"}),
        )
    }
    fn finish(&mut self, ok: bool) -> Value {
        let summary = self.get("summary");
        assert_eq!(summary["ok"], ok, "{summary}");
        assert_eq!(self.child.wait().unwrap().success(), ok);
        summary
    }
}

#[test]
fn single_host_curation_requires_another_preview_and_saves_the_caption() {
    let f = Fixture::new("curate", 1, 2);
    let mut h = Host::start(&f, 2, 1);
    let first = h.get("infer");
    assert_eq!(first["task"], "screening");
    h.send(Host::answer(
        &first,
        json!({"decision":"keep","style":"flat","reason":"synthetic",
        "retained_elements":[]}),
    ));
    assert_eq!(h.get("receipt")["stage"], "annotation");
    let second = h.get("infer");
    assert_eq!(second["task"], "caption");
    assert_eq!(first["media_id"], second["media_id"]);
    assert_ne!(first["request_id"], second["request_id"]);
    assert_eq!(
        first["vision_context"]["prefix_sha256"],
        second["vision_context"]["prefix_sha256"]
    );
    h.send(Host::caption(&second));
    assert_eq!(h.get("receipt")["stage"], "completed");
    let done = h.finish(true);
    assert_eq!(done["accepted_receipts"], 2);
    assert_eq!(done["completed_items"], 1);
    let status = f.status();
    assert_eq!(status["counts"]["completed"], 1);
    assert_eq!(status["host_usage"]["reports"], 2);
    assert!(status["host_usage"]["input_tokens"].is_null());
    assert!(status["host_usage"]["cache_hit_rate"].is_null());
    let read = f
        .service
        .execute("view", json!({"media_id":first["media_id"]}));
    assert!(read.metadata["text"].to_string().contains("A solid square"));
}

#[test]
fn bounded_preparation_and_out_of_order_matching_across_real_pipes() {
    let f = Fixture::new("annotate", 3, 3);
    let mut h = Host::start(&f, 3, 2);
    let a = h.get("infer");
    let b = h.get("infer");
    assert_ne!(a["media_id"], b["media_id"]);
    let mut answer = Host::caption(&b);
    answer["input_tokens"] = json!(100);
    answer["cached_input_tokens"] = json!(40);
    answer["output_tokens"] = json!(23);
    answer["cost_microusd"] = json!(7);
    h.send(answer);
    assert_eq!(h.get("receipt")["request_id"], b["request_id"]);
    let c = h.get("infer");
    assert_eq!(c["remaining_calls_after_dispatch"], 0);
    for header in [a, c] {
        h.send(Host::caption(&header));
        assert_eq!(h.get("receipt")["stage"], "completed");
    }
    let summary = h.finish(true);
    assert_eq!(summary["prefetched"], 1);
    assert_eq!(summary["peak_in_flight"], 2);
    assert_eq!(summary["completed_items"], 3);
    let saved = f.status();
    assert_eq!(saved["counts"]["completed"], 3);
    assert_eq!(saved["host_usage"]["reports"], 3);
    assert_eq!(saved["host_usage"]["cost_microusd"], 7);
    assert_eq!(saved["host_usage"]["cost_reports"], 1);
    assert_eq!(
        saved["host_usage"]["by_model_task"][0]["model"],
        "test-host"
    );
    assert_eq!(saved["host_usage"]["cache_reports"], 1);
}

#[test]
fn mismatched_model_preview_injected_fields_and_host_failure_do_not_write_or_replay() {
    for defect in ["model", "preview", "payload", "host_failure"] {
        let f = Fixture::new("annotate", 1, 1);
        let mut h = Host::start(&f, 1, 1);
        let frame = h.get("infer");
        let mut response = Host::caption(&frame);
        match defect {
            "model" => response["model"] = json!("another-model"),
            "preview" => response["inspected_preview_sha256"] = json!("old"),
            "payload" => response["payload"]["overwrite"] = json!(true),
            _ => response = json!({"request_id":frame["request_id"],"error":"timeout"}),
        }
        h.send(response);
        let stop = h.finish(false);
        assert_eq!(stop["accepted_receipts"], 0);
        assert_eq!(stop["host_failures"], usize::from(defect == "host_failure"));
        assert_eq!(f.status()["host_usage"]["reports"], 0);
        let mut replay = Host::start(&f, 1, 1);
        assert_eq!(replay.finish(false)["reason"], "run_id_reused");
    }
}

#[test]
fn explicit_approval_budget_and_job_turn_are_required_before_opening_host_pipe() {
    let f = Fixture::new("curate", 1, 2);
    for out in [
        f.cmd(1, 1).output().unwrap(),
        f.cmd(0, 1).arg("--allow-writes").output().unwrap(),
        f.cmd(1, 9).arg("--allow-writes").output().unwrap(),
    ] {
        assert_eq!(out.status.code(), Some(2));
        assert!(!String::from_utf8(out.stdout)
            .unwrap()
            .contains("instructions"));
    }
    let handoff = f.service.execute(
        "job_control",
        json!({"job_id":f.job,"action":"handoff_human"}),
    );
    assert!(!handoff.is_error);
    let out = f.cmd(1, 1).arg("--allow-writes").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(f.status()["items"][0]["generation"], 0);
}

#[test]
fn human_handoff_while_inference_is_in_flight_prevents_automatic_write() {
    let f = Fixture::new("curate", 1, 1);
    let mut h = Host::start(&f, 1, 1);
    let view = h.get("infer");
    let handoff = f.service.execute(
        "job_control",
        json!({"job_id":f.job,"action":"handoff_human"}),
    );
    assert!(!handoff.is_error, "{}", handoff.metadata);
    h.send(Host::answer(
        &view,
        json!({"decision":"keep","reason":"fixture","style":"flat","retained_elements":[]}),
    ));
    assert_eq!(h.finish(false)["rejected_responses"], 1);
    let status = f.status();
    assert_eq!(status["handoff"], "human");
    assert_eq!(status["host_usage"]["reports"], 0);
    assert_eq!(status["counts"]["triage"], 1);
}

#[test]
fn crop_recommendation_stops_before_any_automatic_edit_or_annotation() {
    let f = Fixture::new("curate", 1, 1);
    let mut h = Host::start(&f, 3, 1);
    let view = h.get("infer");
    h.send(Host::answer(
        &view,
        json!({"decision":"defer","reason":"fixture","style":"flat","crop_candidate":true}),
    ));
    assert_eq!(h.get("receipt")["stage"], "crop");
    let summary = h.finish(false);
    assert_eq!(summary["reason"], "crop_inspection_required");
    assert_eq!(summary["dispatched"], 1);
    let status = f.status();
    assert_eq!(status["counts"]["crop"], 1);
    assert_eq!(
        status["items"][0]["sha256"],
        view["vision_context"]["current_sha256"]
    );
    assert!(status["items"][0]["owner"].is_null());
}
