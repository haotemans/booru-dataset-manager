//! Bounded, per-revision A/B receipts. The newest proof stays at the root of
//! the old JSON column so a v3 reader can still apply that one candidate.
//! Never derive a receipt from an apply request or a display-only hash.
use super::{error, IngestError, Value};
use crate::agent::{control_params::CropComposition, Settings};
use bdm_domain::editing::CropRect;
use serde::{Deserialize, Serialize};
use serde_json::json;

impl CropComposition {
    pub(super) fn take(payload: &mut Value) -> Result<Self, IngestError> {
        let Some(value) = payload
            .as_object_mut()
            .and_then(|v| v.remove("composition"))
        else {
            return Ok(Self::default());
        };
        let invalid = || {
            error(
                "invalid_arguments",
                "Use at most 32 normalized boxes per list and 8 brief observations per list",
            )
        };
        let notes: Self = serde_json::from_value(value).map_err(|_| invalid())?;
        notes.validate_input()?;
        Ok(notes)
    }

    pub(in crate::agent) fn validate_input(&self) -> Result<(), IngestError> {
        let notes = self;
        if notes.protected_regions.len() > 32
            || notes.removed_regions.len() > 32
            || notes.predicted_benefits.len() > 8
            || notes.risks.len() > 8
            || notes
                .predicted_benefits
                .iter()
                .chain(&notes.risks)
                .any(|text| {
                    text.trim().is_empty() || text.len() > 256 || text.chars().any(char::is_control)
                })
            || notes
                .protected_regions
                .iter()
                .chain(&notes.removed_regions)
                .any(|&[l, t, r, b]| l >= r || t >= b || r > 1000 || b > 1000)
        {
            return Err(error(
                "invalid_arguments",
                "Use at most 32 normalized boxes per list and 8 brief observations per list",
            ));
        }
        Ok(())
    }

    /// Check continuous half-open bounds, not a rounded display thumbnail.
    /// Pixel selection is the actual result of the 32-grid bucket adjustment.
    pub(in crate::agent) fn validate(
        &self,
        crop: CropRect,
        dims: (u32, u32),
    ) -> Result<(), IngestError> {
        let left = u64::from(crop.x) * 1000;
        let top = u64::from(crop.y) * 1000;
        let right = (u64::from(crop.x) + u64::from(crop.width)) * 1000;
        let bottom = (u64::from(crop.y) + u64::from(crop.height)) * 1000;
        let xyxy = |&[l, t, r, b]: &[u32; 4]| {
            [
                u64::from(l) * u64::from(dims.0),
                u64::from(t) * u64::from(dims.1),
                u64::from(r) * u64::from(dims.0),
                u64::from(b) * u64::from(dims.1),
            ]
        };
        if self
            .protected_regions
            .iter()
            .map(xyxy)
            .any(|[l, t, r, b]| l < left || t < top || r > right || b > bottom)
        {
            return Err(error(
                "protected_region_clipped",
                "Aligned native crop would clip a protected region. Replan or keep the original.",
            ));
        }
        if self
            .removed_regions
            .iter()
            .map(xyxy)
            .any(|[l, t, r, b]| l < right && t < bottom && r > left && b > top)
        {
            return Err(error("removed_region_retained", "Aligned native crop still contains a declared removed region. Replan or revise the claim."));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
enum Slot {
    #[default]
    A,
    B,
}

#[derive(Serialize, Deserialize)]
struct Proof {
    #[serde(default)]
    slot: Slot,
    media_id: i64,
    expected_sha256: String,
    bbox_1000_xyxy: [u32; 4],
    ratio: String,
    reason: String,
    model: String,
    preview_sha256: String,
    // Pre-upgrade receipts did not include native geometry or notes.
    #[serde(default)]
    selection: Option<CropRect>,
    #[serde(default)]
    composition: CropComposition,
}

impl Proof {
    fn matches(&self, args: &Value) -> bool {
        self.preview_sha256 == args["preview_sha256"]
            && self.ratio == args["ratio"]
            && args["bbox_1000_xyxy"] == json!(self.bbox_1000_xyxy)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Pair {
    #[serde(flatten)]
    current: Proof,
    #[serde(skip_serializing_if = "Option::is_none")]
    alternative: Option<Proof>,
}

impl Pair {
    pub(super) fn read(
        raw: Option<&str>,
        media: i64,
        sha: &str,
    ) -> Result<Option<Self>, IngestError> {
        let Some(raw) = raw else {
            return Ok(None);
        };
        let pair: Self = serde_json::from_str(raw).map_err(|_| IngestError::Storage)?;
        if pair
            .items()
            .any(|p| p.media_id != media || p.expected_sha256 != sha)
        {
            return Err(error(
                "revision_conflict",
                "Preview belongs to another revision; inspect a fresh image",
            ));
        }
        Ok(Some(pair))
    }

    pub(super) fn record(
        prior: Option<Self>,
        mut payload: Value,
        result: &mut Value,
        notes: CropComposition,
        dimensions: (u32, u32),
    ) -> Result<Self, IngestError> {
        let selection: CropRect = serde_json::from_value(result["selection"].clone())
            .map_err(|_| IngestError::Storage)?;
        notes.validate(selection, dimensions)?;
        payload["preview_sha256"] = result["preview_sha256"].clone();
        let mut current: Proof =
            serde_json::from_value(payload).map_err(|_| IngestError::Storage)?;
        current.selection = Some(selection);
        current.composition = notes;
        let alternative = prior.and_then(|pair| {
            let same = |p: &Proof| {
                p.selection == Some(selection)
                    || (p.bbox_1000_xyxy == current.bbox_1000_xyxy && p.ratio == current.ratio)
            };
            if same(&pair.current) {
                current.slot = pair.current.slot;
                pair.alternative
            } else {
                current.slot = match pair.current.slot {
                    Slot::A => Slot::B,
                    Slot::B => Slot::A,
                };
                Some(pair.current)
            }
        });
        let pair = Self {
            current,
            alternative,
        };
        result["crop_comparison"] = pair.comparison();
        result["preview_slot"] = json!(pair.current.slot);
        Ok(pair)
    }

    fn items(&self) -> impl Iterator<Item = &Proof> {
        std::iter::once(&self.current).chain(self.alternative.as_ref())
    }

    pub(super) fn comparison(&self) -> Value {
        let mut candidates = json!({});
        for proof in self.items() {
            candidates[match proof.slot {
                Slot::A => "A",
                Slot::B => "B",
            }] = json!(proof);
        }
        candidates
    }

    /// Restore just the selected preview, even for two ratios using one bbox:
    /// the old in-memory transport map keys only on media, hash and bbox.
    pub(super) fn restore(
        &self,
        settings: &Settings,
        apply: Option<&Value>,
    ) -> Result<Value, IngestError> {
        let proof = match apply {
            Some(args) => self.items().find(|p| p.matches(args)).ok_or_else(||error("preview_required","Echo one inspected proposal's exact bbox, ratio and preview_sha256 before applying"))?,
            None => &self.current,
        };
        settings
            .previews
            .lock()
            .map_err(|_| IngestError::Storage)?
            .insert(
                (
                    proof.media_id,
                    proof.expected_sha256.clone(),
                    proof.bbox_1000_xyxy,
                ),
                (proof.ratio.clone(), proof.preview_sha256.clone()),
            );
        Ok(json!(proof.slot))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tests::{leased_input, ok, service, start_work};
    use bdm_ports::IngestRepository;
    use md5::{Digest, Md5};
    use std::sync::atomic::AtomicBool;

    // 3:4 synthetic portrait, with a distinguishable strip confined to the lower 4%.
    fn portrait() -> (
        crate::workflow_tests::Fixture,
        bdm_domain::ingest::StoredMedia,
        Value,
    ) {
        let mut f = crate::workflow_tests::fixture();
        let image = image::RgbImage::from_fn(960, 1280, |x, y| {
            if y >= 1230 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([(x % 251) as u8, (y % 251) as u8, 64])
            }
        });
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        f.provider.bytes = bytes.into_inner();
        f.post.image_width = 960;
        f.post.image_height = 1280;
        f.post.md5 = format!("{:x}", Md5::digest(&f.provider.bytes));
        f.post.file_size = f.provider.bytes.len() as u64;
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
        let (s, item, _) = start_work(&f, m.id, "curate");
        ok(&s, "work_view", leased_input(&item, "v", json!({})));
        ok(
            &s,
            "work_assess",
            leased_input(
                &item,
                "triage",
                json!({"crop_candidate":true,"style":"synthetic","decision":"defer","model":"test","reason":"Inspect lower margin"}),
            ),
        );
        (f, m, item)
    }

    fn proposal(ratio: &str) -> Value {
        json!({"ratio":ratio,"bbox_1000_xyxy":[0,0,1000,940],"reason":"Keep center, remove bottom strip","model":"test",
              "composition":{"protected_regions":[[100,100,900,800]],"removed_regions":[[0,960,1000,1000]],"predicted_benefits":["Trim bottom band"],"risks":["Less margin"]}})
    }

    #[test]
    fn observed_bottom_strip_shortlists_a_wider_ratio_and_replays_exact_geometry() {
        let (f, m, item) = portrait();
        let s = service(&f, true);
        let legacy = ok(&s, "bucket_plan", json!({"media_id":m.id}));
        assert!(legacy.get("composition_plan").is_none());
        let notes = json!({"protected_regions":[[110,100,440,780],[620,140,890,720]],"removed_regions":[[0,960,1000,1000]]});
        let request = json!({"media_id":m.id,"expected_sha256":m.sha256,"composition":notes});
        let plan = ok(&s, "bucket_plan", request.clone());
        assert_eq!(legacy["choices"], plan["choices"]);
        let geometry = &plan["composition_plan"];
        assert_eq!(geometry["ratios_checked"], 17);
        assert_eq!(geometry["geometry_only"], true);
        let candidates = geometry["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 2, "{geometry}");
        assert_eq!(candidates[0]["ratio"], "4:5");
        assert_eq!(candidates[0]["selection"]["width"], 960);
        assert_ne!(candidates[0]["selection"], candidates[1]["selection"]);
        assert!(
            candidates[1]["protected_envelope_center_offset"]
                .as_f64()
                .unwrap()
                < candidates[0]["protected_envelope_center_offset"]
                    .as_f64()
                    .unwrap()
        );
        for (candidate, slot) in candidates.iter().zip(["A", "B"]) {
            let inputs = json!({"ratio":candidate["ratio"],"bbox_1000_xyxy":candidate["bbox_1000_xyxy"],"composition":notes,"model":"test","reason":"Protect both instances, avoiding observed bottom band"});
            let preview = ok(&s, "work_preview", leased_input(&item, slot, inputs));
            assert_eq!(preview["preview_slot"], slot);
            assert_eq!(preview["selection"], candidate["selection"]);
            assert!(preview["preview_sha256"]
                .as_str()
                .is_some_and(|s| s.len() == 64));
        }
        assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
        let mut stale = request.clone();
        stale["expected_sha256"] = json!("wrong");
        assert_eq!(
            s.execute("bucket_plan", stale).metadata["code"],
            "stale_image"
        );
        let mut invalid = request;
        invalid["composition"]["protected_regions"] = json!([[0, 0, 500, 1002]]);
        assert_eq!(
            s.execute("bucket_plan", invalid).metadata["code"],
            "invalid_arguments"
        );
    }

    #[test]
    fn planner_never_recommends_clipping_an_edge_subject_or_forcing_an_unneeded_crop() {
        let (f, m, _) = portrait();
        let s = service(&f, true);
        for notes in [
            json!({"protected_regions":[[0,0,1000,1000]]}),
            json!({"protected_regions":[[110,10,900,990]],"removed_regions":[[0,960,1000,1000]]}),
            json!({"protected_regions":[[0,0,160,880],[840,0,1000,880]],"removed_regions":[[0,0,100,100]]}),
        ] {
            let result = ok(
                &s,
                "bucket_plan",
                json!({"media_id":m.id,"expected_sha256":m.sha256,"composition":notes}),
            );
            let geometry = &result["composition_plan"];
            assert_eq!(geometry["action"], "ORIGINAL_OR_REPLAN");
            assert_eq!(geometry["candidates"], json!([]));
            assert_eq!(geometry["original_available"], true);
        }
        assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
    }

    #[test]
    fn both_cross_ratio_receipts_survive_reopen_and_cannot_be_mixed() {
        for slot in ["A", "B"] {
            let (f, m, item) = portrait();
            let s = service(&f, true);
            let a = ok(
                &s,
                "work_preview",
                leased_input(&item, "a", proposal("3:4")),
            );
            let b = ok(
                &s,
                "work_preview",
                leased_input(&item, "b", proposal("4:5")),
            );
            assert_eq!(a["preview_slot"], "A");
            assert_eq!(b["preview_slot"], "B");
            assert_eq!(a["crop_comparison"]["A"], b["crop_comparison"]["A"]);
            assert_ne!(a["preview_sha256"], b["preview_sha256"]);
            assert_eq!(b["selection"]["width"], 960);
            assert_eq!(b["selection"]["height"].as_u64().unwrap() % 32, 0);
            drop(s);
            let s = service(&f, true);
            let proof = &b["crop_comparison"][slot];
            let mut apply = json!({"ratio":proof["ratio"],"bbox_1000_xyxy":proof["bbox_1000_xyxy"],"model":"test","reason":"Compared previews","preview_sha256":if slot=="A" {&b["preview_sha256"]} else {&a["preview_sha256"]}});
            assert_eq!(
                s.execute("work_apply", leased_input(&item, "mixed", apply.clone()))
                    .metadata["code"],
                "preview_required"
            );
            apply["preview_sha256"] = proof["preview_sha256"].clone();
            let mut destructive = apply.clone();
            destructive["overwrite_original"] = json!(true);
            assert_eq!(
                s.execute("work_apply", leased_input(&item, "no", destructive))
                    .metadata["code"],
                "invalid_arguments"
            );
            let request = leased_input(&item, "save", apply);
            let saved = ok(&s, "work_apply", request.clone());
            assert_eq!(saved["selected_crop"], slot);
            assert_eq!(saved["media"]["sha256"], proof["preview_sha256"]);
            assert_eq!(saved["next"]["operation"], "work_view");
            assert_eq!(ok(&s, "work_apply", request), saved);
            let current = f.repo.media_by_id(m.id).unwrap().unwrap();
            let original = current.edit.unwrap().source_archive.unwrap();
            assert_eq!(crate::editing::hash(&original.path).unwrap(), m.sha256);
        }
    }

    #[test]
    fn rejected_geometry_never_replaces_receipts_and_original_can_win() {
        let (f, m, item) = portrait();
        let s = service(&f, true);
        for ratio in ["3:4", "4:5"] {
            ok(
                &s,
                "work_preview",
                leased_input(&item, "p", proposal(ratio)),
            );
        }
        let mut clipped = proposal("3:4");
        clipped["composition"]["protected_regions"] = json!([[0, 0, 1000, 940]]);
        assert_eq!(
            s.execute("work_preview", leased_input(&item, "clipped", clipped))
                .metadata["code"],
            "protected_region_clipped"
        );
        let mut retained = proposal("4:5");
        retained["composition"]["removed_regions"] = json!([[100, 100, 200, 200]]);
        assert_eq!(
            s.execute("work_preview", leased_input(&item, "retained", retained))
                .metadata["code"],
            "removed_region_retained"
        );
        let original = ok(
            &s,
            "work_assess",
            leased_input(
                &item,
                "keep",
                json!({"decision":"keep","retained_elements":[],"crop_outcome":"not_improved","model":"test","style":"synthetic","reason":"Neither improved margins"}),
            ),
        );
        assert_eq!(original["selected_crop"], "ORIGINAL");
        assert_eq!(original["crop_comparison"].as_object().unwrap().len(), 2);
        assert_eq!(original["next_stage"], "annotation");
        assert_eq!(crate::editing::hash(&m.path).unwrap(), m.sha256);
        assert!(f.repo.media_by_id(m.id).unwrap().unwrap().edit.is_none());
    }

    #[test]
    fn legacy_proof_is_readable_and_a_third_distinct_preview_evicts_only_the_oldest() {
        let legacy = json!({"media_id":12,"expected_sha256":"original","preview_sha256":"legacy","ratio":"3:4","bbox_1000_xyxy":[0,0,1000,1000],"model":"test","reason":"Legacy proof","apply":false});
        let mut pair = Pair::read(Some(&legacy.to_string()), 12, "original").unwrap();
        assert!(pair.as_ref().unwrap().current.matches(&legacy));
        assert!(Pair::read(Some(&legacy.to_string()), 12, "changed").is_err());
        for (ratio, width) in [("4:5", 896), ("4:5", 896), ("1:1", 768)] {
            let mut candidate = legacy.clone();
            candidate["ratio"] = json!(ratio);
            let mut result = json!({"selection":{"x":0,"y":0,"width":width,"height":768},"preview_sha256":ratio});
            pair = Some(
                Pair::record(
                    pair,
                    candidate,
                    &mut result,
                    CropComposition::default(),
                    (960, 1280),
                )
                .unwrap(),
            );
            assert_eq!(result["crop_comparison"].as_object().unwrap().len(), 2);
        }
        let latest = pair.unwrap().comparison();
        assert_eq!(latest["A"]["ratio"], "1:1");
        assert_eq!(latest["B"]["ratio"], "4:5");
    }
}
