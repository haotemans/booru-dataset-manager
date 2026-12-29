//! Only a committed desktop permanent deletion leaves a download exclusion.
//! Store identities, never file names, tag strings, URLs or review reports.
use super::{storage, IngestError, SourcePost, SqliteCatalog, StoredMedia};
use rusqlite::{params, Transaction};

pub(crate) fn remember(tx: &Transaction<'_>, item: &StoredMedia) -> Result<(), IngestError> {
    storage(tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS desktop_download_exclusions(
            identity TEXT PRIMARY KEY, removed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
         ) WITHOUT ROWID",
    ))?;
    storage(tx.execute(
        "INSERT OR IGNORE INTO desktop_download_exclusions(identity)
         SELECT 'post:' || provider || ':' || post_id FROM media_sources
         WHERE media_id=?1 AND post_id>0",
        [item.id],
    ))?;
    let mut insert = storage(
        tx.prepare("INSERT OR IGNORE INTO desktop_download_exclusions(identity) VALUES(?1)"),
    )?;
    if let Some(source) = item.post.source_key() {
        storage(insert.execute([format!(
            "post:{}:{}",
            source.provider().key(),
            source.post_id()
        )]))?;
    }
    if valid(&item.post.md5, 32) {
        storage(insert.execute([format!("md5:{}", item.post.md5.to_ascii_lowercase())]))?;
    }
    for digest in [&item.source_sha256, &item.sha256] {
        if valid(digest, 64) {
            storage(insert.execute([format!("sha256:{}", digest.to_ascii_lowercase())]))?;
        }
    }
    Ok(())
}

fn valid(hash: &str, n: usize) -> bool {
    hash.len() == n
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
        && hash.bytes().any(|b| b != b'0')
}

impl SqliteCatalog {
    pub(crate) fn ensure_download_allowed(
        &self,
        post: &SourcePost,
        digest: Option<&str>,
    ) -> Result<(), IngestError> {
        let Some(key) = post.source_key() else {
            return Ok(());
        };
        let initialized:bool=storage(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='desktop_download_exclusions')", [], |r| r.get(0)))?;
        if !initialized {
            return Ok(());
        }
        let blocked: bool = storage(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM desktop_download_exclusions
             WHERE identity IN (?1,?2,?3))",
            params![
                format!("post:{}:{}", key.provider().key(), key.post_id()),
                format!("md5:{}", post.md5.to_ascii_lowercase()),
                format!("sha256:{}", digest.unwrap_or_default())
            ],
            |r| r.get(0),
        ))?;
        if blocked {
            return Err(IngestError::Feedback {
                code: "previously_deleted",
                message: "已永久删除，跳过重复下载。",
                next: None,
            });
        }
        Ok(())
    }
}
