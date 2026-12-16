//! Local host boundary. Never deserialize approval from an Agent request.
//! One authorization is for one Gemini screening, not training, backup or resale.
use super::{contract::feedback, tools, AgentService};
use crate::catalog::SqliteCatalog;
use bdm_domain::{ingest::StoredMedia, media::BlobId, sources::SourceProvider};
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
    // Bind the reviewed metadata without exposing tags or provider URLs.
    source_blob: BlobId,
    source_revision: [u8; 32],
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
        let (origins, source_revision) =
            repo.verified_origin_snapshot(media)
                .map_err(|error| match error {
                    IngestError::DiskFull | IngestError::DatabaseBusy => error,
                    _ => denied(),
                })?;
        if pipeline_id.is_some_and(|id| id <= 0)
            || origins.iter().any(|key| {
                !matches!(
                    key.provider(),
                    SourceProvider::Danbooru | SourceProvider::Gelbooru | SourceProvider::Pixiv
                )
            })
        {
            return Err(denied());
        }
        Ok(GoogleScreenScope {
            catalog: self.catalog.clone(),
            library: self.settings.library_root.clone(),
            media_id: media.id,
            sha256: media.sha256.clone(),
            pipeline_id,
            sources: origins
                .into_iter()
                .map(|key| (key.provider().key().to_owned(), key.post_id()))
                .collect(),
            source_blob: media.source_blob_id().ok_or_else(denied)?,
            source_revision,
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
    use bdm_domain::sources::SourceItemKey;
    use bdm_ports::IngestRepository;
    use std::{sync::atomic::AtomicBool, time::Duration};

    #[test]
    fn reviewed_edits_need_a_known_original_blob() {
        let (mut f, _, media) = fixture();
        let host = service(&f, true);
        let original = host.google_screen_scope(media.id, None).unwrap();
        let preview = crate::editing::crop_preview(
            &media,
            bdm_domain::editing::CropRect {
                x: 10,
                y: 20,
                width: 500,
                height: 400,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        let edited = f.repo.commit_repair(media.id, &preview).unwrap();
        let reviewed = host.google_screen_scope(media.id, None).unwrap();
        assert_ne!(original.sha256, reviewed.sha256);
        assert_eq!(original.source_blob, reviewed.source_blob);
        let replaced = f
            .repo
            .commit_current_edit_overwrite(media.id, &edited.sha256)
            .unwrap();
        assert!(replaced.source_blob_id().is_none());
        assert!(host.google_screen_scope(media.id, None).is_err());
    }

    #[test]
    fn host_approval_is_one_shot_session_bound_and_all_sources_are_revalidated() {
        let (mut f, _, m) = fixture();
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
        let mut page = f.post.clone();
        page.provider = SourceProvider::Pixiv;
        page.id = SourceItemKey::pixiv_page(123, 2).unwrap().post_id();
        page.md5.clear();
        page.file_size = 0;
        assert!(!f
            .repo
            .import(
                &page,
                &f.directory.path().join("library"),
                f.collection,
                800,
                &AtomicBool::new(false),
                &f.provider,
            )
            .unwrap());
        let refreshed = f.repo.media_by_id(m.id).unwrap().unwrap();
        assert!(before
            .consume_google_approval(&f.repo, &refreshed, None)
            .is_err());
        assert_eq!(scope().sources.len(), 2);
        assert_eq!(scope().sources[1], ("pixiv".to_owned(), page.id));
        approve()
            .consume_google_approval(&f.repo, &refreshed, None)
            .unwrap();

        let reviewed = approve();
        let previous = scope();
        f.repo
            .connection
            .execute(
                "UPDATE media_sources SET metadata=json_set(metadata,'$.tag_string',?1)
                 WHERE provider='pixiv' AND post_id=?2",
                rusqlite::params!["updated synthetic labels", page.id],
            )
            .unwrap();
        let updated = scope();
        assert_eq!(previous.sources, updated.sources);
        assert_ne!(previous, updated);
        assert!(reviewed
            .consume_google_approval(&f.repo, &refreshed, None)
            .is_err());
        approve()
            .consume_google_approval(&f.repo, &refreshed, None)
            .unwrap();
        f.repo
            .connection
            .execute("DELETE FROM media_sources WHERE media_id=?1", [m.id])
            .unwrap();
        assert!(host.google_screen_scope(m.id, None).is_err());
    }
}
