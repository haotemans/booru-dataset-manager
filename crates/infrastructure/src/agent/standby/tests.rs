use super::*;
use crate::agent::tests::{fixture, leased_input, ok, start_work};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const PAYLOAD: &str =
    r#"{"caption":"A blue square with flat color.","reason":"Observed current pixels"}"#;
fn local(endpoint: String) -> Profile {
    Profile {
        id: "test-model".into(),
        name: "Mock".into(),
        endpoint,
        model: "test-v1".into(),
        no_auth: true,
        ledger_path: "receipts/{request_id}".into(),
        max_cost_microusd: Some(75),
        timeout_seconds: 5,
        ..Default::default()
    }
}
fn allow(
    f: &crate::workflow_tests::Fixture,
    service: &AgentService,
    job: i64,
    p: &Profile,
    delay: u32,
) {
    save_profile(f.directory.path(), p).unwrap();
    let v = ok(
        service,
        "job_standby",
        json!({"action":"configure","job_id":job,"revision":0,"budget_revision":0,"calls":2,"microusd":120,
        "policy":{"profile":p.id,"binding":p.binding(),"delay_seconds":delay},"confirm":true}),
    );
    assert_eq!(v["standby"]["phase"], "agent");
    assert!(!v.to_string().contains(&p.endpoint));
}
fn trigger(service: &AgentService, job: i64, action: &str, revision: u64) -> Value {
    ok(
        service,
        "job_standby",
        json!({"job_id":job,"action":action,"revision":revision,"confirm":true}),
    )
}
fn mock(responses: Vec<Value>) -> (Profile, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
    mock_with(responses, || {})
}
fn mock_with(
    responses: Vec<Value>,
    before_reply: impl Fn() + Send + 'static,
) -> (Profile, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let events = log.clone();
    let worker = thread::spawn(move || {
        for response in responses {
            let start = Instant::now();
            let mut stream = loop {
                if let Ok((s, _)) = listener.accept() {
                    break s;
                }
                assert!(start.elapsed() < Duration::from_secs(20), "missing request");
                thread::sleep(Duration::from_millis(10));
            };
            // Winsock can inherit the listener's nonblocking mode. Only accept
            // polls. The HTTP reader must wait for headers and body fragments.
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut data = [0; 8192];
            let head = loop {
                let n = stream.read(&mut data).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&data[..n]);
                if let Some(i) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let header = String::from_utf8(bytes[..head].to_vec())
                .unwrap()
                .to_lowercase();
            let header_value = |key: &str| {
                header
                    .lines()
                    .find_map(|s| s.strip_prefix(key))
                    .unwrap_or_default()
                    .trim()
            };
            let id = header_value("x-bdm-request-id:");
            assert_eq!(id.len(), 64);
            let len = header_value("content-length:")
                .parse::<usize>()
                .unwrap_or_default();
            while bytes.len() < head + len {
                let n = stream.read(&mut data).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&data[..n]);
            }
            if header.starts_with("post ") {
                assert_eq!(id, header_value("idempotency-key:"));
                let body = String::from_utf8_lossy(&bytes[head..]);
                assert!(body.contains("data:image/"));
                if body.contains("work_compare") {
                    assert_eq!(body.matches("data:image/").count(), 2);
                } else {
                    assert_eq!(body.matches("data:image/").count(), 1);
                }
                assert!(!body.contains("lease_token") && !body.contains("catalog.sqlite3"));
            } else {
                assert!(header.starts_with(&format!("get /v1/receipts/{id} ")));
            }
            events
                .lock()
                .unwrap()
                .push(header.lines().next().unwrap().to_owned());
            before_reply();
            let content = response.to_string().replace("ORIGINAL_ID", id);
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",content.len(),content).unwrap();
        }
    });
    (local(endpoint), log, worker)
}
fn successful() -> Value {
    json!({"usage":{"cost_microusd":30},"choices":[{"message":{"content":PAYLOAD}}]})
}

#[test]
fn wait_is_cancelled_by_real_activity_not_status_and_pause_wins() {
    let (f, _, m) = fixture();
    let (s, item, job) = start_work(&f, m.id, "annotate");
    let profile = local("http://127.0.0.1:32".into());
    save_profile(f.directory.path(), &profile).unwrap();
    assert!(!run_once(&s).unwrap());
    assert!(
        s.execute(
            "job_standby",
            json!({"job_id":job,"action":"quota","confirm":true,"revision":0})
        )
        .is_error
    );
    allow(&f, &s, job, &profile, 300);
    let status = Session::default();
    status.observe(&ok(&s, "job_status", json!({"job_id":job})));
    status.disconnect(&s).unwrap();
    assert_eq!(read(&f.repo, job).unwrap().phase, "agent");
    let session = Session::default();
    session.observe(&json!({"items":[item]}));
    session.disconnect(&s).unwrap();
    let st = read(&f.repo, job).unwrap();
    assert_eq!(st.phase, "waiting");
    assert!(st.due >= jobs::now() + 295);
    ok(&s, "job_status", json!({"job_id":job}));
    ok(&s, "work_heartbeat", item.clone());
    assert_eq!(read(&f.repo, job).unwrap().phase, "waiting");
    ok(&s, "work_view", leased_input(&item, "view", json!({})));
    assert_eq!(read(&f.repo, job).unwrap().phase, "agent");
    session.disconnect(&s).unwrap();
    ok(&s, "job_control", json!({"job_id":job,"action":"pause"}));
    assert!(!run_once(&s).unwrap());
    assert_eq!(read(&f.repo, job).unwrap().phase, "agent");
}

#[test]
fn does_not_skip_curation_or_grant_original_agent_annotation_during_cooperation() {
    let (f, _, m) = fixture();
    let (s, item, job) = start_work(&f, m.id, "curate");
    allow(&f, &s, job, &local("http://127.0.0.1:32".into()), 300);
    let v = trigger(&s, job, "quota", 1);
    assert_eq!(v["standby"]["phase"], "standby");
    assert!(s.execute("work_view", item).is_error);
    assert!(!run_once(&s).unwrap());
    let claim = || ok(&s, "work_claim", json!({"owner":"other","job_id":job}));
    assert_eq!(claim()["items"], json!([]));
    let v = trigger(
        &s,
        job,
        "cooperate",
        v["standby"]["revision"].as_u64().unwrap(),
    );
    assert_eq!(v["standby"]["phase"], "cooperate");
    let c = claim();
    assert_eq!(c["items"][0]["stage"], "triage");
    ok(&s, "work_release", c["items"][0].clone());
    f.repo
        .connection
        .execute(
            "UPDATE agent_work SET stage='annotation' WHERE job_id=?1",
            [job],
        )
        .unwrap();
    assert_eq!(claim()["items"], json!([]));
    trigger(
        &s,
        job,
        "return",
        v["standby"]["revision"].as_u64().unwrap(),
    );
    assert_eq!(claim()["items"][0]["stage"], "annotation");
    assert!(receipts(&f.repo, job).unwrap().is_empty());
}

#[test]
fn real_http_lookup_saves_once_with_original_id_and_no_second_post() {
    let (f, _, m) = fixture();
    f.repo
        .review_from_desktop(m.id, &m.sha256, m.keep, false, true)
        .unwrap();
    let (s, _, job) = start_work(&f, m.id, "annotate");
    let (p, log, server) = mock(vec![
        json!({}),
        json!({"request_id":"wrong","status":"charged_lost","cost_microusd":60}),
        json!({"request_id":"ORIGINAL_ID","status":"charged_result","cost_microusd":25,"result":null}),
        json!({"request_id":"ORIGINAL_ID","status":"charged_result","cost_microusd":25,"result":serde_json::from_str::<Value>(PAYLOAD).unwrap()}),
    ]);
    allow(&f, &s, job, &p, 0);
    trigger(&s, job, "disconnected", 1);
    assert!(run_once(&s).unwrap(), "{:?}", read(&f.repo, job).unwrap());
    let receipt = &receipts(&f.repo, job).unwrap()[0];
    assert_eq!(receipt.status, "pending");
    let check = || {
        ok(
            &s,
            "job_standby",
            json!({"job_id":job,"action":"check","request_id":receipt.request_id}),
        )
    };
    assert_eq!(check()["budget"]["pending"], 75);
    assert_eq!(check()["budget"]["pending"], 75);
    assert!(!run_once(&s).unwrap());
    assert_eq!(check()["budget"]["settled"], 25);
    assert_eq!(check()["receipts"][0]["status"], "saved");
    assert_eq!(check()["budget"]["attempts"], 1);
    assert_eq!(check()["budget"]["remaining"], 95);
    assert!(jobs::output_complete(&f.repo, &m, "caption").unwrap());
    server.join().unwrap();
    assert_eq!(log.lock().unwrap().len(), 4);
}

#[test]
fn only_explicit_non_execution_releases_call_and_money_and_allows_bounded_retry() {
    let (f, _, m) = fixture();
    f.repo
        .review_from_desktop(m.id, &m.sha256, m.keep, false, true)
        .unwrap();
    let (s, _, job) = start_work(&f, m.id, "annotate");
    let (p, _, server) = mock(vec![
        json!({}),
        json!({"request_id":"ORIGINAL_ID","status":"not_executed","cost_microusd":0}),
        successful(),
    ]);
    allow(&f, &s, job, &p, 300);
    trigger(&s, job, "handoff", 1);
    assert!(run_once(&s).unwrap());
    let id = &receipts(&f.repo, job).unwrap()[0].request_id;
    ledger::check(&s, job, id, false).unwrap();
    assert_eq!(budget::read(&f.repo.connection, job).unwrap().attempts, 0);
    assert!(!run_once(&s).unwrap());
    f.repo
        .connection
        .execute(
            "UPDATE agent_provider_receipts SET due=0 WHERE request_id=?1",
            [id],
        )
        .unwrap();
    assert!(run_once(&s).unwrap());
    server.join().unwrap();
    let bill = budget::read(&f.repo.connection, job).unwrap();
    assert_eq!(
        (bill.attempts, bill.microusd, bill.pending_microusd),
        (1, 30, 0)
    );
    assert!(jobs::output_complete(&f.repo, &m, "caption").unwrap());
}

#[test]
fn paid_missing_result_requires_explicit_reauthorization_and_new_reservation() {
    let (f, _, m) = fixture();
    f.repo
        .review_from_desktop(m.id, &m.sha256, m.keep, false, true)
        .unwrap();
    let (s, _, job) = start_work(&f, m.id, "annotate");
    let (p, log, server) = mock(vec![
        json!({}),
        json!({"request_id":"ORIGINAL_ID","status":"charged_lost","cost_microusd":50}),
    ]);
    allow(&f, &s, job, &p, 300);
    let v = trigger(&s, job, "handoff", 1);
    assert!(run_once(&s).unwrap());
    let id = &receipts(&f.repo, job).unwrap()[0].request_id;
    ledger::check(&s, job, id, false).unwrap();
    assert_eq!(receipts(&f.repo, job).unwrap()[0].status, "lost");
    assert!(!run_once(&s).unwrap());
    let mut c = json!({"job_id":job,"action":"retry_lost","revision":v["standby"]["revision"],"request_id":id});
    assert!(s.execute("job_standby", c.clone()).is_error);
    c["confirm"] = json!(true);
    ok(&s, "job_standby", c);
    assert!(!run_once(&s).unwrap());
    assert_eq!(
        budget::read(&f.repo.connection, job).unwrap().remaining(),
        Some(70)
    );
    server.join().unwrap();
    assert_eq!(log.lock().unwrap().len(), 2);
}

#[test]
fn local_registry_rejects_redirects_or_nonlocal_plaintext_receipt_targets() {
    let mut p = local("https://example.invalid/v1".into());
    p.validate().unwrap();
    for path in [
        "https://other.invalid/{request_id}",
        "../{request_id}",
        "foo",
        "/{request_id}",
        "%2f{request_id}",
    ] {
        p.ledger_path = path.into();
        assert!(p.validate().is_err());
    }
    assert!(local("http://example.invalid".into()).validate().is_err());
}

#[test]
fn compare_native_preview_before_authorized_apply_and_pause_before_final_review() {
    for improved in [true, false] {
        let (f, _, m) = fixture();
        let (s, item, job) = start_work(&f, m.id, "curate");
        ok(&s, "work_view", leased_input(&item, "view", json!({})));
        let triage = ok(
            &s,
            "work_assess",
            leased_input(
                &item,
                "first",
                json!({
                    "crop_candidate":true,"style":"synthetic","decision":"defer","model":"test","reason":"Check margins"
                }),
            ),
        );
        assert_eq!(triage["next_stage"], "crop");
        let completion = |v: Value| json!({"usage":{"cost_microusd":30},"choices":[{"message":{"content":v.to_string()}}]});
        let (mut p, log, server) = mock(vec![
            completion(
                json!({"ratio":"1:1","bbox_1000_xyxy":[20,20,980,980],"reason":"Trim margins",
                "composition":{"protected_regions":[[100,100,900,900]]}}),
            ),
            completion(
                json!({"improved":improved,"reason":"Inspected the second image against the first."}),
            ),
        ]);
        p.crop = true;
        save_profile(f.directory.path(), &p).unwrap();
        ok(
            &s,
            "job_standby",
            json!({"action":"configure","job_id":job,"revision":0,"budget_revision":0,"confirm":true,
            "calls":3,"microusd":200,"policy":{"profile":p.id,"binding":p.binding(),"crop":true}}),
        );
        trigger(&s, job, "handoff", 1);
        assert!(run_once(&s).unwrap(), "{:?}", read(&f.repo, job).unwrap());
        assert_eq!(receipts(&f.repo, job).unwrap()[0].status, "proposed");
        assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
        let reopened = crate::agent::tests::service(&f, true);
        assert!(run_once(&reopened).unwrap());
        assert!(!run_once(&reopened).unwrap());
        let after = f.repo.media_by_id(m.id).unwrap().unwrap();
        assert_eq!(after.sha256 != m.sha256, improved);
        let expected = if improved { "saved" } else { "declined" };
        let receipts = receipts(&f.repo, job).unwrap();
        assert!(
            receipts.iter().any(|r| r.status == expected),
            "{receipts:?}"
        );
        assert_eq!(budget::read(&f.repo.connection, job).unwrap().microusd, 60);
        server.join().unwrap();
        assert_eq!(log.lock().unwrap().len(), 2);
    }
}

#[test]
fn settled_lookup_never_overwrites_a_new_lock_or_rewinds_its_revision() {
    let (mut f, _, m) = fixture();
    f.repo
        .review_from_desktop(m.id, &m.sha256, m.keep, false, true)
        .unwrap();
    let (s, _, job) = start_work(&f, m.id, "annotate");
    let (p, log, server) = mock(vec![
        json!({}),
        json!({"request_id":"ORIGINAL_ID","status":"charged_result","cost_microusd":12,"result":serde_json::from_str::<Value>(PAYLOAD).unwrap()}),
    ]);
    allow(&f, &s, job, &p, 0);
    trigger(&s, job, "quota", 1);
    assert!(run_once(&s).unwrap());
    let id = &receipts(&f.repo, job).unwrap()[0].request_id;
    for (rev, locked) in [(0, true), (1, false)] {
        crate::agent::history::set_lock(
            &mut f.repo,
            m.id,
            &m.sha256,
            crate::agent::history::Field::Caption,
            locked,
            rev,
        )
        .unwrap();
    }
    ledger::check(&s, job, id, false).unwrap();
    ledger::check(&s, job, id, false).unwrap();
    assert_eq!(receipts(&f.repo, job).unwrap()[0].status, "stale");
    assert!(!jobs::output_complete(&f.repo, &m, "caption").unwrap());
    assert_eq!(budget::read(&f.repo.connection, job).unwrap().microusd, 12);
    assert!(!run_once(&s).unwrap());
    server.join().unwrap();
    assert_eq!(log.lock().unwrap().len(), 2);
}

#[test]
fn expired_lease_starts_wait_read_only_and_re_registered_hosts_cannot_send() {
    let (f, _, m) = fixture();
    f.repo
        .review_from_desktop(m.id, &m.sha256, m.keep, false, true)
        .unwrap();
    let (s, _, job) = start_work(&f, m.id, "annotate");
    let (mut p, log, server) = mock(vec![successful()]);
    allow(&f, &s, job, &p, 300);
    let reader = crate::agent::tests::service(&f, false);
    assert!(mcp_worker(&reader).is_none());
    assert!(run_once(&reader).is_err());
    f.repo
        .connection
        .execute("UPDATE agent_work SET expires=1 WHERE job_id=?1", [job])
        .unwrap();
    assert!(!run_once(&s).unwrap());
    assert_eq!(read(&f.repo, job).unwrap().phase, "waiting");
    f.repo
        .connection
        .execute("UPDATE agent_standby SET due=1 WHERE job_id=?1", [job])
        .unwrap();
    remove_profile(f.directory.path(), &p.id).unwrap();
    p.registration = "second".into();
    save_profile(f.directory.path(), &p).unwrap();
    assert!(!run_once(&s).unwrap());
    let st = read(&f.repo, job).unwrap();
    assert_eq!(st.phase, "standby");
    assert!(receipts(&f.repo, job).unwrap().is_empty());
    let v = trigger(&s, job, "return", st.revision);
    let cfg = ok(
        &s,
        "job_standby",
        json!({"action":"configure","job_id":job,"revision":v["standby"]["revision"],"budget_revision":1,
        "calls":2,"microusd":120,"policy":{"profile":p.id,"binding":p.binding()},"confirm":true}),
    );
    trigger(
        &s,
        job,
        "handoff",
        cfg["standby"]["revision"].as_u64().unwrap(),
    );
    assert!(run_once(&s).unwrap());
    server.join().unwrap();
    assert_eq!(log.lock().unwrap().len(), 1);
    assert!(jobs::output_complete(&f.repo, &m, "caption").unwrap());
}

#[test]
fn only_authorized_inflight_results_drain_before_handoff() {
    for destination in ["agent", "human", "discard"] {
        let (f, _, m) = fixture();
        let (s, _, job) = start_work(&f, m.id, "curate");
        let controller = s.clone();
        let assessment = json!({"decision":"keep","style":"synthetic","retained_elements":[],"reason":"Observed a full flat square"});
        let (mut p, _, server) = mock_with(
            vec![
                json!({"usage":{"cost_microusd":18},"choices":[{"message":{"content":assessment.to_string()}}]}),
            ],
            move || {
                if destination == "agent" {
                    let revision = ok(
                        &controller,
                        "job_standby",
                        json!({"job_id":job,"action":"show"}),
                    )["standby"]["revision"]
                        .as_u64()
                        .unwrap();
                    let hand = trigger(&controller, job, "return", revision);
                    assert_eq!(hand["standby"]["phase"], "to_agent");
                } else {
                    let v = ok(
                        &controller,
                        "job_control",
                        json!({"job_id":job,"action":"handoff_human","finish_inflight":destination=="human"}),
                    );
                    assert_eq!(v["handoff_pending"], "human");
                }
            },
        );
        p.review = true;
        save_profile(f.directory.path(), &p).unwrap();
        ok(
            &s,
            "job_standby",
            json!({"action":"configure","job_id":job,"revision":0,"budget_revision":0,"confirm":true,
            "calls":2,"microusd":190,"policy":{"profile":p.id,"binding":p.binding(),"review":true}}),
        );
        trigger(&s, job, "handoff", 1);
        assert!(run_once(&s).unwrap());
        server.join().unwrap();
        let bill = receipts(&f.repo, job).unwrap();
        assert_eq!(bill.len(), 1);
        assert_eq!(bill[0].paid, Some(18));
        assert_eq!(
            bill[0].status,
            if destination == "discard" {
                "stale"
            } else {
                "saved"
            },
            "{destination}"
        );
        assert_eq!(read(&f.repo, job).unwrap().phase, "agent");
        assert_eq!(
            jobs::human_turn(&f.repo.connection, job).unwrap(),
            destination != "agent"
        );
    }
}

#[test]
fn reconcile_partial_responses_without_duplicate_billing_or_versions() {
    for cost_only in [true, false] {
        let (f, _, m) = fixture();
        f.repo
            .review_from_desktop(m.id, &m.sha256, m.keep, false, true)
            .unwrap();
        let (s, _, job) = start_work(&f, m.id, "annotate");
        let first = if cost_only {
            json!({"usage":{"cost_microusd":35}})
        } else {
            json!({"choices":[{"message":{"content":PAYLOAD}}]})
        };
        let (p, log, server) = mock(vec![
            first,
            json!({"request_id":"ORIGINAL_ID","status":"processing"}),
            json!({"request_id":"ORIGINAL_ID","status":"charged_result","cost_microusd":35,"result":serde_json::from_str::<Value>(PAYLOAD).unwrap()}),
        ]);
        allow(&f, &s, job, &p, 0);
        trigger(&s, job, "handoff", 1);
        assert!(run_once(&s).unwrap());
        let bill = receipts(&f.repo, job).unwrap();
        assert_eq!(bill[0].status, "pending");
        let id = &bill[0].request_id;
        ledger::check(&s, job, id, false).unwrap();
        let b = budget::read(&f.repo.connection, job).unwrap();
        assert_eq!(b.pending_microusd, if cost_only { 0 } else { 75 });
        assert_eq!(b.microusd, if cost_only { 35 } else { 0 });
        assert_eq!(
            jobs::output_complete(&f.repo, &m, "caption").unwrap(),
            !cost_only
        );
        ledger::check(&s, job, id, false).unwrap();
        assert_eq!(receipts(&f.repo, job).unwrap()[0].status, "saved");
        assert_eq!(budget::read(&f.repo.connection, job).unwrap().microusd, 35);
        assert_eq!(
            crate::agent::history::timeline(&f.repo, m.id)
                .unwrap()
                .changes
                .iter()
                .filter(|v| v.job == Some(job) && v.field == crate::agent::history::Field::Caption)
                .count(),
            1
        );
        server.join().unwrap();
        assert_eq!(log.lock().unwrap().len(), 3);
    }
}
