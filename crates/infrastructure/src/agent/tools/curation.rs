//! Curated screening is a conservative gate on the client's *observed* evidence.
//! It cannot recognize an image, grant a new purpose, or delete a file.
use super::{
    guidance_error, result, AssessArgs, AssessmentStage, Decision, RetainedElement, ServiceReply,
};
use crate::{catalog::SqliteCatalog, ingest::storage};
use bdm_ports::IngestError;
use rmcp::schemars;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Artwork {
    FinishedIllustration,
    HighQualityComic,
    LowCompletionComic,
    Sketch,
    Lineart,
    Unfinished,
    CharacterSheet,
    ExpressionSheet,
    Meme,
    PixelArt,
    ConceptArt,
    Variation,
    ProcessStage,
    Other,
}

#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
enum Purpose {
    Foundation,
    TextToImage,
    Aesthetic,
    Character,
    CharacterReference,
    StyleReference,
    MultiCharacter,
    Grounding,
    #[serde(alias = "image_editing")]
    Editing,
    Inpainting,
    Outpainting,
    SketchToImage,
    Colorization,
    ExpressionTransfer,
    OutfitTransfer,
    MultiReference,
    ContactSheet,
}

impl Purpose {
    fn general(self) -> bool {
        matches!(self, Self::Foundation | Self::TextToImage | Self::Aesthetic)
    }
}

/// Independent visual scores in 0..100. Leave unobservable or inapplicable axes null.
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Scores {
    completion: Option<u8>,
    technical_quality: Option<u8>,
    anatomy: Option<u8>,
    composition: Option<u8>,
    aesthetics: Option<u8>,
    clarity: Option<u8>,
    detail_quality: Option<u8>,
    training_value: Option<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Watermark,
    Signature,
    Logo,
    Account,
    QrCode,
    SourceLabel,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Impact {
    Retained,
    EdgeCrop,
    SubjectOverlap,
    LargeOcclusion,
    Uncertain,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Mark {
    kind: Kind,
    impact: Impact,
    /// Visible occurrence on the full current image, 0..1000 [left,top,right,bottom].
    bbox: [u16; 4],
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Assessment {
    artwork_type: Artwork,
    scores: Scores,
    /// Subjective certainty, not a calibrated probability.
    #[schemars(range(min = 0, max = 1))]
    confidence: Option<f64>,
    /// Observable evidence, not source popularity, tags or image dimensions.
    #[schemars(length(max = 16))]
    defects: Vec<String>,
    #[schemars(length(max = 16))]
    strengths: Vec<String>,
    suitable_for: Vec<Purpose>,
    /// [] means inspected and absent. Null means unknown. Excludes in-scene artwork text.
    #[schemars(length(max = 32))]
    watermarks: Option<Vec<Mark>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Queue {
    Premium,
    SpecialUse,
    HumanReview,
    Crop,
    RejectReview,
    Feedback,
}

#[derive(Serialize)]
pub(super) struct Route {
    policy: &'static str,
    queue: Queue,
    eligible_for: Vec<Purpose>,
    reasons: Vec<&'static str>,
}

impl Route {
    pub(super) fn decision(&self) -> Decision {
        match self.queue {
            Queue::Premium => Decision::Keep,
            Queue::RejectReview => Decision::Reject,
            _ => Decision::Defer,
        }
    }
}

fn invalid(message: &'static str) -> IngestError {
    guidance_error(
        "invalid_curation",
        message,
        json!({"action":"correct_request","fields":["curation"]}),
    )
}

impl Assessment {
    fn check(&self, args: &AssessArgs) -> Result<(), IngestError> {
        let s = &self.scores;
        if [
            s.completion,
            s.technical_quality,
            s.anatomy,
            s.composition,
            s.aesthetics,
            s.clarity,
            s.detail_quality,
            s.training_value,
        ]
        .into_iter()
        .flatten()
        .any(|v| v > 100)
            || self.confidence.is_some_and(|v| !(0.0..=1.0).contains(&v))
        {
            return Err(invalid(
                "Use scores 0..100, confidence 0..1 or null for unknown.",
            ));
        }
        for items in [&self.strengths, &self.defects] {
            if items.len() > 16
                || items.iter().any(|s| {
                    s.trim().is_empty() || s.len() > 384 || s.chars().any(char::is_control)
                })
            {
                return Err(invalid(
                    "Supply at most 16 nonempty observations per list, each <=384 bytes.",
                ));
            }
        }
        if self.suitable_for.len() > 17
            || self.suitable_for.iter().collect::<BTreeSet<_>>().len() != self.suitable_for.len()
        {
            return Err(invalid("List each proposed training purpose once."));
        }
        if let Some(marks) = &self.watermarks {
            if marks.len() > 32 || args.watermark_present == Some(marks.is_empty()) {
                return Err(invalid("Watermark inventory conflicts with watermark_present or exceeds 32 occurrences."));
            }
            let mut boxes = BTreeSet::new();
            for mark in marks {
                let [l, t, r, b] = mark.bbox;
                if l >= r || t >= b || r > 1000 || b > 1000 || !boxes.insert(mark.bbox) {
                    return Err(invalid("Use distinct nonempty watermark boxes on the current full image within 0..1000."));
                }
            }
        }
        Ok(())
    }

    fn check_retained(&self, args: &AssessArgs) -> Result<(), IngestError> {
        let elements = args.retained_elements.as_deref().ok_or_else(|| {
            invalid("Supply retained_elements for final KEEP, including [] if none.")
        })?;
        let marks = self.watermarks.as_deref().unwrap_or_default();
        let mut expected = BTreeSet::new();
        for mark in marks {
            expected.insert(match mark.kind {
                Kind::Signature => RetainedElement::Signature,
                Kind::Logo => RetainedElement::Logo,
                _ => RetainedElement::Watermark,
            });
        }
        let retained: BTreeSet<_> = elements
            .iter()
            .copied()
            .filter(|e| {
                matches!(
                    e,
                    RetainedElement::Signature | RetainedElement::Logo | RetainedElement::Watermark
                )
            })
            .collect();
        if expected != retained {
            return Err(invalid("Final watermark, signature and logo kinds must match retained_elements; include all retained BBoxes during annotation."));
        }
        Ok(())
    }

    fn route(&self, args: &AssessArgs) -> Result<Route, IngestError> {
        self.check(args)?;
        let mut reasons = Vec::new();
        let score = &self.scores;
        let certainty = self.confidence.unwrap_or_default();
        if certainty < 0.8 {
            reasons.push("low_confidence");
        }
        match &self.watermarks {
            None => reasons.push("watermarks_unknown"),
            Some(marks) => {
                if marks.iter().any(|m| {
                    matches!(
                        m.impact,
                        Impact::SubjectOverlap | Impact::LargeOcclusion | Impact::Uncertain
                    )
                }) {
                    reasons.push("watermark_review");
                }
                if !args.crop_candidate && marks.iter().any(|m| m.impact == Impact::EdgeCrop) {
                    reasons.push("inspect_edge_crop");
                }
            }
        }
        let mut route = Route {
            policy: "curation_v1",
            queue: Queue::HumanReview,
            eligible_for: Vec::new(),
            reasons,
        };
        if matches!(args.stage, AssessmentStage::Preliminary) {
            if args.crop_candidate {
                if !route.reasons.is_empty() {
                    return Err(invalid("Do not start an automatic crop on uncertain evidence or subject-covering marks; submit a final defer without crop_candidate for human review."));
                }
                route.queue = Queue::Crop;
            } else {
                route.reasons.push("preliminary_only");
            }
            return Ok(route);
        }
        if !route.reasons.is_empty() {
            return Ok(route);
        }
        if matches!(args.decision, Decision::Reject) {
            if certainty < 0.9
                || self.defects.is_empty()
                || ![
                    score.completion,
                    score.technical_quality,
                    score.anatomy,
                    score.composition,
                    score.aesthetics,
                    score.clarity,
                    score.detail_quality,
                    score.training_value,
                ]
                .into_iter()
                .flatten()
                .any(|v| v < 65)
                || !self.suitable_for.is_empty()
                || matches!(
                    self.artwork_type,
                    Artwork::Variation
                        | Artwork::ProcessStage
                        | Artwork::Sketch
                        | Artwork::Lineart
                        | Artwork::Unfinished
                        | Artwork::ExpressionSheet
                        | Artwork::CharacterSheet
                )
            {
                route.reasons.push("protect_possible_use");
            } else {
                route.queue = Queue::RejectReview;
            }
            return Ok(route);
        }
        if matches!(args.decision, Decision::Defer) {
            route.reasons.push("explicit_defer");
            return Ok(route);
        }
        let mut eligible: Vec<_> = self
            .suitable_for
            .iter()
            .copied()
            .filter(|p| !p.general())
            .collect();
        let requested_general = self.suitable_for.iter().any(|p| p.general());
        if self.strengths.is_empty() {
            route.reasons.push("missing_positive_evidence");
        }
        if self.suitable_for.is_empty() {
            route.reasons.push("no_training_purpose");
        }
        if !route.reasons.is_empty() {
            return Ok(route);
        }
        if requested_general {
            if matches!(
                self.artwork_type,
                Artwork::LowCompletionComic
                    | Artwork::Sketch
                    | Artwork::Lineart
                    | Artwork::Unfinished
                    | Artwork::ProcessStage
            ) || score.completion.is_none_or(|v| v < 75)
            {
                route.reasons.push("completion_not_premium");
            }
            if score.training_value.is_none_or(|v| v < 70)
                || score.aesthetics.is_none_or(|v| v < 75)
                || [score.technical_quality, score.composition, score.clarity]
                    .into_iter()
                    .any(|v| v.is_none_or(|v| v < 65))
                || [score.anatomy, score.detail_quality]
                    .into_iter()
                    .flatten()
                    .any(|v| v < 50)
            {
                route.reasons.push("premium_quality_review");
            }
            if route.reasons.is_empty() {
                self.check_retained(args)?;
                route.queue = Queue::Premium;
                eligible = self.suitable_for.clone();
            }
        }
        if route.queue != Queue::Premium && !eligible.is_empty() {
            // media.keep currently allows *general* export. Never confer that
            // permission on a sample whose only use is a specialized dataset.
            route.queue = Queue::SpecialUse;
            route.reasons.push("restricted_purpose");
        }
        route.eligible_for = eligible;
        Ok(route)
    }
}

/// Legacy 0..10 mirrors are derived only from recorded scores; prevent mixed
/// reports from passing one threshold with a different value in another UI.
pub(super) fn evaluate(args: &mut AssessArgs) -> Result<Option<Route>, IngestError> {
    let Some(c) = &args.curation else {
        return Ok(None);
    };
    let route = c.route(args)?;
    for (legacy, value) in [
        (&mut args.aesthetic, c.scores.aesthetics),
        (&mut args.training_suitability, c.scores.training_value),
        (&mut args.composition, c.scores.composition),
        (&mut args.detail, c.scores.detail_quality),
    ] {
        if let Some(v) = value {
            let scaled = f64::from(v) / 10.0;
            if legacy.is_some_and(|n| (n - scaled).abs() > 0.05) {
                return Err(invalid(
                    "Legacy scores use 0..10; omit them or match the 0..100 curation values.",
                ));
            }
            *legacy = Some(scaled);
        }
    }
    if let Some(marks) = &c.watermarks {
        args.watermark_present = Some(!marks.is_empty());
    }
    Ok(Some(route))
}

impl Assessment {
    pub(crate) fn aesthetic(&self) -> Option<f64> {
        self.scores
            .aesthetics
            .filter(|v| *v <= 100)
            .map(|v| f64::from(v) / 10.0)
    }
}

/// A sparse queue is allowed to return an empty page with a cursor. Bound the
/// number of *examined* rows as well as the number and size of returned rows.
/// No path lookup, thumbnail read or whole-library count is required.
pub(super) fn page(
    repo: &SqliteCatalog,
    queue: Queue,
    collection: Option<i64>,
    after: i64,
    limit: usize,
) -> Result<ServiceReply, IngestError> {
    let mut stmt = storage(repo.connection.prepare(
        "SELECT r.media_id,r.image_sha256,r.decision,r.report,
                CASE WHEN json_valid(m.metadata) THEN json_extract(m.metadata,'$.sha256')=r.image_sha256 END
                  AND r.decision!='recycled' AND json_valid(r.report)
                  AND NOT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=r.media_id)
                  AND (?2 IS NULL OR EXISTS(SELECT 1 FROM collection_media WHERE media_id=r.media_id AND collection_id=?2))
         FROM agent_reviews r LEFT JOIN media m ON m.id=r.media_id
         WHERE r.media_id>?1 ORDER BY r.media_id LIMIT 128"
    ))?;
    let mut rows = storage(stmt.query(params![after, collection]))?;
    let mut images = Vec::new();
    let mut cursor = None;
    let mut examined = 0;
    let mut bytes = 0;
    while let Some(row) = storage(rows.next())? {
        let id: i64 = storage(row.get(0))?;
        examined += 1;
        if storage(row.get::<_, Option<bool>>(4))? == Some(true) {
            let raw: String = storage(row.get(3))?;
            let report: Value = storage(serde_json::from_str(&raw))?;
            let restored = report["recycle"]["restored_at"].is_number();
            let active = if report["human_override"].is_object() {
                json!(Queue::Feedback)
            } else if report["annotation_hold"].is_object()
                || (restored && report["curation"].is_object())
            {
                json!(Queue::HumanReview)
            } else {
                report["curation_route"]["queue"].clone()
            };
            let sha: String = storage(row.get(1))?;
            if active == json!(queue)
                && report["media_id"] == id
                && report["expected_sha256"] == sha
            {
                let value = json!({"id":id,"sha256":sha,
                    "assessed_decision":if restored {json!("reject")} else {report["decision"].clone()},
                    "decision":storage(row.get::<_,String>(2))?,"model":report["model"],"reason":report["reason"],
                    "stage":report["stage"],"proposed_decision":report["proposed_decision"],
                    "curation":report["curation"],"curation_route":report["curation_route"],
                    "annotation_hold":report["annotation_hold"],"human_override":report["human_override"]});
                bytes += value.to_string().len();
                if !images.is_empty() && bytes > 64 * 1024 {
                    break;
                }
                images.push(value);
            }
        }
        cursor = Some(id);
        if images.len() >= limit {
            break;
        }
    }
    let more = examined == 128 || images.len() >= limit || bytes > 64 * 1024;
    Ok(result(
        json!({"images":images,"curation_queue":queue,"examined":examined,"next_after_id":if more {cursor} else {None},
        "next":{"action": if more {"continue_after_cursor_even_if_empty"} else {"scope_complete"}}}),
    ))
}

impl SqliteCatalog {
    /// Called only by desktop review/cancellation inside the existing transaction.
    /// Preserve the original assessment verbatim, record local corrections
    /// separately, and never promote them to classification rules.
    pub(crate) fn record_curation_override(
        db: &rusqlite::Connection,
        id: i64,
        decision: &str,
    ) -> Result<bool, IngestError> {
        use rusqlite::OptionalExtension;
        let item:Option<(String,String,String)> = storage(db.query_row(
            "SELECT r.image_sha256,r.decision,r.report FROM agent_reviews r JOIN media m ON m.id=r.media_id
             WHERE r.media_id=?1 AND json_extract(m.metadata,'$.sha256')=r.image_sha256
               AND CASE WHEN json_valid(r.report) THEN json_type(r.report,'$.curation')='object' END",
            [id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional())?;
        let Some((sha, previous, raw)) = item else {
            return Ok(false);
        };
        let mut report: Value = storage(serde_json::from_str(&raw))?;
        if previous == decision && report["human_override"]["human_decision"] == decision {
            return Ok(true);
        }
        let original = if report["recycle"]["restored_at"].is_number() {
            "reject"
        } else {
            report["decision"].as_str().unwrap_or_default()
        };
        let error_type = match (original, decision) {
            ("reject", "keep") => "false_negative",
            ("keep", "defer") => "approval_withdrawn",
            ("reject", "defer") => "reject_cancelled",
            ("defer", "keep") => "defer_approved",
            _ => "confirmation",
        };
        let feedback = json!({"media_id":id,"image_sha256":sha,"original_decision":original,
            "previous_decision":previous,"human_decision":decision,"error_type":error_type,
            "model":report["model"],"policy":report["curation_route"]["policy"],
            "revision":report["human_override"]["revision"].as_u64().unwrap_or(0).saturating_add(1),
            "artwork_type":report["curation"]["artwork_type"],"at":crate::agent::jobs::now()});
        report["human_override"] = feedback.clone();
        storage(db.execute("UPDATE agent_reviews SET decision=?2,report=?3,survivor_id=NULL,survivor_sha256=NULL WHERE media_id=?1",
            params![id,decision,report.to_string()]))?;
        storage(db.execute(
            "INSERT INTO audit_log(action,metadata) VALUES('curation_feedback',?1)",
            [feedback.to_string()],
        ))?;
        Ok(true)
    }
}

/// An annotation concern suspends general eligibility; it is not a new visual
/// assessment. Keep the evidence needed for later review and reconciliation.
pub(super) fn hold_for_review(
    repo: &SqliteCatalog,
    media: &bdm_domain::ingest::StoredMedia,
    model: &str,
    reasons: &[String],
) -> Result<(), IngestError> {
    let transaction = storage(repo.connection.unchecked_transaction())?;
    let concern = json!({"reason":reasons.join("; "),"model":model,"review_reasons":reasons});
    let prior = repo
        .agent_review_value(media.id)?
        .filter(|r| r["image_sha256"] == media.sha256 && r["report"]["curation"].is_object());
    let report = if let Some(mut prior) = prior {
        if prior["report"]["human_override"].is_object() {
            return Err(guidance_error(
                "human_review_required",
                "Preserve the manual decision.",
                json!({"action":"leave_for_human_review"}),
            ));
        }
        prior["report"]["annotation_hold"] = concern;
        prior["report"].take()
    } else {
        concern
    };
    super::state::save_review(repo, media.id, &media.sha256, "defer", &report, None)?;
    storage(transaction.execute("UPDATE media SET keep=0 WHERE id=?1", [media.id]))?;
    storage(transaction.commit())
}
