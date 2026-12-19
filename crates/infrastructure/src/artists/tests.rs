use super::*;
use bdm_domain::catalog::{CollectionKind, SourceTag};
use bdm_ports::{CollectionRepository, IngestRepository};
use std::sync::{atomic::AtomicBool, Arc, Barrier};

fn create(repo: &mut SqliteCatalog, account: Account) -> i64 {
    repo.artist_edit(Edit::Create {
        display_name: "同名画师".into(),
        account,
    })
    .unwrap()["artist_id"]
        .as_i64()
        .unwrap()
}

fn get(repo: &mut SqliteCatalog, id: i64) -> Value {
    repo.artist(Query::Get { artist_id: id }).unwrap()
}
fn bind_to(repo: &mut SqliteCatalog, id: i64, revision: i64, account: Account) -> Result<Value> {
    repo.artist_edit(Edit::Bind {
        artist_id: id,
        expected_revision: revision,
        account,
    })
}
fn key(id: &str) -> Account {
    Account::PixivUid(id.into())
}

#[test]
fn first_write_is_atomic_and_never_rebuilds_an_unknown_extension() {
    let mut repo = SqliteCatalog::in_memory().unwrap();
    assert_eq!(
        repo.artist(Query::List { after_id: 0 }).unwrap()["items"],
        json!([])
    );
    assert!(!installed(&repo.connection).unwrap());
    for account in [
        key("0"),
        key("01"),
        key("+1"),
        key("-1"),
        key("name"),
        key("9223372036854775808"),
        Account::LocalId("../test".into()),
        Account::XUserId("@screen".into()),
    ] {
        assert!(repo
            .artist_edit(Edit::Create {
                display_name: "test".into(),
                account
            })
            .is_err());
        assert!(!installed(&repo.connection).unwrap());
    }
    repo.connection.execute_batch("CREATE TABLE bdm_artist_accounts (legacy TEXT); INSERT INTO bdm_artist_accounts VALUES('keep')").unwrap();
    assert!(repo
        .artist_edit(Edit::Create {
            display_name: "test".into(),
            account: key("1")
        })
        .is_err());
    assert_eq!(
        repo.connection
            .query_row("SELECT legacy FROM bdm_artist_accounts", [], |r| r
                .get::<_, String>(0))
            .unwrap(),
        "keep"
    );
    let mut future = SqliteCatalog::in_memory().unwrap();
    future
        .connection
        .pragma_update(None, "user_version", crate::catalog::SCHEMA_VERSION + 1)
        .unwrap();
    assert!(future
        .artist_edit(Edit::Create {
            display_name: "test".into(),
            account: key("1")
        })
        .is_err());
}

#[test]
fn same_name_same_numeric_key_different_providers_and_safe_transfer() {
    let mut repo = SqliteCatalog::in_memory().unwrap();
    let tag = Account::DanbooruTagId("42".into());
    let local = Account::LocalId("artist-42".into());
    let x = Account::XUserId(u64::MAX.to_string());
    let a = create(&mut repo, tag.clone());
    let b = create(&mut repo, key("42"));
    assert_ne!(a, b);
    assert!(bind_to(&mut repo, b, 1, tag.clone()).is_err());
    assert!(repo
        .artist_edit(Edit::Create {
            display_name: "other".into(),
            account: tag.clone()
        })
        .is_err());
    assert_eq!(
        repo.artist(Query::List { after_id: 0 }).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    bind_to(&mut repo, a, 1, local.clone()).unwrap();
    bind_to(&mut repo, a, 2, x.clone()).unwrap();
    let transfer = |to_revision, accounts| Edit::Transfer {
        artist_id: a,
        expected_revision: 3,
        to_artist_id: b,
        to_revision,
        accounts,
    };
    let old_a = get(&mut repo, a);
    let old_b = get(&mut repo, b);
    // Even if the first UPDATE ran, the second belongs to another artist.
    assert!(repo
        .artist_edit(transfer(1, vec![tag.clone(), key("42")]))
        .is_err());
    assert!(repo.artist_edit(transfer(2, vec![tag.clone()])).is_err());
    assert!(repo
        .artist_edit(transfer(1, vec![tag.clone(), tag.clone()]))
        .is_err());
    assert_eq!(get(&mut repo, a), old_a);
    assert_eq!(get(&mut repo, b), old_b);
    let out = repo
        .artist_edit(transfer(1, vec![tag.clone(), x.clone()]))
        .unwrap();
    assert_eq!(out["revision"], 4);
    assert_eq!(out["to_revision"], 2);
    for (account, id) in [(tag, b), (x, b), (local, a), (key("42"), b)] {
        assert_eq!(
            repo.artist(Query::Lookup { account }).unwrap()["artist_id"],
            id
        );
    }
    let rename = |expected_revision| Edit::Rename {
        artist_id: b,
        expected_revision,
        display_name: "新名字".into(),
    };
    repo.artist_edit(rename(2)).unwrap();
    assert!(repo.artist_edit(rename(2)).is_err());
    repo.artist_edit(Edit::SetAliases {
        artist_id: b,
        expected_revision: 3,
        aliases: vec!["同名画师".into()],
    })
    .unwrap();
    assert_eq!(get(&mut repo, b)["aliases"], json!(["同名画师"]));
    assert_eq!(get(&mut repo, b)["bindings"].as_array().unwrap().len(), 3);
    assert_eq!(get(&mut repo, a)["display_name"], "同名画师");
}

#[test]
fn only_explicit_stable_artist_collections_appear_and_unbinding_preserves_originals() {
    let mut f = crate::workflow_tests::fixture();
    let dir = f.directory.path().join("library");
    f.repo
        .import(
            &f.post,
            &dir,
            f.collection,
            800,
            &AtomicBool::new(false),
            &f.provider,
        )
        .unwrap();
    let discovered = f
        .repo
        .list()
        .unwrap()
        .into_iter()
        .find(|c| c.kind == CollectionKind::Artist)
        .unwrap();
    assert!(discovered.source.is_none());
    for collection_id in [f.collection, discovered.id] {
        assert!(f.repo.artist(Query::Collection { collection_id }).is_err());
    }
    let tag = Account::DanbooruTagId("17".into());
    let a = create(&mut f.repo, tag.clone());
    assert!(get(&mut f.repo, a)["bindings"][0]["collection_id"].is_null());
    let artist = f
        .repo
        .add(
            CollectionKind::Artist,
            &SourceTag {
                provider: SourceProvider::Danbooru,
                id: 17,
                name: discovered.name,
                category: 1,
                post_count: 1,
            },
        )
        .unwrap()
        .record
        .id;
    assert_eq!(
        f.repo
            .artist(Query::Collection {
                collection_id: artist
            })
            .unwrap()["account"],
        json!(tag)
    );
    let pixiv = f
        .repo
        .add(
            CollectionKind::Artist,
            &SourceTag {
                provider: SourceProvider::Pixiv,
                id: 17,
                name: "artist".into(),
                category: 1,
                post_count: 1,
            },
        )
        .unwrap()
        .record
        .id;
    assert!(f.repo.has_source(&f.post, pixiv).unwrap());
    let media = f.repo.list_media().unwrap();
    let bytes = std::fs::read(&media[0].path).unwrap();
    let raw = std::fs::read(media[0].path.with_extension("raw_tags.txt")).unwrap();
    let sets = f.repo.list().unwrap();
    let works = |expected_revision, account| Query::Works {
        artist_id: a,
        expected_revision,
        after_media_id: 0,
        account,
    };
    assert_eq!(
        f.repo.artist(works(1, None)).unwrap()["items"][0]["collection_ids"],
        json!([artist])
    );
    bind_to(&mut f.repo, a, 1, key("17")).unwrap();
    assert!(f.repo.artist(works(1, None)).is_err());
    assert_eq!(
        f.repo.artist(works(2, None)).unwrap()["items"],
        json!([{"media_id":media[0].id,"collection_ids":[artist,pixiv]}])
    );
    assert_eq!(
        f.repo.artist(works(2, Some(key("17")))).unwrap()["items"][0]["collection_ids"],
        json!([pixiv])
    );
    for (expected_revision, account) in [(2, tag), (3, key("17"))] {
        f.repo
            .artist_edit(Edit::Unbind {
                artist_id: a,
                expected_revision,
                account,
            })
            .unwrap();
    }
    assert_eq!(f.repo.artist(works(4, None)).unwrap()["items"], json!([]));
    assert!(f.repo.artist(works(4, Some(key("17")))).is_err());
    assert_eq!(f.repo.list().unwrap(), sets);
    assert_eq!(f.repo.list_media().unwrap(), media);
    assert_eq!(std::fs::read(&media[0].path).unwrap(), bytes);
    assert_eq!(
        std::fs::read(media[0].path.with_extension("raw_tags.txt")).unwrap(),
        raw
    );
}

#[test]
fn simultaneous_bind_cannot_steal_an_account_or_advance_the_loser() {
    let f = crate::workflow_tests::fixture();
    let path = f.directory.path().join("catalog.sqlite3");
    let mut repo = SqliteCatalog::connect_existing(&path, false).unwrap();
    let ids = [create(&mut repo, key("1")), create(&mut repo, key("2"))];
    let start = Arc::new(Barrier::new(2));
    let workers = ids.map(|id| {
        let mut r = SqliteCatalog::connect_existing(&path, false).unwrap();
        let start = start.clone();
        std::thread::spawn(move || {
            start.wait();
            bind_to(&mut r, id, 1, key("3")).is_ok()
        })
    });
    let results = workers.map(|w| w.join().unwrap());
    assert_ne!(results[0], results[1]);
    let owner = repo.artist(Query::Lookup { account: key("3") }).unwrap()["artist_id"]
        .as_i64()
        .unwrap();
    for (id, success) in ids.into_iter().zip(results) {
        assert_eq!(success, id == owner);
        assert_eq!(get(&mut repo, id)["revision"], if success { 2 } else { 1 });
    }
}

#[test]
fn profile_and_work_pages_are_ordered_and_bounded() {
    let mut repo = SqliteCatalog::in_memory().unwrap();
    for n in 1..=65 {
        create(&mut repo, key(&n.to_string()));
    }
    let page = repo.artist(Query::List { after_id: 0 }).unwrap();
    assert_eq!(page["next_after_id"], 64);
    assert_eq!(page["items"].as_array().unwrap().len(), 64);
    assert_eq!(
        repo.artist(Query::List { after_id: 64 }).unwrap()["items"][0]["artist_id"],
        65
    );
    let artist = repo
        .add(
            CollectionKind::Artist,
            &SourceTag {
                provider: SourceProvider::Pixiv,
                id: 1,
                name: "test".into(),
                category: 1,
                post_count: 65,
            },
        )
        .unwrap()
        .record
        .id;
    // Metadata-only fixture, no image read or write in the index query.
    for id in 1..=65 {
        repo.connection
            .execute(
                "INSERT INTO media(id,md5,metadata) VALUES(?1,?2,'{}')",
                params![id, format!("{id:032x}")],
            )
            .unwrap();
        repo.connection
            .execute("INSERT INTO collection_media VALUES(?1,?2)", [artist, id])
            .unwrap();
    }
    let page = |r: &mut SqliteCatalog, after_media_id| {
        r.artist(Query::Works {
            artist_id: 1,
            expected_revision: 1,
            after_media_id,
            account: None,
        })
        .unwrap()
    };
    assert_eq!(page(&mut repo, 0)["next_after_media_id"], 64);
    let next = page(&mut repo, 64);
    assert!(next["next_after_media_id"].is_null());
    assert_eq!(
        next["items"],
        json!([{"media_id":65,"collection_ids":[artist]}])
    );
}

#[test]
fn full_registry_rejects_more_bindings_and_oversized_metadata_without_drift() {
    let mut repo = SqliteCatalog::in_memory().unwrap();
    let id = create(&mut repo, key("1"));
    for current in 1..=63 {
        bind_to(&mut repo, id, current, key(&(current + 1).to_string())).unwrap();
    }
    let before = get(&mut repo, id);
    assert_eq!(before["bindings"].as_array().unwrap().len(), 64);
    assert!(bind_to(&mut repo, id, 64, key("65")).is_err());
    for aliases in [
        vec!["重复".to_owned(); 2],
        vec!["x".repeat(257)],
        vec!["\u{0}".to_string()],
        (0..17).map(|n| n.to_string()).collect(),
    ] {
        assert!(repo
            .artist_edit(Edit::SetAliases {
                artist_id: id,
                expected_revision: 64,
                aliases
            })
            .is_err());
    }
    assert_eq!(get(&mut repo, id), before);
    assert!(repo.artist(Query::Lookup { account: key("65") }).unwrap()["artist_id"].is_null());
}

#[test]
fn binding_lookup_is_one_indexed_statement_for_a_full_profile() {
    use std::cell::RefCell;
    thread_local! {
        static TRACE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }
    let mut repo = SqliteCatalog::in_memory().unwrap();
    let id = create(&mut repo, key("1"));
    for n in 2..=64 {
        bind_to(&mut repo, id, n - 1, key(&n.to_string())).unwrap();
    }
    repo.connection
        .execute_batch(
            "WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<10000)
         INSERT INTO collections(provider,source_tag_id,category,tag,remote_post_count)
         SELECT 'pixiv',n,1,'artist-'||n,0 FROM ids",
        )
        .unwrap();
    let mut counts = Vec::new();
    for detail in [true, false] {
        let query = || {
            if detail {
                Query::Get { artist_id: id }
            } else {
                Query::Works {
                    artist_id: id,
                    expected_revision: 64,
                    after_media_id: 0,
                    account: None,
                }
            }
        };
        repo.connection.trace(Some(|sql| {
            if sql.contains("FROM bdm_artist_accounts") || sql.contains("FROM collections ") {
                TRACE.with(|calls| calls.borrow_mut().push(sql.to_owned()));
            }
        }));
        let out = repo.artist(query()).unwrap();
        repo.connection.trace(None);
        let calls = TRACE.with(|calls| calls.take());
        if detail {
            let mut ids: Vec<_> = (1..=64).collect();
            ids.sort_by_key(i32::to_string);
            let expected: Vec<_> = ids
                .into_iter()
                .map(|n| json!({"account": key(&n.to_string()), "collection_id": n}))
                .collect();
            assert_eq!(out["bindings"], json!(expected));
        } else {
            assert_eq!(out["items"], json!([]));
        }
        let steps = repo
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {}", calls[0]))
            .unwrap()
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        println!(
            "detail={detail} binding statements={} plan={steps:?}",
            calls.len()
        );
        if std::env::var_os("BDM_ARTIST_BENCH").is_some() {
            let mut us = Vec::new();
            for _ in 0..200 {
                let start = std::time::Instant::now();
                let next = repo.artist(query()).unwrap();
                us.push(start.elapsed().as_micros());
                assert_eq!(next, out);
            }
            println!("detail={detail} warmed_us={us:?}");
        }
        counts.push(calls.len());
        assert!(steps.iter().all(|s| s.starts_with("SEARCH ")), "{steps:?}");
    }
    assert_eq!(counts, [1, 1]);
}

#[test]
fn joined_bindings_preserve_unknown_collections_and_validate_stored_keys() {
    let mut repo = SqliteCatalog::in_memory().unwrap();
    let id = create(&mut repo, key("42"));
    let tag = Account::DanbooruTagId("42".into());
    let local = Account::LocalId("42".into());
    let x = Account::XUserId(u64::MAX.to_string());
    bind_to(&mut repo, id, 1, tag.clone()).unwrap();
    bind_to(&mut repo, id, 2, local.clone()).unwrap();
    bind_to(&mut repo, id, 3, x.clone()).unwrap();
    repo.connection
        .execute_batch(
            "INSERT INTO collections(provider,source_tag_id,category,tag,remote_post_count)
         VALUES ('danbooru',42,4,'character',0), ('pixiv',42,1,'artist',0)",
        )
        .unwrap();
    assert_eq!(
        get(&mut repo, id)["bindings"],
        json!([
            {"account":tag,"collection_id":null},
            {"account":local,"collection_id":null},
            {"account":key("42"),"collection_id":2},
            {"account":x,"collection_id":null}
        ])
    );
    // CAST('042' AS INTEGER) = 42, but this isn't a canonical account ID.
    repo.connection
        .execute(
            "UPDATE bdm_artist_accounts SET account_id='042' WHERE provider='pixiv'",
            [],
        )
        .unwrap();
    assert!(matches!(
        repo.artist(Query::Get { artist_id: id }),
        Err(IngestError::Feedback {
            code: "artist_schema_mismatch",
            ..
        })
    ));
}
