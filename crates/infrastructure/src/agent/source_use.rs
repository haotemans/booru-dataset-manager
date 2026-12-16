//! Local host boundary. Never deserialize approval from an Agent request.
//! One authorization is for one Gemini screening, not training, backup or resale.
use super::{contract::feedback, tools, AgentService};
use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_domain::ingest::StoredMedia;
use bdm_ports::IngestError;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

/// The host must review every source and its use restrictions, as well as the
/// destination and cost. Neither a matching hash nor one permitted origin can
/// authorize other uses. No signed URLs, credentials or captions are exported.
#[derive(Debug, PartialEq, Eq)]
pub struct GoogleScreenScope {
    pub catalog: PathBuf,
    pub library: PathBuf,
    pub media_id: i64,
    pub sha256: String,
    pub pipeline_id: Option<i64>,
    pub sources: Vec<(String, i64)>,
}

pub(super) type OneShot = Arc<Mutex<Option<(GoogleScreenScope, Instant)>>>;

fn denied() -> IngestError {
    feedback(
        "permission_denied",
        "Google screening needs a new trusted approval for this exact image, pipeline and all sources.",
        None,
    )
}

impl AgentService {
    /// Native preview for a trusted approval UI; not an MCP operation.
    pub fn google_screen_scope(
        &self,
        media_id: i64,
        pipeline_id: Option<i64>,
    ) -> Result<GoogleScreenScope, IngestError> {
        let repo = self.connection(true)?;
        let media = tools::media(&repo, &self.settings, media_id, None)?;
        self.current_scope(&repo, &media, pipeline_id)
    }

    /// Only the trusted host may grant a *reviewed* scope. Recreating a session
    /// drops the permit. Service clones share exactly one use, even on failure.
    pub fn with_google_screen_approval(
        mut self,
        reviewed: GoogleScreenScope,
        expires: Instant,
    ) -> Result<Self, IngestError> {
        if !self.settings.writes
            || reviewed.catalog != self.catalog
            || reviewed.library != self.settings.library_root
            || expires <= Instant::now()
        {
            return Err(denied());
        }
        self.google_approval = Some(Arc::new(Mutex::new(Some((reviewed, expires)))));
        Ok(self)
    }

    fn current_scope(
        &self,
        repo: &SqliteCatalog,
        media: &StoredMedia,
        pipeline_id: Option<i64>,
    ) -> Result<GoogleScreenScope, IngestError> {
        // Keep old catalogs usable locally. Missing provenance or a new provider
        // must never become implicit permission to send the same bytes elsewhere.
        let mut stmt = storage(repo.connection.prepare(
            "SELECT provider,post_id FROM media_sources WHERE media_id=?1 ORDER BY provider,post_id LIMIT 257",
        ))?;
        let sources = storage(
            stmt.query_map([media.id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>()),
        )?;
        if sources.len() > 256
            || !sources
                .iter()
                .any(|(name, id)| name == media.post.provider.key() && *id == media.post.id)
            || sources.iter().any(|(name, id)| {
                *id <= 0 || !matches!(name.as_str(), "danbooru" | "gelbooru" | "pixiv")
            })
            || pipeline_id.is_some_and(|id| id <= 0)
        {
            return Err(denied());
        }
        Ok(GoogleScreenScope {
            catalog: self.catalog.clone(),
            library: self.settings.library_root.clone(),
            media_id: media.id,
            sha256: media.sha256.clone(),
            pipeline_id,
            sources,
        })
    }

    pub(super) fn consume_google_approval(
        &self,
        repo: &SqliteCatalog,
        media: &StoredMedia,
        pipeline_id: Option<i64>,
    ) -> Result<(), IngestError> {
        let grant = self.google_approval.as_ref().ok_or_else(denied)?;
        let (approved, expires) = grant
            .lock()
            .map_err(|_| denied())?
            .take()
            .ok_or_else(denied)?;
        let current = self.current_scope(repo, media, pipeline_id)?;
        if approved != current || Instant::now() >= expires {
            return Err(denied());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tests::{fixture, service};
    use std::time::Duration;

    #[test]
    fn host_approval_is_one_shot_session_bound_and_all_sources_are_revalidated() {
        let (f, _, m) = fixture();
        let host = service(&f, true);
        let scope = || host.google_screen_scope(m.id, None).unwrap();
        let expiry = Instant::now() + Duration::from_secs(60);
        assert!(host
            .clone()
            .with_google_screen_approval(scope(), Instant::now())
            .is_err());
        assert!(service(&f, false)
            .with_google_screen_approval(scope(), expiry)
            .is_err());
        let (other, _, _) = fixture();
        assert!(service(&other, true)
            .with_google_screen_approval(scope(), expiry)
            .is_err());
        let approve = || {
            host.clone()
                .with_google_screen_approval(scope(), expiry)
                .unwrap()
        };
        let permit = approve();
        let clone = permit.clone();
        permit.consume_google_approval(&f.repo, &m, None).unwrap();
        assert!(clone.consume_google_approval(&f.repo, &m, None).is_err());
        assert!(approve()
            .consume_google_approval(&f.repo, &m, Some(7))
            .is_err());
        let mut changed = m.clone();
        changed.sha256 = "00".repeat(32);
        assert!(approve()
            .consume_google_approval(&f.repo, &changed, None)
            .is_err());
        let before = approve();
        f.repo.connection.execute("INSERT INTO media_sources(provider,post_id,media_id,metadata) VALUES('pixiv',?1,?2,'{}')",[m.post.id,m.id]).unwrap();
        assert!(before.consume_google_approval(&f.repo, &m, None).is_err());
        assert_eq!(scope().sources.len(), 2);
        f.repo
            .connection
            .execute("DELETE FROM media_sources WHERE media_id=?1", [m.id])
            .unwrap();
        assert!(host.google_screen_scope(m.id, None).is_err());
    }
}
