use super::*;
use crate::agent::tests::{fixture, ok, service};
use std::cell::Cell;

thread_local! {
    static READS: Cell<usize> = const { Cell::new(0) };
}

fn traced_list(repo: &mut SqliteCatalog, settings: &Settings, limit: usize) -> (Value, usize) {
    READS.with(|count| count.set(0));
    repo.connection.trace(Some(|sql| {
        if sql.trim_start().starts_with("SELECT") {
            READS.with(|count| count.set(count.get() + 1));
        }
    }));
    let args = ListArgs {
        limit: Some(limit),
        ..Default::default()
    };
    let result = list(repo, settings, args).unwrap().metadata;
    repo.connection.trace(None);
    assert!(repo.connection.is_autocommit());
    (result, READS.with(Cell::get))
}

#[test]
fn list_queries_are_bounded_by_page_and_preserve_review_and_artifact_semantics() {
    let (mut f, settings, m) = fixture();
    // Additional catalog entries reuse synthetic metadata. No real files or network.
    f.repo
        .connection
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<23)
        INSERT INTO media(md5,metadata)
        SELECT printf('%032x',i),metadata FROM n CROSS JOIN media WHERE media.id=?1",
            [m.id],
        )
        .unwrap();
    let media = f.repo.media_page(None, 0, 24).unwrap();
    assert_eq!(media.len(), 24);
    for (index, item) in media.iter().enumerate().skip(1) {
        let (kind, state, content, source) = match index % 5 {
            0 => ("tags", "complete", "green", "local-normalization-v1"),
            1 => ("tags", "complete", "red", "manual"),
            2 => ("caption", "complete", "Blue sky", "manual"),
            3 => ("tags", "needs_review", "blue", "test"),
            _ => ("tags", "complete", "　", "test"),
        };
        f.repo
            .connection
            .execute(
                "INSERT INTO text_artifacts(media_id,kind,content,sha256,provenance,state)
             VALUES(?1,?2,?3,'hash',?4,?5)",
                params![item.id, kind, content, source, state],
            )
            .unwrap();
        f.repo
            .connection
            .execute(
                "INSERT INTO agent_reviews(media_id,image_sha256,decision,report)
             VALUES(?1,?2,'defer',?3)",
                params![
                    item.id,
                    if index % 2 == 0 { &m.sha256 } else { "stale" },
                    json!({"stage":"preliminary","reason":"云".repeat(165),"curation":{},
                "curation_route":"manual","annotation_hold":{}})
                    .to_string()
                ],
            )
            .unwrap();
    }
    let (_, single) = traced_list(&mut f.repo, &settings, 1);
    let (page, full) = traced_list(&mut f.repo, &settings, 24);
    eprintln!("list: one media={single} SELECTs; 24 media={full} SELECTs");
    let client = service(&f, false);
    let mut seen = 0;
    let mut after = 0;
    loop {
        let reply = ok(&client, "list", json!({"after_id":after,"limit":24}));
        if after == 0 {
            assert_eq!(page, reply);
        }
        let images = reply["images"].as_array().unwrap();
        if images.is_empty() {
            break;
        }
        for row in images {
            let item = &media[seen];
            assert_eq!(row["id"], item.id);
            assert_eq!(row["agent_review"], review_summary(&f.repo, item).unwrap());
            let text = artifacts(&f.repo, item.id).unwrap();
            assert_eq!(
                row["caption_complete"],
                text.iter()
                    .any(|a| a.kind == "caption" && a.state == "complete" && !a.content.is_empty())
            );
            assert_eq!(
                row["tags_generated"],
                text.iter()
                    .any(|a| a.kind == "tags" && a.is_generated_output())
            );
            assert_eq!(
                row["tags_complete"],
                text.iter()
                    .any(|a| a.kind == "tags" && a.state == "complete" && a.is_generated_output())
            );
            seen += 1;
        }
        after = reply["next_after_id"].as_i64().unwrap();
        assert_eq!(after, media[seen - 1].id);
    }
    assert_eq!(seen, 24);
    assert!(
        full <= 3 && full == single,
        "expected constant SELECT count"
    );
}
