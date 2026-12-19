//! A desktop dataset text edit between human review and a restarted Agent
//! cannot be erased or confused with the requested global Caption.
use super::*;
use bdm_infrastructure::{
    agent::{AgentService, CatalogObserver},
    catalog::SqliteCatalog,
    datasets::{Command as DatasetCommand, TextKind, TextOverride},
};

fn mcp_call(client: &mut Client, id: u64, name: &str, input: Value, failed: bool) -> (Value, bool) {
    client.send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":input}}));
    let response = client.read();
    assert_eq!(response["id"], id);
    let result = &response["result"];
    assert_eq!(result["isError"] == true, failed, "{response}");
    (
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap(),
        result["content"][1]["type"] == "image",
    )
}

fn writer(root: &Path) -> Client {
    let mut cmd = command(root, "mcp-serve");
    cmd.arg("--allow-writes");
    Client::connect(cmd)
}

#[test]
fn desktop_member_caption_stays_local_when_fresh_mcp_resumes_same_curation_work() {
    let temp = fixture();
    let root = temp.path();
    let db = root.join("catalog.sqlite3");
    let library = root.join("library").canonicalize().unwrap();
    let picture = root.join("fixture.jpg");
    image::RgbImage::from_pixel(800, 800, image::Rgb([7, 37, 97]))
        .save(&picture)
        .unwrap();
    let media = call(root, "import_local", json!({"paths":[picture],"collection":"fixture","minimum_short_side":1,"reason":"offline","model":"fixture"}), true, 0)["items"][0]["id"].as_i64().unwrap();
    let dataset = call(
        root,
        "dataset",
        json!({"action":"create","metadata":{"name":"本地训练集"}}),
        true,
        0,
    )["dataset_id"]
        .as_i64()
        .unwrap();
    call(
        root,
        "dataset",
        json!({"action":"members","dataset_id":dataset,"expected_revision":1,"add":[media]}),
        true,
        0,
    );

    let job_plan =
        json!({"mode":"curate","media_ids":[media],"outputs":["caption"],"overwrite":false});
    let mut submit = job_plan.clone();
    submit["request_id"] = json!("same-curation");
    let job = call(root, "job_submit", submit, true, 0)["job_id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        call(root, "jobs_tick", json!({}), true, 0)["stage"],
        "triage"
    );
    let mut old_agent = writer(root);
    let (old, image) = mcp_call(
        &mut old_agent,
        2,
        "bdm_work_next",
        json!({"job_id":job,"owner":"first-client","request_id":"initial"}),
        false,
    );
    assert!(image);
    let old = &old["work"];
    call(
        root,
        "job_control",
        json!({"job_id":job,"action":"handoff_human"}),
        true,
        0,
    );
    let old_lease = json!({"work_id":old["work_id"],"lease_token":old["lease_token"],"generation":old["generation"]});
    let lost = mcp_call(&mut old_agent, 3, "bdm_work_view", old_lease, true);
    assert_eq!(lost.0["code"], "lease_lost");
    assert!(!lost.1);
    drop(old_agent);

    // Use the desktop-only service entry employed by the egui workbench;
    // the MCP client cannot claim the human turn.
    let human = AgentService::open(&db, root, &library, true).unwrap();
    let claimed = human.claim_human(job);
    assert!(!claimed.is_error, "{}", claimed.metadata);
    let lease = &claimed.metadata["items"][0];
    assert_eq!(lease["work_id"], old["work_id"]);
    let visual = human.execute("work_view", lease.clone());
    assert!(!visual.is_error && visual.image.is_some());
    let mut accept = lease.clone();
    accept["request_id"] = json!("human-reviewed");
    accept["payload"] = json!({"decision":"keep","reason":"Inspected synthetic pixels","model":"human","style":"illustration","retained_elements":[]});
    let accepted = human.execute("work_assess", accept);
    assert!(!accepted.is_error, "{}", accepted.metadata);
    assert_eq!(accepted.metadata["next_stage"], "annotation");
    assert_eq!(accepted.metadata["checkpoint"]["actor"], "human");
    let released = human.execute("work_release", lease.clone());
    assert!(!released.is_error, "{}", released.metadata);
    drop(human);

    let read =
        json!({"action":"member_text","dataset_id":dataset,"media_id":media,"kind":"caption"});
    let before = call(root, "dataset", read.clone(), false, 0);
    let identity = CatalogObserver::file_identity(&db).unwrap();
    let save = |view: &Value, content: &str| {
        SqliteCatalog::dataset_member_text_action(
            &db,
            identity,
            &library,
            DatasetCommand::SetMemberText {
                dataset_id: dataset,
                media_id: media,
                kind: TextKind::Caption,
                expected_revision: view["revision"].as_i64().unwrap(),
                expected_text_revision: view["text_revision"].as_str().unwrap().into(),
                text: TextOverride::Custom {
                    content: content.into(),
                },
            },
        )
    };
    let first = save(&before, "第一版人工说明").unwrap();
    let latest = save(&first, "最终版：训练集人工 Caption").unwrap();
    assert_eq!(latest["effective_text"], "最终版：训练集人工 Caption");
    assert_ne!(latest["text_revision"], first["text_revision"]);
    assert!(save(&first, "过期版本不得覆盖").is_err());
    let stale = call(
        root,
        "dataset",
        json!({"action":"set_member_text","dataset_id":dataset,"media_id":media,
        "kind":"caption","expected_revision":first["revision"],"expected_text_revision":first["text_revision"],
        "text":{"mode":"custom","content":"旧外部工具也不得回写"}}),
        true,
        2,
    );
    assert_eq!(stale["code"], "dataset_conflict");
    let observed = call(root, "dataset", read.clone(), false, 0);
    assert_eq!(observed, latest);

    let before_resume = call(root, "job_status", json!({"job_id":job}), false, 0);
    assert_eq!(before_resume["handoff"], "human");
    assert_eq!(
        before_resume["items"][0]["result"]["checkpoint"],
        accepted.metadata["checkpoint"]
    );
    call(
        root,
        "job_control",
        json!({"action":"handoff_agent","job_id":job}),
        true,
        0,
    );
    let mut agent = writer(root);
    let (next, image) = mcp_call(
        &mut agent,
        2,
        "bdm_work_next",
        json!({"job_id":job,"owner":"new-client","request_id":"after-edit"}),
        false,
    );
    assert!(image);
    assert_eq!(next["claim"]["items"][0]["job_id"], job);
    assert_eq!(next["claim"]["items"][0]["stage"], "annotation");
    assert_eq!(
        next["vision_context"]["requested_outputs"],
        json!(["caption"])
    );
    assert_eq!(next["work"]["work_id"], old["work_id"]);
    assert_eq!(next["work"]["expected_sha256"], old["expected_sha256"]);
    assert!(next["work"]["generation"].as_i64().unwrap() > lease["generation"].as_i64().unwrap());
    let explanation = "A blue image with no visible subjects.";
    let mut write = next["work"].clone();
    write["request_id"] = json!("fresh-client-caption");
    write["payload"] =
        json!({"caption":explanation,"model":"fixture","reason":"Read the same synthetic pixels"});
    let (saved, _) = mcp_call(&mut agent, 3, "bdm_work_annotate", write, false);
    assert_eq!(saved["next_stage"], "completed");
    assert_eq!(saved["checkpoint"]["actor"], "agent");
    assert_eq!(saved["checkpoint"]["stage"], "annotation");
    drop(agent);
    let status = call(root, "job_status", json!({"job_id":job}), false, 0);
    assert_eq!(status["items"].as_array().unwrap().len(), 1);
    assert_eq!(status["plan"], before_resume["plan"]);
    assert_eq!(
        status["items"][0]["result"]["checkpoint"],
        saved["checkpoint"]
    );
    let reopened = call(root, "dataset", read, false, 0);
    assert_eq!(reopened["effective_text"], latest["effective_text"]);
    assert_eq!(reopened["global"]["content"], explanation);
    assert_eq!(reopened["revision"], latest["revision"]);
    let repo = SqliteCatalog::connect_existing_metadata(&db, true).unwrap();
    let stored = repo.media_by_id(media).unwrap().unwrap();
    assert_eq!(
        std::fs::read(stored.path.with_extension("txt")).unwrap(),
        explanation.as_bytes()
    );
}
