//! Record the exact fields changed inside the writer's own transaction.
//! Restore is a new change, never a rewrite of a previous receipt.
use super::jobs;
use crate::{ai::AnnotationDetails, catalog::SqliteCatalog, ingest::storage};
use bdm_domain::ingest::StoredMedia;
use bdm_ports::IngestError;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

mod restore;
mod sidecars;
pub use restore::{apply, preview, Disposition, Plan, Report, Row, Selection, Target};
#[cfg(test)]
mod tests;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS annotation_versions(
 seq INTEGER PRIMARY KEY AUTOINCREMENT, media_id INTEGER NOT NULL, sha TEXT NOT NULL,
 job INTEGER, actor TEXT NOT NULL, automated INTEGER NOT NULL, field TEXT NOT NULL,
 previous TEXT NOT NULL, saved TEXT NOT NULL, operation INTEGER, at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
CREATE INDEX IF NOT EXISTS annotation_by_media ON annotation_versions(media_id,field,seq);
CREATE INDEX IF NOT EXISTS annotation_by_job ON annotation_versions(job,seq);
CREATE TABLE IF NOT EXISTS annotation_locks(
 media_id INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE, field TEXT NOT NULL,
 locked INTEGER NOT NULL, revision INTEGER NOT NULL, PRIMARY KEY(media_id,field));
CREATE TABLE IF NOT EXISTS annotation_rollbacks(
 id INTEGER PRIMARY KEY AUTOINCREMENT, request TEXT UNIQUE NOT NULL,
 target TEXT NOT NULL, report TEXT, at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
";

type Result<T> = std::result::Result<T, IngestError>;

pub(crate) fn installed(db: &Connection) -> Result<bool> {
    storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='annotation_versions')",
        [],
        |r| r.get(0),
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Tags,
    Caption,
    Short,
    Long,
    Complement,
    Core,
    Style,
    Boxes,
    Aesthetic,
}

pub const FIELDS: [Field; 9] = [
    Field::Tags,
    Field::Caption,
    Field::Short,
    Field::Long,
    Field::Complement,
    Field::Core,
    Field::Style,
    Field::Boxes,
    Field::Aesthetic,
];

impl Field {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tags => "优化标签",
            Self::Caption => "自然语言",
            Self::Short => "短描述",
            Self::Long => "长描述",
            Self::Complement => "互补描述",
            Self::Core => "核心标签",
            Self::Style => "画风",
            Self::Boxes => "BBox",
            Self::Aesthetic => "美学评分",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Tags => "tags",
            Self::Caption => "caption",
            Self::Short => "short",
            Self::Long => "long",
            Self::Complement => "complement",
            Self::Core => "core",
            Self::Style => "style",
            Self::Boxes => "boxes",
            Self::Aesthetic => "aesthetic",
        }
    }

    fn text(self) -> bool {
        matches!(self, Self::Tags | Self::Caption)
    }

    fn same(self, a: &Value, b: &Value) -> bool {
        if self.text() {
            a["content"] == b["content"]
        } else {
            a == b
        }
    }
}

pub fn describe(field: Field, value: &Value) -> String {
    if field.text() {
        return value["content"].as_str().unwrap_or_default().to_owned();
    }
    if value.is_null() {
        return String::new();
    }
    if let Some(s) = value.as_str() {
        return s.to_owned();
    }
    if field == Field::Style {
        return [
            value["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", "),
            value["description"].as_str().unwrap_or_default().to_owned(),
        ]
        .join("\n")
        .trim()
        .to_owned();
    }
    if matches!(field, Field::Core | Field::Complement) {
        let parts = value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        return parts.join(if field == Field::Core { ", " } else { "\n" });
    }
    serde_json::to_string_pretty(value).unwrap_or_default()
}

#[derive(Clone, Default)]
pub(crate) struct Source {
    pub job: Option<i64>,
    pub actor: String,
    pub automated: bool,
    operation: Option<i64>,
}

impl Source {
    pub(crate) fn job(id: i64, actor: &str, automated: bool) -> Self {
        Self {
            job: Some(id),
            actor: actor.chars().take(96).collect(),
            automated,
            operation: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    id: i64,
    sha: String,
    fields: BTreeMap<Field, Value>,
    details: AnnotationDetails,
    score: Option<f64>,
}

impl Snapshot {
    pub(crate) fn read(db: &Connection, id: i64) -> Result<Self> {
        let (sha, raw, score): (String, Option<String>, Option<f64>) = storage(db.query_row(
            "SELECT json_extract(m.metadata,'$.sha256'),q.provenance,q.aesthetic
             FROM media m LEFT JOIN media_quality q ON q.media_id=m.id WHERE m.id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ))?;
        let details = raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<AnnotationDetails>(s).ok())
            .unwrap_or_default();
        let t = details.training.clone().unwrap_or_default();
        let mut fields = BTreeMap::from([
            (Field::Tags, Value::Null),
            (Field::Caption, Value::Null),
            (Field::Short, json!(t.short_caption)),
            (Field::Long, json!(t.long_caption)),
            (
                Field::Complement,
                json!([t.short_complement, t.long_complement]),
            ),
            (Field::Core, json!(t.core_tags)),
            (
                Field::Style,
                json!({"tags":t.style_tags,"description":t.style_caption}),
            ),
            (
                Field::Boxes,
                json!({"instances":t.instances,"layout":t.expression_sheet,
                "text":details.text_regions,"visual":details.visual_regions,"special":details.special_elements}),
            ),
            (
                Field::Aesthetic,
                json!({"score":score,"review":details.aesthetics}),
            ),
        ]);
        let mut query = storage(db.prepare(
            "SELECT kind,content,state,reviewed,provenance FROM text_artifacts WHERE media_id=?1 AND is_current=1",
        ))?;
        let mut rows = storage(query.query([id]))?;
        while let Some(r) = storage(rows.next())? {
            let key = match storage(r.get::<_, String>(0))?.as_str() {
                "tags" => Field::Tags,
                "caption" => Field::Caption,
                _ => continue,
            };
            fields.insert(
                key,
                json!({"content":storage(r.get::<_,String>(1))?,
                "state":storage(r.get::<_,String>(2))?, "reviewed":storage(r.get::<_,bool>(3))?,
                "provenance":storage(r.get::<_,String>(4))?}),
            );
        }
        Ok(Self {
            id,
            sha,
            fields,
            details,
            score,
        })
    }

    pub(crate) fn record(self, db: &Connection, source: &Source) -> Result<usize> {
        let new = Self::read(db, self.id)?;
        if self.sha != new.sha || db.is_autocommit() {
            return Err(IngestError::Integrity);
        }
        let mut count = 0;
        for (field, old) in self.fields {
            let value = &new.fields[&field];
            if field.same(&old, value) {
                continue;
            }
            if count == 0 {
                storage(db.execute_batch(SCHEMA))?;
            }
            if lock_state(db, self.id, field)?.0 {
                return Err(super::contract::feedback(
                    "annotation_conflict",
                    "This field is locked. Leave it unchanged.",
                    None,
                ));
            }
            let actor = if source.actor.is_empty() {
                "本地修改"
            } else {
                &source.actor
            };
            // A fresh annotation after a crop may replace an old bundle. Never
            // attribute the displaced geometry to the new pixels.
            let origin = if field == Field::Tags {
                self.details.tags_image_sha256.as_ref()
            } else {
                self.details.image_sha256.as_ref()
            };
            let old = match origin {
                Some(hash) if hash != &self.sha && !old.is_null() => {
                    json!({"previous_pixels":hash,"value":old})
                }
                _ => old,
            };
            storage(db.execute("INSERT INTO annotation_versions(media_id,sha,job,actor,automated,field,previous,saved,operation)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",params![self.id,self.sha,source.job,actor,source.automated,field.key(),
                old.to_string(),value.to_string(),source.operation]))?;
            count += 1;
        }
        Ok(count)
    }
}

fn lock_state(db: &Connection, id: i64, field: Field) -> Result<(bool, i64)> {
    Ok(storage(
        db.query_row(
            "SELECT locked,revision FROM annotation_locks WHERE media_id=?1 AND field=?2",
            params![id, field.key()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional(),
    )?
    .unwrap_or_default())
}

pub fn set_lock(
    repo: &mut SqliteCatalog,
    id: i64,
    sha: &str,
    field: Field,
    locked: bool,
    revision: i64,
) -> Result<()> {
    let tx = storage(
        repo.connection
            .transaction_with_behavior(TransactionBehavior::Immediate),
    )?;
    storage(tx.execute_batch(SCHEMA))?;
    super::recycle::require_active(&tx, id)?;
    if Snapshot::read(&tx, id)?.sha != sha || lock_state(&tx, id, field)?.1 != revision {
        return Err(IngestError::Integrity);
    }
    storage(tx.execute(
        "INSERT INTO annotation_locks VALUES(?1,?2,?3,1) ON CONFLICT(media_id,field)
         DO UPDATE SET locked=excluded.locked,revision=revision+1 WHERE locked!=excluded.locked",
        params![id, field.key(), locked],
    ))?;
    storage(tx.commit())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Version {
    pub seq: i64,
    pub media: i64,
    pub sha: String,
    pub previous_pixels: Option<String>,
    pub job: Option<i64>,
    pub actor: String,
    pub automated: bool,
    pub field: Field,
    pub before: Value,
    pub saved: Value,
    pub operation: Option<i64>,
    pub at: String,
}

fn versions(db: &Connection, filter: &str, id: i64) -> Result<Vec<Version>> {
    if !installed(db)? {
        return Ok(Vec::new());
    }
    let mut q = storage(db.prepare(&format!(
        "SELECT seq,media_id,sha,job,actor,automated,field,previous,saved,operation,at
         FROM annotation_versions WHERE {filter}=?1 ORDER BY seq DESC"
    )))?;
    let mut rows = storage(q.query([id]))?;
    let mut result = Vec::new();
    while let Some(r) = storage(rows.next())? {
        let key = storage(r.get::<_, String>(6))?;
        let field = FIELDS
            .iter()
            .find(|f| f.key() == key)
            .copied()
            .ok_or(IngestError::Integrity)?;
        let parse = |i: usize| -> Result<Value> {
            storage(serde_json::from_str(&storage(r.get::<_, String>(i))?))
        };
        let mut before = parse(7)?;
        let previous_pixels = before["previous_pixels"].as_str().map(str::to_owned);
        if previous_pixels.is_some() {
            before = before["value"].take();
        }
        result.push(Version {
            seq: storage(r.get(0))?,
            media: storage(r.get(1))?,
            sha: storage(r.get(2))?,
            job: storage(r.get(3))?,
            actor: storage(r.get(4))?,
            automated: storage(r.get(5))?,
            field,
            previous_pixels,
            before,
            saved: parse(8)?,
            operation: storage(r.get(9))?,
            at: storage(r.get(10))?,
        });
    }
    Ok(result)
}

pub struct Timeline {
    pub changes: Vec<Version>,
    pub sha: String,
    pub current: BTreeMap<Field, Value>,
    pub locks: BTreeMap<Field, (bool, i64)>,
}

pub fn timeline(repo: &SqliteCatalog, id: i64) -> Result<Timeline> {
    let tx = storage(repo.connection.unchecked_transaction())?;
    let changes = versions(&tx, "media_id", id)?;
    let snapshot = Snapshot::read(&tx, id)?;
    let mut locks = BTreeMap::new();
    if installed(&tx)? {
        for field in FIELDS {
            locks.insert(field, lock_state(&tx, id, field)?);
        }
    }
    Ok(Timeline {
        changes,
        sha: snapshot.sha,
        current: snapshot.fields,
        locks,
    })
}
