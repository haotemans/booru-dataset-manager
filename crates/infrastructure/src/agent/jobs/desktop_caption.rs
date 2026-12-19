//! Local GUI adapter to job_plan/job_submit. No general tool dispatcher, model,
//! download, implicit overwrite recovery, or permission to change scoped captions.
use super::{digest, error, plan, submit_existing};
use crate::{agent::CatalogObserver, catalog::SqliteCatalog};
use bdm_ports::IngestError;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::SystemTime,
};

pub const MAX_SELECTION: usize = 10_000;
pub type CatalogIdentity = (u64, u64, SystemTime);

#[derive(Clone)]
pub struct Proposal {
    db: PathBuf,
    identity: CatalogIdentity,
    input: Value,
    sha: String,
    count: i64,
}

fn input(ids: &[i64]) -> Value {
    json!({"mode":"annotate","media_ids":ids,"outputs":["caption"],"overwrite":false})
}

fn opened(
    db: &Path,
    identity: CatalogIdentity,
    readonly: bool,
) -> Result<SqliteCatalog, IngestError> {
    let check = || {
        if CatalogObserver::file_identity(db) == Some(identity) {
            Ok(())
        } else {
            Err(error(
                "catalog_changed",
                "The gallery was replaced. Reopen before planning.",
            ))
        }
    };
    check()?;
    let repo =
        SqliteCatalog::connect_existing_metadata(db, readonly).map_err(IngestError::Catalog)?;
    check()?;
    Ok(repo)
}

impl Proposal {
    pub fn inspect(db: &Path, identity: CatalogIdentity, ids: &[i64]) -> Result<Self, IngestError> {
        if !db.is_absolute()
            || ids.is_empty()
            || ids.len() > MAX_SELECTION
            || ids.iter().any(|&v| v <= 0)
            || ids.iter().collect::<BTreeSet<_>>().len() != ids.len()
        {
            return Err(error(
                "invalid_scope",
                "Choose 1 to 10000 distinct images from the current gallery.",
            ));
        }
        let mut sorted = ids.to_vec();
        sorted.sort_unstable();
        Self::inspect_input(db, identity, input(&sorted))
    }

    pub fn inspect_dataset(
        db: &Path,
        identity: CatalogIdentity,
        id: i64,
        revision: i64,
    ) -> Result<Self, IngestError> {
        if !db.is_absolute() {
            return Err(error(
                "invalid_scope",
                "Open the current local dataset first.",
            ));
        }
        Self::inspect_input(
            db,
            identity,
            json!({"mode":"bucket","dataset":{"id":id,"expected_revision":revision}}),
        )
    }

    fn inspect_input(
        db: &Path,
        identity: CatalogIdentity,
        input: Value,
    ) -> Result<Self, IngestError> {
        let repo = opened(db, identity, true)?;
        let frozen = plan(&repo, &input)?;
        Ok(Self {
            db: db.to_owned(),
            identity,
            input,
            sha: digest(&frozen),
            count: frozen["scope_count"]
                .as_i64()
                .ok_or(IngestError::Integrity)?,
        })
    }

    pub fn count(&self) -> i64 {
        self.count
    }

    pub fn confirm(&self) -> Result<i64, IngestError> {
        let mut repo = opened(&self.db, self.identity, false)?;
        let mut body = self.input.clone();
        body["expected_plan_sha256"] = json!(self.sha);
        let prefix = if self.input.get("dataset").is_some() {
            "desktop-dataset-bucket-v1"
        } else {
            "desktop-caption-v1"
        };
        body["request_id"] = json!(format!("{prefix}-{}", self.sha));
        let reply = submit_existing(&mut repo, body, true)?;
        reply.metadata["job_id"]
            .as_i64()
            .ok_or(IngestError::Integrity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tests::fixture;

    #[test]
    fn preview_cancel_conflict_and_duplicate_use_the_same_durable_job() {
        let (f, _, media) = fixture();
        let db = f.directory.path().join("catalog.sqlite3");
        let file = CatalogObserver::file_identity(&db).unwrap();
        let count = || {
            f.repo
                .connection
                .query_row("SELECT count(*) FROM agent_jobs", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };
        let approved = Proposal::inspect(&db, file, &[media.id]).unwrap();
        drop(approved.clone());
        assert_eq!(count(), 0);
        for bad in [
            vec![],
            vec![media.id, media.id],
            vec![media.id; MAX_SELECTION + 1],
            vec![0],
        ] {
            assert!(Proposal::inspect(&db, file, &bad).is_err());
        }
        let caption = media.path.with_extension("txt");
        std::fs::write(&caption, b"human note without a model").unwrap();
        assert!(matches!(
            approved.confirm(),
            Err(IngestError::Feedback {
                code: "plan_changed",
                ..
            })
        ));
        assert_eq!(count(), 0);
        let current = Proposal::inspect(&db, file, &[media.id]).unwrap();
        let job = current.confirm().unwrap();
        assert_eq!(current.confirm().unwrap(), job);
        assert_eq!(count(), 1);
        let status = super::super::status(&f.repo, job).unwrap();
        assert_eq!(status["plan"]["mode"], "annotate");
        assert_eq!(status["plan"]["outputs"], json!(["caption"]));
        assert_eq!(status["plan"]["overwrite"], false);
        assert!(status["plan"].get("vision_agent").is_none());
        assert_eq!(status["items"][0]["stage"], "local");
        assert_eq!(
            std::fs::read(caption).unwrap(),
            b"human note without a model"
        );
        let other = f.directory.path().join("other.sqlite3");
        drop(SqliteCatalog::open(&other).unwrap());
        assert!(matches!(
            Proposal::inspect(&other, file, &[media.id]),
            Err(IngestError::Feedback {
                code: "catalog_changed",
                ..
            })
        ));
    }

    #[test]
    fn exchanged_catalog_at_same_path_rejects_old_selection_even_with_equal_media_ids() {
        let (left, _, a) = fixture();
        let (right, _, b) = fixture();
        assert_eq!(a.id, b.id);
        let active = left.directory.path().join("catalog.sqlite3");
        let other = right.directory.path().join("catalog.sqlite3");
        let expected = CatalogObserver::file_identity(&active).unwrap();
        let held = Proposal::inspect(&active, expected, &[a.id]).unwrap();
        for repo in [&left.repo, &right.repo] {
            let mode: String = repo
                .connection
                .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode, "delete");
        }
        drop(left.repo);
        drop(right.repo);
        std::fs::rename(
            &active,
            left.directory.path().join("retained-catalog.sqlite3"),
        )
        .unwrap();
        std::fs::copy(other, &active).unwrap();
        assert!(matches!(
            held.confirm(),
            Err(IngestError::Feedback {
                code: "catalog_changed",
                ..
            })
        ));
        let reopened = SqliteCatalog::connect_existing_metadata(&active, true).unwrap();
        let jobs: i64 = reopened
            .connection
            .query_row("SELECT count(*) FROM agent_jobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(jobs, 0);
    }

    #[test]
    fn pending_image_recovery_is_not_replayed_by_preview_or_confirm() {
        let (mut f, _, media) = fixture();
        let db = f.directory.path().join("catalog.sqlite3");
        let file = CatalogObserver::file_identity(&db).unwrap();
        let held = Proposal::inspect(&db, file, &[media.id]).unwrap();
        let image = f.directory.path().join("replacement.jpg");
        image::RgbImage::from_pixel(800, 800, image::Rgb([38, 56, 90]))
            .save(&image)
            .unwrap();
        std::fs::rename(
            &media.thumbnail,
            f.directory.path().join("retained-thumbnail"),
        )
        .unwrap();
        std::fs::create_dir(&media.thumbnail).unwrap();
        assert!(f
            .repo
            .overwrite_media_from_file(media.id, &media.sha256, &image, 1, false)
            .is_err());
        std::fs::rename(
            &media.thumbnail,
            f.directory.path().join("retained-empty-dir"),
        )
        .unwrap();
        let pixels = std::fs::read(&media.path).unwrap();
        assert!(held.confirm().is_err());
        assert!(Proposal::inspect(&db, file, &[media.id]).is_err());
        assert!(!media.thumbnail.exists());
        assert_eq!(std::fs::read(&media.path).unwrap(), pixels);
        let count: i64 = f
            .repo
            .connection
            .query_row("SELECT count(*) FROM agent_jobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }
}
