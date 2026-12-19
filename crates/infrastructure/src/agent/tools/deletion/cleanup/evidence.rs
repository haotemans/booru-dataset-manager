//! Narrow L4 eligibility. Refuse complex ownership/content instead of trying
//! to make a legacy delete safe by moving, unlinking, or repairing it here.
use super::{protected, Result};
use crate::{
    agent::{jobs, recycle},
    catalog::SqliteCatalog,
    ingest::storage,
};
use bdm_domain::ingest::StoredMedia;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata},
    io::Read,
    path::{Component, Path},
};

pub(super) const MAX_PLAN_BYTES: u64 = 512 << 20;
const MAX_IMAGE_BYTES: u64 = 64 << 20;
const MAX_PREVIEW_BYTES: u64 = 4 << 20;
const MAX_TEXT_BYTES: u64 = 64 << 10;
const SECONDARY: [(&str, u64); 4] = [
    ("preview.png", MAX_PREVIEW_BYTES),
    ("original.raw_tags.txt", MAX_TEXT_BYTES),
    ("original.tags.txt", MAX_TEXT_BYTES),
    ("original.txt", MAX_TEXT_BYTES),
];

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct Candidate {
    pub(super) id: i64,
    pub(super) image_sha256: String,
    pub(super) revision: String,
    pub(super) inspected_logical_bytes: u64,
    pub(super) file_entries: usize,
}

#[derive(Serialize)]
struct Entry {
    volume: u64,
    identity: u64,
    bytes: u64,
    sha256: String,
}

fn exists(db: &Connection, table: &str) -> Result<bool> {
    storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [table],
        |row| row.get(0),
    ))
}

fn regular(meta: &Metadata, directory: bool) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
        && if directory {
            meta.is_dir()
        } else {
            meta.is_file()
        }
}

fn direct_directory(path: &Path) -> Result<()> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(protected());
    }
    for ancestor in path.ancestors().filter(|d| d.is_absolute()) {
        if !regular(&storage(fs::symlink_metadata(ancestor))?, true) {
            return Err(protected());
        }
    }
    Ok(())
}

fn entry(path: &Path, cap: u64) -> Result<Entry> {
    let prior = storage(fs::symlink_metadata(path))?;
    if !regular(&prior, false) || prior.len() > cap {
        return Err(protected());
    }
    #[cfg(unix)]
    let file: File = {
        use rustix::fs::{open, Mode, OFlags};
        storage(open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ))?
        .into()
    };
    #[cfg(windows)]
    let file: File = {
        use std::os::windows::fs::OpenOptionsExt;
        storage(
            File::options()
                .read(true)
                .custom_flags(0x0020_0000)
                .open(path),
        )?
    };
    #[cfg(not(any(unix, windows)))]
    return Err(protected());

    fn identity(path: &Path, file: &File, cap: u64) -> Result<(u64, u64, u64)> {
        let named = storage(fs::symlink_metadata(path))?;
        let opened = storage(file.metadata())?;
        if !regular(&named, false)
            || !regular(&opened, false)
            || opened.len() > cap
            || named.len() != opened.len()
            || named.modified().ok() != opened.modified().ok()
        {
            return Err(protected());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if named.nlink() != 1
                || opened.nlink() != 1
                || named.dev() != opened.dev()
                || named.ino() != opened.ino()
                || opened.ino() == 0
            {
                return Err(protected());
            }
            Ok((opened.dev(), opened.ino(), opened.len()))
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let check = storage(
                File::options()
                    .read(true)
                    .custom_flags(0x0020_0000)
                    .open(path),
            )?;
            let n = storage(winapi_util::file::information(&check))?;
            let f = storage(winapi_util::file::information(file))?;
            if n.number_of_links() != 1
                || f.number_of_links() != 1
                || n.file_attributes() & 0x400 != 0
                || f.file_attributes() & 0x400 != 0
                || n.volume_serial_number() != f.volume_serial_number()
                || n.file_index() != f.file_index()
                || f.file_index() == 0
            {
                return Err(protected());
            }
            Ok((f.volume_serial_number(), f.file_index(), opened.len()))
        }
    }

    let before = identity(path, &file, cap)?;
    let mut hash = Sha256::new();
    let count = storage(std::io::copy(&mut (&file).take(before.2), &mut hash))?;
    if count != before.2
        || identity(path, &file, cap)? != before
        || file.metadata().and_then(|m| m.modified()).ok() != prior.modified().ok()
    {
        return Err(protected());
    }
    Ok(Entry {
        volume: before.0,
        identity: before.1,
        bytes: count,
        sha256: format!("{:x}", hash.finalize()),
    })
}

fn stamps(root: &Path, item: &StoredMedia, mut remaining: u64) -> Result<BTreeMap<String, Entry>> {
    let dir = item.path.parent().ok_or_else(protected)?;
    direct_directory(dir)?;
    if item.post.md5.len() != 32
        || !item.post.md5.bytes().all(|v| v.is_ascii_hexdigit())
        || storage(dir.canonicalize())? != root.join("originals").join(&item.post.md5)
        || !matches!(item.current_extension(), "png" | "jpg" | "jpeg" | "webp")
        || item.path.file_stem().and_then(|p| p.to_str()) != Some("original")
        || item.thumbnail != dir.join("preview.png")
    {
        return Err(protected());
    }
    let name = item
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(protected)?;
    let mut entries = BTreeMap::new();
    for item in storage(fs::read_dir(dir))? {
        let path = storage(item)?.path();
        let file = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(protected)?;
        let cap = if file == name {
            MAX_IMAGE_BYTES
        } else {
            SECONDARY
                .iter()
                .find(|(key, _)| *key == file)
                .ok_or_else(protected)?
                .1
        };
        if entries.len() >= 5 {
            return Err(protected());
        }
        let proof = entry(&path, cap.min(remaining))?;
        remaining = remaining.checked_sub(proof.bytes).ok_or_else(protected)?;
        if entries.insert(file.to_owned(), proof).is_some() {
            return Err(protected());
        }
    }
    if entries.len() != 5
        || entries.get(name).is_none_or(|e| e.sha256 != item.sha256)
        || entries.get("original.txt").is_none_or(|e| e.bytes != 0)
        || entries
            .get("original.raw_tags.txt")
            .is_none_or(|e| e.sha256 != hash_text(&item.post.tag_string))
    {
        return Err(protected());
    }
    Ok(entries)
}

fn hash_text(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// Before intent there must be no hold; in the measured engine's final
/// transaction allow only its own exact StagedV2 record, never a legacy
/// recovery or an unrelated pending item.
pub(super) fn snapshot(
    repo: &SqliteCatalog,
    root: &Path,
    id: i64,
    remaining: u64,
    own_stage: bool,
) -> Result<Candidate> {
    let db = &repo.connection;
    let item = repo.media_by_id(id)?.ok_or_else(protected)?;
    if own_stage {
        let raw: String = storage(
            db.query_row(
                "SELECT metadata FROM deletion_journal WHERE media_id=?1
             AND NOT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id<>?1)
             AND length(CAST(metadata AS BLOB))<=65536",
                [id],
                |r| r.get(0),
            )
            .optional(),
        )?
        .ok_or_else(protected)?;
        let held: Value = storage(serde_json::from_str(&raw))?;
        let pair = held["StagedV2"]
            .as_array()
            .filter(|v| v.len() == 2)
            .ok_or_else(protected)?;
        let current: StoredMedia = storage(serde_json::from_value(pair[0].clone()))?;
        let nonce = pair[1]
            .as_str()
            .filter(|n| {
                n.len() == 32
                    && n.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
            .ok_or_else(protected)?;
        if current != item || nonce.is_empty() {
            return Err(protected());
        }
    } else {
        recycle::require_active(db, id)?;
    }
    repo.require_no_pending_edit(&item)?;
    // Match source_identity::bind: an ordinary local import is represented
    // by the exact legacy sentinel and must have no provider references.
    // A real provider import continues to require its sole primary row.
    let local_sentinel = item.post.id == 0
        && item.post.provider == bdm_domain::sources::SourceProvider::Danbooru
        && item.post.file_url.is_none();
    if (item.post.id <= 0 && !local_sentinel)
        || item.keep
        || item.edit.is_some()
        || item.training_master.is_some()
        || !item.character_override.is_empty()
        || item.collections.len() > 1
        || item.source_digest() != Some(item.sha256.as_str())
    {
        return Err(protected());
    }
    let (sha, report): (String, String) = storage(
        db.query_row(
            "SELECT image_sha256,report FROM agent_reviews
         WHERE media_id=?1 AND decision='reject' AND survivor_id IS NULL AND survivor_sha256 IS NULL
           AND length(CAST(report AS BLOB))<=65536",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional(),
    )?
    .ok_or_else(protected)?;
    let review: Value = storage(serde_json::from_str(&report))?;
    if sha != item.sha256
        || review["expected_sha256"] != sha
        || review["media_id"] != id
        || review["stage"] != "final"
        || review["decision"] != "reject"
        || review["proposed_decision"] != "reject"
        || review["crop_candidate"] != false
        || review["human_override"].is_object()
        || review["annotation_hold"].is_object()
        || review["recycle"].is_object()
        || review["curation_route"]["queue"] == "special_use"
    {
        return Err(protected());
    }
    let locked: bool = storage(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_work WHERE media_id=?1 AND
           (busy<>0 OR lease IS NOT NULL OR stage NOT IN ('completed','review','deferred','cancelled')))
          OR EXISTS(SELECT 1 FROM duplicate_candidates WHERE first_id=?1 OR second_id=?1)
          OR EXISTS(SELECT 1 FROM agent_reviews WHERE survivor_id=?1)
          OR EXISTS(SELECT 1 FROM media_sources WHERE media_id=?1 AND (?3=0 OR provider<>?2 OR post_id<>?3))
          OR (?3>0 AND NOT EXISTS(SELECT 1 FROM media_sources WHERE media_id=?1 AND provider=?2 AND post_id=?3))
          OR EXISTS(SELECT 1 FROM collection_media WHERE media_id=?1 LIMIT 1 OFFSET 1)
          OR EXISTS(SELECT 1 FROM text_artifacts WHERE media_id=?1 AND
               (kind='caption' OR reviewed<>0 OR provenance<>'local-normalization-v1'))
          OR EXISTS(SELECT 1 FROM media_quality WHERE media_id=?1 AND provenance<>'{}')",
        params![id,item.post.provider.key(),item.post.id], |r|r.get(0),
    ))?;
    if locked
        || (exists(db, "virtual_dataset_members")?
            && storage(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM virtual_dataset_members WHERE media_id=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            ))?)
    {
        return Err(protected());
    }
    let tags: String = storage(
        db.query_row(
            "SELECT content FROM text_artifacts WHERE media_id=?1 AND kind='tags' AND is_current=1
           AND length(CAST(content AS BLOB))<=65536",
            [id],
            |r| r.get(0),
        )
        .optional(),
    )?
    .ok_or_else(protected)?;
    let stamps = stamps(root, &item, remaining)?;
    if stamps
        .get("original.tags.txt")
        .is_none_or(|e| e.sha256 != hash_text(&tags))
    {
        return Err(protected());
    }
    Ok(Candidate {
        id,
        inspected_logical_bytes: stamps.values().map(|e| e.bytes).sum(),
        file_entries: stamps.len(),
        revision: jobs::digest(&json!([
            "approved-cleanup-member-v1",
            item,
            review,
            stamps,
            tags
        ])),
        image_sha256: sha,
    })
}
