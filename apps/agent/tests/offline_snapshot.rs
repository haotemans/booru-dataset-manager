use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, process::Command};

#[test]
fn offline_snapshot_cli_runs_without_catalog_and_sources_can_disappear() {
    let temp = tempfile::tempdir().unwrap();
    let export = temp.path().join("export");
    let store = temp.path().join("store");
    fs::create_dir_all(export.join(".bdm-manifests")).unwrap();
    fs::create_dir(&store).unwrap();
    let image = b"synthetic bytes for CLI wiring; real image tested in the export library";
    let caption = b"A fixture caption.";
    let hash = |data: &[u8]| format!("{:x}", Sha256::digest(data));
    let image_sha = hash(image);
    let text_sha = hash(caption);
    let index = format!(
        "{}\n",
        json!({
            "schema": "bdm-annotations-v1",
            "media_id": 1,
            "image": "media_1.png",
            "image_sha256": image_sha,
            "source_current_sha256": image_sha,
            "exported_text_kind": "caption",
            "exported_text_sha256": text_sha,
            "annotation_details": null,
            "annotation_sha256": null
        }),
    );
    fs::write(export.join("media_1.png"), image).unwrap();
    fs::write(export.join("media_1.txt"), caption).unwrap();
    fs::write(export.join("annotations.jsonl"), &index).unwrap();
    fs::write(
        export.join(".bdm-manifests/annotations-index.json"),
        serde_json::to_vec(&json!({
            "schema": "bdm-annotation-index-receipt-v1",
            "sha256": hash(index.as_bytes())
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        export.join(".bdm-manifests/media_1.json"),
        serde_json::to_vec(&json!({
            "schema": "bdm-export-v1",
            "layout": "flat",
            "review": "keep",
            "media_id": 1,
            "image": "media_1.png",
            "sha256": image_sha,
            "text_kind": "caption",
            "text_sha256": text_sha,
            "requested_text_sha256": text_sha,
            "requested_annotation_sha256": null
        }))
        .unwrap(),
    )
    .unwrap();
    let created = Command::new(env!("CARGO_BIN_EXE_bdm"))
        .current_dir(temp.path())
        .args(["snapshot-create", "--approved-export"])
        .arg(&export)
        .arg("--store")
        .arg(&store)
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stdout)
    );
    let snapshot: Value = serde_json::from_slice(&created.stdout).unwrap();
    assert_eq!(snapshot["asset_count"], 1);
    fs::remove_dir_all(export).unwrap();
    let verify = Command::new(env!("CARGO_BIN_EXE_bdm"))
        .current_dir(temp.path())
        .args(["snapshot-verify", "--store"])
        .arg(&store)
        .arg("--snapshot")
        .arg(snapshot["snapshot_sha256"].as_str().unwrap())
        .output()
        .unwrap();
    assert!(verify.status.success());
    assert_eq!(verify.stdout, created.stdout);
}
