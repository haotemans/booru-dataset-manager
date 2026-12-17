//! Metadata-only proposals from explicitly selected, related catalog IDs.
//! The representative and previous entry are the only possible predecessors.
use super::*;
use bdm_domain::dedup::DuplicateCandidate;

const LOOKUP: &str = "SELECT metadata FROM duplicate_candidates WHERE first_id=?1 AND second_id=?2";

pub(super) fn sample(service: &AgentService, ids: Vec<i64>, limit: usize) -> Result<ServiceReply> {
    if !(2..=256).contains(&ids.len())
        || !(1..=16).contains(&limit)
        || ids.iter().any(|&v| v <= 0)
        || ids.iter().collect::<BTreeSet<_>>().len() != ids.len()
    {
        return Err(invalid("Select 2..256 distinct positive related IDs in order, representative first, limit 1..16."));
    }
    let repo = service.connection(true)?;
    let tx = storage(repo.connection.unchecked_transaction())?;
    let mut lookup = storage(tx.prepare(LOOKUP))?;
    let mut edges = Vec::new();
    let mut probes = 0;
    for t in 1..ids.len() {
        for s in [0, t - 1].into_iter().take(if t == 1 { 1 } else { 2 }) {
            let mut key = [ids[s], ids[t]];
            key.sort_unstable();
            probes += 1;
            let raw: Option<String> = storage(lookup.query_row(key, |r| r.get(0)).optional())?;
            let Some(raw) = raw else {
                continue;
            };
            let row: DuplicateCandidate = storage(serde_json::from_str(&raw))?;
            if [row.first, row.second] != key {
                return Err(IngestError::Integrity);
            }
            // 'rejected' rejects the *duplicate hypothesis*; neither this
            // state nor pHash is an edit label. Deletion reviews are excluded
            // independently by current image eligibility below.
            let pending = match row.state.as_str() {
                "rejected" => false,
                "pending" => true,
                _ => continue,
            };
            let rank = (pending, row.phash_distance.unwrap_or(u32::MAX), t, s);
            edges.push(rank);
        }
    }
    drop(lookup);
    edges.sort_unstable();
    let mut proposals = Vec::new();
    let mut cache = std::collections::BTreeMap::new();
    let mut chosen = BTreeSet::new();
    for (pending, _, t, s) in &edges {
        if chosen.contains(t) {
            continue;
        }
        for id in [ids[*s], ids[*t]] {
            if let std::collections::btree_map::Entry::Vacant(slot) = cache.entry(id) {
                let Some(m) = repo.media_by_id(id)? else {
                    slot.insert(None);
                    continue;
                };
                let row = repo.agent_review_value(id)?.unwrap_or(Value::Null);
                let safe = eligibility(&m, &row, None).is_ok()
                    && m.path.canonicalize().is_ok_and(|p| {
                        p.starts_with(&service.settings.library_root) && p.is_file()
                    });
                slot.insert(safe.then(|| (m.dimensions(), m.sha256)));
            }
        }
        let (Some((a, left)), Some((b, right))) = (&cache[&ids[*s]], &cache[&ids[*t]]) else {
            continue;
        };
        if a != b || left == right {
            continue;
        }
        chosen.insert(*t);
        proposals.push(json!({"candidate_state":if *pending {"pending"} else {"rejected"},
            "inspect":{"action":"inspect","pair":{"media_ids":[ids[*s],ids[*t]],"expected_sha256":[left,right]}}}));
        if proposals.len() == limit {
            break;
        }
    }
    storage(tx.commit())?;
    Ok(ServiceReply::success(
        json!({"group_size":ids.len(),"candidate_probes":probes,
        "proposals":proposals,"catalog_hints_only":true,"files_exported":0,
        "next":{"action":"inspect_each_related_pair_individually","hint":"Catalog suggestions are not equivalence, eligibility, alignment or edit evidence. Inspect revalidates both images."}}),
    ))
}

#[cfg(test)]
#[test]
fn a_hundred_members_only_probe_197_ordered_keys_and_offer_distinct_scoped_targets() {
    use crate::agent::tests::{ok, service};
    let (f, _, m) = crate::agent::tests::fixture();
    let db = &f.repo.connection;
    let mut query = db.prepare(&format!("EXPLAIN QUERY PLAN {LOOKUP}")).unwrap();
    let plan: String = query.query_row([1, 2], |r| r.get(3)).unwrap();
    assert!(
        plan.contains("SEARCH") && plan.contains("first_id=? AND second_id=?"),
        "{plan}"
    );
    // These are synthetic metadata/index rows, not 100 decoded test images.
    // Reuse the fixture path deliberately: only inspect may attest bytes.
    db.execute("UPDATE media SET keep=1 WHERE id=?1", [m.id])
        .unwrap();
    db.execute(
        "WITH RECURSIVE seq(n) AS (SELECT 2 UNION ALL SELECT n+1 FROM seq WHERE n<100)
        INSERT INTO media(id,md5,metadata,keep) SELECT n,printf('%032x',n),
        json_set(?1,'$.sha256',printf('%064x',n)),1 FROM seq",
        [serde_json::to_string(&m).unwrap()],
    )
    .unwrap();
    db.execute_batch(
        "INSERT INTO duplicate_candidates SELECT 1,id,
        json_object('first',1,'second',id,'state','pending','phash_distance',2)
        FROM media WHERE id>1;
        INSERT INTO duplicate_candidates SELECT id-1,id,
        json_object('first',id-1,'second',id,'state','rejected','phash_distance',3)
        FROM media WHERE id>2;
        UPDATE media SET keep=0 WHERE id=2;",
    )
    .unwrap();
    let host = service(&f, false);
    let group: Vec<_> = (1..=100).collect();
    let reply = ok(
        &host,
        "edit_pair",
        json!({"action":"sample","media_ids":group,"limit":3}),
    );
    assert_eq!(reply["candidate_probes"], 197);
    let rows = reply["proposals"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for (idx, row) in rows.iter().enumerate() {
        assert_eq!(
            row["inspect"]["pair"]["media_ids"],
            json!([idx + 3, idx + 4])
        );
    }
    assert!(
        host.execute("edit_pair", rows[0]["inspect"].clone())
            .is_error
    );
    for (bad, limit) in [(vec![1, 1], 3), (vec![1, 2], 17), ((1..=257).collect(), 1)] {
        assert!(
            host.execute(
                "edit_pair",
                json!({"action":"sample","media_ids":bad,"limit":limit})
            )
            .is_error
        );
    }
}
