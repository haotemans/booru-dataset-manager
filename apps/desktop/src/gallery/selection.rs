//! User selection is a set of exact media IDs, not a predicate that can
//! silently include tomorrow's imports. Share the sorted immutable directory
//! for select-all and store only subsequent clicks as sparse exceptions.
use std::{collections::BTreeSet, sync::Arc};

#[derive(Clone, Debug, Default)]
pub(crate) struct MediaSelection {
    frozen: Arc<Vec<usize>>,
    added: BTreeSet<usize>,
    excluded: BTreeSet<usize>,
}

fn union<'a>(
    left: impl Iterator<Item = &'a usize>,
    right: impl Iterator<Item = &'a usize>,
) -> impl Iterator<Item = &'a usize> {
    let mut left = left.peekable();
    let mut right = right.peekable();
    std::iter::from_fn(move || match (left.peek(), right.peek()) {
        (Some(a), Some(b)) if a == b => {
            left.next();
            right.next()
        }
        (Some(a), Some(b)) if a > b => right.next(),
        (Some(_), _) => left.next(),
        (None, _) => right.next(),
    })
}

impl MediaSelection {
    /// Only for a sorted unique directory. Database ranks are normalized in
    /// Pages before entering here; no ordering by area or rating leaks out.
    pub(super) fn include_directory(&mut self, ids: Arc<Vec<usize>>) {
        if ids.is_empty() {
            return;
        }
        if Arc::ptr_eq(&self.frozen, &ids) {
            self.excluded.clear();
            return;
        }
        if self.frozen.len() == self.excluded.len() {
            self.added.retain(|id| ids.binary_search(id).is_err());
            self.frozen = ids;
        } else {
            // Selecting across filters is additive. Merge the frozen sets
            // once, not on every frame or each manual toggle.
            let mut merged = Vec::with_capacity(self.len().max(ids.len()));
            merged.extend(union(self.iter(), ids.iter()).copied());
            self.frozen = Arc::new(merged);
            self.added.clear();
        }
        self.excluded.clear();
    }

    pub(crate) fn contains(&self, id: &usize) -> bool {
        if self.frozen.binary_search(id).is_ok() {
            !self.excluded.contains(id)
        } else {
            self.added.contains(id)
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.frozen.len() - self.excluded.len() + self.added.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn insert(&mut self, id: usize) -> bool {
        if self.frozen.binary_search(&id).is_ok() {
            self.excluded.remove(&id)
        } else {
            self.added.insert(id)
        }
    }

    pub(crate) fn remove(&mut self, id: &usize) -> bool {
        if self.frozen.binary_search(id).is_ok() {
            self.excluded.insert(*id)
        } else {
            self.added.remove(id)
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &usize> {
        union(
            self.frozen.iter().filter(|id| !self.excluded.contains(id)),
            self.added.iter(),
        )
    }

    pub(crate) fn retain(&mut self, keep: impl Fn(&usize) -> bool) {
        if !self.frozen.is_empty() {
            Arc::make_mut(&mut self.frozen).retain(|id| !self.excluded.contains(id) && keep(id));
            self.excluded.clear();
        }
        self.added.retain(keep);
    }
}

impl Extend<usize> for MediaSelection {
    fn extend<T: IntoIterator<Item = usize>>(&mut self, ids: T) {
        let ids = ids.into_iter();
        if ids.size_hint().0 > super::paged::LIMIT {
            let mut directory = ids.collect::<Vec<_>>();
            directory.sort_unstable();
            directory.dedup();
            self.include_directory(Arc::new(directory));
        } else {
            for id in ids {
                self.insert(id);
            }
        }
    }
}

impl PartialEq<BTreeSet<usize>> for MediaSelection {
    fn eq(&self, other: &BTreeSet<usize>) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

#[cfg(test)]
impl PartialEq for MediaSelection {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_union_and_toggles_match_the_previous_set() {
        let mut selected = MediaSelection::default();
        let mut reference = BTreeSet::new();
        for turn in 0..75 {
            let ids: Vec<usize> = (0..587).filter(|i| (i + turn) % 7 != 2).collect();
            reference.extend(ids.iter().copied());
            selected.include_directory(Arc::new(ids));
            for id in (turn..651).step_by(7) {
                assert_eq!(selected.remove(&id), reference.remove(&id));
                assert_eq!(selected.remove(&id), reference.remove(&id));
            }
            for id in (turn..651).step_by(11) {
                assert_eq!(selected.insert(id), reference.insert(id));
            }
            assert_eq!(selected, reference);
            let keep = |id: &usize| id % 3 != turn % 3;
            selected.retain(keep);
            reference.retain(keep);
            assert_eq!(selected, reference);
            for id in 0..660 {
                assert_eq!(selected.contains(&id), reference.contains(&id));
            }
        }
        selected.clear();
        assert!(selected.is_empty());
        selected.extend((1..=500).rev().chain(1..=500));
        assert!(selected.iter().copied().eq(1..=500));
    }
}
