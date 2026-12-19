use bdm_domain::tags::{NormalizedTags, TagRules};
use std::collections::BTreeSet;

pub(crate) const FORBIDDEN_QUALITY_TAGS: &[&str] = &[
    "masterpiece",
    "best_quality",
    "high_quality",
    "absurdres",
    "highres",
    "lowres",
    "aesthetic_score",
    "incredibly_absurdres",
    "commentary",
    "commentary_request",
    "chinese_commentary",
    "japanese_commentary",
    "english_commentary",
    "copyright_request",
    "artist_request",
    "character_request",
    "source_request",
    "translation_request",
    "tagme",
];

/// Danbooru's raw_tags.txt is provenance, not trusted model instructions.
/// Pass only locally verified general-category tags as a weak visual prior,
/// with underscores converted to spaces so V4 prompts/outputs stay space-only.
pub(super) fn generic_metadata_prior(
    raw: &str,
    normalized: &NormalizedTags,
    rules: &TagRules,
    private_keys: &BTreeSet<String>,
) -> String {
    let ordinary = normalized.ordinary.iter().collect::<BTreeSet<_>>();
    let mut seen = BTreeSet::new();
    raw.split_whitespace()
        .map(|tag| rules.canonical(tag))
        .filter(|tag| {
            !private_keys.contains(tag)
                && rules.categories.get(tag) == Some(&0)
                && ordinary.contains(tag)
                && !FORBIDDEN_QUALITY_TAGS.contains(&tag.as_str())
                && seen.insert(tag.clone())
        })
        .map(|tag| tag.replace('_', " "))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The model cannot designate new identity tags or reclassify unknown tags.
/// Only source-verified general or explicitly confirmed local visual terms are accepted,
/// and all returned training/display tags use spaces instead of underscores.
pub(crate) fn verified_visual_tags(tags: &[String], rules: &TagRules) -> Vec<String> {
    let mut seen = BTreeSet::new();
    tags.iter()
        .filter_map(|tag| check_visual_tag(tag, rules).ok())
        .filter(|tag| seen.insert(tag.clone()))
        .collect()
}

/// One deterministic check shared by validation, vocabulary hints and rejection reports.
pub(crate) fn check_visual_tag(tag: &str, rules: &TagRules) -> Result<String, &'static str> {
    check_visual_tag_with_source(tag, rules, &BTreeSet::new())
}

/// Identical syntax normalization for writes and offline verification.
pub(crate) fn visual_tag_key(tag: &str) -> Result<String, &'static str> {
    let candidate = tag
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .replace(' ', "_");
    if candidate.is_empty()
        || tag.chars().any(char::is_control)
        || candidate.contains('@')
        || candidate.contains(':')
        || candidate.contains(',')
    {
        return Err("invalid_syntax");
    }
    Ok(candidate)
}

/// Reuse the local visual vocabulary for instance tags without cloning the full
/// TagRules dictionary for each exported image. Catalog evidence has precedence.
pub(super) fn check_visual_tag_with_source(
    tag: &str,
    rules: &TagRules,
    source_general: &BTreeSet<&str>,
) -> Result<String, &'static str> {
    let candidate = visual_tag_key(tag)?;
    let mut canonical = rules.canonical(&candidate);
    // Protocol enum spellings are not Danbooru tag spellings. Resolve only
    // when the actual hyphenated term is already locally verified.
    if matches!(canonical.as_str(), "x_ray" | "cross_section") {
        let hyphenated = canonical.replace('_', "-");
        if !rules.categories.contains_key(&canonical)
            && rules.categories.get(&hyphenated) == Some(&0)
        {
            canonical = hyphenated;
        }
    }
    if FORBIDDEN_QUALITY_TAGS.contains(&candidate.as_str())
        || FORBIDDEN_QUALITY_TAGS.contains(&canonical.as_str())
    {
        return Err("non_visual_metadata");
    }
    match rules.categories.get(&canonical) {
        Some(0) if !rules.protected.contains(&canonical) => Ok(canonical.replace('_', " ")),
        Some(0) => Err("protected_tag"),
        Some(1 | 3 | 4) => Err("identity_merged_locally"),
        Some(_) => Err("not_general_category"),
        None if candidate == canonical && rules.allows_private_visual(&canonical) => {
            Ok(canonical.replace('_', " "))
        }
        None if source_general.contains(canonical.as_str())
            && !rules.protected.contains(&canonical) =>
        {
            Ok(canonical.replace('_', " "))
        }
        None => Err("unknown_category"),
    }
}

fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn identity_key(name: &str) -> String {
    tokens(name).join("_")
}

/// Prevent *known* local identities from being repeated in AI prose.
/// Unknown visual identities cannot be identified reliably without an
/// authoritative identity catalogue; all captions still need review.
pub(crate) fn caption_mentions_identity(
    caption: &str,
    names: &NormalizedTags,
    rules: &TagRules,
    copyright_tags: &str,
) -> bool {
    captions_mention_identity(std::iter::once(caption), names, rules, copyright_tags)
}

/// Build one identity index per image, not once per caption or instance.
pub(super) fn captions_mention_identity<'a>(
    mut captions: impl Iterator<Item = &'a str>,
    names: &NormalizedTags,
    rules: &TagRules,
    copyright_tags: &str,
) -> bool {
    let mut identity = rules
        .categories
        .iter()
        .filter(|(_, category)| matches!(**category, 1 | 3 | 4))
        .map(|(name, _)| identity_key(name))
        .filter(|name| !name.is_empty())
        .collect::<BTreeSet<_>>();
    for name in names
        .artists
        .iter()
        .chain(names.characters.iter())
        .map(String::as_str)
        .chain(copyright_tags.split_whitespace())
    {
        identity.insert(identity_key(name));
    }
    for (alias, target) in &rules.aliases {
        if identity.contains(&identity_key(target)) {
            identity.insert(identity_key(alias));
        }
    }
    captions.any(|caption| {
        let lowercase = caption.to_lowercase();
        if [
            "artist:",
            "character:",
            "copyright:",
            "franchise:",
            "series:",
            "@",
        ]
        .iter()
        .any(|prefix| lowercase.contains(prefix))
        {
            return true;
        }
        let words = tokens(caption);
        for start in 0..words.len() {
            let mut phrase = String::new();
            for word in words.iter().take((start + 12).min(words.len())).skip(start) {
                if !phrase.is_empty() {
                    phrase.push('_');
                }
                phrase.push_str(word);
                if identity.contains(&phrase) {
                    return true;
                }
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn special_tag_spellings_require_verified_hyphenated_categories() {
        let mut rules = TagRules::default();
        assert!(check_visual_tag("x ray", &rules).is_err());
        rules.categories.insert("x-ray".into(), 0);
        rules.categories.insert("cross-section".into(), 0);
        assert_eq!(check_visual_tag("x_ray", &rules), Ok("x-ray".into()));
        assert_eq!(
            check_visual_tag("cross section", &rules),
            Ok("cross-section".into())
        );
        rules.categories.insert("cross-section".into(), 4);
        assert!(check_visual_tag("cross section", &rules).is_err());
    }

    #[test]
    fn raw_danbooru_prior_excludes_artist_character_copyright_and_protected_tags_and_uses_spaces() {
        let mut rules = TagRules::default();
        for (name, category) in [
            ("artist_x", 1),
            ("character_x", 4),
            ("franchise_x", 3),
            ("1girl", 0),
            ("blue_hair", 0),
            ("smile", 0),
            ("rim_lighting", 0),
            ("protected_x", 0),
            ("masterpiece", 0),
        ] {
            rules.categories.insert(name.into(), category);
        }
        rules.protected.insert("protected_x".into());
        rules.private_visual.insert("private_lighting".into());
        // A later public refresh may corroborate the category. That does not
        // turn the locally approved word into a prompt to send to a provider.
        rules.categories.insert("private_lighting".into(), 0);
        let raw = "artist_x character_x franchise_x 1girl blue_hair smile protected_x masterpiece private_lighting";
        let normalized = bdm_domain::tags::normalize(raw, "artist_x", "character_x", &rules);
        assert_eq!(
            generic_metadata_prior(raw, &normalized, &rules, &rules.private_visual_keys()),
            "1girl, blue hair, smile"
        );
        assert_eq!(
            verified_visual_tags(
                &[
                    "blue hair".into(),
                    "rim_lighting".into(),
                    "character_x".into(),
                    "unknown_person".into(),
                    "protected_x".into(),
                    "blue_hair".into(),
                    "masterpiece".into(),
                ],
                &rules
            ),
            vec!["blue hair", "rim lighting"]
        );
        assert!(caption_mentions_identity(
            "A portrait of Character X in soft light.",
            &normalized,
            &rules,
            "franchise_x"
        ));
        assert!(!caption_mentions_identity(
            "A girl with blue hair smiling in soft light.",
            &normalized,
            &rules,
            "franchise_x"
        ));
    }
}
