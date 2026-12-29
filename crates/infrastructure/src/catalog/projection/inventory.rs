//! Compact read model for counts, independent filters and virtual layout.
use super::{storage, IngestError, SqliteCatalog};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub const KEPT: u8 = 1;
pub const PENDING: u8 = 2;
pub const REJECTED: u8 = 3;

#[derive(Default, Clone, Copy, Debug)]
pub struct Photo {
    pub id: usize,
    pub width: u32,
    pub height: u32,
    pub review: u8,
    pub tags: u8,
    pub caption: u8,
    pub score: Option<f32>,
    pub general: bool,
    pub sources: u8,
    pub today: bool,
    pub stamp: u64,
    pub year: Option<u16>,
}

#[derive(Default, Clone, Debug)]
pub struct Inventory {
    pub photos: Vec<Photo>,
    pub links: BTreeMap<usize, Vec<usize>>,
    pub rounds: Vec<Round>,
    pub used: BTreeSet<usize>,
    pub local_day: String,
}

#[derive(Default, Clone, Debug)]
pub struct Round {
    pub job: i64,
    pub artists: Vec<String>,
    pub ids: Vec<usize>,
    pub mode: String,
    pub versions: std::sync::Arc<BTreeMap<usize, String>>,
}

impl Inventory {
    pub fn get(&self, id: usize) -> Option<&Photo> {
        self.photos
            .binary_search_by_key(&id, |x| x.id)
            .ok()
            .map(|idx| &self.photos[idx])
    }

    pub fn get_mut(&mut self, id: usize) -> Option<&mut Photo> {
        self.photos
            .binary_search_by_key(&id, |x| x.id)
            .ok()
            .map(|idx| &mut self.photos[idx])
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Usage {
    pub images: u64,
    pub previews: u64,
    pub database: u64,
    pub missing: usize,
}

impl SqliteCatalog {
    pub fn desktop_inventory(&self) -> Result<Inventory, IngestError> {
        let tx = storage(self.connection.unchecked_transaction())?;
        let mut result = Inventory {
            local_day: storage(tx.query_row("SELECT date('now','localtime')", [], |r| r.get(0)))?,
            ..Inventory::default()
        };
        {
            let mut stmt = storage(tx.prepare(include_str!("inventory.sql")))?;
            let rows = storage(stmt.query_map([], |r| {
                let stamp: String = r.get(12)?;
                Ok(Photo {
                    id: r.get(0)?,
                    width: r.get::<_, u32>(1)?.max(1),
                    height: r.get::<_, u32>(2)?.max(1),
                    review: r.get(3)?,
                    tags: r.get(4)?,
                    caption: r.get(5)?,
                    score: r
                        .get::<_, Option<f32>>(6)?
                        .filter(|s| (0.0..=10.0).contains(s)),
                    general: r.get(7)?,
                    sources: r.get(8)?,
                    today: r.get(9)?,
                    stamp: u64::from_str_radix(&stamp, 16).unwrap_or(0),
                    year: r
                        .get::<_, Option<i64>>(13)?
                        .filter(|y| (1800..=2200).contains(y))
                        .map(|y| y as u16),
                })
            }))?;
            result.photos = storage(rows.collect())?;
        }
        {
            let mut query=storage(tx.prepare("SELECT collection_id,media_id FROM collection_media ORDER BY collection_id,media_id"))?;
            let links = storage(query.query_map([], |r| Ok((r.get(0)?, r.get(1)?))))?;
            for item in links {
                let (collection, id) = storage(item)?;
                if result.get(id).is_some() {
                    result.links.entry(collection).or_default().push(id);
                }
            }
        }
        {
            // A preview or a partially resumed export must never count as a round.
            let mut query=storage(tx.prepare("SELECT id, json_extract(metadata,'$.full_artists'), json_extract(metadata,'$.ids'),
                json_extract(metadata,'$.accepted'), coalesce(json_extract(metadata,'$.mode'),''), json_extract(metadata,'$.full_versions') FROM workflow_jobs
                WHERE kind='export' AND json_extract(metadata,'$.state')='completed'
                AND json_array_length(metadata,'$.full_artists')>0 ORDER BY id DESC"))?;
            let mut rows = storage(query.query([]))?;
            while let Some(row) = storage(rows.next())? {
                let artists: Vec<String> =
                    storage(serde_json::from_str(&storage(row.get::<_, String>(1))?))?;
                let ids: Vec<usize> =
                    storage(serde_json::from_str(&storage(row.get::<_, String>(2))?))?;
                let accepted: BTreeSet<usize> = storage(serde_json::from_str(
                    &storage(row.get::<_, Option<String>>(3))?.unwrap_or_else(|| "[]".into()),
                ))?;
                if ids.len() != crate::export::full::TOTAL
                    || artists.len() != crate::export::full::NEW + crate::export::full::OLD
                    || accepted.len() != ids.len()
                    || ids.iter().copied().collect::<BTreeSet<_>>() != accepted
                {
                    continue;
                }
                result.used.extend(&accepted);
                let versions = storage(serde_json::from_str(
                    &storage(row.get::<_, Option<String>>(5))?.unwrap_or_else(|| "{}".into()),
                ))?;
                result.rounds.push(Round {
                    job: storage(row.get(0))?,
                    artists,
                    ids,
                    mode: storage(row.get(4))?,
                    versions: std::sync::Arc::new(versions),
                });
            }
        }
        storage(tx.commit())?;
        Ok(result)
    }

    /// Stat each distinct managed file, including the SQLite WAL. Never decode a thumbnail.
    pub fn desktop_usage(&self, database: &Path) -> Result<Usage, IngestError> {
        let mut usage = Usage::default();
        let mut files = BTreeSet::new();
        for suffix in ["", "-wal", "-shm"] {
            let mut path = database.as_os_str().to_owned();
            path.push(suffix);
            usage.database += std::fs::metadata(path).map(|m| m.len()).unwrap_or_default();
        }
        {
            let mut query=storage(self.connection.prepare("SELECT json_extract(metadata,'$.path'), json_extract(metadata,'$.thumbnail') FROM media"))?;
            let mut rows = storage(query.query([]))?;
            while let Some(row) = storage(rows.next())? {
                for col in 0..2 {
                    let path: Option<String> = storage(row.get(col))?;
                    if let Some(path) = path.filter(|p| !p.is_empty()) {
                        files.insert((path, col));
                    }
                }
            }
        }
        let mut previous = None;
        for (path, col) in files {
            if previous.as_ref() == Some(&path) {
                continue;
            }
            match std::fs::metadata(&path) {
                Ok(m) if m.is_file() => {
                    if col == 0 {
                        usage.images += m.len()
                    } else {
                        usage.previews += m.len()
                    }
                }
                _ => usage.missing += 1,
            }
            previous = Some(path);
        }
        Ok(usage)
    }
}

impl SqliteCatalog {
    /// Count a tag only once per accepted training text, excluding the subject.
    pub fn common_training_tags(
        &self,
        ids: &[usize],
        subject: &str,
    ) -> Result<(usize, Vec<(String, usize)>), IngestError> {
        let normalize = |s: &str| {
            s.trim()
                .trim_start_matches('@')
                .replace(' ', "_")
                .to_lowercase()
        };
        let subject = normalize(subject);
        let mut freq = BTreeMap::new();
        let mut total = 0;
        let mut query=storage(self.connection.prepare("SELECT t.content FROM json_each(?1) j CROSS JOIN text_artifacts t ON t.media_id=j.value
            WHERE t.is_current=1 AND t.kind='tags' AND t.state='complete' AND trim(t.content)<>'' AND t.provenance NOT IN ('','local-normalization-v1')"))?;
        let mut rows = storage(query.query([storage(serde_json::to_string(ids))?]))?;
        while let Some(row) = storage(rows.next())? {
            total += 1;
            let input: String = storage(row.get(0))?;
            let unique: BTreeSet<_> = input
                .split([',', '\n'])
                .map(normalize)
                .filter(|s| {
                    !s.is_empty()
                        && *s != subject
                        && s != &format!("artist:{subject}")
                        && s != &format!("character:{subject}")
                })
                .collect();
            for key in unique {
                *freq.entry(key).or_insert(0usize) += 1;
            }
        }
        let mut tags: Vec<_> = freq.into_iter().collect();
        tags.sort_by_key(|item| std::cmp::Reverse(item.1));
        tags.truncate(20);
        Ok((total, tags))
    }
}
