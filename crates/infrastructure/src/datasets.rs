//! Virtual training sets reference existing media, not download collections.
//! All updates, invalidation events and membership changes commit together.
pub(crate) mod freeze;
pub mod intake;
mod text;
#[cfg(test)]
pub(crate) mod update_trace;
pub use text::{TextKind, TextOverride};

use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_domain::ingest::StoredMedia;
use bdm_ports::IngestError;
use rmcp::schemars;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path};

type Result<T> = std::result::Result<T, IngestError>;

/// No v7 rewrite. These objects are installed together on first write.
/// A legacy client journals deletes BEFORE touching files. Reject its intent
/// here: an FK on media alone could be checked too late to save the original.
const OBJECTS: &[(&str, &str)] = &[
    (
        "virtual_datasets",
        "CREATE TABLE virtual_datasets (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL UNIQUE CHECK(length(name)>0),
        description TEXT NOT NULL,
        trigger_word TEXT NOT NULL,
        cover_media_id INTEGER,
        revision INTEGER NOT NULL CHECK(revision>0)
    )",
    ),
    (
        "virtual_dataset_members",
        "CREATE TABLE virtual_dataset_members (
        dataset_id INTEGER NOT NULL REFERENCES virtual_datasets(id) ON DELETE CASCADE,
        media_id INTEGER NOT NULL REFERENCES media(id) ON DELETE RESTRICT,
        PRIMARY KEY(dataset_id,media_id)
    ) WITHOUT ROWID",
    ),
    (
        "virtual_dataset_refs",
        "CREATE INDEX virtual_dataset_refs ON virtual_dataset_members(media_id,dataset_id)",
    ),
    (
        "virtual_dataset_changes",
        "CREATE TABLE virtual_dataset_changes (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        dataset_id INTEGER NOT NULL,
        revision INTEGER NOT NULL,
        action TEXT NOT NULL,
        changed_count INTEGER NOT NULL
    )",
    ),
    (
        "virtual_dataset_protect",
        "CREATE TRIGGER virtual_dataset_protect BEFORE INSERT ON deletion_journal
        WHEN EXISTS(SELECT 1 FROM virtual_dataset_members WHERE media_id=NEW.media_id)
        BEGIN SELECT RAISE(ABORT,'dataset_member_in_use'); END",
    ),
    (
        "virtual_dataset_no_pending",
        "CREATE TRIGGER virtual_dataset_no_pending BEFORE INSERT ON virtual_dataset_members
        WHEN EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=NEW.media_id)
        BEGIN SELECT RAISE(ABORT,'media_pending_deletion'); END",
    ),
];

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub trigger_word: String,
}

/// Omitted fields are preserved. Empty strings explicitly clear optional fields.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MetadataPatch {
    pub name: Option<String>,
    pub description: Option<String>,
    pub trigger_word: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(extend("type" = "object"))]
pub enum Command {
    List {
        #[serde(default)]
        after_id: i64,
    },
    /// Subsequent pages must echo the revision from the first page.
    Get {
        dataset_id: i64,
        #[serde(default)]
        after_media_id: i64,
        expected_revision: Option<i64>,
    },
    /// Resolve a member field against the current catalog text without writing a TXT.
    MemberText {
        dataset_id: i64,
        media_id: i64,
        kind: TextKind,
    },
    /// Replace only this member field. Echo both revisions from member_text.
    SetMemberText {
        dataset_id: i64,
        media_id: i64,
        kind: TextKind,
        expected_revision: i64,
        expected_text_revision: String,
        text: TextOverride,
    },
    /// Bounded invalidation feed. A gap requires a fresh list and member pages.
    Changes {
        after_seq: i64,
    },
    Create {
        metadata: Metadata,
    },
    /// Patch metadata without touching the cover or omitted fields.
    Update {
        dataset_id: i64,
        expected_revision: i64,
        metadata: MetadataPatch,
    },
    /// Up to 256 distinct member changes per transaction.
    Members {
        dataset_id: i64,
        expected_revision: i64,
        #[serde(default)]
        add: Vec<i64>,
        #[serde(default)]
        remove: Vec<i64>,
    },
    Cover {
        dataset_id: i64,
        expected_revision: i64,
        media_id: i64,
    },
    ClearCover {
        dataset_id: i64,
        expected_revision: i64,
    },
    /// Copy metadata and references. Never copy original files.
    Copy {
        dataset_id: i64,
        expected_revision: i64,
        name: String,
    },
    /// Delete only this virtual set and its references, never media or files.
    Delete {
        dataset_id: i64,
        expected_revision: i64,
    },
}
impl Command {
    pub fn read_only(&self) -> bool {
        matches!(
            self,
            Self::List { .. } | Self::Get { .. } | Self::Changes { .. } | Self::MemberText { .. }
        )
    }
}

fn err(code: &'static str, message: &'static str) -> IngestError {
    IngestError::Feedback {
        code,
        message,
        next: None,
    }
}
fn invalid() -> IngestError {
    err("invalid_arguments","Check the dataset operation, positive IDs, bounded metadata and disjoint member selection.")
}
fn incompatible() -> IngestError {
    err(
        "dataset_schema_mismatch",
        "Do not modify this catalog: incompatible or partial virtual dataset extension.",
    )
}
fn initialized(db: &Connection, write: bool) -> Result<bool> {
    // A long-lived desktop connection could predate an upgrade by another
    // process. Never mutate a future schema or assume FK cascading is active.
    let version: i64 = storage(db.pragma_query_value(None, "user_version", |r| r.get(0)))?;
    let fks: bool = storage(db.pragma_query_value(None, "foreign_keys", |r| r.get(0)))?;
    if version != 7 || !fks {
        return Err(incompatible());
    }
    let mut present = 0;
    let mut q = storage(db.prepare("SELECT sql FROM sqlite_schema WHERE name=?1 COLLATE NOCASE"))?;
    for (name, sql) in OBJECTS {
        let found: Option<String> = storage(q.query_row([name], |r| r.get(0)).optional())?;
        if let Some(found) = found {
            if found != *sql {
                return Err(incompatible());
            }
            present += 1;
        }
    }
    drop(q);
    if present == OBJECTS.len() {
        return Ok(true);
    }
    if present != 0 || text::installed(db)? {
        return Err(incompatible());
    }
    if write {
        for (_, sql) in OBJECTS {
            storage(db.execute_batch(sql))?;
        }
    }
    Ok(write)
}
fn head(db: &Connection) -> Result<i64> {
    storage(db.query_row(
        "SELECT coalesce(max(seq),0) FROM virtual_dataset_changes",
        [],
        |r| r.get(0),
    ))
}
fn check(db: &Connection, id: i64, expected: Option<i64>) -> Result<i64> {
    if id <= 0 {
        return Err(invalid());
    }
    let current: i64 = storage(
        db.query_row(
            "SELECT revision FROM virtual_datasets WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .optional(),
    )?
    .ok_or_else(|| err("dataset_not_found", "Virtual dataset no longer exists."))?;
    if expected.is_some_and(|v| v != current) {
        return Err(err(
            "dataset_conflict",
            "Dataset changed; reload before applying or continuing a page.",
        ));
    }
    Ok(current)
}

const SUMMARY: &str = "SELECT d.id,d.name,d.description,d.trigger_word,d.cover_media_id,d.revision,
    (SELECT count(*) FROM virtual_dataset_members m WHERE m.dataset_id=d.id)
    FROM virtual_datasets d";
fn summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"dataset_id":row.get::<_,i64>(0)?,"metadata":{"name":row.get::<_,String>(1)?,
        "description":row.get::<_,String>(2)?,"trigger_word":row.get::<_,String>(3)?},
        "cover_media_id":row.get::<_,Option<i64>>(4)?,"revision":row.get::<_,i64>(5)?,
        "member_count":row.get::<_,i64>(6)?}),
    )
}
fn query(db: &Connection, root: &Path, cmd: Command, exists: bool) -> Result<Value> {
    let seq = if exists { head(db)? } else { 0 };
    match cmd {
        Command::List { after_id } if after_id >= 0 => {
            let mut rows: Vec<Value> = if exists {
                let mut q = storage(
                    db.prepare(&format!("{SUMMARY} WHERE d.id>?1 ORDER BY d.id LIMIT 33")),
                )?;
                storage(
                    q.query_map([after_id], summary)
                        .and_then(|rows| rows.collect()),
                )?
            } else {
                Vec::new()
            };
            let next = (rows.len() > 32).then(|| rows[31]["dataset_id"].clone());
            rows.truncate(32);
            Ok(json!({"datasets":rows,"seq":seq,"next_after_id":next}))
        }
        Command::Get {
            dataset_id,
            after_media_id,
            expected_revision,
        } if after_media_id >= 0 && (after_media_id == 0 || expected_revision.is_some()) => {
            if !exists {
                return Err(err("dataset_not_found", "Virtual dataset not found."));
            }
            check(db, dataset_id, expected_revision)?;
            let data =
                storage(db.query_row(&format!("{SUMMARY} WHERE d.id=?1"), [dataset_id], summary))?;
            let mut q=storage(db.prepare("SELECT media_id FROM virtual_dataset_members WHERE dataset_id=?1 AND media_id>?2 ORDER BY media_id LIMIT 129"))?;
            let mut ids: Vec<i64> = storage(
                q.query_map(params![dataset_id, after_media_id], |r| r.get(0))
                    .and_then(|rows| rows.collect()),
            )?;
            let next = (ids.len() > 128).then(|| ids[127]);
            ids.truncate(128);
            Ok(json!({"dataset":data,"media_ids":ids,"seq":seq,"next_after_media_id":next}))
        }
        Command::MemberText {
            dataset_id,
            media_id,
            kind,
        } => {
            if !exists {
                return Err(err("dataset_not_found", "Virtual dataset not found."));
            }
            let revision = check(db, dataset_id, None)?;
            text::Member::new(dataset_id, media_id, kind, revision).read(db, root, seq)
        }
        Command::Changes { after_seq } if after_seq >= 0 => {
            let first: i64 = if exists {
                storage(db.query_row(
                    "SELECT coalesce(min(seq),0) FROM virtual_dataset_changes",
                    [],
                    |r| r.get(0),
                ))?
            } else {
                0
            };
            let gap = after_seq > seq || after_seq < first - 1;
            let mut changes = Vec::new();
            if exists && !gap {
                let mut q=storage(db.prepare("SELECT seq,dataset_id,revision,action,changed_count FROM virtual_dataset_changes WHERE seq>?1 ORDER BY seq LIMIT 64"))?;
                changes = storage(
                    q.query_map([after_seq], |r| {
                        Ok(json!({"seq":r.get::<_,i64>(0)?,
                    "dataset_id":r.get::<_,i64>(1)?,"revision":r.get::<_,i64>(2)?,
                    "action":r.get::<_,String>(3)?,"changed_count":r.get::<_,i64>(4)?}))
                    })
                    .and_then(|rows| rows.collect()),
                )?;
            }
            let cursor = changes
                .last()
                .map(|v| v["seq"].clone())
                .unwrap_or(json!(seq));
            Ok(
                json!({"changes":changes,"head_seq":seq,"next_after_seq":cursor,"refresh_required":gap}),
            )
        }
        _ => Err(invalid()),
    }
}
fn validate_meta(db: &Connection, meta: &Metadata, id: i64) -> Result<()> {
    if meta.name.trim().is_empty()
        || meta.name != meta.name.trim()
        || meta.name.len() > 256
        || meta.name.chars().any(char::is_control)
        || meta.description.len() > 2048
        || meta.description.contains('\0')
        || meta.trigger_word.len() > 256
        || meta.trigger_word.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    let taken: bool = storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM virtual_datasets WHERE name=?1 AND id<>?2)",
        params![meta.name, id],
        |r| r.get(0),
    ))?;
    if taken {
        return Err(err("dataset_name_taken", "Choose an unused dataset name."));
    }
    Ok(())
}
fn notify(db: &Connection, id: i64, revision: i64, action: &str, count: usize) -> Result<Value> {
    storage(db.execute("INSERT INTO virtual_dataset_changes(dataset_id,revision,action,changed_count) VALUES(?1,?2,?3,?4)",params![id,revision,action,count]))?;
    let seq = db.last_insert_rowid();
    storage(db.execute(
        "DELETE FROM virtual_dataset_changes WHERE seq<=?1",
        [seq - 512],
    ))?;
    Ok(
        json!({"dataset_id":id,"revision":revision,"seq":seq,"changed":true,"changed_count":count,"action":action}),
    )
}
fn create(db: &Connection, meta: Metadata) -> Result<i64> {
    validate_meta(db, &meta, 0)?;
    storage(db.execute(
        "INSERT INTO virtual_datasets(name,description,trigger_word,revision) VALUES(?1,?2,?3,1)",
        params![meta.name, meta.description, meta.trigger_word],
    ))?;
    Ok(db.last_insert_rowid())
}

fn available_media(db: &Connection, root: &Path, media_id: i64) -> Result<StoredMedia> {
    let row: Option<String> = storage(
        db.query_row(
            "SELECT metadata FROM media WHERE id=?1
             AND NOT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=?1)",
            [media_id],
            |r| r.get(0),
        )
        .optional(),
    )?;
    let item: StoredMedia =
        storage(serde_json::from_str(&row.ok_or_else(|| {
            err("media_unavailable", "Media not found or pending deletion.")
        })?))?;
    if !item.path.is_file() || !item.path.canonicalize().is_ok_and(|p| p.starts_with(root)) {
        return Err(err(
            "media_unavailable",
            "Member must be in the configured library.",
        ));
    }
    Ok(item)
}

fn patch_members(
    db: &Connection,
    root: &Path,
    id: i64,
    add: Vec<i64>,
    remove: Vec<i64>,
) -> Result<usize> {
    let n = add.len() + remove.len();
    let add: BTreeSet<_> = add.into_iter().collect();
    let remove: BTreeSet<_> = remove.into_iter().collect();
    if !(1..=256).contains(&n)
        || n != add.len() + remove.len()
        || !add.is_disjoint(&remove)
        || add.iter().chain(remove.iter()).any(|i| *i <= 0)
    {
        return Err(invalid());
    }
    let root = if !add.is_empty() {
        storage(root.canonicalize())?
    } else {
        root.to_path_buf()
    };
    let mut changed = 0;
    for media_id in add {
        available_media(db, &root, media_id)?;
        changed += storage(db.execute(
            "INSERT INTO virtual_dataset_members(dataset_id,media_id) VALUES(?1,?2)
             ON CONFLICT(dataset_id,media_id) DO NOTHING",
            params![id, media_id],
        ))?;
    }
    let check_text = !remove.is_empty() && text::installed(db)?;
    for media_id in remove {
        if check_text {
            text::ensure_reset(db, id, Some(media_id))?;
        }
        changed += storage(db.execute(
            "DELETE FROM virtual_dataset_members WHERE dataset_id=?1 AND media_id=?2",
            params![id, media_id],
        ))?;
        storage(db.execute(
            "UPDATE virtual_datasets SET cover_media_id=NULL WHERE id=?1 AND cover_media_id=?2",
            params![id, media_id],
        ))?;
    }
    Ok(changed)
}
fn mutate(db: &Connection, root: &Path, cmd: Command) -> Result<Value> {
    use Command::*;
    let (id, revision) = match &cmd {
        Create { .. } => (0, 0),
        Update {
            dataset_id,
            expected_revision,
            ..
        }
        | SetMemberText {
            dataset_id,
            expected_revision,
            ..
        }
        | Members {
            dataset_id,
            expected_revision,
            ..
        }
        | Cover {
            dataset_id,
            expected_revision,
            ..
        }
        | ClearCover {
            dataset_id,
            expected_revision,
        }
        | Copy {
            dataset_id,
            expected_revision,
            ..
        }
        | Delete {
            dataset_id,
            expected_revision,
        } => (
            *dataset_id,
            check(db, *dataset_id, Some(*expected_revision))?,
        ),
        _ => return Err(invalid()),
    };
    let next = revision.checked_add(1).ok_or_else(invalid)?;
    let (action, changed) = match cmd {
        Create { metadata } => return notify(db, create(db, metadata)?, 1, "create", 0),
        Copy { name, .. } => {
            let (description, trigger_word, cover): (String,String,Option<i64>) = storage(db.query_row(
                "SELECT description,trigger_word,cover_media_id FROM virtual_datasets WHERE id=?1",
                [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
            ))?;
            let new_id = create(db, Metadata { name, description, trigger_word })?;
            let count = storage(db.execute(
                "INSERT INTO virtual_dataset_members(dataset_id,media_id)
                 SELECT ?1,media_id FROM virtual_dataset_members WHERE dataset_id=?2",
                params![new_id,id],
            ))?;
            storage(db.execute(
                "UPDATE virtual_datasets SET cover_media_id=?1 WHERE id=?2",
                params![cover,new_id],
            ))?;
            return notify(db, new_id, 1, "copy", count);
        }
        SetMemberText {media_id, kind, expected_text_revision, text, ..} => {
            let member = text::Member::new(id, media_id, kind, revision);
            ("set_member_text", member.write(db, root, &expected_text_revision, text)?)
        }
        Delete { .. } => {
            if text::installed(db)? {
                text::ensure_reset(db, id, None)?;
            }
            let count:usize = storage(db.query_row(
                "SELECT count(*) FROM virtual_dataset_members WHERE dataset_id=?1",
                [id], |r|r.get(0),
            ))?;
            storage(db.execute("DELETE FROM virtual_datasets WHERE id=?1",[id]))?;
            return notify(db,id,next,"delete",count);
        }
        Members { add,remove,.. } => ("members",patch_members(db,root,id,add,remove)?),
        Update { metadata:patch,.. } => {
            let mut data = storage(db.query_row(
                "SELECT name,description,trigger_word FROM virtual_datasets WHERE id=?1",
                [id], |r|Ok(Metadata{name:r.get(0)?, description:r.get(1)?, trigger_word:r.get(2)?})
            ))?;
            if let Some(name)=patch.name { data.name=name; }
            if let Some(description)=patch.description { data.description=description; }
            if let Some(trigger_word)=patch.trigger_word { data.trigger_word=trigger_word; }
            validate_meta(db,&data,id)?;
            let changed = storage(db.execute(
                "UPDATE virtual_datasets SET name=?2,description=?3,trigger_word=?4
                 WHERE id=?1 AND (name<>?2 OR description<>?3 OR trigger_word<>?4)",
                params![id,data.name,data.description,data.trigger_word],
            ))?;
            ("update",changed)
        }
        Cover { media_id,.. } => {
            let member:bool = storage(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM virtual_dataset_members WHERE dataset_id=?1 AND media_id=?2)",
                params![id,media_id], |r|r.get(0),
            ))?;
            if !member {return Err(err("not_a_member","Choose a member as cover."));}
            let changed = storage(db.execute(
                "UPDATE virtual_datasets SET cover_media_id=?1 WHERE id=?2 AND cover_media_id IS NOT ?1",
                params![media_id,id],
            ))?;
            ("cover",changed)
        }
        ClearCover { .. } => ("clear_cover",storage(db.execute(
            "UPDATE virtual_datasets SET cover_media_id=NULL WHERE id=?1 AND cover_media_id IS NOT NULL",
            [id],
        ))?),
        _ => return Err(invalid())
    };
    if changed == 0 {
        return Ok(
            json!({"dataset_id":id,"revision":revision,"seq":head(db)?,"changed":false,"changed_count":0}),
        );
    }
    storage(db.execute(
        "UPDATE virtual_datasets SET revision=?1 WHERE id=?2",
        params![next, id],
    ))?;
    notify(db, id, next, action, changed)
}

fn member_catalog_fence(path: &Path, identity: (u64, u64, std::time::SystemTime)) -> Result<()> {
    if crate::agent::CatalogObserver::file_identity(path) == Some(identity) {
        Ok(())
    } else {
        Err(err(
            "catalog_identity_changed",
            "Reopen the selected library before editing member text.",
        ))
    }
}

impl SqliteCatalog {
    /// The catalog is the metadata scope. Membership never reads image bytes.
    /// New references are restricted to files inside the host's library root.
    pub fn dataset(&mut self, library_root: &Path, command: Command) -> Result<Value> {
        self.dataset_transaction(library_root, command, || Ok(()), false)
    }

    /// Local desktop editor only: use a no-replay connection and refuse a
    /// replaced catalog both before using the pinned connection and before
    /// committing. This is not a cross-platform lock on the OS path.
    /// A successful write returns the member value from the same transaction.
    pub fn dataset_member_text_action(
        path: &Path,
        identity: (u64, u64, std::time::SystemTime),
        library_root: &Path,
        command: Command,
    ) -> Result<Value> {
        if !matches!(
            command,
            Command::MemberText { .. } | Command::SetMemberText { .. }
        ) {
            return Err(invalid());
        }
        let fence = || member_catalog_fence(path, identity);
        fence()?;
        let mut repo = Self::connect_existing_metadata(path, command.read_only())?;
        repo.dataset_transaction(library_root, command, fence, true)
    }

    fn dataset_transaction(
        &mut self,
        library_root: &Path,
        command: Command,
        fence: impl Fn() -> Result<()>,
        member_readback: bool,
    ) -> Result<Value> {
        let write = !command.read_only();
        let readback = match &command {
            Command::SetMemberText {
                dataset_id,
                media_id,
                kind,
                ..
            } if member_readback => Some(Command::MemberText {
                dataset_id: *dataset_id,
                media_id: *media_id,
                kind: *kind,
            }),
            _ => None,
        };
        #[cfg(test)]
        update_trace::phase("transaction_begin");
        let tx = storage(self.connection.transaction_with_behavior(if write {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        }))?;
        fence()?;
        #[cfg(test)]
        update_trace::phase("dataset_schema");
        let exists = initialized(&tx, write)?;
        #[cfg(test)]
        update_trace::phase("dataset_operation");
        let response = if write {
            let response = mutate(&tx, library_root, command)?;
            if let Some(command) = readback {
                query(&tx, library_root, command, true)?
            } else {
                response
            }
        } else {
            query(&tx, library_root, command, exists)?
        };
        fence()?;
        #[cfg(test)]
        update_trace::phase("transaction_commit");
        storage(tx.commit())?;
        Ok(response)
    }
}

#[cfg(test)]
mod tests;
