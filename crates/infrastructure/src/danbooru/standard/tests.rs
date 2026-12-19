use super::*;
use crate::catalog::SqliteCatalog;
use serde_json::{json, Value};
pub(super) const NOW: i64 = 1_700_000_000;
fn tag(id: i64, name: &str, category: u8) -> Value {
    json!({"id":id,"name":name,"category":category,"post_count":105,"is_deprecated":false,"updated_at":"2023-11-14T22:13:20Z"})
}
fn edge(id: i64, from: &str, to: &str, status: &str) -> Value {
    json!({"id":id,"antecedent_name":from,"consequent_name":to,"status":status,"updated_at":"2023-11-14T22:13:20Z"})
}
pub(super) struct Mock {
    pub(super) data: [Vec<Value>; 3],
    pub(super) block: bool,
    pub(super) calls: Vec<(usize, i64, i64)>,
}
impl Default for Mock {
    fn default() -> Self {
        Self {
            data: [
                vec![tag(8, "artist", 1), tag(7, "variant", 4), tag(3, "base", 4)],
                vec![edge(10, "alias", "artist", "active")],
                vec![edge(2, "variant", "base", "active")],
            ],
            block: false,
            calls: vec![],
        }
    }
}
impl Feed for Mock {
    fn page(&mut self, s: usize, b: i64, t: i64) -> Result<(i64, Vec<u8>)> {
        self.calls.push((s, b, t));
        if self.block {
            return Err(CatalogError::AccessDenied.into());
        }
        let v = self.data[s]
            .iter()
            .filter(|r| r["id"].as_i64().unwrap() < b)
            .take(2)
            .collect::<Vec<_>>();
        Ok((NOW, serde_json::to_vec(&v).unwrap()))
    }
}
#[test]
fn stopping_during_pacing_never_requests_or_commits_a_second_page() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct PauseDuringWait<'a> {
        inner: Mock,
        stop: &'a AtomicBool,
    }
    impl Feed for PauseDuringWait<'_> {
        fn page(&mut self, stream: usize, before: i64, since: i64) -> Result<(i64, Vec<u8>)> {
            self.inner.page(stream, before, since)
        }
        fn pause(&self) {
            // Deterministically set the same signal as the GUI during pacing,
            // rather than depending on real sleep or network timing.
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    let t = tempfile::tempdir().unwrap();
    let mut d = Dictionary::open(t.path(), true).unwrap();
    let stop = AtomicBool::new(false);
    let mut feed = PauseDuringWait {
        inner: Mock::default(),
        stop: &stop,
    };
    let mut events = Vec::new();
    let stopped = d
        .sync_session_with_feed(8, false, &stop, &mut feed, |p| events.push(p))
        .unwrap();
    assert!(
        stop.load(Ordering::Relaxed),
        "the test exercised the pacing wait"
    );
    assert_eq!(feed.inner.calls, [(0, FIRST, 0)]);
    assert_eq!(events, [stopped]);
    assert_eq!(
        (stopped.stream, stopped.before_id, stopped.staged_rows),
        (0, 7, 2)
    );
    assert!(
        d.lookup("artist").is_err(),
        "a partial run is not published"
    );
    drop(d);
    let mut reopened = Dictionary::open(t.path(), true).unwrap();
    assert_eq!(reopened.progress().unwrap(), stopped);
    reopened.run(16, false, &mut feed.inner).unwrap();
    assert_eq!(feed.inner.calls[1], (0, 7, 0));
    assert_eq!(reopened.lookup("alias").unwrap().record.unwrap().tag_id, 8);
}
#[test]
fn interrupted_first_run_is_invisible_reopens_and_publishes_all_three() {
    let t = tempfile::tempdir().unwrap();
    let mut feed = Mock::default();
    let mut d = Dictionary::open(t.path(), true).unwrap();
    d.run(1, false, &mut feed).unwrap();
    assert!(d.lookup("artist").is_err());
    let p = d.progress().unwrap();
    assert_eq!((p.stream, p.before_id, p.staged_rows), (0, 7, 2));
    feed.block = true;
    assert!(d.run(3, false, &mut feed).is_err());
    assert_eq!(d.progress().unwrap(), p);
    drop(d);
    let mut d = Dictionary::open(t.path(), true).unwrap();
    feed.block = false;
    d.run(16, false, &mut feed).unwrap();
    assert_eq!(feed.calls[2], (0, 7, 0));
    assert_eq!(d.progress().unwrap().stream, 3);
    let a = d.lookup("alias").unwrap();
    assert_eq!(a.aliases, ["alias"]);
    assert_eq!(a.record.unwrap().tag_id, 8);
    assert_eq!(d.lookup("variant").unwrap().implies, ["base"]);
    assert!(d.lookup("unknown").unwrap().record.is_none());
}
#[test]
fn rename_inactive_edge_and_full_hard_deletion_preserve_two_gallery_overrides() {
    let t = tempfile::tempdir().unwrap();
    let mut d = Dictionary::open(t.path(), true).unwrap();
    let a_path = t.path().join("gallery-a");
    let mut a = SqliteCatalog::open(&a_path).unwrap();
    let mut b = SqliteCatalog::open(&t.path().join("gallery-b")).unwrap();
    let mut feed = Mock::default();
    d.run(16, false, &mut feed).unwrap();
    a.set_local_tag_display_name(8, None, "本图库甲").unwrap();
    b.set_local_tag_display_name(8, None, "本图库乙").unwrap();
    assert!(a.set_local_tag_display_name(8, None, "错误覆盖").is_err());
    feed.data = [
        vec![tag(8, "renamed_artist", 1)],
        vec![edge(10, "alias", "artist", "retired")],
        vec![edge(2, "variant", "base", "retired")],
    ];
    d.run(1, false, &mut feed).unwrap();
    assert_eq!(d.lookup("alias").unwrap().record.unwrap().tag_id, 8);
    feed.block = true;
    assert!(d.run(16, false, &mut feed).is_err());
    assert_eq!(d.current_name(8).unwrap().as_deref(), Some("artist"));
    feed.block = false;
    d.run(16, false, &mut feed).unwrap();
    assert!(feed.calls.iter().any(|t| t.2 == NOW - 300));
    assert_eq!(
        d.current_name(8).unwrap().as_deref(),
        Some("renamed_artist")
    );
    assert!(d.lookup("alias").unwrap().record.is_none());
    assert!(d.lookup("variant").unwrap().implies.is_empty());
    assert!(d.lookup("base").unwrap().record.is_some());
    d.run(16, true, &mut feed).unwrap();
    assert!(d.lookup("base").unwrap().record.is_none());
    assert_eq!(a.local_display_tag_ids("本图库甲").unwrap(), [8]);
    assert_eq!(
        b.local_tag_display_name(8).unwrap().as_deref(),
        Some("本图库乙")
    );
    drop(a);
    assert_eq!(
        SqliteCatalog::open(&a_path)
            .unwrap()
            .local_tag_display_name(8)
            .unwrap()
            .as_deref(),
        Some("本图库甲")
    );
}
#[test]
fn malformed_duplicate_and_drift_fail_closed() {
    let bad =
        |v: Vec<Value>, b: i64, t: i64| parse(&serde_json::to_vec(&v).unwrap(), 0, b, t).is_err();
    assert!(bad(vec![tag(10, "x", 0), tag(10, "x", 0)], FIRST, 0));
    assert!(bad(vec![tag(10, "x", 6)], FIRST, 0));
    assert!(bad(vec![tag(10, "x", 0)], 10, 0));
    assert!(bad(vec![tag(10, "x", 0)], FIRST, NOW + 1));
    assert!(parse(&vec![b' '; BYTE_CAP as usize + 1], 0, FIRST, 0).is_err());
    let t = tempfile::tempdir().unwrap();
    let mut d = Dictionary::open(t.path(), true).unwrap();
    let mut f = Mock::default();
    d.run(16, false, &mut f).unwrap();
    f.data[0] = vec![];
    let p = d.progress().unwrap();
    assert!(d.run(1, true, &mut f).is_err());
    assert_eq!(d.progress().unwrap(), p);
    f.data[0] = vec![tag(12, "base", 0)];
    d.run(1, false, &mut f).unwrap();
    assert!(d.run(16, false, &mut f).is_err());
    assert_eq!(d.lookup("base").unwrap().record.unwrap().tag_id, 3);
    d.abandon_staging().unwrap();
    assert!(d.current_name(12).unwrap().is_none());
}
#[test]
fn unrelated_gallery_at_managed_filename_is_rejected_unmodified() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join(FILE);
    let db = SqliteCatalog::open(&p).unwrap();
    drop(db);
    let old = std::fs::read(&p).unwrap();
    assert!(Dictionary::open(t.path(), true).is_err());
    assert_eq!(old, std::fs::read(p).unwrap());
}
#[test]
fn request_shape_never_contains_credentials_gallery_tags_or_private_names() {
    let src = Official(DanbooruProvider::new(None).unwrap());
    for (i, path) in PATHS.iter().enumerate() {
        let req = src.request(i, 42, NOW).unwrap().build().unwrap();
        assert_eq!(req.method(), reqwest::Method::GET);
        assert_eq!(
            req.url().origin().ascii_serialization(),
            "https://danbooru.donmai.us"
        );
        assert_eq!(req.url().path(), format!("/{path}"));
        let pairs = req
            .url()
            .query_pairs()
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(
            src.request(i, FIRST, 0)
                .unwrap()
                .build()
                .unwrap()
                .url()
                .query_pairs()
                .collect::<std::collections::BTreeMap<_, _>>()["page"],
            "1"
        );
        assert_eq!(pairs.len(), 4);
        assert_eq!(pairs["only"], FIELDS[i]);
        assert_eq!(pairs["page"], "b42");
        assert_eq!(pairs["limit"], "100");
        assert_eq!(pairs["search[updated_at]"], ">=2023-11-14T22:13:20+00:00");
        assert!(req.body().is_none());
        assert!(req.headers().get("Authorization").is_none());
    }
}
#[test]
fn stale_request_cannot_write_into_another_round_and_alias_cycles_do_not_resolve() {
    let t = tempfile::tempdir().unwrap();
    let mut d = Dictionary::open(t.path(), true).unwrap();
    struct Raced<'a> {
        other: Dictionary,
        src: &'a mut Mock,
    }
    impl Feed for Raced<'_> {
        fn page(&mut self, s: usize, b: i64, t: i64) -> Result<(i64, Vec<u8>)> {
            self.other.run(1, false, self.src)?;
            self.src.page(s, b, t)
        }
    }
    let mut src = Mock::default();
    let mut race = Raced {
        other: Dictionary::open(t.path(), true).unwrap(),
        src: &mut src,
    };
    assert!(d.run(1, false, &mut race).is_err());
    assert_eq!(d.progress().unwrap().staged_rows, 2);
    src.data[1] = vec![edge(9, "a", "b", "active"), edge(3, "b", "a", "active")];
    d.run(16, false, &mut src).unwrap();
    assert!(d.lookup("a").is_err());
}

#[test]
fn prefix_only_sees_published_entries_with_bounded_literal_results_and_alias_precedence() {
    let temp = tempfile::tempdir().unwrap();
    drop(Dictionary::open(temp.path(), true).unwrap());
    let sql = Connection::open(temp.path().join(FILE)).unwrap();
    let ts = "2023-11-14T22:13:20Z";
    for (id, name, deprecated) in [
        (1, "rain", false), // Existing tag row shadowed by the exact active alias.
        (2, "background", false),
        (3, "rain_blue", false),
        (4, "rain_ribbon", false),
        (5, "rain_yore", true),
        (6, "lit%_only", false),
        (7, "lita_only", false),
    ] {
        sql.execute(
            "INSERT INTO entries VALUES(0,0,?,?,NULL,0,15,NULL,?,?)",
            params![id, name, deprecated, ts],
        )
        .unwrap();
    }
    for (id, spelling, target, status) in [
        (10, "rain", "background", "active"),
        (11, "rain_alt", "indirect", "active"),
        (12, "indirect", "rain_ribbon", "active"),
        (13, "rain_loop1", "rain_loop2", "active"),
        (14, "rain_loop2", "rain_loop1", "active"),
        (15, "rain_missing", "deleted", "active"),
        (16, "rain_retired", "rain_ribbon", "retired"),
        (17, "rain_zold", "rain_yore", "active"),
    ] {
        sql.execute(
            "INSERT INTO entries VALUES(0,1,?,?,?,NULL,NULL,?,NULL,?)",
            params![id, spelling, target, status, ts],
        )
        .unwrap();
    }
    for i in 0..64 {
        sql.execute(
            "INSERT INTO entries VALUES(0,0,?,?,NULL,0,15,NULL,0,?)",
            params![100 + i, format!("cap_{i:02}"), ts],
        )
        .unwrap();
    }
    sql.execute(
        "INSERT INTO entries VALUES(1,0,1,'rain_in_staging',NULL,0,15,NULL,0,?)",
        [ts],
    )
    .unwrap();
    let reader = Dictionary::open(temp.path(), false).unwrap();
    assert_eq!(
        reader.suggestions("RAIN").unwrap(),
        PrefixSuggestions::Unpublished
    );
    sql.execute("UPDATE sync SET watermark=?", [NOW]).unwrap();
    let published = |query| match reader.suggestions(query).unwrap() {
        PrefixSuggestions::Published(matches) => matches,
        state => panic!("expected a published dictionary, got {state:?}"),
    };
    assert!(published("unknown").is_empty());
    let result = published(" RAIN ");
    let matches: Vec<_> = result
        .iter()
        .map(|r| (r.spelling.as_str(), r.canonical_name.as_str(), r.deprecated))
        .collect();
    assert_eq!(
        matches,
        [
            ("rain", "background", false),
            ("rain_blue", "rain_blue", false),
            ("rain_ribbon", "rain_ribbon", false),
            ("rain_alt", "rain_ribbon", false),
            ("rain_yore", "rain_yore", true),
            ("rain_zold", "rain_yore", true),
        ]
    );
    assert_eq!(
        reader
            .lookup("rain")
            .unwrap()
            .record
            .unwrap()
            .canonical_name,
        "background"
    );
    assert_eq!(published("lit%_")[0].spelling, "lit%_only");
    assert_eq!(published("lit%").len(), 1, "percent is literal");
    assert_eq!(
        reader.suggestions("r").unwrap(),
        PrefixSuggestions::InvalidInput
    );
    let capped = published("cap_");
    assert_eq!(capped.len(), 8);
    assert_eq!(capped.first().unwrap().spelling, "cap_00");
    assert_eq!(capped.last().unwrap().spelling, "cap_07");
    assert_eq!(published("cap_"), capped);
    sql.execute("UPDATE sync SET active=1", []).unwrap();
    let switched = published("rain");
    assert_eq!(switched.len(), 1);
    assert_eq!(switched[0].spelling, "rain_in_staging");
}
