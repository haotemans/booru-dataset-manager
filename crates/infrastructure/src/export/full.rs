//! Fixed-size Full rounds. A completed export is the local proxy for training.
//! Selection runs in the preview worker. Persist the exact groups for resume.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub const NEW: usize = 12;
pub const OLD: usize = 120;
pub const NEW_SIZE: usize = 50;
pub const OLD_SIZE: usize = 20;
pub const TOTAL: usize = NEW * NEW_SIZE + OLD * OLD_SIZE;

#[derive(Default)]
struct Pool {
    last_export: i64,
    // Unique across all Booru collections for this artist. Zero means unseen.
    images: BTreeMap<i64, i64>,
}

type Pools = BTreeMap<String, Pool>;

fn pools(repo: &SqliteCatalog, job: &WorkflowJob) -> Result<Pools, IngestError> {
    let mut pools = Pools::new();
    // Look up prior exports across the entire catalog, even for a selection
    // containing only new images of an established artist.
    let mut history = storage(repo.connection.prepare(
        "SELECT w.id, a.value FROM workflow_jobs w, json_each(w.metadata,'$.full_artists') a
         WHERE w.kind='export' AND json_extract(w.metadata,'$.state')='completed'",
    ))?;
    let mut previous = storage(history.query([]))?;
    while let Some(row) = storage(previous.next())? {
        let id: i64 = storage(row.get(0))?;
        let name: String = storage(row.get(1))?;
        let pool = pools.entry(name).or_default();
        pool.last_export = pool.last_export.max(id);
    }
    let mut query = storage(repo.connection.prepare(
        "WITH entries AS (
             SELECT a.value AS id, w.id AS last_job, 0 AS eligible
             FROM workflow_jobs w, json_each(w.metadata,'$.accepted') a
             WHERE w.kind='export' AND json_extract(w.metadata,'$.state')='completed'
             UNION ALL
             SELECT m.id, 0, 1 FROM json_each(?1) s CROSS JOIN media m ON m.id=s.value
             WHERE m.keep=1
               AND NOT EXISTS (SELECT 1 FROM agent_reviews r
                               WHERE r.media_id=m.id AND r.decision='recycled')
               AND EXISTS (SELECT 1 FROM text_artifacts t WHERE t.media_id=m.id
                           AND t.kind=?2 AND t.is_current=1 AND t.state='complete'
                           AND trim(t.content)!='')
         ), pool AS (
             SELECT id, max(last_job) AS last_job, max(eligible) AS eligible
             FROM entries GROUP BY id
         )
         SELECT CASE WHEN c.provider='pixiv' THEN 'pixiv:' ELSE 'booru:' END || c.tag,
                p.id, p.last_job, p.eligible
         FROM pool p CROSS JOIN collection_media cm ON cm.media_id=p.id
         CROSS JOIN collections c ON c.id=cm.collection_id WHERE c.category=1",
    ))?;
    let ids = storage(serde_json::to_string(&job.ids))?;
    let mut rows = storage(query.query(rusqlite::params![ids, job.mode]))?;
    while let Some(row) = storage(rows.next())? {
        let name: String = storage(row.get(0))?;
        let last: i64 = storage(row.get(2))?;
        let pool = pools.entry(name).or_default();
        pool.last_export = pool.last_export.max(last);
        if storage(row.get::<_, bool>(3))? {
            pool.images.insert(storage(row.get(1))?, last);
        }
    }
    Ok(pools)
}

pub struct Selection {
    pub ids: Vec<i64>,
    pub artists: Vec<String>,
    reused: usize,
    ready: [usize; 2],
}

fn choose(
    pools: &Pools,
    mut usable: impl FnMut(i64) -> Result<bool, IngestError>,
) -> Result<Selection, IngestError> {
    let mut artists = Vec::new();
    let mut ids = Vec::new();
    let mut used = BTreeSet::<i64>::new();
    let mut reused = 0;
    let mut ready = [0; 2];
    for (index, (limit, size)) in [(NEW, NEW_SIZE), (OLD, OLD_SIZE)].into_iter().enumerate() {
        let mut groups: Vec<_> = pools
            .iter()
            .filter(|(_, p)| (p.last_export > 0) == (index == 1) && p.images.len() >= size)
            .collect();
        // Rotate old artists, then give scarce pools first access to shared media.
        groups.sort_by_key(|(_, p)| (p.last_export, p.images.len()));
        for (name, pool) in groups {
            let mut fresh = Vec::new();
            let mut past = Vec::new();
            for (&id, &last) in &pool.images {
                if !used.contains(&id) {
                    if last == 0 {
                        fresh.push(id);
                    } else {
                        past.push((last, id));
                    }
                }
            }
            past.sort_unstable_by(|a, b| b.cmp(a));
            let mut group = Vec::new();
            let mut repeats = 0;
            while group.len() < size {
                // Alternate while both exist, then fill from the remaining side.
                let replay = fresh.is_empty() || (!past.is_empty() && group.len() % 2 == 1);
                let next = if replay {
                    past.pop().map(|(_, id)| id)
                } else {
                    fresh.pop()
                };
                let Some(id) = next else { break };
                if usable(id)? {
                    group.push(id);
                    repeats += usize::from(replay);
                }
            }
            if group.len() == size {
                used.extend(group.iter().copied());
                ids.extend(group);
                artists.push(name.clone());
                reused += repeats;
                ready[index] += 1;
                if ready[index] == limit {
                    break;
                }
            }
        }
    }
    Ok(Selection {
        ids,
        artists,
        reused,
        ready,
    })
}

fn empty_root(root: &Path) -> Result<(), IngestError> {
    guard::directory(root)?;
    if root.exists() && storage(fs::read_dir(root))?.next().is_some() {
        return Err(IngestError::StorageDetails(
            "每轮 Full 训练请使用独立的空目录，避免混入其他轮次。".into(),
        ));
    }
    Ok(())
}

pub fn preview(repo: &SqliteCatalog, job: &WorkflowJob) -> Result<Preview, IngestError> {
    empty_root(Path::new(&job.destination))?;
    let rules = repo.tag_rules()?;
    let selection = choose(&pools(repo, job)?, |id| {
        let Some(media) = repo.media_by_id(id)? else {
            return Ok(false);
        };
        let (text, _) = report::requested_text(repo, &media, &job.mode, &rules)?;
        Ok(media.keep && media.path.is_file() && !text.trim().is_empty())
    })?;
    if selection.ids.len() != TOTAL {
        let [new, old] = selection.ready;
        return Err(IngestError::StorageDetails(format!(
            "Full 配额不足：新画师 {new}/{NEW} 位，老画师 {old}/{OLD} 位。每位分别需 {NEW_SIZE}、{OLD_SIZE} 张已保留且文本可用的图片。未写入文件。"
        )));
    }
    let selected = WorkflowJob {
        ids: selection.ids.clone(),
        full_artists: selection.artists.clone(),
        mode: job.mode.clone(),
        destination: job.destination.clone(),
        export_layout: "flat".into(),
        ..Default::default()
    };
    let mut result = report::preview(repo, &selected)?;
    result.summary = format!(
        "Full · {TOTAL} 张 · 老画师新图 {} 张，旧图 {} 张\n{}",
        OLD * OLD_SIZE - selection.reused,
        selection.reused,
        result.summary
    );
    result.full = Some(selection);
    Ok(result)
}

pub(super) fn validate(
    repo: &SqliteCatalog,
    job: &WorkflowJob,
    root: &Path,
) -> Result<(), IngestError> {
    if job.cursor == 0 {
        empty_root(root)?;
    }
    let artist_count = job.full_artists.iter().collect::<BTreeSet<_>>().len();
    if job.export_layout != "flat"
        || job.ids.len() != TOTAL
        || job.ids.iter().collect::<BTreeSet<_>>().len() != TOTAL
        || job.full_artists.len() != NEW + OLD
        || artist_count != NEW + OLD
    {
        return Err(IngestError::Integrity);
    }
    let pools = pools(repo, job)?;
    let mut ids = job.ids.iter();
    for (i, name) in job.full_artists.iter().enumerate() {
        let size = if i < NEW { NEW_SIZE } else { OLD_SIZE };
        let mut group = ids.by_ref().take(size);
        if !pools.get(name).is_some_and(|p| {
            (p.last_export == 0) == (i < NEW) && group.all(|id| p.images.contains_key(id))
        }) {
            return Err(IngestError::StorageDetails(
                "画师归属、可用图片或导出历史已变化，请重新检查 Full 配额。".into(),
            ));
        }
    }
    Ok(())
}

pub struct ArtistStock {
    pub collection: usize,
    pub tag: String,
    pub total: usize,
    pub kept: usize,
    pub eligible: usize,
    pub old: bool,
}

#[derive(Default)]
pub struct Overview {
    pub artists: Vec<ArtistStock>,
    pub ready: [usize; 2],
    pub fifty: usize,
}

/// Inventory and Full estimates come from one read snapshot. Never touch image
/// files here. The export preview still verifies files and filtered text.
pub fn overview(repo: &SqliteCatalog, captions: bool) -> Result<Overview, IngestError> {
    let tx = storage(repo.connection.unchecked_transaction())?;
    let job = WorkflowJob {
        ids: repo
            .gallery_directory()?
            .into_iter()
            .map(|id| id as i64)
            .collect(),
        mode: if captions { "caption" } else { "tags" }.into(),
        ..Default::default()
    };
    let pools = pools(repo, &job)?;
    let ready = choose(&pools, |_| Ok(true))?.ready;
    let mut query = storage(tx.prepare(
        "WITH inventory AS (
             SELECT CASE WHEN c.provider='pixiv' THEN 'pixiv:' ELSE 'booru:' END || c.tag AS artist,
                    c.tag, min(c.id) AS collection_id, m.id, m.keep
             FROM collections c JOIN collection_media cm ON cm.collection_id=c.id
             JOIN media m ON m.id=cm.media_id
             WHERE c.category=1 AND NOT EXISTS (
                 SELECT 1 FROM agent_reviews r WHERE r.media_id=m.id AND r.decision='recycled')
             GROUP BY artist,m.id
         )
         SELECT artist,tag,min(collection_id),count(*),sum(keep)
         FROM inventory GROUP BY artist ORDER BY count(*) DESC,artist",
    ))?;
    let mut rows = storage(query.query([]))?;
    let mut artists = Vec::new();
    while let Some(row) = storage(rows.next())? {
        let key: String = storage(row.get(0))?;
        let pool = pools.get(&key);
        artists.push(ArtistStock {
            collection: storage(row.get(2))?,
            tag: storage(row.get(1))?,
            total: storage(row.get(3))?,
            kept: storage(row.get(4))?,
            eligible: pool.map_or(0, |p| p.images.len()),
            old: pool.is_some_and(|p| p.last_export > 0),
        });
    }
    Ok(Overview {
        fifty: artists.iter().filter(|a| a.total >= NEW_SIZE).count(),
        artists,
        ready,
    })
}
