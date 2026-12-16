use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn dataset_recipe_cli_pins_inputs_and_outputs_without_a_catalog() {
    let root = tempfile::tempdir().unwrap();
    let recipe = json!({
        "schema": "bdm-dataset-recipe-v1",
        "name": "Example Foundation",
        "version": 1,
        "seed": 42,
        "validation_basis_points": 10000,
        "caption_basis_points": { "tags_and_caption": 10000 }
    });
    let image_sha = "f1".repeat(32);
    let tags_sha = "f2".repeat(32);
    let short_sha = "f3".repeat(32);
    let manifest = json!({
        "schema": "bdm-frozen-manifest-v1",
        "manifest_id": "2026-12-16-fixture",
        "assets": [
            {
                "asset_id": 2,
                "image_sha256": image_sha,
                "approved": true,
                "annotation": {
                    "valid": true,
                    "for_image_sha256": image_sha,
                    "hashes": { "tags": tags_sha, "short_caption": short_sha }
                }
            },
            { "asset_id": 1, "image_sha256": image_sha, "approved": false }
        ],
        "links": []
    });
    let recipe = serde_json::to_vec_pretty(&recipe).unwrap();
    let manifest = serde_json::to_vec_pretty(&manifest).unwrap();
    fs::write(root.path().join("recipe.json"), &recipe).unwrap();
    fs::write(root.path().join("manifest.json"), &manifest).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_bdm"))
            .current_dir(root.path())
            .args([
                "dataset-recipe",
                "--recipe",
                "recipe.json",
                "--manifest",
                "manifest.json",
            ])
            .output()
            .unwrap()
    };
    let output = run();
    assert!(output.status.success(), "{:?}", output.stderr);
    assert_eq!(output.stdout, run().stdout);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    use sha2::{Digest, Sha256};
    assert_eq!(
        report["manifest_sha256"],
        format!("{:x}", Sha256::digest(&manifest))
    );
    assert_eq!(
        report["recipe_sha256"],
        format!("{:x}", Sha256::digest(&recipe))
    );
    assert_eq!(report["validation_count"], 1);
    assert_eq!(report["train_count"], 0);
    assert_eq!(
        report["assignments"][0],
        json!({
            "asset_id": 2,
            "cohort_id": 1,
            "partition": "validation",
            "image_sha256": image_sha,
            "caption_mode": "tags_and_caption",
            "caption_hashes": {"tags": tags_sha, "short_caption": short_sha}
        })
    );
    assert_eq!(
        report["excluded"][0],
        json!({"asset_id":1,"reason":"not_approved"})
    );
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);

    let unsafe_hash_reference = String::from_utf8(manifest)
        .unwrap()
        .replace(&image_sha, "../missing.png");
    fs::write(root.path().join("manifest.json"), unsafe_hash_reference).unwrap();
    let invalid = run();
    assert!(!invalid.status.success());
    let error: Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert_eq!(error["error"]["code"], "cli_error");
    assert!(error.get("assignments").is_none());
}
