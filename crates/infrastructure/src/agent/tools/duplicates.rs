//! Candidate discovery is advisory. Pair review is a single, fenced mutation;
//! similarity scores are never evidence of interchangeable originals.
use super::{guidance_error, media, provenance, result, seen, writes};
use crate::{
    agent::{state, PairArgs, ScanArgs, ServiceReply, Settings},
    catalog::SqliteCatalog,
    ingest::{self, storage},
};
use bdm_domain::{dedup::DuplicateCandidate, ingest::StoredMedia};
use bdm_ports::IngestError;
use image::{ImageDecoder, ImageReader, RgbaImage};
use rusqlite::{params, OptionalExtension};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, io::Cursor, sync::atomic::AtomicBool};

pub(in crate::agent) fn scan(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: ScanArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    if args.media_ids.len() > 64 {
        return Err(IngestError::InvalidMedia);
    }
    let ids = args.media_ids.into_iter().collect::<BTreeSet<_>>();
    if ids.len() < 2
        || args
            .similarity
            .is_some_and(|s| !s.is_finite() || !(0.85..=1.0).contains(&s))
    {
        return Err(IngestError::InvalidMedia);
    }
    for id in &ids {
        media(repo, settings, *id, None)?;
    }
    // Analysis runs outside the media mutation lock. visual::run revalidates
    // and commits under a short lock for each analyzed image.
    let mut job = repo.new_workflow("agent-dedup", ids.iter().copied().collect())?;
    job.dismissed = true;
    job.review_similarity = Some(args.similarity.unwrap_or(0.95));
    crate::visual::run(
        repo,
        &mut job,
        &settings.project_root.join("models/dinov3"),
        &AtomicBool::new(false),
        |_| {},
    )?;
    let (count, candidates) = scoped_candidates(repo, &ids)?;
    repo.audit(
        "agent_duplicate_scan",
        &json!({"job":job.id,"ids":ids,"state":job.state}).to_string(),
    )?;
    Ok(result(
        json!({"state":job.state,"error":job.error,"candidate_count":count,"candidates":candidates,"more_pending":count>24,"files_deleted":0,
            "next":{"action":"inspect_pairs_or_report_scan_error","tool":"bdm_view_image","hint":"On analysis failure report it; do not claim dedup complete. View both current images first. Only unedited pixel-identical originals may enter duplicate deletion review. Keep variants separately or leave for human review."}}),
    ))
}

// Drive the composite PK from the two SMALL input sets. Even for a popular
// image with a million neighbours, probe at most 64 * 63 / 2 candidate keys.
const SCOPED: &str = "
    WITH scope(id) AS MATERIALIZED (SELECT value FROM json_each(?1))
    SELECT c.first_id, c.second_id, c.metadata
    FROM scope a CROSS JOIN scope b CROSS JOIN duplicate_candidates c
    WHERE a.id < b.id AND c.first_id=a.id AND c.second_id=b.id
    ORDER BY a.id, b.id";

fn scoped_candidates(
    repo: &SqliteCatalog,
    ids: &BTreeSet<i64>,
) -> Result<(usize, Vec<DuplicateCandidate>), IngestError> {
    let mut stmt = storage(repo.connection.prepare(SCOPED))?;
    let mut rows = storage(stmt.query([storage(serde_json::to_string(ids))?]))?;
    let mut count = 0;
    let mut out = Vec::new();
    while let Some(row) = storage(rows.next())? {
        let raw: String = storage(row.get(2))?;
        let candidate: DuplicateCandidate = storage(serde_json::from_str(&raw))?;
        if (candidate.first, candidate.second) != (storage(row.get(0))?, storage(row.get(1))?) {
            return Err(IngestError::Integrity);
        }
        if candidate.state == "pending" {
            count += 1;
            if out.len() < 24 {
                out.push(candidate);
            }
        }
    }
    Ok((count, out))
}

fn conflict(message: &'static str) -> IngestError {
    guidance_error(
        "invalid_transition",
        message,
        json!({"action":"request_local_review","files_deleted":0}),
    )
}

fn pending(repo: &SqliteCatalog, ids: [i64; 2]) -> Result<DuplicateCandidate, IngestError> {
    let raw: Option<String> = storage(
        repo.connection
            .query_row(
                "SELECT metadata FROM duplicate_candidates WHERE first_id=?1 AND second_id=?2",
                ids,
                |row| row.get(0),
            )
            .optional(),
    )?;
    let pair: DuplicateCandidate =
        storage(serde_json::from_str(&raw.ok_or_else(|| {
            conflict("No scanned candidate. Inspect the current scan first.")
        })?))?;
    if [pair.first, pair.second] != ids || pair.state != "pending" {
        return Err(conflict(
            "This pair has already been resolved or changed. Preserve that decision.",
        ));
    }
    Ok(pair)
}

fn unmodified(m: &StoredMedia) -> bool {
    m.edit.is_none() && m.source_sha256 == m.sha256
}

struct Pixels {
    native_sha256: String,
    dimensions: (u32, u32),
    color: image::ColorType,
    orientation: image::metadata::Orientation,
    profile: Option<[u8; 32]>,
    preview: RgbaImage,
}

// Validate the actual immutable bytes and compare native samples, including
// alpha and 16-bit channels. Decode one bounded image at a time, outside the
// catalog mutation lock. The preview is ONLY a change-location hint.
fn pixels(m: &StoredMedia) -> Result<Pixels, IngestError> {
    if !unmodified(m) {
        return Err(conflict(
            "Edited, normalized or unknown originals need human comparison.",
        ));
    }
    let bytes = ingest::read_capped_bytes(&m.path)?;
    if format!("{:x}", Sha256::digest(&bytes)) != m.sha256 {
        return Err(IngestError::Integrity);
    }
    let mut reader = storage(ImageReader::new(Cursor::new(&bytes)).with_guessed_format())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = storage(reader.into_decoder())?;
    if decoder.total_bytes() > 256 * 1024 * 1024 {
        return Err(conflict(
            "Pixel comparison exceeds the decode budget. Leave for human review.",
        ));
    }
    let orientation = storage(decoder.orientation())?;
    let profile = storage(decoder.icc_profile())?.map(|icc| Sha256::digest(icc).into());
    drop(decoder);
    let image = ingest::validate(&bytes, &m.post, m.minimum_short_side)?;
    Ok(Pixels {
        native_sha256: format!("{:x}", Sha256::digest(image.as_bytes())),
        dimensions: (image.width(), image.height()),
        color: image.color(),
        orientation,
        profile,
        preview: image.thumbnail(256, 256).into_rgba8(),
    })
}

// A coarse high-contrast delta, not a semantic edit label or edit mask.
// Absence of a hint (including small changes or compression noise) is never
// considered evidence of equivalence. Bounds are half-open in current pixels.
fn difference_hint(a: &RgbaImage, b: &RgbaImage) -> Option<[u32; 4]> {
    let (w, h) = a.dimensions();
    if b.dimensions() != (w, h) || w == 0 || h == 0 {
        return None;
    }
    let mut bounds = [w, h, 0, 0];
    for ((x, y, p), q) in a.enumerate_pixels().zip(b.pixels()) {
        if p.0.iter().zip(q.0).any(|(v, other)| v.abs_diff(other) > 16) {
            bounds[0] = bounds[0].min(x);
            bounds[1] = bounds[1].min(y);
            bounds[2] = bounds[2].max(x + 1);
            bounds[3] = bounds[3].max(y + 1);
        }
    }
    (bounds[0] < bounds[2]).then(|| {
        [
            bounds[0] * 1000 / w,
            bounds[1] * 1000 / h,
            (bounds[2] * 1000).div_ceil(w),
            (bounds[3] * 1000).div_ceil(h),
        ]
    })
}

fn prove_equal(first: &StoredMedia, second: &StoredMedia) -> Result<String, IngestError> {
    let a = pixels(first)?;
    let b = pixels(second)?;
    if a.dimensions != b.dimensions
        || a.color != b.color
        || a.orientation != b.orientation
        || a.profile != b.profile
    {
        return Err(conflict(
            "Geometry, orientation, color type or ICC profile differs. Human comparison required.",
        ));
    }
    if a.native_sha256 != b.native_sha256 {
        return Err(guidance_error(
            "invalid_transition",
            "Different pixels are not proof of duplicate artwork. No image was queued.",
            json!({"action":"keep_both_or_request_local_review","files_deleted":0,
                "difference_hint_bbox_1000_xyxy":difference_hint(&a.preview,&b.preview),
                "hint":"A coarse current-image contrast hint is not a semantic label. Inspect the originals, including any expression or outfit changes. Null does not prove equality."}),
        ));
    }
    Ok(a.native_sha256)
}

fn inspected(
    repo: &SqliteCatalog,
    settings: &Settings,
    args: &PairArgs,
) -> Result<[StoredMedia; 2], IngestError> {
    let first = media(
        repo,
        settings,
        args.first_id,
        Some(&args.expected_sha256[0]),
    )?;
    let second = media(
        repo,
        settings,
        args.second_id,
        Some(&args.expected_sha256[1]),
    )?;
    seen(settings, &first.sha256)?;
    seen(settings, &second.sha256)?;
    Ok([first, second])
}

pub(in crate::agent) fn pair(
    repo: &mut SqliteCatalog,
    settings: &Settings,
    args: PairArgs,
) -> Result<ServiceReply, IngestError> {
    writes(settings)?;
    provenance(&args.reason, &args.model)?;
    let mut ids = [args.first_id, args.second_id];
    ids.sort_unstable();
    if ids[0] <= 0 || ids[0] == ids[1] || args.survivor_id.is_some_and(|id| !ids.contains(&id)) {
        return Err(IngestError::InvalidMedia);
    }
    let original = pending(repo, ids)?;
    let proof = if args.survivor_id.is_some() {
        let [first, second] = inspected(repo, settings, &args)?;
        Some(prove_equal(&first, &second)?)
    } else {
        None
    };

    let _guard = repo.media_lock.lock().map_err(|_| IngestError::Storage)?;
    let tx = storage(rusqlite::Transaction::new_unchecked(
        &repo.connection,
        rusqlite::TransactionBehavior::Immediate,
    ))?;
    // Claims use SQLite without the file lock. Fence leases and manual state
    // under the same writer transaction as the review and audit records.
    let [first, second] = inspected(repo, settings, &args)?;
    if pending(repo, ids)? != original {
        return Err(conflict(
            "Candidate evidence changed. Inspect the current scan again.",
        ));
    }
    let report = json!({"stage":"duplicate","first_id":first.id,"second_id":second.id,"survivor_id":args.survivor_id,
        "expected_sha256":args.expected_sha256, "native_pixel_sha256":proof,
        "candidate":original,"reason":args.reason,"model":args.model});
    if let Some(id) = args.survivor_id {
        let (keep, reject) = if first.id == id {
            (&first, &second)
        } else {
            (&second, &first)
        };
        crate::workflows::verify_delete_text(&tx, reject)?;
        let reviewed: bool = storage(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM text_artifacts WHERE media_id=?1 AND is_current=1 AND (reviewed=1 OR provenance!='local-normalization-v1'))",
            [reject.id], |row| row.get(0),
        ))?;
        let existing = repo.agent_review_value(keep.id)?;
        if !unmodified(keep)
            || !unmodified(reject)
            || reject.keep
            || reviewed
            || !reject.character_override.is_empty()
            || repo.agent_review_value(reject.id)?.is_some()
            || existing
                .as_ref()
                .is_some_and(|r| r["decision"] != "keep" || r["image_sha256"] != keep.sha256)
        {
            return Err(conflict(
                "Existing review, protection or edit. No decision was replaced.",
            ));
        }
        state::save_review(
            repo,
            reject.id,
            &reject.sha256,
            "reject",
            &report,
            Some((keep.id, &keep.sha256)),
        )?;
        // Reserve this survivor against overlapping proposals, without
        // converting a pair choice into final quality/training approval.
        if existing.is_none() {
            state::save_review(repo, keep.id, &keep.sha256, "keep", &report, None)?;
        }
    } else {
        for m in [&first, &second] {
            if repo
                .agent_review_value(m.id)?
                .is_some_and(|r| r["decision"] == "reject")
            {
                return Err(conflict(
                    "Existing rejection needs human review before keeping both.",
                ));
            }
        }
    }
    // Keep-both is a relation decision, not an assessment of either image's
    // training quality. Preserve existing reviews and the discovery evidence.
    if storage(tx.execute(
        "UPDATE duplicate_candidates SET metadata=json_set(metadata,'$.state','rejected')
         WHERE first_id=?1 AND second_id=?2 AND json_extract(metadata,'$.state')='pending'",
        params![ids[0], ids[1]],
    ))? != 1
    {
        return Err(IngestError::Integrity);
    }
    repo.audit("agent_duplicate_decision", &report.to_string())?;
    storage(tx.commit())?;
    Ok(result(json!({"decision":report,"files_deleted":0,
        "queued_for_deletion":args.survivor_id.is_some(),
        "next":{"action":"continue_requested_workflow","hint":"Resolve the next returned pair; rescan if more_pending was true. Final deletion stays in the UI review queue."}})))
}

#[cfg(test)]
mod tests;
