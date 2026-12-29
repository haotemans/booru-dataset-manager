use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use bdm_config::JsonOutputMode;
use bdm_ports::IngestRepository;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::mpsc,
};

fn profile() -> AiProfile {
    AiProfile {
        source_tag_categories: None,
        id: "synthetic-test".into(),
        endpoint: "http://127.0.0.1:1/v1".into(),
        model: "synthetic-model".into(),
        group: String::new(),
        credentials: None,
        settings: Default::default(),
        max_concurrency: 1,
        upload_approval: None,
        artist_tag_format: "legacy".into(),
        character_tag_format: "plain".into(),
    }
}

#[test]
fn source_category_lookup_validates_new_visual_tags_without_sending_its_key_to_ai() {
    struct Categories(std::sync::Arc<std::sync::atomic::AtomicUsize>, &'static str);
    impl bdm_ports::TagCategoryProvider for Categories {
        fn lookup_categories(
            &self,
            names: &[String],
        ) -> Result<BTreeMap<String, u8>, bdm_ports::CatalogError> {
            assert_eq!(self.1, "synthetic-source-only-key");
            self.0.fetch_add(1, Ordering::Relaxed);
            assert!(names.contains(&"new_visual_tag".into()));
            Ok(BTreeMap::from([
                ("new_visual_tag".into(), 0),
                ("new_artist_name".into(), 1),
            ]))
        }
    }
    let mut f = crate::workflow_tests::fixture();
    let cancel = AtomicBool::new(false);
    f.post.provider = bdm_domain::sources::SourceProvider::Gelbooru;
    f.post.file_url = Some("https://img3.gelbooru.com/images/ab/cd/fixture.png".into());
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &cancel,
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    let (endpoint, worker) = server(vec![(
        200,
        response(json!([{"id":media.id,"tags":["new_visual_tag","new_artist_name"]}])),
    )]);
    let mut profile = profile();
    profile.endpoint = endpoint;
    profile.settings.send_images = true;
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    profile.source_tag_categories = Some(Box::new(Categories(
        calls.clone(),
        "synthetic-source-only-key",
    )));
    profile.upload_approval = Some(UploadApproval {
        profile_id: profile.id.clone(),
        endpoint: profile.endpoint.clone(),
        model: profile.model.clone(),
        settings: profile.settings.clone(),
        ids: BTreeSet::from([media.id]),
    });
    let mut job = f.repo.new_workflow("optimize", vec![media.id]).unwrap();
    job.mode = "tags".into();
    run(&mut f.repo, &mut job, &profile, &cancel, |_| {}).unwrap();
    assert!(calls.load(Ordering::Relaxed) > 0);
    let requests = worker.join().unwrap();
    assert!(!requests[0]
        .to_string()
        .contains("synthetic-source-only-key"));
    assert_eq!(job.state, "completed");
    let artifact = f
        .repo
        .list_artifacts()
        .unwrap()
        .into_iter()
        .find(|a| a.kind == "tags")
        .unwrap();
    assert!(artifact.content.contains("new visual tag"));
    assert!(!artifact.content.contains('_'));
    assert!(!artifact.content.contains("new artist name"));
}

struct MockServer {
    driver: mpsc::Sender<()>,
    worker: std::thread::JoinHandle<Vec<Value>>,
}

impl MockServer {
    fn join(self) -> std::thread::Result<Vec<Value>> {
        // The workflow ran synchronously. No new request can be made after
        // the driver is done; missing requests still fail the test.
        drop(self.driver);
        self.worker.join()
    }
}

fn server(responses: Vec<(u16, Value)>) -> (String, MockServer) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let (driver, driver_finished) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let expected = responses.len();
        let mut requests = Vec::new();
        for (status, response) in responses {
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        // Preparing a batch (and preparing it again for recovery)
                        // is not HTTP time. Reqwest bounds the actual request and
                        // the accepted socket still has its read timeout below.
                        assert!(
                            matches!(driver_finished.try_recv(), Err(mpsc::TryRecvError::Empty)),
                            "workflow stopped after {} of {expected} expected requests",
                            requests.len()
                        );
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 8192];
            loop {
                let n = stream.read(&mut buffer).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buffer[..n]);
                if let Some(offset) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let header = String::from_utf8_lossy(&bytes[..offset]);
                    assert!(header.starts_with("POST /v1/chat/completions HTTP/1.1"));
                    let length: usize = header
                        .lines()
                        .find_map(|line| {
                            line.split_once(':')
                                .filter(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                                .map(|(_, value)| value.trim().parse().unwrap())
                        })
                        .unwrap();
                    if bytes.len() >= offset + 4 + length {
                        requests.push(
                            serde_json::from_slice(&bytes[offset + 4..offset + 4 + length])
                                .unwrap(),
                        );
                        let response = response.to_string();
                        write!(stream, "HTTP/1.1 {status} Result\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
                        break;
                    }
                }
            }
        }
        requests
    });
    (endpoint, MockServer { driver, worker })
}

#[test]
fn mock_server_rejects_a_missing_request_when_the_driver_finishes() {
    let (endpoint, worker) = server(vec![(200, json!({})), (200, json!({}))]);
    let response = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
        .post(endpoint)
        .body("{}")
        .send()
        .unwrap();
    assert_eq!(response.text().unwrap(), "{}");
    let failure = worker.join().expect_err("one request is missing");
    assert_eq!(
        failure.downcast_ref::<String>().map(String::as_str),
        Some("workflow stopped after 1 of 2 expected requests")
    );
}

fn response(rows: Value) -> Value {
    json!({"choices":[{"message":{"content":json!({"schema":"bdm-text-v1","items":rows}).to_string()},"finish_reason":"stop"}]})
}

#[test]
fn gateway_response_formats_preserve_ids_and_explain_incomplete_success() {
    let items = [json!({"id":7})];
    let payload = json!({"schema":"bdm-text-v1","items":[{"id":7,"caption":"A tree on a hill."}]})
        .to_string();
    for content in [
        json!(payload),
        json!(format!("```json\n{payload}\n```")),
        json!([{"type":"text","text":payload}]),
    ] {
        let response = json!({"choices":[{"finish_reason":"stop","message":{"content":content}}]});
        assert!(decode_response(&response, &items, "caption")
            .unwrap()
            .items
            .contains_key(&7));
    }
    for (response, reason) in [
        (
            json!({"choices":[{"finish_reason":"length","message":{"content":"{"}}]}),
            "length",
        ),
        (json!({"choices":[{"message":{"content":""}}]}), "空文本"),
        (
            json!({"choices":[{"message":{"content":"not json"}}]}),
            "JSON",
        ),
        (
            json!({"choices":[{"message":{"content":{"schema":"bdm-text-v1","items":[{"id":8,"caption":"wrong ID"}]}}}]}),
            "ID",
        ),
    ] {
        let error = match decode_response(&response, &items, "caption") {
            Ok(_) => panic!("invalid response accepted"),
            Err(error) => error,
        };
        assert!(error.message().contains(reason));
        assert!(!error.message().contains("not json"));
    }
}

#[test]
fn gateway_diagnostics_identify_invalid_fields_without_echoing_remote_text() {
    let input = [json!({"id":7})];
    for (value, expected) in [
        (json!({"items":[]}), "schema"),
        (
            json!({"schema":"bdm-text-v1","items":[{"id":"7","caption":"private"}]}),
            "不是整数",
        ),
        (
            json!({"schema":"bdm-text-v1","items":[{"id":8,"caption":"private"}]}),
            "不在本批",
        ),
        (
            json!({"schema":"bdm-text-v1","items":[{"id":7,"description":"private"}]}),
            "额外字段",
        ),
        (
            json!({"schema":"bdm-text-v1","items":[{"id":7,"caption":42}]}),
            "不是字符串",
        ),
    ] {
        let message = invalid_result_reason(&value.to_string(), &input, "caption");
        assert!(message.contains(expected));
        assert!(!message.contains("private"));
    }
}

#[test]
fn http_endpoints_support_remote_hosts_and_preserve_url_validation() {
    for endpoint in [
        "http://example.com/v1",
        "http://192.168.1.10:8080/v1",
        "https://example.com/v1",
    ] {
        assert_eq!(
            request_url(endpoint).unwrap().as_str(),
            format!("{endpoint}/chat/completions")
        );
    }
    assert_eq!(
        request_url("http://example.com/v1/chat/completions/")
            .unwrap()
            .as_str(),
        "http://example.com/v1/chat/completions/"
    );
    for endpoint in [
        "ftp://example.com/v1",
        "http://user:secret@example.com/v1",
        "http://example.com/v1?key=secret",
        "http://example.com/v1#fragment",
        "http://",
    ] {
        assert!(matches!(request_url(endpoint), Err(AiError::Configuration)));
    }
}

#[test]
fn response_accepts_matching_operation_echo_without_relaxing_schema() {
    let expected = [1025, 1027].into_iter().collect();
    let mut envelope = json!({"operation":"caption","schema":"bdm-text-v1","items":[
        {"id":1025,"caption":"A red square on white."},
        {"id":1027,"caption":"A blue circle on white."}
    ]});
    let parsed = protocol::parse(&envelope.to_string(), &expected, "caption").unwrap();
    assert_eq!(parsed.items.len(), 2);
    envelope["operation"] = json!("tags");
    assert!(matches!(
        protocol::parse(&envelope.to_string(), &expected, "caption"),
        Err(AiError::Content)
    ));
    envelope["operation"] = json!("caption");
    envelope["unexpected"] = json!(true);
    assert!(matches!(
        protocol::parse(&envelope.to_string(), &expected, "caption"),
        Err(AiError::Content)
    ));
    envelope.as_object_mut().unwrap().remove("unexpected");
    envelope["schema"] = json!("wrong");
    assert!(matches!(
        protocol::parse(&envelope.to_string(), &expected, "caption"),
        Err(AiError::Content)
    ));
}

#[test]
fn image_compression_preserves_ratio_small_images_alpha_and_original_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    for (width, height, expected) in [
        (2048, 512, (1024, 256)),
        (512, 2048, (256, 1024)),
        (80, 40, (80, 40)),
        (1, 2000, (1, 1024)),
    ] {
        let path = directory.path().join(format!("{width}x{height}.png"));
        image::RgbaImage::from_pixel(width, height, image::Rgba([255, 0, 0, 0]))
            .save(&path)
            .unwrap();
        let original = std::fs::read(&path).unwrap();
        let prepared = images::prepare(1, &path, &AiRequestSettings::default(), &cancel).unwrap();
        let bytes = STANDARD
            .decode(
                prepared
                    .data_url
                    .strip_prefix("data:image/jpeg;base64,")
                    .unwrap(),
            )
            .unwrap();
        assert!(bytes.len() < 1024 * 1024);
        let decoded = image::load_from_memory(&bytes).unwrap().to_rgb8();
        assert_eq!((decoded.width(), decoded.height()), expected);
        assert!(decoded.get_pixel(0, 0).0.iter().all(|c| *c >= 250));
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
    let invalid = directory.path().join("bad.png");
    std::fs::write(&invalid, b"invalid image").unwrap();
    assert!(matches!(
        images::prepare(1, &invalid, &AiRequestSettings::default(), &cancel),
        Err(AiError::Image)
    ));
    assert!(matches!(
        images::prepare(
            1,
            &invalid,
            &AiRequestSettings::default(),
            &AtomicBool::new(true)
        ),
        Err(AiError::Cancelled)
    ));
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 5);
}

#[test]
fn image_compression_adapts_quality_and_size_for_large_payloads() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("high-entropy.png");
    let image = image::RgbImage::from_fn(1024, 1024, |x, y| {
        image::Rgb([
            (x.wrapping_mul(37).wrapping_add(y * 13) as u8),
            (x.wrapping_mul(17).wrapping_add(y * 53) as u8),
            (x.wrapping_mul(91).wrapping_add(y * 7) as u8),
        ])
    });
    image.save(&path).unwrap();
    let settings = AiRequestSettings {
        jpeg_quality: 95,
        ..Default::default()
    };
    let prepared = images::prepare(1, &path, &settings, &AtomicBool::new(false)).unwrap();
    let bytes = STANDARD
        .decode(
            prepared
                .data_url
                .strip_prefix("data:image/jpeg;base64,")
                .unwrap(),
        )
        .unwrap();
    assert!(bytes.len() <= 1024 * 1024);
    let decoded = image::load_from_memory(&bytes).unwrap();
    assert!(decoded.width() <= 1024 && decoded.height() <= 1024);
    assert!((decoded.width() as f32 / decoded.height() as f32 - 1.0).abs() < 0.01);
}

#[test]
fn strict_json_parser_preserves_valid_ids_and_rejects_invalid_results() {
    let expected = BTreeSet::from([1, 2, 3, 4]);
    assert!(matches!(
        protocol::parse("{}", &expected, "unknown"),
        Err(AiError::Configuration)
    ));
    let parsed = protocol::parse(
        &json!({"schema":"bdm-text-v1","items":[
            {"id":4,"caption":"Valid fourth result."},
            {"id":1,"caption":"First duplicate"},{"id":1,"caption":"Second duplicate"},
            {"id":2,"caption":3},{"id":99,"caption":"Unknown ID"},
            {"id":3,"caption":" ","extra":true}
        ]})
        .to_string(),
        &expected,
        "caption",
    )
    .unwrap();
    assert_eq!(parsed.items.keys().copied().collect::<Vec<_>>(), vec![4]);
    for content in [
        "```json\n{}\n```".into(),
        "{} trailing text".into(),
        json!({"schema":"wrong","items":[]}).to_string(),
        json!({"schema":"bdm-text-v1","items":{},"extra":true}).to_string(),
        "x".repeat(protocol::MAX_RESPONSE_BYTES + 1),
    ] {
        assert!(matches!(
            protocol::parse(&content, &expected, "caption"),
            Err(AiError::Content)
        ));
    }
    let parsed = protocol::parse(
        &json!({"schema":"bdm-text-v1","items":[
            {"id":1,"tags":["scenery"]},{"id":2,"tags":["bad\u{0000}tag"]},
            {"id":3,"tags":[42]},{"id":4,"tags":["a".repeat(257)]}
        ]})
        .to_string(),
        &expected,
        "tags",
    )
    .unwrap();
    assert_eq!(parsed.items.len(), 1);
}

#[test]
fn output_modes_are_explicit_and_multimodal_items_keep_ids() {
    let mut profile = profile();
    let input = vec![json!({"id":42,"tags":["scenery"]})];
    for mode in [
        JsonOutputMode::PromptOnly,
        JsonOutputMode::JsonObject,
        JsonOutputMode::JsonSchema,
    ] {
        profile.settings.json_output = mode;
        let body = protocol::body(&profile, &input, &[], "tags").unwrap();
        if mode == JsonOutputMode::PromptOnly {
            assert!(body.get("response_format").is_none());
        }
        if mode == JsonOutputMode::JsonSchema {
            assert_eq!(
                body["response_format"]["json_schema"]["schema"]["properties"]["items"]["maxItems"],
                1
            );
            assert_eq!(body["response_format"]["json_schema"]["strict"], true);
        }
        assert!(body["messages"][1]["content"].is_string());
    }
    let images = vec![images::PreparedImage {
        id: 42,
        width: 80,
        height: 40,
        data_url: "data:image/jpeg;base64,c3ludGhldGlj".into(),
    }];
    let paired = vec![json!({"id":42,"tags":["scenery"],"paired_txt":"A scenic view."})];
    let body = protocol::body(&profile, &paired, &images, "caption").unwrap();
    let content = body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(content[1]["text"].as_str().unwrap()).unwrap()
            ["image_item_id"],
        42
    );
    let tag_body = protocol::body(&profile, &paired, &images, "tags").unwrap();
    assert!(tag_body["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains(&profile.settings.tag_system_prompt));
    assert!(body["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains(&profile.settings.caption_system_prompt));
    assert!(protocol::body(&profile, &input, &images, "tags").is_err());
    assert!(protocol::body(
        &profile,
        &[paired[0].clone(), paired[0].clone()],
        &images,
        "caption"
    )
    .is_err());
}

#[test]
fn eight_images_are_correlated_with_eight_danbooru_metadata_items_in_one_json() {
    let mut profile = profile();
    profile.settings.batch_size = 8;
    profile.settings.json_output = JsonOutputMode::JsonSchema;
    let input = (1..=8i64)
        .map(|id| json!({"id":id,"tags":["1girl"],"paired_txt":format!("1girl, pose_{id}")}))
        .collect::<Vec<_>>();
    let images = (1..=8i64)
        .map(|id| images::PreparedImage {
            id,
            width: 128,
            height: 256,
            data_url: format!("data:image/jpeg;base64,{id}"),
        })
        .collect::<Vec<_>>();
    let body = protocol::body(&profile, &input, &images, "tags").unwrap();
    assert_eq!(
        body["response_format"]["json_schema"]["schema"]["properties"]["items"]["minItems"],
        8
    );
    let pieces = body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(pieces.len(), 17);
    let payload: Value = serde_json::from_str(pieces[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["items"].as_array().unwrap().len(), 8);
    for index in 0..8 {
        let id = (index + 1) as i64;
        let marker: Value =
            serde_json::from_str(pieces[1 + index * 2]["text"].as_str().unwrap()).unwrap();
        assert_eq!(marker["image_item_id"], id);
        assert_eq!(payload["items"][index]["id"], id);
        assert!(pieces[2 + index * 2]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/jpeg;base64,"));
    }
    let mut wrong_images = images;
    wrong_images[7].id = 9;
    assert!(protocol::body(&profile, &input, &wrong_images, "tags").is_err());
}

#[test]
fn caption_upload_requires_scope_approval_and_sends_compressed_json_to_local_service() {
    let mut f = crate::workflow_tests::fixture();
    let cancel = AtomicBool::new(false);
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &cancel,
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    let original = std::fs::read(&media.path).unwrap();
    let mut profile = profile();
    profile.settings.send_images = true;
    profile.settings.image_max_edge = 512;
    let mut job = f.repo.new_workflow("optimize", vec![media.id]).unwrap();
    job.mode = "caption".into();
    run(&mut f.repo, &mut job, &profile, &cancel, |_| {}).unwrap();
    assert_eq!(job.state, "awaiting_approval");
    assert!(job.accepted.is_empty());
    let (endpoint, server) = server(vec![(
        200,
        response(json!([{"id":media.id,"caption":"A landscape."}])),
    )]);
    profile.endpoint = endpoint;
    profile.upload_approval = Some(UploadApproval {
        profile_id: profile.id.clone(),
        endpoint: profile.endpoint.clone(),
        model: profile.model.clone(),
        settings: profile.settings.clone(),
        ids: BTreeSet::from([media.id]),
    });
    run(&mut f.repo, &mut job, &profile, &cancel, |_| {}).unwrap();
    let requests = server.join().unwrap();
    let content = requests[0]["messages"][1]["content"].as_array().unwrap();
    let input: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(input["items"][0]["id"], media.id);
    let bytes = STANDARD
        .decode(
            content[2]["image_url"]["url"]
                .as_str()
                .unwrap()
                .strip_prefix("data:image/jpeg;base64,")
                .unwrap(),
        )
        .unwrap();
    let decoded = image::load_from_memory(&bytes).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (512, 512));
    assert_eq!(job.state, "completed");
    assert_eq!(std::fs::read(&media.path).unwrap(), original);
    let artifact = f
        .repo
        .list_artifacts()
        .unwrap()
        .into_iter()
        .find(|a| a.kind == "caption")
        .unwrap();
    assert_eq!(artifact.state, "complete");
    assert!(artifact.content.starts_with("@artist artist, character, "));
}

#[test]
fn identical_second_caption_job_reuses_sqlite_artifact_without_another_http_request() {
    let mut f = crate::workflow_tests::fixture();
    let cancel = AtomicBool::new(false);
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &cancel,
            &f.provider,
        )
        .unwrap();
    let id = f.repo.list_media().unwrap().remove(0).id;
    let (endpoint, server) = server(vec![(
        200,
        response(json!([{"id":id,"caption":"A landscape."}])),
    )]);
    let mut profile = profile();
    profile.endpoint = endpoint;
    profile.settings.send_images = true;
    profile.settings.use_cache = true;
    profile.upload_approval = Some(UploadApproval {
        profile_id: profile.id.clone(),
        endpoint: profile.endpoint.clone(),
        model: profile.model.clone(),
        settings: profile.settings.clone(),
        ids: BTreeSet::from([id]),
    });
    let mut first = f.repo.new_workflow("optimize", vec![id]).unwrap();
    first.mode = "caption".into();
    run(&mut f.repo, &mut first, &profile, &cancel, |_| {}).unwrap();
    assert_eq!(server.join().unwrap().len(), 1);
    assert_eq!(first.state, "completed");
    let mut second = f.repo.new_workflow("optimize", vec![id]).unwrap();
    second.mode = "caption".into();
    // The mock HTTP server is gone. Reaching the network would fail this test.
    run(&mut f.repo, &mut second, &profile, &cancel, |_| {}).unwrap();
    assert_eq!(second.state, "completed");
    assert!(second.accepted.contains(&id));
    let artifact = f
        .repo
        .list_artifacts()
        .unwrap()
        .into_iter()
        .find(|a| a.kind == "caption")
        .unwrap();
    assert_eq!(artifact.state, "complete");
    assert!(artifact.provenance.contains(":cache="));
}

#[test]
fn client_configuration_errors_pause_without_failing_items() {
    let mut f = crate::workflow_tests::fixture();
    let cancel = AtomicBool::new(false);
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &cancel,
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    let (endpoint, server) = server(vec![(400, json!({"error":{"code":"model_not_found"}}))]);
    let mut profile = profile();
    profile.endpoint = endpoint;
    profile.settings.send_images = true;
    profile.upload_approval = Some(UploadApproval {
        profile_id: profile.id.clone(),
        endpoint: profile.endpoint.clone(),
        model: profile.model.clone(),
        settings: profile.settings.clone(),
        ids: BTreeSet::from([media.id]),
    });
    let mut job = f.repo.new_workflow("optimize", vec![media.id]).unwrap();
    job.mode = "tags".into();
    run(&mut f.repo, &mut job, &profile, &cancel, |_| {}).unwrap();
    assert_eq!(server.join().unwrap().len(), 1);
    assert_eq!(job.state, "paused");
    assert_eq!(job.cursor, 0);
    assert!(job.deferred.is_empty());
    assert!(job.error.as_ref().unwrap().contains("API"));
    assert!(job.analysis_errors.contains_key(&media.id));
}

#[test]
fn content_filter_is_persisted_as_failure_and_successful_resume_clears_it() {
    let mut f = crate::workflow_tests::fixture();
    let cancel = AtomicBool::new(false);
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &cancel,
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    let caption_before = std::fs::read(media.path.with_extension("txt")).ok();
    let blocked = json!({"choices":[{"finish_reason":"content_filter","message":{"content":""}}]});
    let (endpoint, worker) = server(vec![(200, blocked.clone()), (200, blocked)]);
    let mut profile = profile();
    profile.endpoint = endpoint;
    profile.settings.batch_size = 1;
    profile.settings.send_images = true;
    profile.upload_approval = Some(UploadApproval {
        profile_id: profile.id.clone(),
        endpoint: profile.endpoint.clone(),
        model: profile.model.clone(),
        settings: profile.settings.clone(),
        ids: BTreeSet::from([media.id]),
    });
    let mut job = f.repo.new_workflow("optimize", vec![media.id]).unwrap();
    job.mode = "caption".into();
    run(&mut f.repo, &mut job, &profile, &cancel, |_| {}).unwrap();
    let blocked_requests = worker.join().unwrap_or_else(|failure| {
        eprintln!(
            "blocked stage state={} errors={:?}",
            job.state, job.analysis_errors
        );
        std::panic::resume_unwind(failure)
    });
    assert_eq!(blocked_requests.len(), 2);
    assert_eq!(job.state, "deferred");
    assert!(job.accepted.is_empty());
    assert_eq!(job.deferred, vec![media.id]);
    assert!(job.error.as_ref().unwrap().contains("content_filter"));
    assert_eq!(job.analysis_errors[&media.id].len(), 2);
    assert_eq!(
        std::fs::read(media.path.with_extension("txt")).ok(),
        caption_before
    );
    assert!(!f
        .repo
        .list_artifacts()
        .unwrap()
        .iter()
        .any(|a| a.kind == "caption"));
    let persisted = f
        .repo
        .list_workflows()
        .unwrap()
        .into_iter()
        .find(|j| j.id == job.id)
        .unwrap();
    assert_eq!(persisted.analysis_errors, job.analysis_errors);
    let count: i64 = f
        .repo
        .connection
        .query_row(
            "SELECT count(*) FROM audit_log WHERE action='api_batch_failure'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 2);

    let (endpoint, worker) = server(vec![(
        200,
        response(json!([{"id":media.id,"caption":"A landscape."}])),
    )]);
    profile.endpoint = endpoint;
    profile.upload_approval = Some(UploadApproval {
        profile_id: profile.id.clone(),
        endpoint: profile.endpoint.clone(),
        model: profile.model.clone(),
        settings: profile.settings.clone(),
        ids: BTreeSet::from([media.id]),
    });
    run(&mut f.repo, &mut job, &profile, &cancel, |_| {}).unwrap();
    assert_eq!(worker.join().unwrap().len(), 1);
    assert_eq!(job.state, "completed");
    assert!(job.accepted.contains(&media.id));
    assert!(job.deferred.is_empty());
    assert!(job.analysis_errors.is_empty());
    assert!(job.error.is_none());
}

#[test]
fn explicit_api_refusal_does_not_log_remote_text() {
    let (endpoint, worker) = server(vec![(
        200,
        json!({"choices":[{"finish_reason":"stop","message":{"content":null,"refusal":"remote-sensitive-detail"}}]}),
    )]);
    let mut profile = profile();
    profile.endpoint = endpoint;
    let error = request(
        &Client::new(),
        &profile,
        &[json!({"id":1,"tags":[]})],
        &[],
        "caption",
        &AtomicBool::new(false),
    )
    .err()
    .unwrap();
    assert!(matches!(error, AiError::ContentFiltered));
    assert!(!error.message().contains("remote-sensitive-detail"));
    assert_eq!(worker.join().unwrap().len(), 1);
}

#[test]
fn vision_tagging_uses_danbooru_prior_and_auto_saves_result() {
    let mut f = crate::workflow_tests::fixture();
    for tag in ["local_glow", "old_local_alias", "private_only"] {
        f.repo.set_private_visual_tag(tag, true).unwrap();
    }
    let mut rules = f.repo.tag_rules().unwrap();
    rules
        .aliases
        .insert("old_local_alias".into(), "upstream_glow".into());
    f.repo.save_tag_rules(&rules).unwrap();
    // Upstream now labels two confirmed private concepts as ordinary public
    // tags; the third remains unknown to the public dictionary altogether.
    f.post
        .tag_string
        .push_str(" local_glow old_local_alias private_only");
    f.post
        .tag_string_general
        .push_str(" local_glow upstream_glow");
    let cancel = AtomicBool::new(false);
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &cancel,
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    let txt = media.path.with_extension("raw_tags.txt");
    assert!(std::fs::read_to_string(&txt).unwrap().contains("scenery"));
    let (endpoint, worker) = server(vec![(
        200,
        response(json!([{"id":media.id,"tags":["scenery"]}])),
    )]);
    let mut profile = profile();
    profile.endpoint = endpoint;
    profile.settings.send_images = true;
    profile.settings.batch_size = 8;
    profile.upload_approval = Some(UploadApproval {
        profile_id: profile.id.clone(),
        endpoint: profile.endpoint.clone(),
        model: profile.model.clone(),
        settings: profile.settings.clone(),
        ids: BTreeSet::from([media.id]),
    });
    let mut job = f.repo.new_workflow("optimize", vec![media.id]).unwrap();
    job.mode = "tags".into();
    run(&mut f.repo, &mut job, &profile, &cancel, |_| {}).unwrap();
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 1);
    let content = requests[0]["messages"][1]["content"].as_array().unwrap();
    assert_eq!(content.len(), 3);
    let input: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(input["items"][0]["id"], media.id);
    assert_eq!(input["items"][0]["tags"], json!(["scenery"]));
    assert_eq!(input["items"][0]["paired_txt"], "scenery");
    for token in [
        "local glow",
        "local_glow",
        "upstream glow",
        "upstream_glow",
        "old local alias",
        "old_local_alias",
        "private only",
        "private_only",
    ] {
        assert!(
            !content[0]["text"].as_str().unwrap().contains(token),
            "{token}"
        );
    }
    let artifact = f
        .repo
        .list_artifacts()
        .unwrap()
        .into_iter()
        .find(|a| a.kind == "tags")
        .unwrap();
    assert_eq!(artifact.state, "complete");
    assert!(artifact.content.contains("scenery"));
    assert!(std::fs::read_to_string(txt)
        .unwrap()
        .contains("special_term"));
    assert_eq!(job.state, "completed");
}

#[test]
fn v4_joint_inference_produces_both_caption_and_space_tags_with_bbox_in_one_call() {
    let mut f = crate::workflow_tests::fixture();
    let cancel = AtomicBool::new(false);
    f.repo
        .import(
            &f.post,
            &f.directory.path().join("library"),
            f.collection,
            800,
            &cancel,
            &f.provider,
        )
        .unwrap();
    let media = f.repo.list_media().unwrap().remove(0);
    let mut rules = f.repo.tag_rules().unwrap();
    rules.categories.extend([
        ("solo".into(), 0),
        ("1girl".into(), 0),
        ("long_hair".into(), 0),
        ("white_dress".into(), 0),
        ("scenery".into(), 0),
        ("rim_lighting".into(), 0),
        ("lineart".into(), 0),
        ("speech_bubble".into(), 0),
    ]);
    f.repo.save_tag_rules(&rules).unwrap();

    let joint_response = json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {
                "content": json!({
                    "schema": "bdm-v4-joint-v1",
                    "items": [{
                        "id": media.id,
                        "caption": "a girl with long hair wearing a white dress, standing in front of a scenic background, soft rim lighting from the left, clean lineart, a speech bubble in the top right reading \"Hello\"",
                        "optimized_tags": [
                            "solo",
                            "1girl",
                            "long_hair",
                            "white dress",
                            "scenery",
                            "rim_lighting",
                            "lineart",
                            "speech bubble"
                        ],
                        "training": {
                            "core_tags":["solo","long_hair"],
                            "short_caption":"A girl in a white dress stands in sunlight.",
                            "long_caption":"A girl in a white dress stands in the field, her long hair lit from the left.",
                            "short_complement":"She stands in sunlight.",
                            "long_complement":"She stands in a field looking toward the light.",
                            "style_tags":["lineart"],"style_caption":"Fine outlines taper into the light.",
                            "instances":[{"instance_id":"p1","bbox_1000_xyxy":[100,40,900,990],
                                "caption":"A girl in a white dress stands in the field.","tags":["white dress"]}]
                        },
                        "text_regions": [{
                            "text": "Hello",
                            "bbox_1000_xyxy": [700, 80, 920, 210],
                            "kind": "dialog",
                            "legibility": "readable"
                        }],
                        "special_elements": ["x_ray"],
                        "aesthetic_score":8.6,"composition_score":9,"detail_score":8.5,"completion_score":9.2,"is_sketch":false,"is_comic":false,"watermark":true,"reason":"主体突出，右下角有水印"
                    }]
                }).to_string()
            }
        }]
    });
    let (endpoint, worker) = server(vec![(200, joint_response)]);
    let mut profile = profile();
    profile.endpoint = endpoint;
    profile.artist_tag_format = "at".into();
    profile.character_tag_format = "plain".into();
    profile.settings.send_images = true;
    profile.upload_approval = Some(UploadApproval {
        profile_id: profile.id.clone(),
        endpoint: profile.endpoint.clone(),
        model: profile.model.clone(),
        settings: profile.settings.clone(),
        ids: BTreeSet::from([media.id]),
    });
    let mut job = f.repo.new_workflow("optimize", vec![media.id]).unwrap();
    job.mode = "joint".into();
    job.user_hint = "focus on speech bubble and lighting".into();
    run(&mut f.repo, &mut job, &profile, &cancel, |_| {}).unwrap();
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 1);
    let content = requests[0]["messages"][1]["content"].as_array().unwrap();
    let input: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(input["operation"], "joint");
    assert_eq!(input["schema"], "bdm-v4-joint-v1");
    assert_eq!(
        input["items"][0]["user_hint"],
        "focus on speech bubble and lighting"
    );
    assert_eq!(job.state, "completed");

    let artifacts = f.repo.list_artifacts().unwrap();
    let caption = artifacts.iter().find(|a| a.kind == "caption").unwrap();
    let tags = artifacts.iter().find(|a| a.kind == "tags").unwrap();
    assert_eq!(caption.state, "complete");
    assert_eq!(tags.state, "complete");
    assert!(caption
        .content
        .starts_with("@artist, character, a girl with long hair"));
    assert!(!caption.content.contains('\n'));
    assert_eq!(
        tags.content,
        "@artist, character, special term, solo, 1girl, long hair, white dress, scenery, rim lighting, lineart, speech bubble"
    );
    assert!(!tags.content.contains('_'));
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("txt")).unwrap(),
        caption.content
    );
    assert_eq!(
        std::fs::read_to_string(media.path.with_extension("tags.txt")).unwrap(),
        tags.content
    );
    let details = f.repo.list_annotation_details().unwrap();
    let media_details = &details[&media.id];
    let bundle = media_details.training.as_ref().unwrap();
    assert_eq!(bundle.core_tags, ["solo", "long hair"]);
    assert_eq!(bundle.style_tags, ["lineart"]);
    assert_eq!(bundle.instances[0].bbox_1000_xyxy, [100, 40, 900, 990]);
    assert!(bundle.short_caption.is_some() && bundle.long_caption.is_some());
    assert!(bundle.short_complement.is_some() && bundle.long_complement.is_some());
    assert!(requests[0]["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("short_complement"));
    let review = media_details.aesthetics.as_ref().unwrap();
    let (_, signature) = caption.provenance.split_once(":cache=").unwrap();
    let cached = results::cached(&f.repo, &media, "joint", signature)
        .unwrap()
        .unwrap();
    assert_eq!(cached.details.as_ref(), Some(media_details));
    assert_eq!(review.model, profile.model);
    assert_eq!(review.rating.aesthetic_score, 8.6);
    assert!(review.rating.watermark);
    assert!(requests[0]["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("aesthetic_score"));
    assert_eq!(media_details.schema_version, "2.0");
    assert_eq!(media_details.text_regions.len(), 1);
    assert_eq!(media_details.text_regions[0].text, "Hello");
    assert_eq!(
        media_details.text_regions[0].bbox_1000_xyxy,
        [700, 80, 920, 210]
    );
    assert_eq!(media_details.special_elements, vec!["x_ray"]);
    assert_eq!(
        media_details.user_hint.as_deref(),
        Some("focus on speech bubble and lighting")
    );
}
