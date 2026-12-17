//! Ascending keyset pages. Narrow by the collection's primary key before
//! looking up media. Do not page the expanded collection associations.
use super::SqliteCatalog;
use crate::ingest::storage;
use bdm_domain::ingest::StoredMedia;
use bdm_ports::IngestError;
use rusqlite::params;

const ALL: &str = "SELECT m.id,m.metadata,m.keep,
    (SELECT json_group_array(collection_id) FROM collection_media WHERE media_id=m.id)
    FROM media m WHERE m.id>?1
      AND NOT EXISTS(SELECT 1 FROM agent_reviews r WHERE r.media_id=m.id AND r.decision='recycled')
    ORDER BY m.id LIMIT ?2";
const SCOPED: &str = "SELECT m.id,m.metadata,m.keep,
    (SELECT json_group_array(collection_id) FROM collection_media WHERE media_id=m.id)
    FROM collection_media cm CROSS JOIN media m ON m.id=cm.media_id
    WHERE cm.collection_id=?3 AND cm.media_id>?1
      AND NOT EXISTS(SELECT 1 FROM agent_reviews r WHERE r.media_id=m.id AND r.decision='recycled')
    ORDER BY cm.media_id LIMIT ?2";

impl SqliteCatalog {
    /// One statement, including all collection links, so the row and links
    /// cannot come from different commits. No file or image decoding.
    pub fn media_page(
        &self,
        collection: Option<i64>,
        after: i64,
        limit: usize,
    ) -> Result<Vec<StoredMedia>, IngestError> {
        if collection.is_some_and(|id| id <= 0) || !(1..=256).contains(&limit) {
            return Err(IngestError::InvalidMedia);
        }
        let mut query = storage(self.connection.prepare_cached(if collection.is_some() {
            SCOPED
        } else {
            ALL
        }))?;
        let mut rows = if let Some(id) = collection {
            storage(query.query(params![after, limit, id]))?
        } else {
            storage(query.query(params![after, limit]))?
        };
        let mut result = Vec::with_capacity(limit);
        while let Some(row) = storage(rows.next())? {
            let json: String = storage(row.get(1))?;
            let mut item: StoredMedia = storage(serde_json::from_str(&json))?;
            item.id = storage(row.get(0))?;
            item.keep = storage(row.get(2))?;
            let links: String = storage(row.get(3))?;
            item.collections = storage(serde_json::from_str(&links))?;
            result.push(item);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use crate::workflow_tests::fixture;
    use bdm_ports::{CollectionRepository, IngestRepository};
    use rusqlite::params;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn pages_preserve_links_and_use_authoritative_ids_and_review_flags() {
        let mut f = fixture();
        f.repo
            .import(
                &f.post,
                &f.directory.path().join("library"),
                f.collection,
                800,
                &AtomicBool::new(false),
                &f.provider,
            )
            .unwrap();
        let m = f.repo.list_media().unwrap().remove(0);
        let extra = f.repo.add_query("another_scope").unwrap().record.id;
        f.repo.connection.execute(
            "INSERT INTO media(id,md5,metadata,keep) SELECT 1000000,'test',metadata,1 FROM media WHERE id=?1",
            [m.id],
        ).unwrap();
        f.repo
            .connection
            .execute("INSERT INTO collection_media VALUES(?1,1000000)", [extra])
            .unwrap();
        f.repo
            .connection
            .execute(
                "INSERT INTO collection_media VALUES(?1,?2)",
                params![extra, m.id],
            )
            .unwrap();
        let all = f.repo.list_media().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(f.repo.media_page(None, 0, 1).unwrap(), all[..1]);
        assert_eq!(f.repo.media_page(None, m.id, 1).unwrap(), all[1..]);
        assert_eq!(f.repo.media_page(Some(extra), 0, 2).unwrap(), all);
        assert_eq!(
            f.repo.media_page(Some(f.collection), 0, 256).unwrap(),
            all[..1]
        );
        assert!(f.repo.media_page(Some(999), 0, 2).unwrap().is_empty());
        assert!(f.repo.media_page(Some(0), 0, 2).is_err());
        assert!(f.repo.media_page(None, 0, 257).is_err());
        assert!(f.repo.media_page(None, 0, 0).is_err());
    }
}
