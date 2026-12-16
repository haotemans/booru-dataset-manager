//! Deterministic train/validation partitions that keep connected work together.
//!
//! Callers must include every eligible asset and every known duplicate, variation,
//! edit or derivation edge before generating a frozen split. Missing links cannot
//! be inferred from IDs. Membership may change if a new edge merges two cohorts.
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const SPLIT_ALGORITHM: &str = "linked-min-id-splitmix64-v1";
const SCALE: u16 = 10_000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Partition {
    Train,
    Validation,
}

#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub struct Assignment {
    pub asset_id: i64,
    pub cohort_id: i64,
    pub partition: Partition,
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum SplitError {
    #[error("validation basis points must be in 0..=10000")]
    InvalidRatio,
    #[error("asset ID {0} must be positive")]
    InvalidAsset(i64),
    #[error("asset ID {0} is duplicated")]
    DuplicateAsset(i64),
    #[error("linked asset ID {0} is not in the split input")]
    MissingLinkedAsset(i64),
}

/// Group linked assets transitively before choosing a partition. The caller
/// supplies links as an iterator (no separate edge collection is needed).
/// A cohort's smallest ID keys the stable selection. Output is sorted by ID.
/// The ratio is a target over cohorts, not a guarantee over individual assets.
pub fn partition_assets(
    mut asset_ids: Vec<i64>,
    links: impl IntoIterator<Item = [i64; 2]>,
    seed: u64,
    validation_basis_points: u16,
) -> Result<Vec<Assignment>, SplitError> {
    if validation_basis_points > SCALE {
        return Err(SplitError::InvalidRatio);
    }
    asset_ids.sort_unstable();
    if let Some(&id) = asset_ids.first().filter(|id| **id <= 0) {
        return Err(SplitError::InvalidAsset(id));
    }
    if let Some(duplicate) = asset_ids.windows(2).find(|ids| ids[0] == ids[1]) {
        return Err(SplitError::DuplicateAsset(duplicate[0]));
    }
    let mut forest: Vec<_> = asset_ids
        .iter()
        .enumerate()
        .map(|(index, _)| Node {
            parent: index,
            minimum: index,
            rank: 0,
        })
        .collect();
    for [left, right] in links {
        let find = |id| {
            asset_ids
                .binary_search(&id)
                .map_err(|_| SplitError::MissingLinkedAsset(id))
        };
        let mut a = root(&mut forest, find(left)?);
        let mut b = root(&mut forest, find(right)?);
        if a == b {
            continue;
        }
        if forest[a].rank < forest[b].rank {
            std::mem::swap(&mut a, &mut b);
        }
        forest[b].parent = a;
        forest[a].minimum = forest[a].minimum.min(forest[b].minimum);
        if forest[a].rank == forest[b].rank {
            forest[a].rank += 1;
        }
    }
    Ok(asset_ids
        .iter()
        .enumerate()
        .map(|(index, &asset_id)| {
            let representative = root(&mut forest, index);
            let cohort_id = asset_ids[forest[representative].minimum];
            let hash = mix((cohort_id as u64) ^ seed);
            let partition = if u128::from(hash) * u128::from(SCALE)
                < (u128::from(validation_basis_points) << 64)
            {
                Partition::Validation
            } else {
                Partition::Train
            };
            Assignment {
                asset_id,
                cohort_id,
                partition,
            }
        })
        .collect())
}

struct Node {
    parent: usize,
    minimum: usize,
    rank: u8,
}

fn root(forest: &mut [Node], mut index: usize) -> usize {
    while forest[index].parent != index {
        let grandparent = forest[forest[index].parent].parent;
        forest[index].parent = grandparent;
        index = grandparent;
    }
    index
}

pub(super) fn mix(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_variations_edits_and_derivations_never_cross_partitions() {
        let ids: Vec<_> = (1..=100).collect();
        let links = [[12, 6], [90, 40], [12, 40], [6, 8], [90, 8], [8, 8]];
        let expected = partition_assets(ids.clone(), links, 42, 2_500).unwrap();
        let reordered = partition_assets(
            ids.into_iter().rev().collect(),
            links.into_iter().rev().map(|[x, y]| [y, x]),
            42,
            2_500,
        )
        .unwrap();
        assert_eq!(expected, reordered);
        let shared_partition = expected[5].partition;
        for id in [6, 8, 12, 40, 90] {
            let assignment = expected[id - 1];
            assert_eq!(assignment.cohort_id, 6);
            assert_eq!(assignment.partition, shared_partition);
        }
        assert!(expected.iter().any(|row| row.partition == Partition::Train));
        assert!(expected
            .iter()
            .any(|row| row.partition == Partition::Validation));
    }

    #[test]
    fn invalid_or_incomplete_scope_is_rejected() {
        assert_eq!(
            partition_assets(vec![4, 4], [], 0, 500),
            Err(SplitError::DuplicateAsset(4))
        );
        assert_eq!(
            partition_assets(vec![0], [], 0, 500),
            Err(SplitError::InvalidAsset(0))
        );
        assert_eq!(
            partition_assets(vec![4], [[4, 5]], 0, 500),
            Err(SplitError::MissingLinkedAsset(5))
        );
        assert_eq!(
            partition_assets(vec![4], [], 0, 10_001),
            Err(SplitError::InvalidRatio)
        );
    }

    #[test]
    fn endpoints_and_stable_hash_version() {
        assert_eq!(mix(0), 0xe220_a839_7b1d_cdaf);
        assert_eq!(
            partition_assets(vec![1], [], u64::MAX, 0).unwrap()[0].partition,
            Partition::Train
        );
        assert_eq!(
            partition_assets(vec![1], [], 0, 10_000).unwrap()[0].partition,
            Partition::Validation
        );
    }
}
