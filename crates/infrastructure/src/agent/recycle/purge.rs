//! Native desktop confirmation only. The CLI/MCP recycle command stays reversible.
use super::*;
use crate::agent::CatalogObserver;
use bdm_domain::ingest::StoredMedia;
use sha2::{Digest, Sha256};

pub(crate) struct Check<'a> {
    pub(crate) id: i64,
    bin: bool,
    require_rejection: bool,
    service: &'a AgentService,
    token: String,
    files: Value,
}

// Hash the exact flat contents, including archives and sidecars. Do not follow
// links, recursively remove directories, or accept a new file after preview.
fn inventory(dir: &Path) -> Result<Value> {
    if !storage(fs::symlink_metadata(dir))?.is_dir() {
        return Err(IngestError::Integrity);
    }
    let mut files = std::collections::BTreeMap::new();
    for entry in storage(fs::read_dir(dir))? {
        let entry = storage(entry)?;
        if !storage(entry.file_type())?.is_file() {
            return Err(IngestError::Integrity);
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| IngestError::Integrity)?;
        let mut file = storage(fs::File::open(entry.path()))?;
        let mut hash = Sha256::new();
        let bytes = storage(std::io::copy(&mut file, &mut hash))?;
        files.insert(name, (bytes, format!("{:x}", hash.finalize())));
    }
    Ok(json!(files))
}

impl Check<'_> {
    pub(crate) fn verify_stage(&self, dir: &Path) -> Result<()> {
        if inventory(dir)? != self.files {
            return Err(IngestError::Integrity);
        }
        Ok(())
    }
    pub(crate) fn validate(
        &self,
        repo: &SqliteCatalog,
        tx: &Transaction<'_>,
        item: &StoredMedia,
        journaled: bool,
    ) -> Result<()> {
        let current = repo.media_by_id(self.id)?.ok_or_else(conflict)?;
        if &current != item || self.snapshot(repo, item, journaled)? != self.token {
            return Err(conflict());
        }
        if self.bin && !journaled {
            // Release only this hold in the same IMMEDIATE transaction that
            // installs its durable deletion journal. Never unhold on preview.
            let sql = guard::before(tx, false)?;
            if storage(tx.execute("UPDATE agent_reviews SET decision='defer' WHERE media_id=?1 AND decision='recycled'",[self.id]))?!=1 {return Err(conflict())}
            guard::after(tx, sql)?;
        }
        Ok(())
    }
    fn snapshot(
        &self,
        repo: &SqliteCatalog,
        item: &StoredMedia,
        journaled: bool,
    ) -> Result<String> {
        let db = &repo.connection;
        let id = self.id;
        check_scope(db, &[id], true, true)?;
        repo.require_no_pending_edit(item)?;
        let held: bool = storage(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=?1)",
            [id],
            |r| r.get(0),
        ))?;
        let review: Option<(String, String)> = storage(
            db.query_row(
                "SELECT decision,report FROM agent_reviews WHERE media_id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional(),
        )?;
        let decision = review.as_ref().map(|r| r.0.as_str());
        if self.require_rejection && (decision!=Some("reject") || !storage(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_reviews WHERE media_id=?1 AND image_sha256=?2 AND decision='reject')",
            rusqlite::params![id,item.sha256],|r|r.get::<_,bool>(0)))?) {
            return Err(conflict());
        }
        if held != journaled
            || (self.bin && decision != Some(if journaled { "defer" } else { "recycled" }))
            || (!self.bin && decision == Some("recycled"))
        {
            return Err(conflict());
        }
        let identity =
            CatalogObserver::file_identity(&self.service.catalog).ok_or_else(conflict)?;
        let root = storage(self.service.settings.library_root.canonicalize())?;
        let path = storage(item.path.canonicalize())?;
        if !path.starts_with(&root) {
            return Err(IngestError::Integrity);
        }
        let mut q=storage(db.prepare("SELECT provider,post_id FROM media_sources WHERE media_id=?1 ORDER BY provider,post_id"))?;
        let sources: Vec<(String, i64)> = storage(
            q.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
                .and_then(|rows| rows.collect()),
        )?;
        let state = if self.bin { Some("recycled") } else { decision };
        Ok(jobs::digest(&json!([
            "desktop-delete-v1",
            self.service.catalog,
            identity,
            root,
            path,
            self.bin,
            item,
            state,
            review.as_ref().map(|r| &r.1),
            sources,
            jobs::annotation_revision(repo, item)?,
            self.files
        ])))
    }
}

impl AgentService {
    /// Recompute each confirmation independently. Never add newly eligible
    /// items to a previously confirmed selection.
    pub fn desktop_purge(
        &self,
        images: &[(i64, String)],
        bin: bool,
        approval: Option<&str>,
    ) -> Result<ServiceReply> {
        self.purge_impl(images, bin, approval, false)
    }

    pub fn desktop_purge_reviewed(
        &self,
        images: &[(i64, String)],
        approval: Option<&str>,
    ) -> Result<ServiceReply> {
        self.purge_impl(images, false, approval, true)
    }

    fn purge_impl(
        &self,
        images: &[(i64, String)],
        bin: bool,
        approval: Option<&str>,
        require_rejection: bool,
    ) -> Result<ServiceReply> {
        validate_ids(&images.iter().map(|x| x.0).collect::<Vec<_>>(), usize::MAX)?;
        let write = approval.is_some();
        if write && !self.settings.writes {
            return Err(feedback("read_only", "只读图库不能永久删除。", None));
        }
        let approved: std::collections::BTreeMap<i64, String> = match approval {
            Some(v) => serde_json::from_str(v).map_err(|_| invalid())?,
            None => Default::default(),
        };
        let mut repo = self.connection(!write)?;
        let mut items = vec![];
        let mut blocked = vec![];
        let mut tokens = std::collections::BTreeMap::new();
        for (id, sha) in images {
            if write && !approved.contains_key(id) {
                continue;
            }
            let result = (|| -> Result<Value> {
                let lock = repo.media_lock.clone();
                let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
                let item = repo.media_by_id(*id)?.ok_or_else(conflict)?;
                if !bin && item.keep {
                    // Nobody's batch deletes what its owner approved.
                    return Err(feedback("approved", "已通过，未改动。", None));
                }
                if item.sha256 != *sha {
                    return Err(conflict());
                }
                let dir = item.path.parent().ok_or(IngestError::Integrity)?;
                let root = storage(self.settings.library_root.canonicalize())?;
                if !storage(dir.canonicalize())?.starts_with(root) {
                    return Err(IngestError::Integrity);
                }
                let paths = workflows::delete_targets(&item)?;
                workflows::verify_delete_text(&repo.connection, &item)?;
                let files = inventory(dir)?;
                if paths.len() != files.as_object().ok_or_else(conflict)?.len() {
                    return Err(conflict());
                }
                let mut check = Check {
                    id: *id,
                    bin,
                    require_rejection,
                    service: self,
                    files,
                    token: String::new(),
                };
                check.token = check.snapshot(&repo, &item, false)?;
                let row = json!({"media_id":id,"path":dir,"files":check.files,"keep":item.keep,"collections":item.collections.len()});
                if write {
                    if approved.get(id) != Some(&check.token) {
                        return Err(conflict());
                    }
                    repo.delete_checked_locked(
                        &BTreeSet::from([*id]),
                        None,
                        "desktop-permanent-delete",
                        Some(&check),
                    )?;
                }
                tokens.insert(*id, check.token);
                Ok(row)
            })();
            match result {
                Ok(row) => items.push(row),
                Err(e) => {
                    let message = match e {
                        IngestError::Feedback { message, .. } => message,
                        IngestError::Integrity => "原件或标注不匹配，或目录包含额外文件。",
                        _ if write => "删除未完全完成，请核对磁盘和中断记录。",
                        _ => "文件不可用或数据库忙，请检查原图和 TXT。",
                    };
                    blocked.push(json!({"media_id":id,"message":message}));
                }
            }
        }
        Ok(ServiceReply::success(
            json!({"applied":write,"items":items,"blocked":blocked,"plan_sha256":storage(serde_json::to_string(&tokens))?}),
        ))
    }
}
