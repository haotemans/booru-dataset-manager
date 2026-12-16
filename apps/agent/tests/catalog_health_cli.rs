use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn catalog_health_cli_discovers_and_executes_without_writes() {
    let exe = env!("CARGO_BIN_EXE_bdm");
    let schema = Command::new(exe)
        .args(["schema", "catalog_health"])
        .output()
        .unwrap();
    assert!(schema.status.success());
    let schema: Value = serde_json::from_slice(&schema.stdout).unwrap();
    assert_eq!(schema["input_schema"]["additionalProperties"], false);

    let root = tempfile::tempdir().unwrap();
    let catalog = root.path().join("catalog.sqlite3");
    let library = root.path().join("library");
    fs::create_dir(&library).unwrap();
    let run = |operation: &str, writes: bool| {
        let mut cmd = Command::new(exe);
        cmd.arg(operation)
            .arg("--catalog")
            .arg(&catalog)
            .arg("--project-root")
            .arg(root.path())
            .arg("--library-root")
            .arg(&library);
        if writes {
            cmd.arg("--allow-writes");
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    run("init", true);
    let bytes = fs::read(&catalog).unwrap();
    let report = run("catalog_health", false);
    assert_eq!(run("catalog_health", true), report);
    assert_eq!(report["scan"], "full_local_metadata");
    assert_eq!(report["media"]["total"], 0);
    assert_eq!(report["annotation_artifacts"]["caption_current"], 0);
    assert_eq!(report["jobs"]["agent_work"]["failed"], 0);
    assert_eq!(report["visual_semantics_verified"], json!(false));
    assert_eq!(fs::read(&catalog).unwrap(), bytes);
}
