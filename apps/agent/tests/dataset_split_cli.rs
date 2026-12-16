use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn cli_reports_transitive_link_groups_without_opening_a_catalog() {
    let root = tempfile::tempdir().unwrap();
    let plan = root.path().join("plan.json");
    let input = json!({
        "asset_ids":[3,5,1,9], "links":[[3,5],[1,3]], "seed":42,
        "validation_basis_points":2500
    });
    let invoke = |input: Value| {
        fs::write(&plan, input.to_string()).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_bdm"))
            .current_dir(root.path())
            .arg("dataset-split")
            .arg("--input")
            .arg(&plan)
            .output()
            .unwrap();
        let body: Value = serde_json::from_slice(&result.stdout).unwrap();
        (result.status, body)
    };
    let (status, report) = invoke(input.clone());
    assert!(status.success());
    assert_eq!(report["algorithm"], "linked-min-id-splitmix64-v1");
    let rows = report["assignments"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    for (row, id) in rows.iter().zip([1, 3, 5]) {
        assert_eq!(row["asset_id"], id);
        assert_eq!(row["cohort_id"], 1);
        assert_eq!(row["partition"], rows[0]["partition"]);
    }
    assert_eq!(rows[3]["cohort_id"], 9);
    assert_eq!(invoke(input).1, report);
    let (status, error) = invoke(json!({
        "asset_ids":[3,1], "links":[[1,5]], "seed":42, "validation_basis_points":2500
    }));
    assert_eq!(status.code(), Some(2));
    assert_eq!(error["error"]["code"], "cli_error");
    assert!(error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("linked asset ID 5"));
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}
