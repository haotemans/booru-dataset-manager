use bdm_infrastructure::{agent::AgentService, ai::AnnotationDetails, catalog::SqliteCatalog};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};
fn sha(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[test]
fn scoped_cli_trainer_reads_two_sets_and_japanese_ocr_without_touching_global_text() {
    // This Rust integration test links production volume reservation code,
    // which uses the user's HOME (Unix) or LOCALAPPDATA (Windows). The
    // gallery is already synthetic; isolate the process-wide state too.
    // Re-exec rather than changing environment variables in the test process.
    const CHILD: &str = "BDM_SCOPED_TRAINER_FIXTURE_CHILD";
    const TEST: &str =
        "scoped_cli_trainer_reads_two_sets_and_japanese_ocr_without_touching_global_text";
    if std::env::var_os(CHILD).is_none() {
        let state = tempfile::tempdir().unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
            .env(CHILD, state.path())
            .env("HOME", state.path())
            .env("USERPROFILE", state.path())
            .env("LOCALAPPDATA", state.path())
            .env("TMPDIR", state.path())
            .env("TEMP", state.path())
            .env("TMP", state.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            result.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{stderr}"
        );
        print!("{stdout}");
        return;
    }
    // Guard the inner fixture against re-exec outside the isolated state.
    let state = std::env::var_os(CHILD).unwrap();
    for key in ["HOME", "LOCALAPPDATA", "TMPDIR"] {
        assert_eq!(std::env::var_os(key).as_ref(), Some(&state));
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let db = root.join("catalog.sqlite3");
    let library = root.join("library");
    fs::create_dir(&library).unwrap();
    let mut repo = SqliteCatalog::open(&db).unwrap();
    let host = AgentService::open(&db, root, &library, true).unwrap();
    let call = |op, payload| {
        let r = host.execute(op, payload);
        assert!(!r.is_error, "{op}: {}", r.metadata);
        r.metadata
    };
    let mut ids = vec![];
    let mut unchanged = vec![];
    for k in 0..2 {
        let original = root.join(format!("input{k}.jpg"));
        image::RgbImage::from_fn(803, 801, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 241) as u8, 100 + k])
        })
        .save(&original)
        .unwrap();
        fs::write(original.with_extension("txt"), "Original author prompt.").unwrap();
        let import = call(
            "import_local",
            json!({"paths":[original],"collection":"local smoke","minimum_short_side":1,"model":"offline","reason":"generated fixture"}),
        );
        let id = import["items"][0]["id"].as_i64().unwrap();
        ids.push(id);
        let m = repo.media_by_id(id).unwrap().unwrap();
        repo.set_media_keep(id, true).unwrap();
        repo.write_artifact(&m, "tags", "water, sky", "test", "complete")
            .unwrap();
        repo.review_artifact(id, "tags").unwrap();
        repo.write_artifact(&m, "caption", "Global English caption.", "test", "complete")
            .unwrap();
        repo.save_annotation_details(id,&AnnotationDetails{
            image_sha256:Some(m.sha256.clone()),training:Some(serde_json::from_value(json!({"short_caption":"Global short training description.","instances":[{"instance_id":"a","bbox_1000_xyxy":[250,250,750,750],"caption":"A rectangle near the middle."}]})).unwrap()),
            text_regions:serde_json::from_value(json!([{"bbox_1000_xyxy":[130,125,350,280],"kind":"sign","text":"空の店","language":"ja","legibility":"readable"}])).unwrap(),..Default::default()
        }).unwrap();
        for p in [
            original.with_extension("txt"),
            original,
            m.path.with_extension("txt"),
            m.path.with_extension("tags.txt"),
            m.path,
        ] {
            unchanged.push((p.clone(), fs::read(p).unwrap()));
        }
    }
    let annotation_before = serde_json::to_value(repo.list_annotation_details().unwrap()).unwrap();
    let mut freezes = vec![];
    for (name, caption, source_language, translation) in [
        ("A", "集合甲：一幅画。", "zh", "Set A: a painting."),
        ("B", "Set B: clouds in the sky.", "en", "集合乙：云。"),
    ] {
        let ds = call(
            "dataset",
            json!({"action":"create","metadata":{"name":name}}),
        )["dataset_id"]
            .clone();
        let mut rev = call(
            "dataset",
            json!({"action":"members","dataset_id":ds,"expected_revision":1,"add":ids}),
        )["revision"]
            .clone();
        for id in &ids {
            let p = call(
                "dataset",
                json!({"action":"member_text","dataset_id":ds,"media_id":id,"kind":"caption"}),
            );
            rev=call("dataset",json!({"action":"set_member_text","dataset_id":ds,"expected_revision":rev,"media_id":id,"kind":"caption","expected_text_revision":p["text_revision"],"text":{"mode":"custom","content":caption}}))["revision"].clone();
        }
        let output = root.join(name);
        fs::create_dir(&output).unwrap();
        let mut req = json!({"action":"inspect","dataset":{"id":ds,"expected_revision":rev},"output":output,"recipe":{"schema":"bdm-dataset-recipe-v1","name":"scoped training","version":1,"seed":42,"validation_basis_points":0,"caption_basis_points":{"short_caption":10000}}});
        req["expected_selection_sha256"] =
            call("gallery_recipe", req.clone())["selection_sha256"].clone();
        req["action"] = json!("export");
        call("gallery_recipe", req);
        let manifest = sha(fs::read(output.join("manifest.json")).unwrap());
        freezes.push((output.clone(), manifest.clone()));
        let cli = env!("CARGO_BIN_EXE_bdm");
        let records = |digest: &str| {
            Command::new(cli)
                .arg("trainer-records")
                .arg("--frozen-export")
                .arg(&output)
                .args([
                    "--manifest-sha256",
                    digest,
                    "--partition",
                    "train",
                    "--resolution",
                    "1024",
                ])
                .output()
                .unwrap()
        };
        let r = records(&manifest);
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let bundle: Value = serde_json::from_slice(&r.stdout).unwrap();
        assert_eq!(records(&manifest).stdout, r.stdout);
        let wrong = records(&"0".repeat(64));
        assert_eq!(wrong.status.code(), Some(2));
        assert!(wrong.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&wrong.stderr).contains("metadata digest mismatch"),
            "{}",
            String::from_utf8_lossy(&wrong.stderr)
        );
        let mut entries = vec![];
        for row in bundle["samples"].as_array().unwrap() {
            assert_eq!(row["caption"], caption);
            assert_eq!(row["dataset_caption"], true);
            assert!(row["cohort_id"].as_i64().unwrap() > 0);
            assert_eq!(row["regions"][0]["kind"], "ocr");
            assert_eq!(row["regions"][0]["text"], "空の店");
            assert_eq!(row["regions"][1]["text"], "A rectangle near the middle.");
            assert_eq!(row["bucket"]["output"], json!([800, 800]));
            let path = output.join(row["image"].as_str().unwrap());
            assert_eq!(
                fs::read_to_string(path.with_extension("txt"))
                    .unwrap()
                    .trim(),
                "water, sky"
            );
            entries.push(json!({"id":row["id"],"image_sha256":row["image_sha256"],"caption_sha256":sha(caption),"source_language":source_language,"translation":translation}));
        }
        assert_eq!(entries.len(), 2);
        // Exercise both actual training languages on the same batch, not merely
        // a chance outcome from two draws. Never edit or reorder frozen inputs.
        let seed = (0u64..1000)
            .find(|seed| {
                let draws: Vec<bool> = entries
                    .iter()
                    .map(|r| {
                        let key = serde_json::to_vec(&json!([
                            "bdm-language-v1",
                            seed,
                            0,
                            r["id"],
                            r["image_sha256"]
                        ]))
                        .unwrap();
                        Sha256::digest(key)[0] < 128
                    })
                    .collect();
                draws[0] != draws[1]
            })
            .unwrap()
            .to_string();
        let langs = root.join(format!("{name}-lang.json"));
        fs::write(&langs,serde_json::to_vec(&json!({"schema":"bdm-language-supplement-v1","dataset":bundle["dataset"],"manifest_sha256":manifest,"members":entries})).unwrap()).unwrap();
        if let Some(python) = std::env::var_os("BDM_CPU_TRAINER_PYTHON") {
            let script =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/bdm_train_cpu.py");
            let run = || {
                Command::new(&python)
                    .arg(&script)
                    .arg("--bdm")
                    .arg(cli)
                    .arg("--package")
                    .arg(&output)
                    .arg("--manifest-sha256")
                    .arg(&manifest)
                    .arg("--languages")
                    .arg(&langs)
                    .args(["--seed", &seed, "--zh-bps", "5000", "--resolution", "1024"])
                    .output()
                    .unwrap()
            };
            let r = run();
            assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
            let log_path = root.join(format!("{name}-training.json"));
            fs::write(&log_path, &r.stdout).unwrap();
            let log: Value = serde_json::from_slice(&fs::read(&log_path).unwrap()).unwrap();
            assert_ne!(log["before_sha256"], log["after_sha256"]);
            assert!(log["steps"][0]["loss"].as_f64().unwrap().is_finite());
            let samples = log["steps"][0]["samples"].as_array().unwrap();
            assert_eq!(samples.len(), 2);
            assert_ne!(samples[0]["language"], samples[1]["language"]);
            for sample in samples {
                let text = if sample["language"] == source_language {
                    caption
                } else {
                    translation
                };
                assert_eq!(sample["caption_sha256"], sha(text));
                assert_eq!(sample["regions"][0]["text_sha256"], sha("空の店"));
                assert_eq!(
                    sample["regions"][1]["text_sha256"],
                    sha("A rectangle near the middle.")
                );
            }
            let replay = run();
            assert!(
                replay.status.success(),
                "{}",
                String::from_utf8_lossy(&replay.stderr)
            );
            assert_eq!(r.stdout, replay.stdout);
            println!("{name} {}", log);
        }
    }
    if let Some(python) = std::env::var_os("BDM_CPU_TRAINER_PYTHON") {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/bdm_train_cpu.py");
        let pair = || {
            let mut cmd = Command::new(&python);
            cmd.arg(&script)
                .arg("--bdm")
                .arg(env!("CARGO_BIN_EXE_bdm"))
                .arg("--package")
                .arg(&freezes[0].0)
                .arg("--manifest-sha256")
                .arg(&freezes[0].1)
                .arg("--counterpart-package")
                .arg(&freezes[1].0)
                .arg("--counterpart-manifest-sha256")
                .arg(&freezes[1].1)
                .args([
                    "--source-language",
                    "zh",
                    "--seed",
                    "42",
                    "--resolution",
                    "1024",
                    "--zh-bps",
                    "5000",
                    "--batch-size",
                    "1",
                ]);
            cmd
        };
        let json = |mut cmd: Command| -> Value {
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            serde_json::from_slice(&out.stdout).unwrap()
        };
        let mut full = pair();
        full.args(["--epochs", "2", "--steps", "4", "--workers", "0"]);
        let full = json(full);
        assert_eq!(full["counterpart_manifest_sha256"], freezes[1].1);
        assert_eq!(full["steps"].as_array().unwrap().len(), 4);
        assert_eq!(full["steps"][0]["samples"][0]["epoch"], 0);
        assert_eq!(full["steps"][2]["samples"][0]["epoch"], 1);
        for step in full["steps"].as_array().unwrap() {
            let sample = &step["samples"][0];
            assert_eq!(sample["regions"][0]["text_sha256"], sha("空の店"));
            assert_eq!(
                sample["caption_sha256"],
                if sample["language"] == "zh" {
                    sha("集合甲：一幅画。")
                } else {
                    sha("Set B: clouds in the sky.")
                }
            );
        }
        let mut resume = pair();
        resume.args([
            "--batch-offset",
            "1",
            "--epochs",
            "2",
            "--steps",
            "3",
            "--workers",
            "2",
            "--resume-plan-sha256",
            full["sampler_plan_sha256"].as_str().unwrap(),
        ]);
        let resumed = json(resume);
        for i in 0..3 {
            assert_eq!(
                resumed["steps"][i]["samples"],
                full["steps"][i + 1]["samples"]
            );
        }
        assert_eq!(resumed["next_cursor"], full["next_cursor"]);
        let rejected = pair()
            .args(["--format", "anima-sd-scripts"])
            .output()
            .unwrap();
        assert!(!rejected.status.success() && rejected.stdout.is_empty());
        let mut anima = pair();
        anima.args(["--format", "anima-sd-scripts", "--allow-global-only"]);
        let output = json(anima);
        let rows = output.as_object().unwrap();
        assert_eq!(rows.len(), 2);
        for (path, row) in rows {
            assert!(Path::new(path).is_file());
            assert!(Path::new(path).starts_with(freezes[0].0.canonicalize().unwrap()));
            assert_eq!(row["image_size"], json!([803, 801]));
            assert!(["集合甲：一幅画。", "Set B: clouds in the sky."]
                .contains(&row["caption"].as_str().unwrap()));
        }
        // An independent native-loader check can be run with the optional
        // pinned checkout. It runs the upstream dataset loader, not the tokenizer or model.
        if let Some(pinned) = std::env::var_os("BDM_SD_SCRIPTS_FINETUNING_PY") {
            let meta = root.join("anima.json");
            fs::write(&meta, serde_json::to_vec(&output).unwrap()).unwrap();
            let mut probe = Command::new(&python);
            probe
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../scripts/check_pinned_anima_metadata.py"),
                )
                .arg(pinned)
                .arg(meta);
            if let Some(extra) = std::env::var_os("BDM_SD_SCRIPTS_PYTHONPATH") {
                probe.env("PYTHONPATH", extra);
            }
            let proof = probe.output().unwrap();
            assert!(
                proof.status.success(),
                "{}",
                String::from_utf8_lossy(&proof.stderr)
            );
            print!("{}", String::from_utf8_lossy(&proof.stdout));
        }
        println!("Actual paired catalog freezes: two epochs, deterministic suffix with 2 spawned workers, raw OCR retained and Anima metadata emitted.");
    }
    for (p, bytes) in unchanged {
        assert_eq!(fs::read(p).unwrap(), bytes);
    }
    assert_eq!(
        serde_json::to_value(repo.list_annotation_details().unwrap()).unwrap(),
        annotation_before
    );
}
