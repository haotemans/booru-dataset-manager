//! BDM subprocess end-to-end over two redirected OS pipes. No SSH host,
//! credential, socket, external model or production catalog is used here.
use bdm_infrastructure::{agent::AgentService, catalog::SqliteCatalog};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

fn pipe(cmd: &mut Command, input: &[u8], success: bool) -> Output {
    let mut proc = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let sent = proc.stdin.take().unwrap().write_all(input);
    let result = proc.wait_with_output().unwrap();
    assert_eq!(
        result.status.success(),
        success,
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    if success {
        sent.unwrap();
    }
    result
}

struct Fixture {
    dir: tempfile::TempDir,
    service: AgentService,
    catalog: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let library = root.join("library");
        let db = root.join("catalog.sqlite3");
        fs::create_dir(&library).unwrap();
        drop(SqliteCatalog::open(&db).unwrap());
        let service = AgentService::open(&db, root, &library, true).unwrap();
        let mut f = Self {
            dir,
            service,
            catalog: String::new(),
        };
        let status = f.call(json!({"op":"status"}));
        assert_eq!(status["result"]["read_only"], true);
        f.catalog = status["catalog"].as_str().unwrap().to_owned();
        f
    }
    fn server(&self) -> Command {
        let root = self.dir.path();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bdm"));
        cmd.arg("remote-read-serve")
            .arg("--catalog")
            .arg(root.join("catalog.sqlite3"))
            .arg("--project-root")
            .arg(root)
            .arg("--library-root")
            .arg(root.join("library"));
        cmd
    }
    fn serve(&self, request: &Value, ok: bool) -> Vec<u8> {
        let data = serde_json::to_vec(request).unwrap();
        pipe(&mut self.server(), &data, ok).stdout
    }
    fn receive(&self, request: &Value, frame: &[u8], image: Option<&Path>, ok: bool) -> Value {
        let input = self.dir.path().join("request.json");
        fs::write(&input, request.to_string()).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bdm"));
        cmd.args(["remote-read", "--reply-stdin", "--input"])
            .arg(input);
        if let Some(path) = image {
            cmd.arg("--output").arg(path);
        }
        let result = pipe(&mut cmd, frame, ok);
        serde_json::from_slice(&result.stdout).unwrap()
    }
    fn call(&self, query: Value) -> Value {
        let request = json!({"version":1, "query":query});
        self.receive(&request, &self.serve(&request, true), None, true)
    }
    fn page(&self, after_id: i64) -> Value {
        self.call(json!({"op":"list","after_id":after_id, "limit":1,"catalog":self.catalog}))
            ["result"]
            .clone()
    }
    fn execute(&self, op: &str, args: Value) -> Value {
        let reply = self.service.execute(op, args);
        assert!(!reply.is_error, "{}", reply.metadata);
        reply.metadata
    }
    fn import(&self, second: bool) -> Value {
        let input = self.dir.path().join("private.png");
        let hex = if second {
            "89504e470d0a1a0a0000000d4948445200000002000000020802000000fdd49a730000001049444154789c63f83fdf078818201400387207a9e63b5e7a0000000049454e44ae426082"
        } else {
            "89504e470d0a1a0a0000000d4948445200000002000000020802000000fdd49a730000001049444154789c6370dbb91c88182014002cb2069941f8e1960000000049454e44ae426082"
        };
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        fs::write(&input, bytes).unwrap();
        self.execute(
            "import_local",
            json!({"paths":[input],"collection":"private_query",
            "minimum_short_side":1,"reason":"synthetic","model":"test"}),
        )["items"][0]["id"]
            .clone()
    }
}

#[test]
fn reconnect_replays_local_events_and_rejects_old_catalog_and_gap() {
    let f = Fixture::new();
    let first = f.import(false);
    let page = f.page(0);
    assert_eq!(page["images"][0]["id"], first);
    assert!(page["next_after_id"].is_null());
    let changes = |after: i64, limit: usize| {
        let mut body = f
            .call(json!({"op":"changes", "catalog":f.catalog, "after":after,"limit":limit}))
            ["result"]
            .clone();
        body.as_object_mut().unwrap().remove("op");
        let local = f.execute("changes", json!({"after":after,"limit":limit}));
        assert_eq!(body, local);
        body
    };
    let at_disconnect = changes(0, 256)["next_cursor"].as_i64().unwrap();
    assert!(at_disconnect > 0);
    let second = f.import(true);
    let next_page = f.page(0);
    let id = next_page["next_after_id"].as_i64().unwrap();
    assert_eq!(id, first);
    assert_eq!(f.page(id)["images"][0]["id"], second);
    assert!(!next_page.to_string().contains("private"));
    let mut cursor = at_disconnect;
    loop {
        let reply = changes(cursor, 1);
        assert_eq!(reply["events"][0]["id"], cursor + 1);
        cursor += 1;
        if reply["head"] == cursor {
            break;
        }
    }
    assert_eq!(changes(cursor, 256)["events"], json!([]));
    let gap = changes(cursor + 1, 1);
    assert_eq!(gap["snapshot_required"], true);
    assert_eq!(gap["events"], json!([]));
    let another = Fixture::new();
    assert_ne!(f.catalog, another.catalog);
    another.serve(
        &json!({"version":1,"query":{"catalog":f.catalog,"op":"changes","after":0,"limit":1}}),
        false,
    );
}

#[test]
fn serve_current_preview_never_sends_paths_and_client_does_not_publish_bad_bytes() {
    let f = Fixture::new();
    let id = f.import(false);
    let db = f.dir.path().join("catalog.sqlite3");
    let before = fs::read(&db).unwrap();
    let row = f.page(0)["images"][0].clone();
    let request = json!({"version":1,"query":{"op":"preview","catalog":f.catalog,"media_id":id,
        "sha256":row["sha256"],"max_edge":384}});
    let frame = f.serve(&request, true);
    let dest = f.dir.path().join("thumb.jpg");
    let mut broken = frame.clone();
    let i = broken.len() - 5;
    broken[i] ^= 0x40;
    f.receive(&request, &broken, Some(&dest), false);
    f.receive(&request, &frame[..frame.len() - 1], Some(&dest), false);
    let delimiter = frame.iter().position(|&b| b == b'\n').unwrap();
    let mut header: serde_json::Value = serde_json::from_slice(&frame[..delimiter]).unwrap();
    header["result"]["display_dimensions"] = json!([3, 2]);
    let mut claimed_wrong_dimensions = serde_json::to_vec(&header).unwrap();
    claimed_wrong_dimensions.extend_from_slice(&frame[delimiter..]);
    f.receive(&request, &claimed_wrong_dimensions, Some(&dest), false);
    let mut other = request.clone();
    other["query"]["max_edge"] = json!(512);
    f.receive(&other, &frame, Some(&dest), false);
    assert!(!dest.exists());
    let verified = f.receive(&request, &frame, Some(&dest), true);
    assert!(!verified.to_string().contains("private"));
    assert_eq!(verified["result"]["display_dimensions"], json!([2, 2]));
    let jpeg = fs::read(&dest).unwrap();
    assert_eq!(
        verified["result"]["jpeg_sha256"],
        format!("{:x}", Sha256::digest(&jpeg))
    );
    assert!(jpeg.starts_with(&[0xff, 0xd8, 0xff]));
    fs::write(&dest, "preserve").unwrap();
    f.receive(&request, &frame, Some(&dest), false);
    assert_eq!(fs::read(&dest).unwrap(), b"preserve");
    other["query"]["sha256"] = json!("0".repeat(64));
    f.serve(&other, false);
    assert_eq!(fs::read(db).unwrap(), before);
    f.execute("view", json!({"media_id":id}));
    f.execute("assess",json!({"media_id":id,"expected_sha256":row["sha256"],"decision":"reject",
        "stage":"final","style":"illustration","reason":"Synthetic fixture","model":"unit-test","retained_elements":[]}));
    let mut args =
        json!({"action":"stage","media_ids":[id],"actor":"test","policy_version":"test"});
    args["expected_plan_sha256"] = f.execute("recycle", args.clone())["plan_sha256"].clone();
    f.execute("recycle", args);
    assert_eq!(f.page(0)["images"], json!([]));
    f.serve(&request, false);
}

#[test]
fn only_read_projection_and_bounded_frames_are_accepted() {
    let f = Fixture::new();
    let db = f.dir.path().join("catalog.sqlite3");
    let before = fs::read(&db).unwrap();
    for request in [
        json!({"version":1,"query":{"op":"status","catalog":"private"}}),
        json!({"version":2,"query":{"op":"status"}}),
        json!({"version":1,"query":{"op":"job_submit"}}),
        json!({"version":1,"query":{"op":"preview","catalog":f.catalog,"media_id":1,"sha256":"0".repeat(64),"max_edge":2048}}),
        json!({"version":1,"query":{"op":"changes","catalog":f.catalog,"after":1,"limit":257}}),
    ] {
        let error = f.serve(&request, false);
        assert!(!String::from_utf8(error).unwrap().contains("private"));
    }
    pipe(f.server().arg("--allow-writes"), b"", false);
    pipe(&mut f.server(), &vec![b' '; 4097], false);
    assert_eq!(fs::read(db).unwrap(), before);
}
