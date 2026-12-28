//! Narrow, local human correction of an existing final-image bundle. No
//! synthetic agent lease, sidecar writes, model calls or implicit approvals.
use super::*;
use crate::agent::{jobs, recycle};
use ai::{AnnotationDetails, SubjectInstance, TrainingAnnotation};
use rusqlite::{Transaction, TransactionBehavior};

pub(super) fn conflict() -> IngestError {
    guidance_error(
        "annotation_conflict",
        "Image or annotation changed. Reopen the current image before editing.",
        json!({"action":"refresh_image"}),
    )
}

pub(super) fn respect_locks(
    details: &AnnotationDetails,
    training: &TrainingAnnotation,
) -> Result<(), IngestError> {
    for id in &details.locked_instances {
        let old = details.training.as_ref().ok_or_else(conflict)?;
        let subject = old
            .instances
            .iter()
            .find(|i| &i.instance_id == id)
            .ok_or_else(conflict)?;
        if !training.instances.contains(subject)
            || old.expression_sheet.iter().find(|c| &c.instance_id == id)
                != training
                    .expression_sheet
                    .iter()
                    .find(|c| &c.instance_id == id)
        {
            return Err(guidance_error(
                "human_review_required",
                "A person or expression is locked by a human. Preserve it or request manual review.",
                json!({"instance_id":id,"action":"leave_for_human_review"}),
            ));
        }
    }
    Ok(())
}

fn eligible(
    repo: &SqliteCatalog,
    m: &StoredMedia,
    d: &AnnotationDetails,
) -> Result<(), IngestError> {
    recycle::require_active(&repo.connection, m.id)?;
    if !m.keep
        || m.sha256.is_empty()
        || d.image_sha256.as_ref() != Some(&m.sha256)
        || d.training.is_none()
        || !d.review_reasons.is_empty()
        || !repo.agent_review_value(m.id)?.is_some_and(|r| {
            r["image_sha256"] == m.sha256
                && r["decision"] == "keep"
                && r["report"]["stage"] == "final"
                && r["report"]["retained_elements"].is_array()
        })
    {
        return Err(conflict());
    }
    Ok(())
}

impl SqliteCatalog {
    /// Pixel-changing Agent writes invalidate the whole bundle. Check once
    /// before preparation and again under the catalog's process-wide media lock.
    pub(crate) fn agent_pixel_fence(&self, m: &StoredMedia) -> Result<String, IngestError> {
        self.require_unedited(m.id)?;
        let d = annotation_details(self, m.id)?;
        if d.image_sha256.as_ref() == Some(&m.sha256) && !d.locked_instances.is_empty() {
            return Err(guidance_error(
                "human_review_required",
                "This edit would invalidate a human-locked instance. Request a local review.",
                json!({"action":"leave_for_human_review"}),
            ));
        }
        Ok(format!(
            "{}:{}",
            m.sha256,
            jobs::annotation_revision(self, m)?
        ))
    }

    pub(crate) fn check_pixel_fence(
        &self,
        m: &StoredMedia,
        fence: Option<&str>,
    ) -> Result<(), IngestError> {
        if let Some(expected) = fence {
            if self.agent_pixel_fence(m)? != expected {
                return Err(conflict());
            }
        }
        Ok(())
    }

    /// Open only the displayed bundle, capturing the complete agent revision
    /// (including sidecars and manual corrections) in one read transaction.
    pub fn region_revision(
        &self,
        id: i64,
        displayed: &AnnotationDetails,
    ) -> Result<String, IngestError> {
        let tx = storage(self.connection.unchecked_transaction())?;
        let m = self.media_by_id(id)?.ok_or_else(conflict)?;
        if &annotation_details(self, id)? != displayed {
            return Err(conflict());
        }
        eligible(self, &m, displayed)?;
        let revision = jobs::annotation_revision(self, &m)?;
        storage(tx.commit())?;
        Ok(revision)
    }

    /// Commit one reviewed set of boxes, preserving identity exclusions,
    /// caption provenance and all unrelated metadata. Audit and delta are
    /// transactionally coupled to the corrected bundle.
    pub fn commit_manual_regions(
        &self,
        id: i64,
        sha: &str,
        revision: &str,
        instances: Vec<SubjectInstance>,
        mut locked: Vec<String>,
    ) -> Result<AnnotationDetails, IngestError> {
        let _guard = self.media_lock.lock().map_err(|_| IngestError::Storage)?;
        let m = self.media_by_id(id)?.ok_or_else(conflict)?;
        if m.sha256 != sha || editing::hash(&m.path)? != sha {
            return Err(conflict());
        }
        let tx = storage(Transaction::new_unchecked(
            &self.connection,
            TransactionBehavior::Immediate,
        ))?;
        if self.media_by_id(id)?.as_ref() != Some(&m)
            || jobs::annotation_revision(self, &m)? != revision
        {
            return Err(conflict());
        }
        let mut d = annotation_details(self, id)?;
        eligible(self, &m, &d)?;
        let training = d.training.as_mut().ok_or_else(conflict)?;
        let before = std::mem::replace(&mut training.instances, instances);
        locked.sort();
        locked.dedup();
        if locked
            .iter()
            .any(|id| !training.instances.iter().any(|i| &i.instance_id == id))
        {
            return Err(IngestError::InvalidMedia);
        }
        training
            .validate(&m, &tag_rules(self, &m)?)
            .map_err(|reason| {
                guidance_error(
                    "invalid_training",
                    "Invalid instance correction.",
                    json!({"reason":reason}),
                )
            })?;
        // Changing the population must not silently contradict a count in
        // existing training TXT. Correct that separately, never rewrite it.
        if before.len() != training.instances.len() {
            if let Some(tags) = artifacts(self, id)?.into_iter().find(|a| a.kind == "tags") {
                let terms = tags
                    .content
                    .split(',')
                    .map(|t| t.trim().replace(' ', "_"))
                    .collect::<Vec<_>>();
                if bdm_domain::tags::minimum_depicted_people(&terms.join(" "))
                    > training.instances.len()
                    || (training.instances.len() != 1 && terms.iter().any(|t| t == "solo"))
                {
                    return Err(IngestError::InvalidMedia);
                }
            }
        }
        if before == training.instances && d.locked_instances == locked {
            return Ok(d);
        }
        let next = d
            .manual_region_revision
            .unwrap_or_default()
            .checked_add(1)
            .ok_or(IngestError::Integrity)?;
        self.audit(
            "manual_region_edit",
            &json!({"id":id,"image_sha256":sha,"prior_revision":revision,
            "manual_revision":next,"before":before,"after":training.instances,
            "previous_locks":d.locked_instances,"locks":locked})
            .to_string(),
        )?;
        d.locked_instances = locked;
        d.manual_region_revision = Some(next);
        self.save_annotation_details(id, &d)?;
        storage(tx.commit())?;
        Ok(d)
    }
}
