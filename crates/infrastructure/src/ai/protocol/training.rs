//! Optional dense training output. Never infer an identity from the prose or the box.
use super::valid_box;
use crate::ai::identity;
use bdm_domain::{
    ingest::StoredMedia,
    tags::{normalize_media_tags, TagRules},
};
use rmcp::schemars;
use serde::{Deserialize, Serialize};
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrainingAnnotation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_caption: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_caption: Option<String>,
    /// One independent record per visible person, including repeated depictions.
    #[serde(default)]
    pub instances: Vec<SubjectInstance>,
}

impl TrainingAnnotation {
    /// Local checks only. Semantic and spatial correctness still need visual inspection.
    pub fn validate(&self, media: &StoredMedia, rules: &TagRules) -> Result<(), &'static str> {
        if self.short_caption.is_none() && self.long_caption.is_none() && self.instances.is_empty()
        {
            return Err("empty_training");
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
            .chain(self.instances.iter().map(|i| &i.caption))
            .map(String::as_str);
        if identity::captions_mention_identity(
            captions,
            &normalize_media_tags(media, rules),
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
