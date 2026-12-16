use super::*;
use crate::agent::tests::{fixture, leased_input, ok, service, start_work};

#[test]
fn routes_use_declared_host_availability_without_claiming_execution() {
    let (f, _, m) = fixture();
    let s = service(&f, true);
    let policy = s.policy().metadata;
    assert_eq!(
        policy["vision_agent"]["prefix_sha256"],
        format!(
            "{:x}",
            Sha256::digest(policy["instructions"].as_str().unwrap().as_bytes())
        )
    );
    let plan = json!({"mode":"annotate","media_ids":[m.id],"outputs":["caption","tags"],
        "vision_agent":{"available_models":["Luna","host:caption"],"fallback_model":"Luna",
        "automatic_fallback":true,"models":{"caption":"host:caption"},"prompt_versions":{"tags":"v2"}}});
    let preview = ok(&s, "job_plan", plan.clone());
    let mut submit = plan;
    submit["expected_plan_sha256"] = preview["plan_sha256"].clone();
    submit["request_id"] = json!("profile");
    let mut changed = submit.clone();
    changed["vision_agent"]["prompt_versions"]["tags"] = json!("v3");
    assert_eq!(
        s.execute("job_submit", changed).metadata["code"],
        "plan_changed"
    );
    let job = ok(&s, "job_submit", submit)["job_id"].clone();
    ok(&s, "jobs_tick", json!({}));
    let call = json!({"job_id":job,"owner":"test","request_id":"next"});
    let reply = s.execute("work_next", call.clone());
    assert!(reply.image.is_some(), "{}", reply.metadata);
    let context = &reply.metadata["vision_context"];
    assert_eq!(
        context["prefix_sha256"],
        policy["vision_agent"]["prefix_sha256"]
    );
    assert_eq!(context["routes"]["tags"]["preferred_model"], "Hydrogen");
    assert_eq!(context["routes"]["tags"]["candidate_model"], "Luna");
    assert_eq!(context["routes"]["tags"]["status"], "fallback");
    assert_eq!(
        context["routes"]["caption"]["candidate_model"],
        "host:caption"
    );
    assert_eq!(context["routes"]["caption"]["status"], "preferred");
    assert!(context["routes"].get("bbox").is_none());
    assert!(context.get("model_used").is_none());
    assert_eq!(
        *context,
        ok(&service(&f, true), "work_next", call)["vision_context"]
    );
    let mut tile = reply.metadata["work"].clone();
    tile["payload"] = json!({"bbox_1000_xyxy":[100,100,500,500]});
    assert!(ok(&s, "work_view", tile).get("vision_context").is_none());
    let status = ok(
        &service(&f, false),
        "job_status",
        json!({"job_id":job,"include_usage":true}),
    );
    assert_eq!(status["host_usage"]["reports"], 0);
    assert!(status["host_usage"]["cache_hit_rate"].is_null());
    assert!(status["host_usage"]["input_tokens"].is_null());
}

#[test]
fn legacy_tasks_have_unverified_hints_and_no_assumed_fallback() {
    let profile = Profile::default();
    let route = profile.route(Task::Screening);
    assert_eq!(route["status"], "unverified");
    assert!(route["candidate_model"].is_null());
    let profile =
        Profile::parse(&json!({"available_models":["Luna"],"fallback_model":"Luna"})).unwrap();
    assert_eq!(profile.route(Task::Crop)["status"], "unavailable");
    for bad in [
        json!({"max_in_flight":0}),
        json!({"max_in_flight":17}),
        json!({"automatic_fallback":true}),
        json!({"models":{"bogus":"Luna"}}),
        json!({"models":{"caption":"http://example.org"}}),
        json!({"preferred_model":"\n"}),
        json!({"prompt_versions":{"tags":""}}),
    ] {
        assert!(Profile::parse(&bad).is_err(), "{bad}");
    }
}

#[test]
fn changing_one_prompt_or_image_invalidates_only_dependent_keys() {
    let (_, _, mut media) = fixture();
    let plan = json!({"outputs":["tags","caption"]});
    let mut profile = Profile::default();
    let keys = |p: &Profile, m: &StoredMedia, revision: &str| {
        let c = Context {
            profile: p,
            plan: &plan,
            stage: "annotation",
            media: m,
            revision,
        };
        (c.seed(Task::Caption), c.seed(Task::Tags))
    };
    let base = keys(&profile, &media, "original");
    profile.max_in_flight = 4;
    assert_eq!(base, keys(&profile, &media, "original"));
    profile.prompt_versions.insert(Task::Tags, "v2".into());
    let new = keys(&profile, &media, "original");
    assert_eq!(base.0, new.0);
    assert_ne!(base.1, new.1);
    assert_ne!(new.0, keys(&profile, &media, "manual").0);
    media.sha256 = "changed-current-image".into();
    assert_ne!(new.0, keys(&profile, &media, "original").0);
}

#[test]
fn successful_host_reports_are_optional_fenced_and_count_once_across_finish_replays() {
    let (f, _, m) = fixture();
    let (s, item, job) = start_work(&f, m.id, "curate");
    ok(&s, "work_view", leased_input(&item, "view", json!({})));
    let mut bad = leased_input(
        &item,
        "bad",
        json!({"decision":"keep","style":"test","reason":"fixture","model":"host","retained_elements":[],
        "host_usage":{"task":"screening","model_version":"v1","input_tokens":100,"cached_input_tokens":101}}),
    );
    assert_eq!(
        s.execute("work_assess", bad.clone()).metadata["code"],
        "invalid_arguments"
    );
    bad["payload"]["host_usage"]["cached_input_tokens"] = json!(0);
    bad["payload"]["host_usage"]
        .as_object_mut()
        .unwrap()
        .remove("input_tokens");
    assert_eq!(
        s.execute("work_assess", bad.clone()).metadata["code"],
        "invalid_arguments"
    );
    bad["payload"]["host_usage"]["input_tokens"] = json!(1);
    bad["payload"]["host_usage"]["task"] = json!("tags");
    assert_eq!(
        s.execute("work_assess", bad.clone()).metadata["code"],
        "invalid_arguments"
    );
    let mut write = json!({"work_id":item["work_id"],"lease_token":item["lease_token"],"generation":item["generation"],
    "expected_sha256":item["expected_sha256"],"request_id":"finish","payload":{
       "assessment":{"decision":"keep","style":"flat illustration","reason":"fixture","model":"host-a","retained_elements":[],
            "host_usage":{"task":"screening","model_version":"v1","input_tokens":100,"cached_input_tokens":50,"elapsed_ms":100}},
       "annotation":{"caption":"A blue square with flat color.","model":"host-b","reason":"fixture",
            "host_usage":{"task":"caption","model_version":"v5","input_tokens":200,"elapsed_ms":200,"output_tokens":56,"cost_microusd":122}}
    }});
    let saved = ok(&s, "work_finish", write.clone());
    assert_eq!(saved["assessment"]["vision_context"]["stage"], "annotation");
    assert_eq!(saved["annotation"]["host_usage"]["model"], "host-b");
    assert_eq!(
        saved["annotation"]["host_usage"]["analysis_key"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(saved, ok(&service(&f, true), "work_finish", write.clone()));
    write["payload"]["annotation"]["host_usage"]["input_tokens"] = json!(201);
    assert_eq!(
        s.execute("work_finish", write).metadata["code"],
        "idempotency_conflict"
    );
    let status = ok(
        &service(&f, false),
        "job_status",
        json!({"job_id":job,"include_usage":true}),
    );
    let mut usage = status["host_usage"].clone();
    let groups = usage
        .as_object_mut()
        .unwrap()
        .remove("by_model_task")
        .unwrap();
    assert_eq!(groups.as_array().unwrap().len(), 2);
    assert_eq!(groups[0]["model"], "host-a");
    assert_eq!(groups[0]["metrics"]["cost_microusd"], Value::Null);
    assert_eq!(groups[1]["metrics"]["cost_microusd"], 122);
    assert_eq!(groups[1]["metrics"]["cache_hit_rate"], Value::Null);
    assert_eq!(
        usage,
        json!({"source":"successful_write_host_reports","reports":2,"input_tokens":300,
        "input_reports":2,"output_reports":1,"output_tokens":56,
        "cost_reports":1,"cost_microusd":122,"elapsed_reports":2,"ungrouped_reports":0,
        "cache_reports":1,"cached_input_tokens":50,"cache_hits":1,"cache_hit_rate":1.0,"average_elapsed_ms":150.0})
    );
    assert!(ok(&s, "job_status", json!({"job_id":job}))
        .get("host_usage")
        .is_none());
}

#[test]
fn lease_cap_covers_batches_and_other_clients_and_does_not_starve_unrelated_jobs() {
    let (f, _, m) = fixture();
    let clone_media = |md5: &str| {
        f.repo
            .connection
            .execute(
                "INSERT INTO media(md5,metadata,keep) SELECT ?2,metadata,0 FROM media WHERE id=?1",
                rusqlite::params![m.id, md5],
            )
            .unwrap();
        let id = f.repo.connection.last_insert_rowid();
        f.repo
            .connection
            .execute(
                "UPDATE media SET metadata=json_set(metadata,'$.id',?1) WHERE id=?1",
                [id],
            )
            .unwrap();
        id
    };
    let second = clone_media("second");
    let third = clone_media("third");
    let s = service(&f, true);
    let job=ok(&s,"job_submit",json!({"request_id":"first-job","mode":"annotate","media_ids":[m.id,second],"outputs":["caption"],"vision_agent":{"max_in_flight":1}}))["job_id"].clone();
    let other=ok(&s,"job_submit",json!({"request_id":"other-job","mode":"annotate","media_ids":[third],"outputs":["caption"]}))["job_id"].clone();
    for _ in 0..3 {
        ok(&s, "jobs_tick", json!({}));
    }
    for malformed in [json!(0), json!(-1), json!("not-a-job")] {
        let denied = s.execute("work_claim", json!({"owner":"first","job_id":malformed}));
        assert_eq!(denied.metadata["code"], "invalid_arguments");
    }
    let request = json!({"owner":"first","job_id":job,"limit":16,"request_id":"batch"});
    let first = ok(&s, "work_claim", request.clone());
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    let second_client = service(&f, true);
    assert_eq!(
        first["items"],
        ok(&second_client, "work_claim", request)["items"]
    );
    assert_eq!(
        ok(
            &second_client,
            "work_claim",
            json!({"job_id":job,"owner":"second"})
        )["items"],
        json!([])
    );
    assert_eq!(
        ok(
            &second_client,
            "work_claim",
            json!({"owner":"second","limit":1})
        )["items"][0]["job_id"],
        other
    );
    ok(&s, "work_release", first["items"][0].clone());
    assert_eq!(
        ok(
            &second_client,
            "work_claim",
            json!({"job_id":job,"owner":"second"})
        )["items"][0]["job_id"],
        job
    );
}

/// Compare the actual selector before/after on the same in-memory SQLite database.
/// No catalog, downloads, model, image I/O or GUI timings are involved.
#[test]
#[ignore = "manual scale microbenchmark: one million synthetic work records"]
fn benchmark_claim_selector() {
    use crate::agent::jobs::{claim_query, SCHEMA};
    let db = rusqlite::Connection::open_in_memory().unwrap();
    // Only the three control-plane tables under test exist in this disposable DB.
    db.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute_batch(
        "WITH RECURSIVE jobs(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM jobs WHERE n<100)
         INSERT INTO agent_jobs(id,request_id,fingerprint,plan,options,state)
         SELECT n,n,'fp','{}','{}',CASE WHEN n=100 THEN 'running' ELSE 'completed' END FROM jobs;
         WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<1000000)
         INSERT INTO agent_work(id,job_id,media_id,sha,revision,stage)
         SELECT n,(n-1)/10000+1,n,'sha','revision',
            CASE WHEN n>990000 THEN 'annotation' ELSE 'completed' END FROM ids;
         UPDATE agent_work SET lease='live',expires=9999999999 WHERE id=990001;",
    )
    .unwrap();
    for job in [0_i64, 100] {
        let scope = if job == 0 { "?1=0" } else { "w.job_id=?1" };
        // Baseline 6ca397b8, Agent (non-human) path.
        let baseline = format!("SELECT w.id,w.job_id,w.media_id,j.options FROM agent_work w JOIN agent_jobs j ON j.id=w.job_id WHERE j.state='running' AND w.stage IN ('triage','crop','final','annotation') AND coalesce((SELECT human FROM agent_handoffs WHERE job_id=w.job_id),0)=?3 AND w.lease IS NULL AND {scope} AND NOT EXISTS(SELECT 1 FROM agent_work active WHERE active.media_id=w.media_id AND active.lease IS NOT NULL) ORDER BY w.id LIMIT ?2");
        for (name, sql) in [("base", baseline), ("next", claim_query(job))] {
            let mut q = db.prepare(&sql).unwrap();
            let mut latencies = [0u128; 9];
            for time in &mut latencies {
                let start = std::time::Instant::now();
                let id = q
                    .query_row([job, 1, 0], |row| row.get::<_, i64>(0))
                    .unwrap();
                *time = start.elapsed().as_nanos();
                assert_eq!(id, 990002);
            }
            latencies.sort_unstable();
            println!(
                "selector={name} job_filter={job} rows=1000000 n=9 median_ns={}",
                latencies[4]
            );
        }
    }
}

#[test]
fn joint_host_result_is_bound_to_all_requested_task_versions_but_not_unrelated_tasks() {
    let (_, _, media) = fixture();
    let plan = json!({"outputs":["caption","tags"]});
    let mut profile = Profile::default();
    let report = |profile: &Profile, covered: Value| {
        let context = Context {
            profile,
            plan: &plan,
            stage: "annotation",
            media: &media,
            revision: "first",
        };
        let mut payload = json!({"model":"test-host","host_usage":{"task":"caption","model_version":"v1","covered_tasks":covered}});
        context
            .take_usage(&mut payload)
            .map(|v| v.unwrap()["analysis_key"].clone())
    };
    let tasks = json!(["tags", "caption"]);
    let base = report(&profile, tasks.clone()).unwrap();
    assert!(report(&profile, json!(["tags"])).is_err());
    assert!(report(&profile, json!(["caption", "crop"])).is_err());
    profile.prompt_versions.insert(Task::Crop, "unused".into());
    assert_eq!(base, report(&profile, json!(["caption", "tags"])).unwrap());
    profile.prompt_versions.insert(Task::Tags, "changed".into());
    assert_ne!(base, report(&profile, tasks).unwrap());
}
