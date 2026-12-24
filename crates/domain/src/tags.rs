use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CharacterRelation {
    pub base: String,
    pub variant: String,
    pub verified: bool,
    /// Retained for saved-rule compatibility. Tag co-occurrence cannot establish
    /// a conflict: an image can depict several characters or character variants.
    #[serde(default)]
    pub exclusive_group: String,
    pub evidence: String,
}

pub const DANBOORU_CHARACTER_IMPLICATION: &str = "danbooru-active-character-implication-v1";
pub const DANBOORU_CHARACTER_IMPLICATION_PENDING: &str =
    "danbooru-active-character-implication-pending-v1";
const LEGACY_CHARACTER_IMPLICATION: &str =
    "Danbooru active implication; semantic hierarchy awaits confirmation";

impl CharacterRelation {
    pub fn source_verified(&self) -> bool {
        self.verified && self.evidence == DANBOORU_CHARACTER_IMPLICATION
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterHierarchyCheck {
    pub raw_characters: BTreeSet<String>,
    pub effective_characters: BTreeSet<String>,
    pub redundant_bases: BTreeSet<String>,
    pub ambiguous_bases: BTreeSet<String>,
    pub preserved_bases: BTreeSet<String>,
    pub forced_drop_bases: BTreeSet<String>,
    pub minimum_people: usize,
    pub raw_character_count: usize,
    pub reduced_character_count: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TagRules {
    pub aliases: BTreeMap<String, String>,
    pub categories: BTreeMap<String, u8>,
    pub characters: Vec<CharacterRelation>,
    pub protected: BTreeSet<String>,
    pub rejected_characters: BTreeSet<(String, String)>,
    pub resolved_aliases: BTreeSet<String>,
    pub discovered_characters: BTreeSet<String>,
    /// Explicit local corrections of mistaken source artist identities.
    pub excluded_artists: BTreeSet<String>,
    /// User-confirmed local visual terms. Loaded separately from the public
    /// rule cache: catalog refreshes and stale rule writers cannot edit them.
    #[serde(skip)]
    pub private_visual: BTreeSet<String>,
}

impl TagRules {
    /// Unknown ordinary visual terms may be approved locally, but public
    /// aliases, known identities and protected names never acquire this grant.
    pub fn allows_private_visual(&self, key: &str) -> bool {
        self.private_visual.contains(key) && self.available_for_private_visual(key)
    }

    /// Filter both persisted spellings and current canonical equivalents when
    /// building outbound metadata. Compute once per batch, not per image.
    pub fn private_visual_keys(&self) -> BTreeSet<String> {
        let mut keys = self.private_visual.clone();
        keys.extend(self.private_visual.iter().map(|key| self.canonical(key)));
        // The annotation validator also accepts these protocol enum spellings
        // as their locally verified hyphenated forms.
        for (enum_key, synonym) in [("x_ray", "x-ray"), ("cross_section", "cross-section")] {
            if keys.contains(enum_key) || keys.contains(synonym) {
                keys.insert(enum_key.into());
                keys.insert(synonym.into());
            }
        }
        keys
    }

    pub fn available_for_private_visual(&self, key: &str) -> bool {
        !self.categories.contains_key(key)
            && !self.aliases.contains_key(key)
            && !self.protected.contains(key)
            && !self
                .protected
                .iter()
                .any(|name| self.aliases.contains_key(name) && self.canonical(name) == key)
            && !self.excluded_artists.contains(key)
            && !self.discovered_characters.contains(key)
            && !self
                .characters
                .iter()
                .any(|r| r.base == key || r.variant == key)
    }

    pub fn is_excluded_artist(&self, name: &str) -> bool {
        let name = name.trim();
        let name = name
            .strip_prefix("@artist ")
            .or_else(|| name.strip_prefix("artist:"))
            .unwrap_or(name);
        let key = name.trim_start_matches('@').replace(' ', "_");
        self.excluded_artists.contains(&key)
            || self.excluded_artists.contains(&self.canonical(&key))
    }
    /// Called only with an active, exact-source implication. Character category checks
    /// and graph validation are required; implication does not establish exclusivity.
    pub fn accept_character_implication(&mut self, base: &str, variant: &str) -> bool {
        self.record_character_implication(base, variant, true)
    }

    /// Record a newly discovered active-source implication for review without
    /// silently enabling automatic base-tag suppression before confirmation.
    pub fn propose_character_implication(&mut self, base: &str, variant: &str) -> bool {
        self.record_character_implication(base, variant, false)
    }

    fn record_character_implication(
        &mut self,
        base: &str,
        variant: &str,
        auto_verify: bool,
    ) -> bool {
        let base = self.canonical(base);
        let variant = self.canonical(variant);
        if base == variant
            || self.categories.get(&base) != Some(&4)
            || self.categories.get(&variant) != Some(&4)
            || self
                .rejected_characters
                .iter()
                .any(|(b, v)| self.canonical(b) == base && self.canonical(v) == variant)
        {
            return false;
        }
        let mut candidate = self.clone();
        if let Some(relation) = candidate
            .characters
            .iter_mut()
            .find(|r| self.canonical(&r.base) == base && self.canonical(&r.variant) == variant)
        {
            // Preserve manual or pending decisions when auto-verifying, and avoid duplicates.
            if !auto_verify || relation.verified {
                return false;
            }
            relation.verified = true;
            relation.evidence = DANBOORU_CHARACTER_IMPLICATION.into();
        } else {
            candidate.characters.push(CharacterRelation {
                base: base.clone(),
                variant: variant.clone(),
                verified: true,
                exclusive_group: String::new(),
                evidence: DANBOORU_CHARACTER_IMPLICATION.into(),
            });
        }
        if candidate.validate_characters().is_err() {
            if !self
                .characters
                .iter()
                .any(|r| self.canonical(&r.base) == base && self.canonical(&r.variant) == variant)
            {
                self.characters.push(CharacterRelation {
                    base,
                    variant,
                    verified: false,
                    exclusive_group: String::new(),
                    evidence: DANBOORU_CHARACTER_IMPLICATION.into(),
                });
            }
            return false;
        }
        if auto_verify {
            self.characters = candidate.characters;
        } else {
            self.characters.push(CharacterRelation {
                base,
                variant,
                verified: false,
                exclusive_group: String::new(),
                evidence: DANBOORU_CHARACTER_IMPLICATION_PENDING.into(),
            });
        }
        true
    }

    pub fn confirm_character_relation(
        &mut self,
        base: &str,
        variant: &str,
    ) -> Result<bool, &'static str> {
        let base = self.canonical(base);
        let variant = self.canonical(variant);
        if base == variant || base.is_empty() || variant.is_empty() {
            return Err("本体和变体必须是不同的角色 Tag。");
        }
        if self.categories.get(&base) != Some(&4) || self.categories.get(&variant) != Some(&4) {
            return Err("本体和变体须为两个已知 Danbooru 角色 Tag。");
        }
        let aliases = &self.aliases;
        self.rejected_characters.retain(|(b, v)| {
            !(canonical_with_aliases(aliases, b) == base
                && canonical_with_aliases(aliases, v) == variant)
        });
        let mut candidate = self.clone();
        let changed = if let Some(relation) = candidate.characters.iter_mut().find(|r| {
            canonical_with_aliases(aliases, &r.base) == base
                && canonical_with_aliases(aliases, &r.variant) == variant
        }) {
            if relation.verified {
                false
            } else {
                relation.verified = true;
                relation.evidence = "human-confirmed".into();
                true
            }
        } else {
            candidate.characters.push(CharacterRelation {
                base,
                variant,
                verified: true,
                exclusive_group: String::new(),
                evidence: "human-confirmed".into(),
            });
            true
        };
        candidate.validate_characters()?;
        self.characters = candidate.characters;
        Ok(changed)
    }

    pub fn reject_character_relation(&mut self, base: &str, variant: &str) -> bool {
        let base = self.canonical(base);
        let variant = self.canonical(variant);
        if base.is_empty() || variant.is_empty() {
            return false;
        }
        let inserted = self
            .rejected_characters
            .insert((base.clone(), variant.clone()));
        let before = self.characters.len();
        let aliases = &self.aliases;
        self.characters.retain(|r| {
            !(canonical_with_aliases(aliases, &r.base) == base
                && canonical_with_aliases(aliases, &r.variant) == variant)
        });
        inserted || self.characters.len() != before
    }

    /// Upgrade only the provenance written by the previous source-discovery code.
    /// Arbitrary inferred or manually entered candidates are never auto-approved.
    pub fn process_discovered_characters(&mut self) -> usize {
        let candidates: Vec<_> = self
            .characters
            .iter()
            .filter(|r| {
                !r.verified
                    && matches!(
                        r.evidence.as_str(),
                        DANBOORU_CHARACTER_IMPLICATION | LEGACY_CHARACTER_IMPLICATION
                    )
            })
            .map(|r| (r.base.clone(), r.variant.clone()))
            .collect();
        candidates
            .into_iter()
            .filter(|(base, variant)| self.accept_character_implication(base, variant))
            .count()
    }

    pub fn canonical(&self, name: &str) -> String {
        canonical_with_aliases(&self.aliases, name)
    }

    fn redundant_character_bases<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> BTreeSet<String> {
        if self.validate_characters().is_err() {
            return BTreeSet::new();
        }
        let present: BTreeSet<_> = names.into_iter().map(|name| self.canonical(name)).collect();
        let mut parents: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for r in self.characters.iter().filter(|r| r.verified) {
            parents
                .entry(self.canonical(&r.variant))
                .or_default()
                .insert(self.canonical(&r.base));
        }
        let mut redundant = BTreeSet::new();
        let mut pending = present;
        while let Some(name) = pending.pop_first() {
            for parent in parents.get(&name).into_iter().flatten() {
                if redundant.insert(parent.clone()) {
                    pending.insert(parent.clone());
                }
            }
        }
        redundant
    }

    pub fn validate_characters(&self) -> Result<(), &'static str> {
        let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for relation in self.characters.iter().filter(|r| r.verified) {
            let base = self.canonical(&relation.base);
            let variant = self.canonical(&relation.variant);
            if base == variant || base.is_empty() || variant.is_empty() {
                return Err("本体和变体必须是不同的角色 Tag。");
            }
            if !edges.entry(base).or_default().insert(variant) {
                return Err("角色关系已存在，请修改已有关系。");
            }
        }
        for start in edges.keys() {
            let mut pending = edges.get(start).cloned().unwrap_or_default();
            let mut seen = BTreeSet::new();
            while let Some(next) = pending.pop_first() {
                if &next == start {
                    return Err("角色分级存在循环，请检查本体和变体的方向。");
                }
                if seen.insert(next.clone()) {
                    pending.extend(edges.get(&next).into_iter().flatten().cloned());
                }
            }
        }
        Ok(())
    }

    pub fn evaluate_media_characters(
        &self,
        media: &crate::ingest::StoredMedia,
    ) -> CharacterHierarchyCheck {
        let mut raw_characters = BTreeSet::new();
        for token in media.post.tag_string_character.split_whitespace() {
            let canonical = self.canonical(token);
            if !canonical.is_empty() {
                raw_characters.insert(canonical);
            }
        }
        for token in media.post.tag_string.split_whitespace() {
            let canonical = self.canonical(token);
            if self.categories.get(&canonical) == Some(&4) {
                raw_characters.insert(canonical);
            }
        }
        self.resolve_redundant_for_chars(
            &raw_characters,
            minimum_depicted_people(&media.post.tag_string),
            &media.character_override,
        )
    }

    fn resolve_redundant_for_chars(
        &self,
        raw_characters: &BTreeSet<String>,
        minimum_people: usize,
        override_cfg: &crate::ingest::CharacterHierarchyOverride,
    ) -> CharacterHierarchyCheck {
        let raw_character_count = raw_characters.len();
        let candidates = if self.validate_characters().is_ok() {
            self.redundant_character_bases(raw_characters.iter().map(String::as_str))
        } else {
            BTreeSet::new()
        };
        let keep: BTreeSet<_> = override_cfg
            .keep_bases
            .iter()
            .map(|t| self.canonical(t))
            .filter(|t| raw_characters.contains(t))
            .collect();
        let drop_set: BTreeSet<_> = override_cfg
            .drop_bases
            .iter()
            .map(|t| self.canonical(t))
            .filter(|t| raw_characters.contains(t) && !keep.contains(t))
            .collect();
        let preserved_bases: BTreeSet<_> = candidates.intersection(&keep).cloned().collect();
        let forced_drop_bases: BTreeSet<_> = candidates
            .difference(&keep)
            .filter(|t| drop_set.contains(*t))
            .cloned()
            .collect();
        let remaining_candidates: BTreeSet<_> = candidates
            .difference(&keep)
            .filter(|t| !drop_set.contains(*t))
            .cloned()
            .collect();
        let unpreserved_candidate_count = candidates.difference(&keep).count();
        let reduced_character_count =
            raw_character_count.saturating_sub(unpreserved_candidate_count);
        let (redundant_bases, ambiguous_bases) = if !remaining_candidates.is_empty()
            && minimum_people >= 2
            && reduced_character_count < minimum_people
        {
            (forced_drop_bases.clone(), remaining_candidates)
        } else {
            (
                candidates.difference(&keep).cloned().collect(),
                BTreeSet::new(),
            )
        };
        let effective_characters: BTreeSet<_> = raw_characters
            .difference(&redundant_bases)
            .cloned()
            .collect();
        CharacterHierarchyCheck {
            raw_characters: raw_characters.clone(),
            effective_characters,
            redundant_bases,
            ambiguous_bases,
            preserved_bases,
            forced_drop_bases,
            minimum_people,
            raw_character_count,
            reduced_character_count,
        }
    }
}

fn canonical_with_aliases(aliases: &BTreeMap<String, String>, name: &str) -> String {
    let original = name.to_owned();
    let mut name = name.to_owned();
    let mut seen = BTreeSet::new();
    while let Some(next) = aliases.get(&name) {
        if !seen.insert(name.clone()) {
            // An ambiguous alias cycle must not invent a canonical identity.
            return original;
        }
        name = next.clone();
    }
    name
}

fn parse_count_bucket(token: &str, singular: &str, plural: &str, multiple: &str) -> Option<usize> {
    if token == singular {
        Some(1)
    } else if token == multiple {
        Some(2)
    } else {
        token
            .strip_suffix(plural)
            .and_then(|n| n.trim_end_matches('+').parse::<usize>().ok())
            .filter(|&n| n >= 2)
    }
}

pub fn minimum_depicted_people(raw_tags: &str) -> usize {
    let mut girls = 0usize;
    let mut boys = 0usize;
    let mut others = 0usize;
    let mut saw_solo = false;
    let tokens: Vec<String> = if raw_tags.contains(',') {
        raw_tags
            .split(',')
            .map(|t| {
                t.split_whitespace()
                    .collect::<Vec<_>>()
                    .join("_")
                    .to_lowercase()
            })
            .collect()
    } else {
        raw_tags
            .split_whitespace()
            .map(|t| t.trim().to_lowercase())
            .collect()
    };
    for token in tokens {
        if token == "solo" {
            saw_solo = true;
        }
        if let Some(n) = parse_count_bucket(&token, "1girl", "girls", "multiple_girls") {
            girls = girls.max(n);
        }
        if let Some(n) = parse_count_bucket(&token, "1boy", "boys", "multiple_boys") {
            boys = boys.max(n);
        }
        if let Some(n) = parse_count_bucket(&token, "1other", "others", "multiple_others") {
            others = others.max(n);
        }
    }
    let total = girls.saturating_add(boys).saturating_add(others);
    if total == 0 && saw_solo {
        1
    } else {
        total
    }
}

/// Apply confirmed character hierarchy to a view or export without rewriting its
/// source artifact. A base survives whenever its specific variant is absent.
pub fn filter_character_tags(content: &str, comma_separated: bool, rules: &TagRules) -> String {
    filter_identity_tags(content, comma_separated, rules, "", None, None)
}

fn filter_identity_tags(
    content: &str,
    comma_separated: bool,
    rules: &TagRules,
    artists: &str,
    allowed: Option<&BTreeSet<String>>,
    media_guard: Option<(usize, &crate::ingest::CharacterHierarchyOverride)>,
) -> String {
    let source_artists: BTreeSet<_> = artists
        .split_whitespace()
        .map(|n| rules.canonical(n))
        .collect();
    let tags: Vec<_> = if comma_separated {
        content.split(',').map(str::trim).collect()
    } else {
        content.split_whitespace().collect()
    };
    let name = |tag: &str| {
        if tag.starts_with("artist:") || tag.starts_with("@artist ") {
            return String::new();
        }
        let tag = tag.strip_prefix("character:").unwrap_or(tag);
        rules.canonical(&tag.trim_start_matches('@').replace(' ', "_"))
    };
    let names: Vec<_> = tags.iter().map(|tag| name(tag)).collect();
    let redundant = if let Some((min_people, override_cfg)) = media_guard {
        let present_chars: BTreeSet<String> = tags
            .iter()
            .zip(&names)
            .filter_map(|(tag, name)| {
                let artist_name = tag
                    .strip_prefix("@artist ")
                    .or_else(|| tag.strip_prefix("artist:"))
                    .unwrap_or(tag)
                    .trim_start_matches('@')
                    .replace(' ', "_");
                let artist_name = rules.canonical(&artist_name);
                let is_artist = tag.starts_with('@')
                    || tag.starts_with("artist:")
                    || source_artists.contains(&artist_name)
                    || rules.categories.get(&artist_name) == Some(&1);
                let known_non_character = matches!(rules.categories.get(name), Some(0 | 1 | 3 | 5));
                (!name.is_empty() && !is_artist && !known_non_character).then(|| name.clone())
            })
            .collect();
        let eff_min = min_people.max(minimum_depicted_people(content));
        rules
            .resolve_redundant_for_chars(&present_chars, eff_min, override_cfg)
            .redundant_bases
    } else {
        rules.redundant_character_bases(names.iter().map(String::as_str))
    };
    let retained: Vec<_> = tags
        .iter()
        .zip(&names)
        .filter(|(tag, name)| {
            let artist_name = tag
                .strip_prefix("@artist ")
                .or_else(|| tag.strip_prefix("artist:"))
                .unwrap_or(tag)
                .trim_start_matches('@')
                .replace(' ', "_");
            let artist_name = rules.canonical(&artist_name);
            let artist = tag.starts_with('@')
                || tag.starts_with("artist:")
                || source_artists.contains(&artist_name)
                || rules.categories.get(&artist_name) == Some(&1);
            !redundant.contains(*name)
                && !rules.is_excluded_artist(tag)
                && !allowed.is_some_and(|names| artist && !names.contains(&artist_name))
        })
        .map(|(tag, _)| *tag)
        .collect();
    if retained.len() == tags.len() {
        content.to_owned()
    } else {
        retained.join(if comma_separated { ", " } else { " " })
    }
}

/// Filter only the locally formatted identity prefix, never comma-delimited
/// fragments inside the visual prose. Kept spans retain their exact bytes.
pub fn filter_caption_characters(
    content: &str,
    artists: &str,
    characters: &str,
    rules: &TagRules,
) -> String {
    filter_caption_identities(content, artists, characters, rules, None, None)
}

fn filter_caption_identities(
    content: &str,
    artists: &str,
    characters: &str,
    rules: &TagRules,
    allowed: Option<&BTreeSet<String>>,
    media_guard: Option<(usize, &crate::ingest::CharacterHierarchyOverride)>,
) -> String {
    let mut artists: BTreeSet<_> = artists
        .split_whitespace()
        .map(|n| rules.canonical(n))
        .collect();
    artists.extend(allowed.into_iter().flatten().cloned());
    let characters: BTreeSet<_> = characters
        .split_whitespace()
        .map(|n| rules.canonical(n))
        .collect();
    let mut prefix = Vec::new();
    let mut offset = 0;
    let mut seen = BTreeSet::new();
    for span in content.split_inclusive(',') {
        let tag = span
            .trim_end_matches(',')
            .trim()
            .trim_start_matches('\u{feff}');
        let artist_mark = tag.starts_with("@artist ") || tag.starts_with("artist:");
        let name = tag
            .strip_prefix("@artist ")
            .or_else(|| tag.strip_prefix("artist:"))
            .or_else(|| tag.strip_prefix("character:"))
            .unwrap_or_else(|| tag.trim_start_matches('@'));
        let name = rules.canonical(
            &name
                .split_whitespace()
                .collect::<Vec<_>>()
                .join("_")
                .to_lowercase(),
        );
        let is_artist = artists.contains(&name) || rules.is_excluded_artist(tag);
        let excluded_artist = rules.is_excluded_artist(tag)
            || (is_artist && allowed.is_some_and(|names| !names.contains(&name)));
        let is_character = !artist_mark && characters.contains(&name) && !is_artist;
        if !is_artist && !is_character {
            break;
        }
        if !seen.insert((name.clone(), is_character)) {
            break;
        }
        prefix.push((
            offset,
            offset + span.len(),
            name,
            is_character,
            excluded_artist,
        ));
        offset += span.len();
        if prefix.len() >= artists.len() + characters.len() + rules.excluded_artists.len() {
            break;
        }
    }
    let redundant = if let Some((min_people, override_cfg)) = media_guard {
        let present_chars: BTreeSet<String> =
            prefix.iter().filter(|r| r.3).map(|r| r.2.clone()).collect();
        rules
            .resolve_redundant_for_chars(&present_chars, min_people, override_cfg)
            .redundant_bases
    } else {
        rules.redundant_character_bases(prefix.iter().filter(|r| r.3).map(|r| r.2.as_str()))
    };
    let removed: Vec<_> = prefix
        .iter()
        .filter(|r| (r.3 && redundant.contains(&r.2)) || r.4)
        .collect();
    if removed.is_empty() {
        return content.to_owned();
    }
    let mut result = String::new();
    let mut cursor = 0;
    for span in &removed {
        result.push_str(&content[cursor..span.0]);
        cursor = span.1;
    }
    result.push_str(&content[cursor..]);
    if removed[0].0 == 0 {
        let bom = if content.starts_with('\u{feff}') {
            "\u{feff}"
        } else {
            ""
        };
        return format!("{bom}{}", result.trim_start());
    }
    result
}

fn allowed_artists(
    media: &crate::ingest::StoredMedia,
    rules: &TagRules,
) -> Option<BTreeSet<String>> {
    (!media.artist_scope.is_empty()).then(|| {
        media
            .artist_scope
            .iter()
            .map(|name| rules.canonical(name))
            .filter(|name| !rules.is_excluded_artist(name))
            .collect()
    })
}

pub fn filter_media_tags(
    content: &str,
    comma_separated: bool,
    media: &crate::ingest::StoredMedia,
    rules: &TagRules,
) -> String {
    filter_identity_tags(
        content,
        comma_separated,
        rules,
        &media.post.tag_string_artist,
        allowed_artists(media, rules).as_ref(),
        Some((
            minimum_depicted_people(&media.post.tag_string),
            &media.character_override,
        )),
    )
}

pub fn filter_media_caption(
    content: &str,
    media: &crate::ingest::StoredMedia,
    rules: &TagRules,
) -> String {
    filter_caption_identities(
        content,
        &media.post.tag_string_artist,
        &media.post.tag_string_character,
        rules,
        allowed_artists(media, rules).as_ref(),
        Some((
            minimum_depicted_people(&media.post.tag_string),
            &media.character_override,
        )),
    )
}

pub fn normalize_media_tags(
    media: &crate::ingest::StoredMedia,
    rules: &TagRules,
) -> NormalizedTags {
    let check = rules.evaluate_media_characters(media);
    let guard = Some((
        minimum_depicted_people(&media.post.tag_string),
        &media.character_override,
    ));
    let mut normalized = match allowed_artists(media, rules) {
        None => normalize_with_redundant(
            &media.post.tag_string,
            &media.post.tag_string_artist,
            &media.post.tag_string_character,
            rules,
            Some(&check.redundant_bases),
        ),
        Some(allowed) => {
            let raw = filter_identity_tags(
                &media.post.tag_string,
                false,
                rules,
                &media.post.tag_string_artist,
                Some(&allowed),
                guard,
            );
            let raw = format!(
                "{} {}",
                raw,
                allowed.iter().cloned().collect::<Vec<_>>().join(" ")
            );
            normalize_with_redundant(
                &raw,
                &allowed.iter().cloned().collect::<Vec<_>>().join(" "),
                &media.post.tag_string_character,
                rules,
                Some(&check.redundant_bases),
            )
        }
    };
    if !check.ambiguous_bases.is_empty() {
        let kept = check
            .ambiguous_bases
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        normalized.warnings.push(format!(
            "检测到多人标签（至少 {} 人）但消重后仅剩 {} 个角色，已保留母角色 [{}] 供复核是否同框。",
            check.minimum_people, check.reduced_character_count, kept
        ));
    }
    normalized
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NormalizedTags {
    pub tags: Vec<String>,
    pub artists: Vec<String>,
    pub characters: Vec<String>,
    pub ordinary: Vec<String>,
    pub protected: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn normalize(raw: &str, artists: &str, characters: &str, rules: &TagRules) -> NormalizedTags {
    normalize_with_redundant(raw, artists, characters, rules, None)
}

fn normalize_with_redundant(
    raw: &str,
    artists: &str,
    characters: &str,
    rules: &TagRules,
    allowed_redundant: Option<&BTreeSet<String>>,
) -> NormalizedTags {
    let canonical = |name: &str| rules.canonical(name);
    let artist_names: BTreeSet<_> = artists.split_whitespace().map(canonical).collect();
    let character_names: BTreeSet<_> = characters.split_whitespace().map(canonical).collect();
    let protected_names: BTreeSet<_> = rules.protected.iter().map(|name| canonical(name)).collect();
    let mut tags: Vec<_> = raw
        .split_whitespace()
        .filter(|tag| !rules.is_excluded_artist(tag))
        .map(canonical)
        .collect();
    let mut seen = BTreeSet::new();
    tags.retain(|tag| seen.insert(tag.clone()));
    let mut result = NormalizedTags::default();
    if rules.validate_characters().is_ok() {
        let mut redundant = rules.redundant_character_bases(tags.iter().map(String::as_str));
        if let Some(allowed) = allowed_redundant {
            redundant.retain(|tag| allowed.contains(tag));
        }
        tags.retain(|tag| !redundant.contains(tag));
    } else {
        result
            .warnings
            .push("角色分级无效，已保留所有角色标签供审核。".into());
    }
    // Every specific character tag survives. Co-occurrence alone does not tell us
    // whether tags describe one depiction or several depictions in the same image.
    for tag in tags {
        if rules.is_excluded_artist(&tag) {
            continue;
        }
        if artist_names.contains(&tag) || rules.categories.get(&tag) == Some(&1) {
            result.artists.push(tag.clone());
            result.tags.push(format!("@artist {tag}"));
        } else if character_names.contains(&tag) || rules.categories.get(&tag) == Some(&4) {
            result.characters.push(tag.clone());
            result.tags.push(tag);
        } else {
            if (rules.categories.get(&tag) == Some(&0) || rules.allows_private_visual(&tag))
                && !protected_names.contains(&tag)
            {
                result.ordinary.push(tag.clone());
            } else {
                result.protected.push(tag.clone());
                if !rules.categories.contains_key(&tag) {
                    result.warnings.push(format!("未解析标签: {tag}"));
                }
            }
            result.tags.push(tag);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_person_counts_never_wrap_to_zero() {
        assert_eq!(
            minimum_depicted_people(&format!("{}girls 1boy", usize::MAX)),
            usize::MAX
        );
    }

    #[test]
    fn explicit_artist_exclusions_preserve_other_artists_and_visual_prose() {
        let ignored = "1920x1080_(artist)";
        let mut rules = TagRules::default();
        rules.excluded_artists.insert(ignored.into());
        rules.categories.insert(ignored.into(), 1);
        rules.categories.insert("nvl".into(), 1);
        rules.categories.insert("1234".into(), 1);
        let raw = "1920x1080_(artist) nvl 1234 scenery character";
        let normalized = normalize(raw, "1920x1080_(artist) nvl 1234", "character", &rules);
        assert_eq!(normalized.artists, vec!["nvl", "1234"]);
        assert!(!normalized.tags.iter().any(|t| t.contains("1920x1080")));
        assert_eq!(
            filter_character_tags(raw, false, &rules),
            "nvl 1234 scenery character"
        );
        assert_eq!(
            filter_character_tags("@artist 1920x1080_(artist), @nvl, scenery", true, &rules),
            "@nvl, scenery"
        );
        let caption =
            "@1920x1080 (artist), @nvl, character, A poster reads 1920x1080, beside a tree.";
        assert_eq!(
            filter_caption_characters(caption, "1920x1080_(artist) nvl", "character", &rules),
            "@nvl, character, A poster reads 1920x1080, beside a tree."
        );
        assert!(normalize(
            raw,
            "1920x1080_(artist) nvl 1234",
            "character",
            &TagRules::default()
        )
        .artists
        .contains(&ignored.into()));
        rules.aliases.insert(ignored.into(), "nvl".into());
        assert!(!rules.is_excluded_artist("nvl"));
        assert_eq!(
            normalize(raw, "1920x1080_(artist) nvl 1234", "character", &rules).artists,
            vec!["nvl", "1234"]
        );
        assert_eq!(
            filter_caption_characters(caption, "1920x1080_(artist) nvl", "character", &rules),
            "@nvl, character, A poster reads 1920x1080, beside a tree."
        );
    }

    #[test]
    fn caption_prefix_prefers_verified_variant_without_editing_prose_or_other_people() {
        let base = "kazusa_(blue_archive)";
        let variant = "kazusa_(band)_(blue_archive)";
        let mut rules = TagRules::default();
        rules.characters.push(CharacterRelation {
            base: base.into(),
            variant: variant.into(),
            verified: true,
            exclusive_group: String::new(),
            evidence: "user confirmed".into(),
        });
        let body =
            "A singer, holding a bass.\r\nPrinted words remain unchanged, including punctuation.";
        for prefix in ["@dusk ming", "artist:dusk ming", "dusk ming"] {
            let text=format!("{prefix}, kazusa (band) (blue archive), kazusa (blue archive), another character, {body}");
            assert_eq!(
                filter_caption_characters(
                    &text,
                    "dusk_ming",
                    &format!("{variant} {base} another_character"),
                    &rules
                ),
                format!("{prefix}, kazusa (band) (blue archive), another character, {body}")
            );
        }
        let lone = format!("@dusk ming, kazusa (blue archive), {body}");
        assert_eq!(
            filter_caption_characters(&lone, "dusk_ming", base, &rules),
            lone
        );
        let narrative="@dusk ming, kazusa (band) (blue archive), kazusa (blue archive), A printed label reads, kazusa (blue archive), beside the figure.";
        assert_eq!(filter_caption_characters(narrative,"dusk_ming",&format!("{base} {variant}"),&rules),"@dusk ming, kazusa (band) (blue archive), A printed label reads, kazusa (blue archive), beside the figure.");
        rules.characters[0].verified = false;
        assert_eq!(
            filter_caption_characters(narrative, "dusk_ming", &format!("{base} {variant}"), &rules),
            narrative
        );
    }

    #[test]
    fn verified_descendant_suppresses_ancestor_when_intermediate_tag_is_absent() {
        let mut rules = TagRules::default();
        for (base, variant) in [("base", "costume"), ("costume", "anniversary")] {
            rules.characters.push(CharacterRelation {
                base: base.into(),
                variant: variant.into(),
                verified: true,
                exclusive_group: String::new(),
                evidence: "confirmed".into(),
            });
        }
        assert_eq!(
            normalize(
                "base anniversary another_person",
                "",
                "base anniversary another_person",
                &rules
            )
            .characters,
            vec!["anniversary", "another_person"]
        );
        assert_eq!(
            filter_caption_characters(
                "base, anniversary, another person, A scene.",
                "",
                "base anniversary another_person",
                &rules
            ),
            "anniversary, another person, A scene."
        );
    }

    #[test]
    fn character_filter_keeps_a_lone_base_and_only_removes_confirmed_redundancy() {
        let mut rules = TagRules::default();
        rules.characters.push(CharacterRelation {
            base: "phoenix_reffaella".into(),
            variant: "phoenix_reffaella_(the_illness_called_life)".into(),
            verified: true,
            exclusive_group: String::new(),
            evidence: "human-confirmed".into(),
        });
        let base = "phoenix_reffaella";
        let variant = "phoenix_reffaella_(the_illness_called_life)";
        assert_eq!(filter_character_tags(base, false, &rules), base);
        assert_eq!(filter_character_tags(variant, false, &rules), variant);
        let raw = format!("solo {base} {variant} another_character");
        assert_eq!(
            filter_character_tags(&raw, false, &rules),
            format!("solo {variant} another_character")
        );
        for prefix in ["", "character:", "@"] {
            let text = format!("{prefix}{base}, {prefix}{variant}, other_variant");
            assert_eq!(
                filter_character_tags(&text, true, &rules),
                format!("{prefix}{variant}, other_variant")
            );
        }
        rules.aliases.insert("old_name".into(), base.into());
        assert_eq!(
            filter_character_tags(&format!("old_name {variant}"), false, &rules),
            variant
        );
        rules.characters[0].verified = false;
        assert_eq!(filter_character_tags(&raw, false, &rules), raw);
        // A matching prefix alone must never be interpreted as a relationship.
        assert_eq!(
            filter_character_tags(&format!("{base} {base}_(unknown)"), false, &rules),
            format!("{base} {base}_(unknown)")
        );
    }

    #[test]
    fn source_implications_auto_normalize_without_inventing_exclusivity() {
        let mut rules = TagRules::default();
        for name in ["aria", "aria_human", "aria_robot", "unrelated"] {
            rules.categories.insert(name.into(), 4);
        }
        assert!(rules.accept_character_implication("aria", "aria_human"));
        assert!(rules.accept_character_implication("aria", "aria_robot"));
        assert!(!rules.accept_character_implication("aria", "aria_human"));
        assert!(rules
            .characters
            .iter()
            .all(|r| r.source_verified() && r.exclusive_group.is_empty()));
        let result = normalize(
            "aria aria_human aria_robot unrelated",
            "",
            "aria aria_human aria_robot unrelated",
            &rules,
        );
        assert_eq!(
            result.characters,
            vec!["aria_human", "aria_robot", "unrelated"]
        );
        assert!(result.warnings.is_empty());
    }

    #[test]
    fn source_processing_respects_rejections_categories_aliases_and_cycles() {
        let mut rules = TagRules::default();
        rules.categories.extend([
            ("base".into(), 4),
            ("variant".into(), 4),
            ("scenery".into(), 0),
        ]);
        rules.aliases.insert("old_base".into(), "base".into());
        rules
            .rejected_characters
            .insert(("old_base".into(), "variant".into()));
        assert!(!rules.accept_character_implication("base", "variant"));
        assert!(!rules.accept_character_implication("base", "scenery"));
        assert!(!rules.accept_character_implication("base", "base"));
        rules.rejected_characters.clear();
        assert!(rules.accept_character_implication("old_base", "variant"));
        assert!(!rules.accept_character_implication("variant", "base"));
        assert!(rules.validate_characters().is_ok());
        assert!(rules
            .characters
            .iter()
            .any(|r| r.base == "variant" && !r.verified));
    }

    #[test]
    fn cached_discovery_upgrade_preserves_manual_rules_and_unknown_candidates() {
        let mut rules = TagRules::default();
        for name in ["base", "costume", "other", "unknown"] {
            rules.categories.insert(name.into(), 4);
        }
        rules.characters = vec![
            CharacterRelation {
                base: "base".into(),
                variant: "costume".into(),
                verified: false,
                exclusive_group: String::new(),
                evidence: LEGACY_CHARACTER_IMPLICATION.into(),
            },
            CharacterRelation {
                base: "base".into(),
                variant: "other".into(),
                verified: true,
                exclusive_group: "outfit".into(),
                evidence: "human-confirmed".into(),
            },
            CharacterRelation {
                base: "base".into(),
                variant: "unknown".into(),
                verified: false,
                exclusive_group: String::new(),
                evidence: "inferred from name".into(),
            },
        ];
        assert_eq!(rules.process_discovered_characters(), 1);
        assert_eq!(rules.process_discovered_characters(), 0);
        assert!(rules.characters[0].source_verified());
        assert_eq!(rules.characters[1].exclusive_group, "outfit");
        assert_eq!(rules.characters[1].evidence, "human-confirmed");
        assert!(!rules.characters[2].verified);
    }
    #[test]
    fn verified_variants_replace_only_their_base_and_coexist_without_conflicts() {
        let mut rules = TagRules {
            characters: vec![
                CharacterRelation {
                    base: "ganyu".into(),
                    variant: "ganyu_costume".into(),
                    verified: true,
                    exclusive_group: "costume".into(),
                    evidence: "human".into(),
                },
                CharacterRelation {
                    base: "ganyu".into(),
                    variant: "ganyu_other".into(),
                    verified: true,
                    exclusive_group: "costume".into(),
                    evidence: "human".into(),
                },
            ],
            ..Default::default()
        };
        rules.categories.extend([
            ("ganyu".into(), 4),
            ("ganyu_costume".into(), 4),
            ("ganyu_other".into(), 4),
            ("unrelated".into(), 4),
            ("special_term".into(), 0),
        ]);
        rules.protected.insert("special_term".into());
        let raw = "ganyu ganyu_costume ganyu_other unrelated special_term";
        let output = normalize(raw, "", "ganyu ganyu_costume ganyu_other unrelated", &rules);
        assert!(!output.characters.contains(&"ganyu".into()));
        assert_eq!(
            output.characters,
            vec!["ganyu_costume", "ganyu_other", "unrelated"]
        );
        assert!(output.warnings.is_empty());
        assert!(output.protected.contains(&"special_term".into()));
        rules.characters.iter_mut().for_each(|r| r.verified = false);
        assert!(normalize(raw, "", "ganyu", &rules)
            .characters
            .contains(&"ganyu".into()));
        assert_eq!(
            raw,
            "ganyu ganyu_costume ganyu_other unrelated special_term"
        );
    }

    #[test]
    fn multiple_characters_keep_their_own_variants_and_unrelated_base_tags() {
        let mut rules = TagRules::default();
        rules.aliases.insert("old_a".into(), "a".into());
        for name in ["a", "a_costume", "b", "b_costume", "third"] {
            rules.categories.insert(name.into(), 4);
        }
        for (base, variant) in [("a", "a_costume"), ("b", "b_costume")] {
            rules.characters.push(CharacterRelation {
                base: base.into(),
                variant: variant.into(),
                verified: true,
                exclusive_group: "costume".into(),
                evidence: "human".into(),
            });
        }
        for (raw, expected) in [
            ("old_a a_costume b third", vec!["a_costume", "b", "third"]),
            (
                "old_a a_costume b b_costume third",
                vec!["a_costume", "b_costume", "third"],
            ),
        ] {
            let output = normalize(raw, "", raw, &rules);
            assert_eq!(output.characters, expected);
            assert!(output.warnings.is_empty());
        }
    }

    #[test]
    fn hierarchy_uses_aliases_and_rejects_cycles_without_losing_characters() {
        let mut rules = TagRules::default();
        rules.aliases.insert("old_base".into(), "base".into());
        rules.characters.push(CharacterRelation {
            base: "old_base".into(),
            variant: "variant".into(),
            verified: true,
            exclusive_group: String::new(),
            evidence: "human".into(),
        });
        assert_eq!(
            normalize(
                "old_base variant unrelated_base",
                "",
                "old_base variant unrelated_base",
                &rules
            )
            .characters,
            vec!["variant", "unrelated_base"]
        );
        rules.characters.push(CharacterRelation {
            base: "variant".into(),
            variant: "base".into(),
            verified: true,
            exclusive_group: String::new(),
            evidence: "human".into(),
        });
        assert!(rules.validate_characters().is_err());
        let output = normalize("old_base variant", "", "old_base variant", &rules);
        assert_eq!(output.characters, vec!["base", "variant"]);
        assert!(!output.warnings.is_empty());
    }
    #[test]
    fn unverified_hierarchy_and_cyclic_aliases_preserve_source_terms() {
        let mut rules = TagRules::default();
        rules.aliases.insert("a".into(), "b".into());
        rules.aliases.insert("b".into(), "a".into());
        assert_eq!(rules.canonical("a"), "a");
        assert_eq!(rules.canonical("b"), "b");
        rules.characters.push(CharacterRelation {
            base: "a".into(),
            variant: "b".into(),
            verified: false,
            exclusive_group: String::new(),
            evidence: "candidate".into(),
        });
        assert_eq!(
            normalize("a b", "", "a b", &rules).characters,
            vec!["a", "b"]
        );
    }

    #[test]
    fn propose_confirm_and_reject_character_relations_follow_review_gate() {
        let mut rules = TagRules::default();
        rules.categories.extend([
            ("ceobe_(arknights)".into(), 4),
            ("kay_(arknights)".into(), 4),
            ("angelina_(arknights)".into(), 4),
            ("gilberta_(arknights)".into(), 4),
        ]);
        assert!(rules.propose_character_implication("ceobe_(arknights)", "kay_(arknights)"));
        assert!(!rules.propose_character_implication("ceobe_(arknights)", "kay_(arknights)"));
        assert_eq!(rules.process_discovered_characters(), 0);
        assert!(!rules.characters[0].verified);
        assert_eq!(
            rules.characters[0].evidence,
            DANBOORU_CHARACTER_IMPLICATION_PENDING
        );

        assert_eq!(
            rules.confirm_character_relation("ceobe_(arknights)", "kay_(arknights)"),
            Ok(true)
        );
        assert!(rules.characters[0].verified);
        assert_eq!(
            rules.confirm_character_relation("ceobe_(arknights)", "kay_(arknights)"),
            Ok(false)
        );

        assert!(rules.propose_character_implication("angelina_(arknights)", "gilberta_(arknights)"));
        assert!(rules.reject_character_relation("angelina_(arknights)", "gilberta_(arknights)"));
        assert!(
            !rules.propose_character_implication("angelina_(arknights)", "gilberta_(arknights)")
        );
    }

    #[test]
    fn multi_person_guard_preserves_ambiguous_base_until_overridden() {
        use crate::ingest::{SourcePost, StoredMedia};
        use crate::sources::SourceProvider;

        let mut rules = TagRules::default();
        for tag in [
            "ceobe_(arknights)",
            "kay_(arknights)",
            "angelina_(arknights)",
            "gilberta_(arknights)",
            "surtr_(arknights)",
            "laevatain_(arknights)",
        ] {
            rules.categories.insert(tag.into(), 4);
        }
        rules.categories.extend([
            ("1girl".into(), 0),
            ("2girls".into(), 0),
            ("3girls".into(), 0),
            ("solo".into(), 0),
        ]);
        assert_eq!(
            rules.confirm_character_relation("ceobe_(arknights)", "kay_(arknights)"),
            Ok(true)
        );
        assert_eq!(
            rules.confirm_character_relation("angelina_(arknights)", "gilberta_(arknights)"),
            Ok(true)
        );
        assert_eq!(
            rules.confirm_character_relation("surtr_(arknights)", "laevatain_(arknights)"),
            Ok(true)
        );

        let make_media = |general: &str, chars: &str| StoredMedia {
            training_master: None,
            id: 1,
            post: SourcePost {
                created_at: None,
                provider: SourceProvider::Danbooru,
                id: 1,
                md5: "abc".into(),
                file_url: None,
                file_ext: "png".into(),
                file_size: 1,
                image_width: 800,
                image_height: 800,
                tag_string: format!("{chars} {general}"),
                tag_string_artist: String::new(),
                tag_string_character: chars.into(),
                tag_string_general: general.into(),
                tag_string_copyright: String::new(),
                tag_string_meta: String::new(),
                rating: "g".into(),
                is_deleted: false,
            },
            path: Default::default(),
            thumbnail: Default::default(),
            sha256: "sha".into(),
            source_sha256: "src".into(),
            collections: Default::default(),
            artist_scope: Default::default(),
            character_override: Default::default(),
            keep: true,
            minimum_short_side: 800,
            flatten_transparency: true,
            edit: None,
        };

        // 1girl + variant drops redundant base automatically.
        let solo_kay = make_media("1girl solo", "ceobe_(arknights) kay_(arknights)");
        let solo_check = rules.evaluate_media_characters(&solo_kay);
        assert!(solo_check.ambiguous_bases.is_empty());
        assert_eq!(
            solo_check.redundant_bases,
            BTreeSet::from(["ceobe_(arknights)".into()])
        );
        assert_eq!(
            normalize_media_tags(&solo_kay, &rules).characters,
            vec!["kay_(arknights)"]
        );
        assert_eq!(
            filter_media_caption(
                "ceobe (arknights), kay (arknights), A smiling dog girl.",
                &solo_kay,
                &rules
            ),
            "kay (arknights), A smiling dog girl."
        );

        // 3girls with 3 distinct surviving variants drops all 3 bases safely.
        let trio = make_media(
            "3girls",
            "angelina_(arknights) ceobe_(arknights) gilberta_(arknights) kay_(arknights) laevatain_(arknights) surtr_(arknights)",
        );
        let trio_check = rules.evaluate_media_characters(&trio);
        assert!(trio_check.ambiguous_bases.is_empty());
        assert_eq!(
            normalize_media_tags(&trio, &rules).characters,
            vec![
                "gilberta_(arknights)",
                "kay_(arknights)",
                "laevatain_(arknights)"
            ]
        );

        // 2girls with only [ceobe, kay] is ambiguous (2 people > 1 surviving): preserves base.
        let mut duo_ceobe_kay = make_media("2girls", "ceobe_(arknights) kay_(arknights)");
        let duo_check = rules.evaluate_media_characters(&duo_ceobe_kay);
        assert_eq!(
            duo_check.ambiguous_bases,
            BTreeSet::from(["ceobe_(arknights)".into()])
        );
        assert!(duo_check.redundant_bases.is_empty());
        let duo_norm = normalize_media_tags(&duo_ceobe_kay, &rules);
        assert_eq!(
            duo_norm.characters,
            vec!["ceobe_(arknights)", "kay_(arknights)"]
        );
        assert!(!duo_norm.warnings.is_empty());
        assert_eq!(
            filter_media_caption(
                "ceobe (arknights), kay (arknights), Two girls eating waffles.",
                &duo_ceobe_kay,
                &rules
            ),
            "ceobe (arknights), kay (arknights), Two girls eating waffles."
        );

        // Explicit keep_bases resolves ambiguity while preserving ceobe.
        duo_ceobe_kay
            .character_override
            .keep_bases
            .insert("ceobe_(arknights)".into());
        let kept_norm = normalize_media_tags(&duo_ceobe_kay, &rules);
        assert_eq!(
            kept_norm.characters,
            vec!["ceobe_(arknights)", "kay_(arknights)"]
        );
        assert!(kept_norm.warnings.is_empty());

        // Explicit drop_bases resolves ambiguity and strips ceobe.
        duo_ceobe_kay.character_override.keep_bases.clear();
        duo_ceobe_kay
            .character_override
            .drop_bases
            .insert("ceobe_(arknights)".into());
        let dropped_norm = normalize_media_tags(&duo_ceobe_kay, &rules);
        assert_eq!(dropped_norm.characters, vec!["kay_(arknights)"]);
        assert!(dropped_norm.warnings.is_empty());
        assert_eq!(
            filter_media_tags(
                "ceobe (arknights), kay (arknights), 2girls",
                true,
                &duo_ceobe_kay,
                &rules
            ),
            "kay (arknights), 2girls"
        );
    }
}
