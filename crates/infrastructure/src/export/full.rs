//! Fixed-size Full rounds. A completed export is the local proxy for training.
//! Selection runs in the preview worker. Persist the exact groups for resume.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub const NEW: usize = 12;
pub const OLD: usize = 120;
pub const NEW_SIZE: usize = 50;
pub const OLD_SIZE: usize = 20;
pub const TOTAL: usize = NEW * NEW_SIZE + OLD * OLD_SIZE;

/// Stable keys and selector order shared by regular and Full exports.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Text {
    Caption,
    #[default]
    Tags,
    Short,
    Long,
    Bbox,
    Core,
    MixedShort,
    MixedLong,
    Style,
}

impl Text {
    pub const ALL: [Self; 9] = [
        Self::Caption,
        Self::Tags,
        Self::Short,
        Self::Long,
        Self::Bbox,
        Self::Core,
        Self::MixedShort,
        Self::MixedLong,
        Self::Style,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Caption => "caption",
            Self::Tags => "tags",
            Self::Short => "short",
            Self::Long => "long",
            Self::Bbox => "bbox",
            Self::Core => "core",
            Self::MixedShort => "mixed_short",
            Self::MixedLong => "mixed_long",
            Self::Style => "style",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Caption => "自然语言",
            Self::Tags => "优化标签",
            Self::Short => "短描述",
            Self::Long => "长描述",
            Self::Bbox => "BBox 描述",
            Self::Core => "核心标签",
            Self::MixedShort => "核心 + 短互补",
            Self::MixedLong => "核心 + 长互补",
            Self::Style => "画风",
        }
    }

    pub fn structured(self) -> bool {
        !matches!(self, Self::Caption | Self::Tags)
    }

    pub fn from_key(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == value)
    }
}

mod sampling;
use sampling::{select_new, select_old, Candidate};

#[derive(Default)]
struct Pool {
    last_export: i64,
    last_full: i64,
    previous: BTreeSet<i64>,
    images: BTreeMap<i64, Candidate>,
}

type Pools = BTreeMap<String, Pool>;

fn pools(repo: &SqliteCatalog, job: &WorkflowJob) -> Result<Pools, IngestError> {
    let mut pools = Pools::new();
    // Look up prior exports across the entire catalog, even for a selection
    // containing only new images of an established artist.
    let mut history = storage(repo.connection.prepare(
        "SELECT id,json_extract(metadata,'$.full_artists'),json_extract(metadata,'$.ids')
         FROM workflow_jobs WHERE kind='export' AND json_extract(metadata,'$.state')='completed'
           AND json_array_length(metadata,'$.full_artists')=?1
           AND json_array_length(metadata,'$.ids')=?2 AND json_array_length(metadata,'$.accepted')=?2
           AND (SELECT count(DISTINCT value) FROM json_each(workflow_jobs.metadata,'$.ids'))=?2
           AND NOT EXISTS(SELECT value FROM json_each(workflow_jobs.metadata,'$.ids')
                          EXCEPT SELECT value FROM json_each(workflow_jobs.metadata,'$.accepted'))
         ORDER BY id DESC",
    ))?;
    let mut previous = storage(history.query([NEW + OLD, TOTAL]))?;
    while let Some(row) = storage(previous.next())? {
        let id: i64 = storage(row.get(0))?;
        let names: Vec<String> = storage(serde_json::from_str(&storage(row.get::<_, String>(1))?))?;
        let ids: Vec<i64> = storage(serde_json::from_str(&storage(row.get::<_, String>(2))?))?;
        let mut items = ids.into_iter();
        for (index, name) in names.into_iter().enumerate() {
            let group = items
                .by_ref()
                .take(if index < NEW { NEW_SIZE } else { OLD_SIZE })
                .collect::<BTreeSet<_>>();
            let pool = pools.entry(name).or_default();
            if pool.last_full == 0 {
                pool.last_full = id;
                pool.last_export = id;
                pool.previous = group;
            }
        }
    }
    let mut eras = BTreeMap::new();
    if let Some(db) = repo.connection.path().filter(|name| !name.is_empty()) {
        let reports =
            crate::catalog::style::all(Path::new(db)).map_err(IngestError::StorageDetails)?;
        for (name, report) in reports {
            let index = eras.entry(name).or_insert_with(BTreeMap::new);
            for (k, group) in report.groups.into_iter().enumerate() {
                for (id, sha) in group.members {
                    index.insert(id as i64, (sha, group.year.unwrap_or_default(), k + 1));
                }
            }
        }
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
                               WHERE r.media_id=m.id AND (r.decision='recycled' OR
                                     (r.decision='reject' AND r.image_sha256=json_extract(m.metadata,'$.sha256'))))
               AND ((?2 IN ('tags','caption') AND EXISTS (
                  SELECT 1 FROM text_artifacts t WHERE t.media_id=m.id
                           AND t.kind=?2 AND t.is_current=1 AND t.state='complete'
                           AND t.provenance NOT IN ('','local-normalization-v1')
                           AND trim(t.content,char(9,10,11,12,13,32))!=''))
               OR (?2='style' AND m.id IN (SELECT value FROM json_each(?3)))
               OR (?2 NOT IN ('tags','caption') AND EXISTS (
                SELECT 1 FROM media_quality q WHERE q.media_id=m.id
                AND CASE WHEN json_valid(q.provenance) THEN
                    json_extract(q.provenance,'$.image_sha256')=json_extract(m.metadata,'$.sha256')
                    AND coalesce(json_array_length(q.provenance,'$.review_reasons'),0)=0
                    AND CASE ?2
                        WHEN 'short' THEN trim(json_extract(q.provenance,'$.training.short_caption'))<>''
                        WHEN 'long' THEN trim(json_extract(q.provenance,'$.training.long_caption'))<>''
                        WHEN 'core' THEN json_array_length(q.provenance,'$.training.core_tags')>0
                        WHEN 'mixed_short' THEN json_array_length(q.provenance,'$.training.core_tags')>0
                            AND trim(json_extract(q.provenance,'$.training.short_complement'))<>''
                        WHEN 'mixed_long' THEN json_array_length(q.provenance,'$.training.core_tags')>0
                            AND trim(json_extract(q.provenance,'$.training.long_complement'))<>''
                        WHEN 'style' THEN json_array_length(q.provenance,'$.training.style_tags')>0
                            OR trim(json_extract(q.provenance,'$.training.style_caption'))<>''
                        WHEN 'bbox' THEN json_array_length(q.provenance,'$.training.instances')>0
                            AND (trim(json_extract(q.provenance,'$.training.short_caption'))<>''
                              OR (json_array_length(q.provenance,'$.training.core_tags')>0
                                AND trim(json_extract(q.provenance,'$.training.short_complement'))<>''))
                        ELSE 0 END
                ELSE 0 END)))
           AND NOT EXISTS(SELECT 1 FROM media_quality version WHERE version.media_id=m.id
                         AND json_extract(CASE WHEN json_valid(version.provenance) THEN version.provenance ELSE '{}' END,
                                  CASE WHEN ?2='tags' THEN '$.tags_image_sha256' ELSE '$.image_sha256' END)
                             <> json_extract(m.metadata,'$.sha256'))
         ), pool AS (
             SELECT id, max(last_job) AS last_job, max(eligible) AS eligible, count(DISTINCT nullif(last_job,0)) AS frequency
             FROM entries GROUP BY id
         )
         SELECT CASE WHEN c.provider='pixiv' THEN 'pixiv:' ELSE 'booru:' END || c.tag,
                p.id, p.last_job, p.eligible, p.frequency, json_extract(m.metadata,'$.sha256'),
                coalesce(json_extract(m.metadata,'$.post.created_at'),''),
                CASE WHEN json_extract(CASE WHEN json_valid(q.provenance) THEN q.provenance ELSE '{}' END,'$.image_sha256')=json_extract(m.metadata,'$.sha256')
                      AND json_type(q.provenance,'$.aesthetics.rating.aesthetic_score') IN ('integer','real')
                     THEN json_extract(q.provenance,'$.aesthetics.rating.aesthetic_score')
                     WHEN json_valid(r.report) AND json_type(r.report,'$.aesthetic') IN ('integer','real')
                     THEN json_extract(r.report,'$.aesthetic') END
         FROM pool p CROSS JOIN collection_media cm ON cm.media_id=p.id
         CROSS JOIN collections c ON c.id=cm.collection_id
         JOIN media m ON m.id=p.id
         LEFT JOIN media_quality q ON q.media_id=p.id
         LEFT JOIN agent_reviews r ON r.media_id=p.id AND r.image_sha256=json_extract(m.metadata,'$.sha256')
         WHERE c.category=1",
    ))?;
    let ids = storage(serde_json::to_string(&job.ids))?;
    let archived = if job.mode == "style" {
        storage(serde_json::to_string(&repo.style_notes().current_ids(repo)))?
    } else {
        "[]".into()
    };
    let mut rows = storage(query.query(rusqlite::params![ids, job.mode, archived]))?;
    while let Some(row) = storage(rows.next())? {
        let name: String = storage(row.get(0))?;
        let last: i64 = storage(row.get(2))?;
        let pool = pools.entry(name.clone()).or_default();
        pool.last_export = pool.last_export.max(last);
        if storage(row.get::<_, bool>(3))? {
            let id: i64 = storage(row.get(1))?;
            let sha: String = storage(row.get(5))?;
            let date: String = storage(row.get(6))?;
            let fallback = date
                .get(..4)
                .and_then(|v| v.parse::<u16>().ok())
                .filter(|y| (1800..=2200).contains(y))
                .unwrap_or_default();
            let (year, group) = eras
                .get(&name)
                .and_then(|m| m.get(&id))
                .filter(|(h, _, _)| h == &sha)
                .map_or((fallback, 0), |(_, yr, k)| (*yr, *k));
            pool.images.insert(
                id,
                Candidate {
                    last,
                    frequency: storage(row.get(4))?,
                    year,
                    group,
                    date,
                    score: storage(row.get::<_, Option<f64>>(7))?
                        .filter(|s| (0.0..=10.0).contains(s)),
                },
            );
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
            let group = if index == 0 {
                select_new(pool, &used, size, &mut usable)?
            } else {
                select_old(pool, &used, size, &mut usable)?
            };
            let repeats = group.iter().filter(|id| pool.images[id].last > 0).count();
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
    overview_for(repo, if captions { Text::Caption } else { Text::Tags })
}

pub fn overview_for(repo: &SqliteCatalog, text: Text) -> Result<Overview, IngestError> {
    let tx = storage(repo.connection.unchecked_transaction())?;
    let job = WorkflowJob {
        ids: repo
            .gallery_directory()?
            .into_iter()
            .map(|id| id as i64)
            .collect(),
        mode: text.key().into(),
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
        fifty: artists.iter().filter(|a| a.kept >= NEW_SIZE).count(),
        artists,
        ready,
    })
}
