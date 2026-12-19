//! A sparse overlay, not a second set of global artifacts or sidecars.
//! Missing row = inherit; empty UTF-8 value = intentionally blank.
use super::{available_media, err, incompatible, invalid, storage, Result};
use rmcp::schemars;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

const TABLE: &str = "CREATE TABLE virtual_dataset_text (
    dataset_id INTEGER NOT NULL,
    media_id INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('tags','caption')),
    content TEXT NOT NULL CHECK(length(CAST(content AS BLOB))<=65536),
    based_on TEXT NOT NULL CHECK(length(based_on)=64),
    PRIMARY KEY(dataset_id,media_id,kind),
    FOREIGN KEY(dataset_id,media_id) REFERENCES virtual_dataset_members(dataset_id,media_id) ON DELETE RESTRICT
) WITHOUT ROWID";

pub(super) fn installed(db: &Connection) -> Result<bool> {
    let sql: Option<String> = storage(
        db.query_row(
            "SELECT sql FROM sqlite_schema WHERE name='virtual_dataset_text' COLLATE NOCASE",
            [],
            |row| row.get(0),
        )
        .optional(),
    )?;
    match sql.as_deref() {
        Some(TABLE) => Ok(true),
        Some(_) => Err(incompatible()),
        None => Ok(false),
    }
}

// Old hosts with foreign keys enabled are also fenced by ON DELETE RESTRICT.
pub(super) fn ensure_reset(db: &Connection, id: i64, media: Option<i64>) -> Result<()> {
    let exists: bool = match media {
        Some(m) => storage(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM virtual_dataset_text WHERE dataset_id=?1 AND media_id=?2)",
            params![id, m],
            |row| row.get(0),
        ))?,
        None => storage(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM virtual_dataset_text WHERE dataset_id=?1)",
            [id],
            |row| row.get(0),
        ))?,
    };
    if exists {
        return Err(err("dataset_text_in_use", "Review member text and explicitly restore inheritance before removing members or deleting their dataset."));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextKind {
    Caption,
    Tags,
}
impl TextKind {
    fn key(self) -> &'static str {
        match self {
            Self::Caption => "caption",
            Self::Tags => "tags",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum TextOverride {
    /// Explicitly remove the local value and follow future global changes.
    Inherit {},
    /// Keep this field empty even when a global value exists.
    Blank {},
    /// Non-whitespace UTF-8 text, up to 65536 bytes. Kept verbatim.
    Custom { content: String },
}

#[derive(Serialize)]
struct Global {
    id: i64,
    content: String,
    state: String,
    reviewed: bool,
}

struct View {
    image_sha256: String,
    installed: bool,
    global: Option<Global>,
    local: Option<(String, String)>,
    source_revision: String,
    text_revision: String,
}

#[derive(Serialize)]
pub(super) struct Member {
    dataset_id: i64,
    media_id: i64,
    kind: TextKind,
    revision: i64,
}

fn digest(input: impl Serialize) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(storage(serde_json::to_vec(&input))?)
    ))
}

impl Member {
    pub(super) fn new(dataset_id: i64, media_id: i64, kind: TextKind, revision: i64) -> Self {
        Self {
            dataset_id,
            media_id,
            kind,
            revision,
        }
    }

    // Called under the same transaction as the version check and any update.
    fn view(&self, db: &Connection, root: &Path) -> Result<View> {
        if self.media_id <= 0 {
            return Err(invalid());
        }
        let member: bool = storage(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM virtual_dataset_members WHERE dataset_id=?1 AND media_id=?2)",
            params![self.dataset_id, self.media_id], |row|row.get(0),
        ))?;
        if !member {
            return Err(err("not_a_member", "Select an existing dataset member."));
        }
        let media = available_media(db, &storage(root.canonicalize())?, self.media_id)?;
        let global = storage(
            db.query_row(
                "SELECT id,content,state,reviewed FROM text_artifacts
             WHERE media_id=?1 AND kind=?2 AND is_current=1",
                params![self.media_id, self.kind.key()],
                |r| {
                    Ok(Global {
                        id: r.get(0)?,
                        content: r.get(1)?,
                        state: r.get(2)?,
                        reviewed: r.get(3)?,
                    })
                },
            )
            .optional(),
        )?;
        let installed = installed(db)?;
        let local: Option<(String, String)> = if installed {
            storage(
                db.query_row(
                    "SELECT content,based_on FROM virtual_dataset_text
                 WHERE dataset_id=?1 AND media_id=?2 AND kind=?3",
                    params![self.dataset_id, self.media_id, self.kind.key()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional(),
            )?
        } else {
            None
        };
        // The dataset revision alone cannot detect a new global annotation
        // version, a review of the same artifact, or an image crop.
        let source_revision = digest((&media.sha256, &global))?;
        let text_revision = digest(("bdm-member-text-v1", self, &source_revision, &local))?;
        Ok(View {
            image_sha256: media.sha256,
            installed,
            global,
            local,
            source_revision,
            text_revision,
        })
    }

    pub(super) fn read(&self, db: &Connection, root: &Path, seq: i64) -> Result<Value> {
        let view = self.view(db, root)?;
        let (mode, effective, source_changed) = match &view.local {
            Some((content, base)) => (
                if content.is_empty() {
                    "blank"
                } else {
                    "custom"
                },
                Some(content),
                base != &view.source_revision,
            ),
            None => ("inherit", view.global.as_ref().map(|g| &g.content), false),
        };
        Ok(json!({
            "dataset_id":self.dataset_id, "media_id":self.media_id, "kind":self.kind,
            "revision":self.revision, "seq":seq, "text_revision":view.text_revision,
            "mode":mode, "effective_text":effective, "global":view.global,
            "source_changed":source_changed,
        }))
    }

    /// Freeze the overlay against its exact current source, never silently
    /// rebase a stored value (including Blank) onto changed source evidence.
    pub(super) fn freeze(
        &self,
        db: &Connection,
        root: &Path,
        sha: &str,
    ) -> Result<super::freeze::Field> {
        let view = self.view(db, root)?;
        if view.image_sha256 != sha
            || view
                .local
                .as_ref()
                .is_some_and(|(_, base)| base != &view.source_revision)
        {
            return Err(err("dataset_text_conflict", "The dataset member or its source changed; review this member's text before exporting."));
        }
        Ok(super::freeze::Field {
            revision: view.text_revision,
            content: view.local.map(|(text, _)| text),
        })
    }

    pub(super) fn write(
        &self,
        db: &Connection,
        root: &Path,
        expected: &str,
        text: TextOverride,
    ) -> Result<usize> {
        let content = match text {
            TextOverride::Custom { content } => {
                if content.len() > 65536 || content.trim().is_empty() || content.contains('\0') {
                    return Err(err("invalid_arguments", "Use blank for empty text; custom requires 1..65536 UTF-8 bytes without NUL."));
                }
                Some(content)
            }
            TextOverride::Blank {} => Some(String::new()),
            TextOverride::Inherit {} => None,
        };
        #[cfg(test)]
        super::update_trace::phase("member_revision");
        let view = self.view(db, root)?;
        if expected != view.text_revision {
            return Err(err(
                "dataset_text_conflict",
                "Reload this member field; its source, identity or value has changed.",
            ));
        }
        check_lease(db, self.media_id)?;
        let key = params![self.dataset_id, self.media_id, self.kind.key()];
        let Some(content) = content else {
            if view.local.is_none() {
                return Ok(0);
            }
            return storage(db.execute(
                "DELETE FROM virtual_dataset_text WHERE dataset_id=?1 AND media_id=?2 AND kind=?3",
                key,
            ));
        };
        if !view.installed {
            #[cfg(test)]
            super::update_trace::phase("member_lazy_schema");
            storage(db.execute_batch(TABLE))?;
        }
        #[cfg(test)]
        super::update_trace::phase("member_update");
        storage(db.execute(
            "INSERT INTO virtual_dataset_text(dataset_id,media_id,kind,content,based_on)
             VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(dataset_id,media_id,kind) DO UPDATE
             SET content=excluded.content,based_on=excluded.based_on
             WHERE content<>excluded.content OR based_on<>excluded.based_on",
            params![
                self.dataset_id,
                self.media_id,
                self.kind.key(),
                content,
                view.source_revision
            ],
        ))
    }
}

pub(super) fn check_lease(db: &Connection, media_id: i64) -> Result<()> {
    // No standalone writes while another worker owns this image.
    // Old catalogs may not have installed the optional Agent tables.
    let has_work: bool = storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='agent_work' COLLATE NOCASE)",
        [],
        |row| row.get(0),
    ))?;
    if has_work && storage(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_work WHERE media_id=?1 AND lease IS NOT NULL AND expires>unixepoch())",
            [media_id], |row|row.get::<_,bool>(0),
        ))? {
            return Err(err("media_leased", "Wait for active work to finish and reload this member."));
        }
    Ok(())
}
