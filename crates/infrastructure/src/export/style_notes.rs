//! Read-only compatibility with audited, append-only style annotations. Never
//! infer a style sentence by splitting prose, or modify the source artifacts.
use super::{guard, report, SqliteCatalog};
use crate::ai::TrainingAnnotation;
use rusqlite::params;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Read, path::Path, sync::Arc};

#[derive(Deserialize)]
struct Receipt {
    session: String,
    changes_sha256: String,
}

#[derive(Deserialize)]
struct Additions {
    session: String,
    changes: Vec<Note>,
}

#[derive(Deserialize)]
struct Hashes {
    tags: String,
    caption: String,
}

#[derive(Deserialize)]
struct Note {
    media_id: i64,
    image_sha256: String,
    tags_added: Vec<String>,
    caption_added: String,
    new_sha256: Hashes,
}

impl Receipt {
    fn read(&self, root: &Path) -> Option<Additions> {
        if !self.session.starts_with("style-append-")
            || self.session.len() > 128
            || !self
                .session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        let path = root
            .join("backups")
            .join(&self.session)
            .join("additions.json");
        let mut bytes = Vec::new();
        const LIMIT: u64 = 32 * 1024 * 1024;
        guard::open(&path)
            .ok()??
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > LIMIT
            || format!("{:x}", Sha256::digest(&bytes)) != self.changes_sha256
        {
            return None;
        }
        let additions: Additions = serde_json::from_slice(&bytes).ok()?;
        (self.session == additions.session).then_some(additions)
    }
}

#[derive(Clone, Default)]
pub struct StyleNotes(Arc<BTreeMap<i64, Note>>);

impl SqliteCatalog {
    /// Only consulted when a style view or export is requested.
    pub fn style_notes(&self) -> &StyleNotes {
        self.style_notes
            .get_or_init(|| StyleNotes::load(self).unwrap_or_default())
    }
}

impl StyleNotes {
    fn load(repo: &SqliteCatalog) -> Option<Self> {
        let root = Path::new(repo.connection.path()?).parent()?;
        let mut query = repo
            .connection
            .prepare(
                "SELECT metadata FROM audit_log WHERE action='style_annotation_append' ORDER BY id",
            )
            .ok()?;
        let receipts = query.query_map([], |r| r.get::<_, String>(0)).ok()?;
        let mut notes = BTreeMap::new();
        for value in receipts.flatten() {
            let Some(batch) = serde_json::from_str::<Receipt>(&value)
                .ok()
                .and_then(|r| r.read(root))
            else {
                continue;
            };
            for note in batch.changes {
                notes.insert(note.media_id, note);
            }
        }
        Some(Self(Arc::new(notes)))
    }

    /// Verify both raw texts on every use, including immediately before writing.
    pub fn verified(
        &self,
        id: i64,
        image_sha256: &str,
        tags: &str,
        caption: &str,
    ) -> Option<TrainingAnnotation> {
        let note = self.0.get(&id)?;
        if image_sha256.is_empty()
            || note.image_sha256 != image_sha256
            || report::text_hash(tags)? != note.new_sha256.tags
            || report::text_hash(caption)? != note.new_sha256.caption
            || !tags.trim_end().ends_with(&note.tags_added.join(", "))
            || !caption.trim_end().ends_with(&note.caption_added)
            || note.caption_added.trim().is_empty()
            || note.caption_added.chars().any(char::is_control)
            || note
                .tags_added
                .iter()
                .any(|t| t.chars().any(char::is_control))
        {
            return None;
        }
        Some(TrainingAnnotation {
            style_tags: note
                .tags_added
                .iter()
                .map(|t| t.replace('_', " "))
                .collect(),
            style_caption: Some(note.caption_added.clone()),
            ..Default::default()
        })
    }

    pub(super) fn current(&self, repo: &SqliteCatalog, id: i64) -> Option<TrainingAnnotation> {
        self.0.get(&id)?;
        let mut query = repo.connection.prepare_cached(
            "SELECT json_extract(m.metadata,'$.sha256'),t.content,c.content
             FROM media m JOIN text_artifacts t ON t.media_id=m.id AND t.kind='tags' AND t.is_current=1
             JOIN text_artifacts c ON c.media_id=m.id AND c.kind='caption' AND c.is_current=1
             WHERE m.id=?1 AND c.state='complete'",
        ).ok()?;
        query
            .query_row(params![id], |r| {
                Ok(self.verified(
                    id,
                    &r.get::<_, String>(0)?,
                    &r.get::<_, String>(1)?,
                    &r.get::<_, String>(2)?,
                ))
            })
            .ok()?
    }

    pub(super) fn current_ids(&self, repo: &SqliteCatalog) -> Vec<i64> {
        self.0
            .keys()
            .copied()
            .filter(|&id| self.current(repo, id).is_some())
            .collect()
    }
}
