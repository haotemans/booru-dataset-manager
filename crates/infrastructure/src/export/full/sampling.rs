use super::*;

#[derive(Default)]
pub(super) struct Candidate {
    pub last: i64,
    pub frequency: usize,
    pub date: String,
    pub year: u16,
    pub group: usize,
    pub score: Option<f64>,
}

/// Start with the most recent known style phase. The zero bucket has no date
/// evidence and is used only after all known phases have been exhausted.
pub(super) fn select_new(
    pool: &Pool,
    used: &BTreeSet<i64>,
    limit: usize,
    usable: &mut impl FnMut(i64) -> Result<bool, IngestError>,
) -> Result<Vec<i64>, IngestError> {
    let mut years = BTreeMap::<u16, BTreeMap<usize, Vec<i64>>>::new();
    for (&id, item) in &pool.images {
        if !used.contains(&id) {
            years
                .entry(item.year)
                .or_default()
                .entry(item.group)
                .or_default()
                .push(id);
        }
    }
    let mut result = Vec::new();
    for mut groups in years.into_values().rev() {
        if result.len() == limit {
            break;
        }
        let mut total = 0;
        let single = groups.len() == 1;
        for items in groups.values_mut() {
            items.sort_unstable_by(|a, b| {
                pool.images[b].date.cmp(&pool.images[a].date).then(b.cmp(a))
            });
            for id in std::mem::take(items) {
                if usable(id)? {
                    items.push(id);
                }
                if single && items.len() + result.len() == limit {
                    break;
                }
            }
            total += items.len();
        }
        if total == 0 {
            continue;
        }
        let target = (limit - result.len()).min(total);
        let mut left = target;
        let mut quotas = Vec::new();
        for (key, items) in &groups {
            let count = items.len() * target / total;
            left -= count;
            quotas.push((std::cmp::Reverse(items.len() * target % total), *key, count));
        }
        quotas.sort_unstable();
        for (i, (_, k, count)) in quotas.into_iter().enumerate() {
            result.extend(
                groups[&k]
                    .iter()
                    .take(count + usize::from(i < left))
                    .copied(),
            );
        }
    }
    Ok(result)
}

// Exponential race with a reproducible draw per image and successful round.
// The modest 0.8..1.2 adjustment breaks ties only. Missing scores are neutral.
fn tie(id: i64, round: i64, score: Option<f64>) -> f64 {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    (round, id).hash(&mut hash);
    let u = ((hash.finish() >> 11) as f64 + 1.0) / 9_007_199_254_740_993.0;
    -u.ln() / (1. + (score.unwrap_or(5.) - 5.) * 0.04)
}

pub(super) fn select_old(
    pool: &Pool,
    used: &BTreeSet<i64>,
    limit: usize,
    usable: &mut impl FnMut(i64) -> Result<bool, IngestError>,
) -> Result<Vec<i64>, IngestError> {
    let mut parts: [Vec<(usize, i64, f64, i64)>; 3] = Default::default();
    for (&id, m) in &pool.images {
        if used.contains(&id) {
            continue;
        }
        let lane = if pool.previous.contains(&id) {
            2
        } else {
            usize::from(m.last > 0)
        };
        parts[lane].push((m.frequency, m.last, tie(id, pool.last_full, m.score), id));
    }
    for list in &mut parts {
        list.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0)
                .then(b.1.cmp(&a.1))
                .then_with(|| b.2.total_cmp(&a.2))
                .then(b.3.cmp(&a.3))
        });
    }
    let mut result = Vec::new();
    let mut new = 0;
    while result.len() < limit {
        let first = usize::from(new > result.len() / 2);
        let Some((_, _, _, id)) = parts[first]
            .pop()
            .or_else(|| parts[1 - first].pop())
            .or_else(|| parts[2].pop())
        else {
            break;
        };
        if usable(id)? {
            new += usize::from(pool.images[&id].last == 0);
            result.push(id);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_rotates_outside_previous_before_balancing() {
        for (stock, repeats) in [(40, 0), (30, 10), (20, 20)] {
            let mut pool = Pool {
                last_full: 9,
                previous: (1..=20).collect(),
                ..Default::default()
            };
            for id in 1..=stock {
                pool.images.insert(
                    id,
                    Candidate {
                        last: if id <= 20 { 9 } else { 0 },
                        score: Some(if id <= 20 { 10. } else { 4. }),
                        ..Default::default()
                    },
                );
            }
            let chosen = select_old(&pool, &BTreeSet::new(), 20, &mut |_| Ok(true)).unwrap();
            assert_eq!(chosen.len(), 20);
            assert_eq!(chosen.iter().filter(|i| **i <= 20).count(), repeats);
        }
    }
    #[test]
    fn old_balances_new_and_older_exports_without_overweighting_scores() {
        let mut pool = Pool {
            last_full: 9,
            ..Default::default()
        };
        for id in 1..=60 {
            pool.images.insert(
                id,
                Candidate {
                    frequency: usize::from(id <= 40) + usize::from(id <= 20),
                    last: if id <= 40 { 1 } else { 0 },
                    score: (id <= 20).then_some(10.),
                    ..Default::default()
                },
            );
        }
        let chosen = select_old(&pool, &BTreeSet::new(), 20, &mut |_| Ok(true)).unwrap();
        assert_eq!(chosen.iter().filter(|i| **i > 40).count(), 10);
        assert!(chosen.iter().all(|id| *id > 20));
    }
    #[test]
    fn new_distributes_the_latest_year_by_usable_group_sizes() {
        let mut pool = Pool::default();
        for id in 1..=140 {
            pool.images.insert(
                id,
                Candidate {
                    year: if id > 121 { 2022 } else { 2026 },
                    group: usize::from(id > 80),
                    date: if id > 121 { "2026-12-31" } else { "2026-01-01" }.into(),
                    ..Default::default()
                },
            );
        }
        let chosen = select_new(&pool, &BTreeSet::new(), 50, &mut |id| Ok(id != 91)).unwrap();
        assert_eq!(chosen.len(), 50);
        assert_eq!(chosen.iter().filter(|i| **i <= 80).count(), 33);
        assert!(chosen.iter().all(|id| *id <= 121 && *id != 91));
    }
}
