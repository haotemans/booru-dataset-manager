//! A crop proposal cannot apply itself. Store only verified geometry, regenerate
//! the native preview on the next lease, and compare both images in a separately
//! authorized and budgeted call. Any version or hash mismatch leaves it unapplied.
use super::{runner::Lease, *};

pub(super) fn propose(
    service: &AgentService,
    repo: &SqliteCatalog,
    lease: &Lease,
    id: &str,
    payload: Value,
) -> Result<&'static str> {
    let composition = &payload["composition"];
    if !composition["protected_regions"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        return Ok("invalid");
    }
    let preview = lease.submit(service, "work_preview", "", payload.clone());
    if preview.is_error
        || !preview.metadata["preview_sha256"].is_string()
        || preview.image.is_none()
    {
        return Ok("invalid");
    }
    let mut regions = json!({"protected_regions":composition["protected_regions"]});
    if composition["removed_regions"].is_array() {
        regions["removed_regions"] = composition["removed_regions"].clone();
    }
    let proposal = json!({"ratio":preview.metadata["ratio"],"bbox_1000_xyxy":preview.metadata["bbox_1000_xyxy"],
                         "preview_sha256":preview.metadata["preview_sha256"],"composition":regions});
    let tx = storage(Transaction::new_unchecked(
        &repo.connection,
        TransactionBehavior::Immediate,
    ))?;
    if !lease.authorized(&tx, &state(&tx, lease.job)?)? || storage(tx.execute(
        "UPDATE agent_vision_attempts SET outcome=json_set(coalesce(outcome,'{}'),'$.proposal',json(?2))
         WHERE request_id=?1 AND job_id=?3 AND work_id=?4 AND stage='crop'
          AND EXISTS(SELECT 1 FROM agent_provider_receipts WHERE request_id=?1 AND operation='work_preview' AND status='retrieving')",
        params![id,proposal.to_string(),lease.job,lease.item["work_id"].as_i64()]))? != 1 {
        return Ok("stale");
    }
    storage(tx.commit())?;
    Ok("proposed")
}

pub(super) fn replay(
    service: &AgentService,
    model: &Profile,
    lease: &Lease,
) -> Result<Option<ServiceReply>> {
    let Some(proposal) = &lease.proposal else {
        return Ok(None);
    };
    let preview = lease.submit(service,"work_preview","",json!({
        "model":model.model,"reason":"Compare verified proposal against the current image",
        "ratio":proposal["ratio"],"bbox_1000_xyxy":proposal["bbox_1000_xyxy"],"composition":proposal["composition"]
    }));
    if preview.is_error
        || preview.image.is_none()
        || preview.metadata["preview_sha256"] != proposal["preview_sha256"]
    {
        return Err(IngestError::Integrity);
    }
    Ok(Some(preview))
}
