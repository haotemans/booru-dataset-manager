//! Read-only tag statistics. The gallery's current page is never a sample.
use super::{storage, IngestError, SqliteCatalog, StoredMedia, TagRules};
use bdm_domain::tags::{filter_media_tags, normalize_media_tags};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct Samples {
    pub ids: BTreeSet<usize>,
    pub words: BTreeMap<String, Vec<usize>>,
}

pub fn key(value: &str) -> String {
    let value = value.trim();
    let tag = ["@artist ", "@character ", "artist:", "character:", "@"]
        .into_iter()
        .find_map(|prefix| value.strip_prefix(prefix))
        .unwrap_or(value);
    tag.trim().replace(' ', "_").to_lowercase()
}

impl Samples {
    /// Add the words on one image exactly once. Keep the IDs for a precise
    /// gallery drill-down, including words absent from the source text.
    pub fn add<'a>(&mut self, id: usize, words: impl Iterator<Item = &'a str>) {
        let words: BTreeSet<_> = words.map(key).filter(|word| !word.is_empty()).collect();
        if words.is_empty() || !self.ids.insert(id) {
            return;
        }
        for word in words {
            self.words.entry(word).or_default().push(id);
        }
    }

    pub fn matches(&self, tag: &str) -> &[usize] {
        self.words.get(tag).map(Vec::as_slice).unwrap_or_default()
    }

    pub fn partners(&self, tag: &str, limit: usize) -> Vec<(String, usize)> {
        let hits: BTreeSet<_> = self.matches(tag).iter().copied().collect();
        if hits.is_empty() {
            return Vec::new();
        }
        let mut pairs: Vec<_> = self
            .words
            .iter()
            .filter(|(word, _)| word.as_str() != tag)
            .filter_map(|(word, ids)| {
                let n = ids.iter().filter(|id| hits.contains(*id)).count();
                (n > 0).then_some((word, n))
            })
            .collect();
        pairs.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        pairs.truncate(limit);
        pairs.into_iter().map(|(s, n)| (s.clone(), n)).collect()
    }
}

#[derive(Default)]
pub struct TagIndex {
    pub raw: Samples,
    pub optimized: Samples,
    pub kept: usize,
    pub warnings: Vec<(usize, String)>,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Comparison {
    pub paired: usize,
    pub added: usize,
    pub removed: usize,
    pub renamed: usize,
    pub unchanged: usize,
}

impl TagIndex {
    pub fn samples(&self, optimized: bool) -> &Samples {
        if optimized {
            &self.optimized
        } else {
            &self.raw
        }
    }

    /// Compare the *same* images. A spelling change within an alias group
    /// must not simultaneously register as a removal and an addition.
    pub fn compare(&self, tag: &str, rules: &TagRules) -> Comparison {
        let mut result = Comparison {
            paired: self.raw.ids.intersection(&self.optimized.ids).count(),
            ..Default::default()
        };
        let canonical = rules.canonical(tag);
        let mut spellings = BTreeSet::from([tag, canonical.as_str()]);
        for name in rules.aliases.keys() {
            if (self.raw.words.contains_key(name) || self.optimized.words.contains_key(name))
                && rules.canonical(name) == canonical
            {
                spellings.insert(name.as_str());
            }
        }
        let mut raw = BTreeSet::new();
        let mut optimized = BTreeSet::new();
        let mut same = BTreeSet::<usize>::new();
        for word in spellings {
            let before = self.raw.matches(word);
            let after = self.optimized.matches(word);
            let left: BTreeSet<_> = before.iter().copied().collect();
            same.extend(after.iter().filter(|id| left.contains(*id)).copied());
            raw.extend(
                before
                    .iter()
                    .filter(|id| self.optimized.ids.contains(*id))
                    .copied(),
            );
            optimized.extend(
                after
                    .iter()
                    .filter(|id| self.raw.ids.contains(*id))
                    .copied(),
            );
        }
        result.unchanged = same.len();
        result.renamed = raw.intersection(&optimized).count() - same.len();
        result.added = optimized.difference(&raw).count();
        result.removed = raw.difference(&optimized).count();
        result
    }
}

impl SqliteCatalog {
    /// Stream metadata in a single SQLite snapshot. Only tag-to-ID postings
    /// survive the scan. No files are decoded and no annotations are changed.
    pub fn tag_index(
        &self,
        scope: Option<&BTreeSet<usize>>,
        include_warnings: bool,
        cancelled: impl Fn() -> bool,
    ) -> Result<TagIndex, IngestError> {
        let tx = storage(self.connection.unchecked_transaction())?;
        let rules = self.tag_rules()?;
        let mut index = TagIndex::default();
        let ids = storage(serde_json::to_string(&scope))?;
        let mut statement = storage(tx.prepare(
            "SELECT m.id, m.metadata, m.keep, r.decision,
                    CASE WHEN t.state='complete'
                          AND t.provenance NOT IN ('', 'local-normalization-v1')
                          AND CASE WHEN q.provenance IS NULL THEN 1
                            WHEN json_valid(q.provenance) THEN
                              coalesce(json_array_length(q.provenance,'$.review_reasons'),0)=0
                              AND coalesce(json_extract(q.provenance,'$.tags_image_sha256'),
                                           json_extract(q.provenance,'$.image_sha256'),
                                           json_extract(m.metadata,'$.sha256'))=json_extract(m.metadata,'$.sha256')
                            ELSE 0 END
                         THEN t.content END
             FROM media m
             LEFT JOIN agent_reviews r ON r.media_id=m.id AND r.image_sha256=json_extract(m.metadata,'$.sha256')
             LEFT JOIN text_artifacts t ON t.media_id=m.id AND t.kind='tags' AND t.is_current=1
             LEFT JOIN media_quality q ON q.media_id=m.id
             WHERE NOT EXISTS (SELECT 1 FROM agent_reviews deleted
                               WHERE deleted.media_id=m.id AND deleted.decision='recycled')
               AND (?1='null' OR m.id IN (SELECT media_id FROM collection_media
                                           WHERE collection_id IN (SELECT value FROM json_each(?1))))
             ORDER BY m.id",
        ))?;
        let mut rows = storage(statement.query([ids]))?;
        while let Some(row) = storage(rows.next())? {
            if cancelled() {
                return Err(IngestError::Storage);
            }
            let id: usize = storage(row.get(0))?;
            let kept = storage(row.get::<_, bool>(2))?;
            if !kept && !include_warnings {
                continue;
            }
            let mut media: StoredMedia =
                storage(serde_json::from_str(&storage(row.get::<_, String>(1))?))?;
            media.id = id as i64;
            media.keep = kept;
            if include_warnings {
                index.warnings.extend(
                    normalize_media_tags(&media, &rules)
                        .warnings
                        .into_iter()
                        .map(|warning| (id, warning)),
                );
            }
            if !media.keep || storage(row.get::<_, Option<String>>(3))?.as_deref() == Some("reject")
            {
                continue;
            }
            index.kept += 1;
            index.raw.add(id, media.post.tag_string.split_whitespace());
            if let Some(text) = storage(row.get::<_, Option<String>>(4))? {
                let filtered = filter_media_tags(&text, true, &media, &rules);
                index.optimized.add(id, filtered.split([',', '\n']));
            }
        }
        drop(rows);
        drop(statement);
        storage(tx.commit())?;
        Ok(index)
    }
}

#[cfg(test)]
mod tests;
