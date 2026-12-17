//! Keyset walk of existing candidate edges or adjacent imports. No Cartesian
//! expansion. A connected component here is a page-local review aid, NOT a
//! partition key, identity assertion, direction label or approval.
use super::*;
use bdm_domain::dedup::DuplicateCandidate;
use std::collections::BTreeMap;

const PAGE: usize = 128;
const INDEXED: &str = "SELECT first_id,second_id,metadata FROM duplicate_candidates
    WHERE (first_id,second_id)>(?1,?2) ORDER BY first_id,second_id LIMIT 129";
const NEIGHBORS: &str = "SELECT a.id,b.id,d.metadata FROM media a
    JOIN media b ON b.id=(SELECT id FROM media WHERE id>a.id ORDER BY id LIMIT 1)
    LEFT JOIN duplicate_candidates d ON d.first_id=a.id AND d.second_id=b.id
    WHERE a.id>=?1 AND (a.id,b.id)>(?1,?2) ORDER BY a.id LIMIT 129";

#[derive(Clone, Copy, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(in crate::agent) enum Source {
    #[default]
    Indexed,
    Neighbors,
}

struct Edge {
    ids: [i64; 2],
    data: Option<DuplicateCandidate>,
}

fn scan(repo: &SqliteCatalog, source: Source, after: [i64; 2]) -> Result<Vec<Edge>> {
    let sql = match source {
        Source::Indexed => INDEXED,
        Source::Neighbors => NEIGHBORS,
    };
    let mut stmt = storage(repo.connection.prepare(sql))?;
    let mut rows = storage(stmt.query(after))?;
    let mut edges = vec![];
    while let Some(row) = storage(rows.next())? {
        let ids: [i64; 2] = [storage(row.get(0))?, storage(row.get(1))?];
        let raw: Option<String> = storage(row.get(2))?;
        let data: Option<DuplicateCandidate> = raw
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| IngestError::Integrity)?;
        if ids[0] <= 0
            || ids[0] >= ids[1]
            || data.as_ref().is_some_and(|d| [d.first, d.second] != ids)
        {
            return Err(IngestError::Integrity);
        }
        edges.push(Edge { ids, data });
    }
    Ok(edges)
}

fn overlap(left: &str, right: &str) -> bool {
    let tags: BTreeSet<_> = left.split_whitespace().collect();
    right.split_whitespace().any(|t| tags.contains(t))
}

// Discard single-signal matches and avoid pixel IO on ineligible records.
// An independent, local changed-pixel and alignment gate is mandatory below.
fn candidate(repo: &SqliteCatalog, edge: &Edge) -> Result<Option<(Pair, Value)>> {
    if edge
        .data
        .as_ref()
        .is_some_and(|d| !matches!(d.state.as_str(), "rejected" | "pending"))
    {
        return Ok(None);
    }
    let [a, b] = edge.ids;
    let (Some(left), Some(right)) = (repo.media_by_id(a)?, repo.media_by_id(b)?) else {
        return Ok(None);
    };
    if left.dimensions() != right.dimensions() || left.sha256 == right.sha256 {
        return Ok(None);
    }
    let artist = overlap(&left.post.tag_string_artist, &right.post.tag_string_artist);
    let character = overlap(
        &left.post.tag_string_character,
        &right.post.tag_string_character,
    );
    let adjacent_post = left.post.provider == right.post.provider
        && left.post.id > 0
        && right.post.id > 0
        && left.post.id.abs_diff(right.post.id) <= 3;
    let phash = edge
        .data
        .as_ref()
        .and_then(|d| d.phash_distance)
        .filter(|&n| n <= 8);
    let cosine = edge
        .data
        .as_ref()
        .filter(|d| {
            d.model_version
                .as_ref()
                .is_some_and(|v| !v.trim().is_empty())
        })
        .and_then(|d| d.cosine)
        .filter(|s| (0.95..=1.).contains(s));
    if !(artist && (character || adjacent_post) || phash.is_some() || cosine.is_some()) {
        return Ok(None);
    }
    for m in [&left, &right] {
        let row = repo.agent_review_value(m.id)?.unwrap_or(Value::Null);
        if eligibility(m, &row, None).is_err() {
            return Ok(None);
        }
    }
    let hints = json!({"same_artist_tag":artist,"same_character_tag":character,
        "nearby_post_ids":adjacent_post,"phash_distance":phash,"cosine":cosine,
        "candidate_state":edge.data.as_ref().map(|d|&d.state)});
    Ok(Some((
        Pair {
            media_ids: edge.ids,
            expected_sha256: [left.sha256, right.sha256],
            ratio: None,
            origin: None,
        },
        hints,
    )))
}

fn verify(service: &AgentService, repo: &SqliteCatalog, pair: &Pair) -> Result<Value> {
    let tx = storage(repo.connection.unchecked_transaction())?;
    let [left, right] = snapshot(service, repo, pair, None)?;
    storage(tx.commit())?;
    let images = pixels::analyze(&left.media, &right.media, pair, None)?;
    Ok(json!({"difference":images.difference,"geometry":images.geometry}))
}

pub(super) fn run(
    service: &AgentService,
    source: Source,
    after: Option<[i64; 2]>,
    limit: usize,
) -> Result<ServiceReply> {
    if !(1..=8).contains(&limit) || after.is_some_and(|[a, b]| a <= 0 || a >= b) {
        return Err(invalid(
            "Choose 1..8 pairs and use the previous ordered after cursor or omit it.",
        ));
    }
    let repo = service.connection(true)?;
    let edges = scan(&repo, source, after.unwrap_or([0, 0]))?;
    let mut groups = BTreeMap::<i64, i64>::new();
    let mut proposals = vec![];
    let mut skipped = vec![];
    let mut consumed = 0;
    for edge in edges.iter().take(PAGE) {
        if proposals.len() + skipped.len() >= limit {
            break;
        }
        consumed += 1;
        let [a, b] = edge.ids;
        let x = groups.get(&a).copied().unwrap_or(a);
        let y = groups.get(&b).copied().unwrap_or(b);
        if x == y {
            continue;
        } // Only sample a spanning forest on this bounded page.
        let Some((pair, hints)) = candidate(&repo, edge)? else {
            continue;
        };
        match verify(service, &repo, &pair) {
            Ok(signal) => {
                let root = x.min(y);
                for id in groups.values_mut() {
                    if *id == x || *id == y {
                        *id = root;
                    }
                }
                groups.insert(a, root);
                groups.insert(b, root);
                proposals.push((
                    a,
                    json!({"hints":hints,"signal":signal,
                    "inspect":{"action":"inspect","pair":pair}}),
                ));
            }
            Err(error) => {
                let detail = super::super::contract::public_error(&error);
                skipped.push(
                    json!({"media_ids":edge.ids,"code":detail["code"],"reason":detail["message"]}),
                );
            }
        }
    }
    let mut connected = BTreeMap::<i64, Vec<_>>::new();
    for (id, p) in proposals {
        connected.entry(groups[&id]).or_default().push(p);
    }
    let result:Vec<_>=connected.into_iter().map(|(root,p)|json!({
        "representative_id":root,"media_ids":groups.iter().filter_map(|(id,g)|(*g==root).then_some(id)).collect::<Vec<_>>(),
        "proposals":p})).collect();
    let cursor = (consumed < edges.len()).then(|| edges[consumed - 1].ids);
    Ok(ServiceReply::success(
        json!({"source":source,"scanned":consumed,"next_after":cursor,
        "groups":result,"group_scope":"page_only","skipped":skipped,"semantics_verified":false,"files_exported":0,
        "next":{"action":"inspect_each_pair_before_semantic_review",
            "hint":"Inspect the aligned source, target and difference. Verify the change, unchanged features, direction, geometry and training suitability. Skip uncertain pairs. Reverse edits require a new inspection. Explicitly requested approved directions only: export_batch."}}),
    ))
}

#[cfg(test)]
#[test]
fn sparse_page_advances_even_without_any_acceptable_edge() {
    use crate::agent::tests::{fixture, ok, service};
    let (f, _, m) = fixture();
    let host = service(&f, false);
    let db = &f.repo.connection;
    db.execute(
        "WITH RECURSIVE seq(n) AS (SELECT 2 UNION ALL SELECT n+1 FROM seq WHERE n<131)
       INSERT INTO media(id,md5,metadata,keep) SELECT n,printf('%032x',n),?1,0 FROM seq",
        [serde_json::to_string(&m).unwrap()],
    )
    .unwrap();
    db.execute_batch(
        "INSERT INTO duplicate_candidates SELECT 1,id,
       json_object('first',1,'second',id,'state','pending','phash_distance',1)
       FROM media WHERE id>1;",
    )
    .unwrap();
    for (source, sql) in [("indexed", INDEXED), ("neighbors", NEIGHBORS)] {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let explain: Vec<String> = stmt
            .query_map([1, 2], |r| r.get(3))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert!(
            explain
                .iter()
                .all(|s| !s.contains("SCAN ") && !s.contains("TEMP B-TREE")),
            "{explain:?}"
        );
        let first = ok(
            &host,
            "edit_pair",
            json!({"action":"discover","source":source,"limit":1}),
        );
        assert_eq!(first["scanned"], 128);
        assert_eq!(first["groups"], json!([]));
        let next = ok(
            &host,
            "edit_pair",
            json!({"action":"discover","source":source,"limit":1,"after":first["next_after"]}),
        );
        assert_eq!(next["scanned"], 2);
        assert_eq!(next["next_after"], Value::Null);
    }
}
