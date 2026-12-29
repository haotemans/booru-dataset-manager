//! Optional dense training output. Never infer an identity from the prose or the box.
mod sheet;
use super::valid_box;
use crate::ai::identity;
use bdm_domain::{
    ingest::StoredMedia,
    tags::{normalize_media_tags, CharacterHierarchyCheck, NormalizedTags, TagRules},
};
use rmcp::schemars;
use serde::{Deserialize, Serialize};
pub use sheet::ExpressionCell;
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubjectInstance {
    /// Unique within this image. ASCII letters, digits, dash or underscore, 1..64 bytes.
    pub instance_id: String,
    /// Exact canonical local character tag. Omit both identity fields when uncertain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub character_tag: Option<String>,
    /// Exact source variant with a verified direct relation to character_tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_tag: Option<String>,
    /// Visible bounds [left,top,right,bottom], normalized integer edges 0..1000
    /// on the final image, top-left origin, right/bottom exclusive.
    pub bbox_1000_xyxy: [i64; 4],
    /// Distinct ordinary visual terms from the local vocabulary, not identities.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Anonymous factual prose for this instance only.
    pub caption: String,
}

impl SubjectInstance {
    /// Also checked before displaying boxes loaded from external or legacy catalogs.
    pub fn valid_bbox(&self) -> bool {
        valid_box(self.bbox_1000_xyxy)
    }
}

/// A source identity that is completely outside a native crop. This does
/// not change the original metadata or a manual character hierarchy decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CroppedSubject {
    /// Exact effective source tag: the specific outfit if one is present.
    pub source_tag: String,
    /// Visible bounds on the *parent*, not the final image. Normalized xyxy.
    pub parent_bbox_1000_xyxy: [i64; 4],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CropExclusions {
    /// SHA-256 of the inspected image immediately before its first native crop.
    pub parent_sha256: String,
    pub subjects: Vec<CroppedSubject>,
}

impl CropExclusions {
    fn validate(
        &self,
        media: &StoredMedia,
        rules: &TagRules,
        hierarchy: &CharacterHierarchyCheck,
        instances: &[SubjectInstance],
    ) -> Result<(), &'static str> {
        // Nested edits do not retain their intermediate dimensions. Never
        // project such boxes against an unrelated original or resized image.
        let dims = (media.post.image_width, media.post.image_height);
        let edit = media
            .edit
            .as_ref()
            .filter(|e| {
                e.operation == "crop"
                    && e.output_sha256 == media.sha256
                    && e.parent_sha256 == self.parent_sha256
                    && e.parent_sha256 == e.source_sha256
                    && e.parent_sha256 != e.output_sha256
                    && e.parent_sha256.len() == 64
                    && e.parent_sha256.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .ok_or("unverified_parent_crop")?;
        let mut crop = edit
            .crop
            .filter(|c| c.valid(dims))
            .ok_or("unverified_parent_crop")?;
        if let Some(plan) = &edit.training {
            if !plan.native
                || bdm_domain::training::verify(crop.width, crop.height, plan).as_ref() != Ok(plan)
            {
                return Err("unverified_parent_crop");
            }
            crop.x += plan.offset[0];
            crop.y += plan.offset[1];
            [crop.width, crop.height] = plan.output;
        }
        if media.dimensions() != (crop.width, crop.height) {
            return Err("unverified_parent_crop");
        }
        if self.subjects.is_empty()
            || self.subjects.len() > 64
            || instances.is_empty()
            || !hierarchy.ambiguous_bases.is_empty()
            || rules.validate_characters().is_err()
        {
            return Err("incomplete_crop_identity_inventory");
        }
        let mut remaining = hierarchy.effective_characters.clone();
        for instance in instances {
            let tag = instance
                .variant_tag
                .as_ref()
                .or(instance.character_tag.as_ref())
                .ok_or("unbound_visible_instance")?;
            if instance.variant_tag.is_none()
                && rules
                    .characters
                    .iter()
                    .any(|r| r.verified && rules.canonical(&r.variant) == *tag)
            {
                return Err("missing_visible_variant_binding");
            }
            remaining.remove(tag);
        }
        for subject in &self.subjects {
            let tag = &subject.source_tag;
            if !remaining.remove(tag)
                || hierarchy.preserved_bases.contains(tag)
                || rules.protected.iter().any(|t| rules.canonical(t) == *tag)
                || rules.categories.get(tag).is_some_and(|c| *c != 4)
            {
                return Err("unknown_visible_or_protected_crop_identity");
            }
            let bounds = subject.parent_bbox_1000_xyxy;
            if !valid_box(bounds) {
                return Err("invalid_parent_bbox");
            }
            let [left, top, right, bottom] = bounds;
            // Compare in thousandths of a pixel. Integer flooring on the
            // right/bottom would hide a partially visible boundary pixel.
            let (x0, x1) = (left * i64::from(dims.0), right * i64::from(dims.0));
            let (y0, y1) = (top * i64::from(dims.1), bottom * i64::from(dims.1));
            if x0 / 1000 >= x1 / 1000
                || y0 / 1000 >= y1 / 1000
                || (x0 < i64::from(crop.x + crop.width) * 1000
                    && x1 > i64::from(crop.x) * 1000
                    && y0 < i64::from(crop.y + crop.height) * 1000
                    && y1 > i64::from(crop.y) * 1000)
            {
                return Err("empty_or_partially_visible_parent_bbox");
            }
        }
        if !remaining.is_empty() {
            return Err("incomplete_crop_identity_inventory");
        }
        Ok(())
    }

    /// Called only after validation. Never use this reduced list to validate
    /// the prose: the full source name set must still be protected.
    pub(crate) fn project(&self, names: &mut NormalizedTags) {
        names
            .characters
            .retain(|tag| !self.subjects.iter().any(|s| &s.source_tag == tag));
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrainingAnnotation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_caption: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_caption: Option<String>,
    /// Salient verified visual terms only. Source identities are added locally.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub core_tags: Vec<String>,
    /// Prose written to complement core_tags, independent of standalone captions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_complement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_complement: Option<String>,
    /// A single group for linked sampling of rendering terms and their explanation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub style_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_caption: Option<String>,
    /// One independent record per visible person, including repeated depictions.
    #[serde(default)]
    pub instances: Vec<SubjectInstance>,
    /// Explicit full exclusions after crop. Submit both tags and caption when
    /// changing exclusions; never use for ambiguity, occlusion or partial cuts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cropped_out: Option<CropExclusions>,
    /// Optional expression sheet, one cell per instance. Keep the whole image
    /// and give it a short or long caption. Order need not be row-major.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expression_sheet: Vec<ExpressionCell>,
}

impl TrainingAnnotation {
    /// Local checks only. Semantic and spatial correctness still need visual inspection.
    pub fn validate(&self, media: &StoredMedia, rules: &TagRules) -> Result<(), &'static str> {
        if self.short_caption.is_none()
            && self.long_caption.is_none()
            && self.instances.is_empty()
            && self.core_tags.is_empty()
            && self.style_tags.is_empty()
            && self.style_caption.is_none()
        {
            return Err("empty_training");
        }
        if self.core_tags.is_empty()
            && (self.short_complement.is_some() || self.long_complement.is_some())
        {
            return Err("missing_core_tags");
        }
        if self.instances.len() > 64 {
            return Err("too_many_instances");
        }
        let prose = |s: &str, limit| {
            !s.trim().is_empty()
                && s.len() <= limit
                && !s.chars().any(char::is_control)
                && !s.contains(['<', '>'])
        };
        if self.short_caption.as_ref().is_some_and(|s| !prose(s, 2048))
            || self.long_caption.as_ref().is_some_and(|s| !prose(s, 8192))
            || self
                .short_complement
                .as_ref()
                .is_some_and(|s| !prose(s, 2048))
            || self
                .long_complement
                .as_ref()
                .is_some_and(|s| !prose(s, 8192))
            || self.style_caption.as_ref().is_some_and(|s| !prose(s, 2048))
        {
            return Err("invalid_training_caption");
        }
        let hierarchy = rules.evaluate_media_characters(media);
        let verified_graph = !self.instances.iter().any(|i| i.variant_tag.is_some())
            || rules.validate_characters().is_ok();
        let mut ids = BTreeSet::new();
        let mut boxes = BTreeSet::new();
        let source_general: BTreeSet<_> =
            media.post.tag_string_general.split_whitespace().collect();
        for terms in [&self.core_tags, &self.style_tags] {
            if terms.len() > 64 {
                return Err("too_many_training_tags");
            }
            let mut unique = BTreeSet::new();
            for tag in terms {
                if tag.len() > 256
                    || identity::check_visual_tag_with_source(tag, rules, &source_general)? != *tag
                    || !unique.insert(tag)
                {
                    return Err("invalid_or_duplicate_training_tag");
                }
            }
        }
        for instance in &self.instances {
            let id = &instance.instance_id;
            if id.is_empty()
                || id.len() > 64
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                || !ids.insert(id)
            {
                return Err("invalid_or_duplicate_instance_id");
            }
            if !instance.valid_bbox() || !boxes.insert(instance.bbox_1000_xyxy) {
                return Err("invalid_or_duplicate_instance_bbox");
            }
            if !prose(&instance.caption, 2048) {
                return Err("invalid_instance_caption");
            }
            let valid_binding = match (&instance.character_tag, &instance.variant_tag) {
                (None, None) => true,
                (Some(name), None) => {
                    hierarchy.effective_characters.contains(name)
                        && !hierarchy.ambiguous_bases.contains(name)
                }
                (Some(name), Some(variant)) => {
                    verified_graph
                        && hierarchy.effective_characters.contains(variant)
                        && rules.characters.iter().any(|r| {
                            r.verified
                                && rules.canonical(&r.base) == *name
                                && rules.canonical(&r.variant) == *variant
                        })
                }
                (None, Some(_)) => false,
            };
            if !valid_binding {
                return Err("unverified_character_or_variant");
            }
            if instance.tags.len() > 64 {
                return Err("too_many_instance_tags");
            }
            let mut unique = BTreeSet::new();
            for tag in &instance.tags {
                if tag.len() > 256 {
                    return Err("invalid_instance_tag");
                }
                let canonical =
                    identity::check_visual_tag_with_source(tag, rules, &source_general)?;
                if canonical != *tag || !unique.insert(canonical) {
                    return Err("noncanonical_or_duplicate_instance_tag");
                }
            }
        }
        if !self.expression_sheet.is_empty() {
            if self.expression_sheet.len() < 2
                || self.expression_sheet.len() != self.instances.len()
                || (self.short_caption.is_none() && self.long_caption.is_none())
            {
                return Err("incomplete_expression_sheet");
            }
            for cell in &self.expression_sheet {
                if !ids.remove(&cell.instance_id)
                    || !prose(&cell.expression, 256)
                    || cell
                        .action
                        .as_ref()
                        .is_some_and(|action| !prose(action, 512))
                {
                    return Err("invalid_or_duplicate_expression_cell");
                }
            }
        }
        let names = normalize_media_tags(media, rules);
        if let Some(crop) = &self.cropped_out {
            if names.characters.iter().collect::<BTreeSet<_>>()
                != hierarchy.effective_characters.iter().collect()
            {
                return Err("inconsistent_source_character_inventory");
            }
            crop.validate(media, rules, &hierarchy, &self.instances)?;
        }
        if serde_json::to_vec(self)
            .map_err(|_| "invalid_training")?
            .len()
            > 128 * 1024
        {
            return Err("training_too_large");
        }
        let captions = self
            .short_caption
            .iter()
            .chain(&self.long_caption)
            .chain(&self.short_complement)
            .chain(&self.long_complement)
            .chain(&self.style_caption)
            .chain(self.instances.iter().map(|i| &i.caption))
            .chain(
                self.expression_sheet
                    .iter()
                    .flat_map(|cell| std::iter::once(&cell.expression).chain(cell.action.iter())),
            )
            .map(String::as_str);
        if identity::captions_mention_identity(
            captions,
            &names,
            rules,
            &media.post.tag_string_copyright,
        ) {
            return Err("identity_in_training_prose");
        }
        Ok(())
    }

    /// Deterministic inline serialization. Structured rows remain authoritative.
    pub fn inline_bbox_caption(&self) -> String {
        self.instances
            .iter()
            .map(|i| {
                let [x1, y1, x2, y2] = i.bbox_1000_xyxy;
                format!("<box>{x1},{y1},{x2},{y2}</box> {}", i.caption)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}
