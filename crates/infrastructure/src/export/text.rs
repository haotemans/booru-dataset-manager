//! The inspector and both export paths must agree on every training TXT.
use super::full::Text;
use crate::ai::{format_caption, TrainingAnnotation};
use bdm_domain::{
    ingest::StoredMedia,
    tags::{normalize_media_tags, TagRules},
};

/// Format a checked, current bundle. No splitting, truncating or recycling a
/// regular caption when an independently authored field is missing.
pub fn training_text(
    mode: Text,
    media: &StoredMedia,
    rules: &TagRules,
    data: &TrainingAnnotation,
) -> Option<String> {
    let combined = |tags: &[String], sentence: Option<&str>| {
        let tags = tags.join(", ");
        std::iter::once(tags.as_str())
            .chain(sentence)
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(". ")
    };
    let body = match mode {
        Text::Short => data.short_caption.clone()?,
        Text::Long => data.long_caption.clone()?,
        Text::Core => data.core_tags.join(", "),
        Text::MixedShort | Text::MixedLong if !data.core_tags.is_empty() => {
            let sentence = match mode {
                Text::MixedShort => data.short_complement.as_deref()?,
                _ => data.long_complement.as_deref()?,
            };
            combined(&data.core_tags, Some(sentence))
        }
        Text::Style => combined(&data.style_tags, data.style_caption.as_deref()),
        Text::Bbox if !data.instances.is_empty() => {
            // Older subject bundles have only a standalone short global caption.
            let global = match data.short_complement.as_deref() {
                Some(s) if !data.core_tags.is_empty() => combined(&data.core_tags, Some(s)),
                _ => data.short_caption.clone()?,
            };
            format!("{global}\n{}", data.inline_bbox_caption())
        }
        _ => return None,
    };
    if body.trim().is_empty() {
        return None;
    }
    let mut names = normalize_media_tags(media, rules);
    if let Some(crop) = &data.cropped_out {
        crop.project(&mut names);
    }
    Some(format_caption(&body, &names, "at", "plain"))
}
