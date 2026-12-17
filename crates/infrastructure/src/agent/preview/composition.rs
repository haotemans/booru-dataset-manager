//! Geometry-only shortlisting. The host supplies observations, compares the
//! actual native preview(s) and may always prefer the uncropped original.
use crate::agent::{
    contract::feedback,
    control_params::{CropComposition, MediaIdArgs},
    tools, ServiceReply, Settings,
};
use crate::catalog::SqliteCatalog;
use bdm_domain::{
    editing::CropRect,
    training::{bucket_choices, RATIOS, STEP},
};
use bdm_ports::IngestError;
use serde_json::{json, Value};

type Box1000 = [u32; 4];

pub(in crate::agent) fn plan(
    repo: &SqliteCatalog,
    settings: &Settings,
    args: MediaIdArgs,
) -> Result<ServiceReply, IngestError> {
    let id = args.media_id;
    let media = if args.composition.is_some() || args.expected_sha256.is_some() {
        let media = tools::media(repo, settings, id, None)?;
        if args.expected_sha256.as_deref() != Some(media.sha256.as_str()) {
            return Err(feedback(
                "stale_image",
                "Use the current inspected SHA with these composition observations.",
                None,
            ));
        }
        media
    } else {
        repo.media_by_id(id)?.ok_or(IngestError::InvalidMedia)?
    };
    let dims = media.dimensions();
    let choices = bucket_choices(dims.0, dims.1);
    let mut reply = json!({"media_id":id,"sha256":media.sha256,"choices":choices,"native_pixels_unchanged":true,
        "next":{"tool":"bdm_view_image","hint":"Planning is geometry only; inspect composition before selecting a crop."}});
    if let Some(notes) = args.composition {
        notes.validate_input()?;
        if notes.protected_regions.is_empty() {
            return Err(feedback(
                "invalid_arguments",
                "At least one observed protected region is required for composition planning.",
                None,
            ));
        }
        reply["composition_plan"] = shortlist(dims, &notes);
        reply["next"] = json!({"action":"compare_with_original","hint":"These observations and geometric suggestions are not inspection evidence. Preview selected boxes with work_preview and compare actual full images before deciding. Keep the original or replan if needed."});
    }
    Ok(ServiceReply::success(reply))
}

// At most five intervals per axis irrespective of the number of subjects.
// Only trim outside the protected envelope. Upper edges of integer-pixel
// crops are exclusive; the final *aligned* selection is validated again.
fn intervals(axis: usize, protected: Box1000, notes: &CropComposition) -> Vec<(u32, u32)> {
    let mut lo = 0;
    let mut hi = 1000;
    for r in &notes.removed_regions {
        if r[axis + 2] <= protected[axis] {
            lo = lo.max(r[axis + 2]);
        }
        if r[axis] >= protected[axis + 2] {
            hi = hi.min(r[axis]);
        }
    }
    let mut spans = vec![(0, 1000), (lo, 1000), (0, hi), (lo, hi)];
    let margin = (protected[axis] - lo).min(hi - protected[axis + 2]);
    spans.push((protected[axis] - margin, protected[axis + 2] + margin));
    spans.sort_unstable();
    spans.dedup();
    spans
}

struct Candidate {
    bbox: Box1000,
    ratio: &'static str,
    native: CropRect,
    retained: f64,
    offset: f64,
    tier: u32,
}

impl Candidate {
    fn distinct(&self, other: &Self) -> bool {
        let (a, b) = (self.native, other.native);
        [
            a.x.abs_diff(b.x),
            a.y.abs_diff(b.y),
            a.width.abs_diff(b.width),
            a.height.abs_diff(b.height),
        ]
        .into_iter()
        .any(|d| d >= STEP)
    }
    fn summary(&self, goal: &str) -> Value {
        json!({"goal":goal,"bbox_1000_xyxy":self.bbox,"ratio":self.ratio,"selection":self.native,
            "resolution":self.tier,"retained_fraction":self.retained,"loss_fraction":1.-self.retained,
            "protected_envelope_center_offset":self.offset,"removed_region_overlap":0,
            "native_pixels":u64::from(self.native.width)*u64::from(self.native.height)})
    }
}

fn shortlist(dims: (u32, u32), notes: &CropComposition) -> Value {
    let protected = notes
        .protected_regions
        .iter()
        .fold([1000, 1000, 0, 0], |p, r| {
            [
                p[0].min(r[0]),
                p[1].min(r[1]),
                p[2].max(r[2]),
                p[3].max(r[3]),
            ]
        });
    let xs = intervals(0, protected, notes);
    let ys = intervals(1, protected, notes);
    let mut choices = Vec::new();
    let mut feasible = 0;
    for (ratio, _, _) in RATIOS {
        let before = choices.len();
        for &(left, right) in &xs {
            for &(top, bottom) in &ys {
                let bbox = [left, top, right, bottom];
                let Ok(outer) = tools::rect(bbox, dims) else {
                    continue;
                };
                let Ok((native, bucket)) = tools::crop_geometry(outer, ratio) else {
                    continue;
                };
                if notes.validate(native, dims).is_err() {
                    continue;
                }
                let offset = |axis: usize, extent: u32, start: u32, len: u32| {
                    let center = f64::from(protected[axis] + protected[axis + 2])
                        * f64::from(extent)
                        / 2000.;
                    ((center - f64::from(start)) / f64::from(len) - 0.5).abs()
                };
                choices.push(Candidate {
                    bbox,
                    ratio,
                    native,
                    tier: bucket.resolution,
                    retained: (f64::from(native.width) * f64::from(native.height))
                        / (f64::from(dims.0) * f64::from(dims.1)),
                    offset: offset(0, dims.0, native.x, native.width)
                        + offset(1, dims.1, native.y, native.height),
                });
            }
        }
        feasible += usize::from(choices.len() > before);
    }
    choices.sort_by(|a, b| {
        b.retained
            .total_cmp(&a.retained)
            .then_with(|| a.offset.total_cmp(&b.offset))
    });
    let mut proposals = Vec::new();
    // A preset alone, or a one-grid rounding change, is not a reason to crop.
    if !notes.removed_regions.is_empty() {
        if let Some(a) = choices.first() {
            proposals.push(a.summary("preserve_native_area"));
            if let Some(b) = choices
                .iter()
                .filter(|b| {
                    b.distinct(a) && b.retained >= a.retained * 0.85 && b.offset + 0.02 < a.offset
                })
                .min_by(|a, b| a.offset.total_cmp(&b.offset))
            {
                proposals.push(b.summary("recenter_protected_envelope"));
            }
        }
    }
    json!({"geometry_only":true,"ratios_checked":RATIOS.len(),"feasible_ratios":feasible,
        "original_available":true,"action":if proposals.is_empty() {"ORIGINAL_OR_REPLAN"} else {"INSPECT_PREVIEWS"},
        "candidates":proposals})
}
