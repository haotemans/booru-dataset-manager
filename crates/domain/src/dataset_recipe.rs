//! Offline planning against caller-frozen content references. No file or catalog I/O.
use crate::dataset_split::{mix, partition_assets, Assignment, SplitError};
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use thiserror::Error;

pub const RECIPE_ALGORITHM: &str = "eligible-caption-weighted-splitmix64-v1";
const SHARE: u32 = 10_000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum RecipeSchema {
    #[serde(rename = "bdm-dataset-recipe-v1")]
    V1,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub schema: RecipeSchema,
    pub name: String,
    pub version: u32,
    pub seed: u64,
    pub validation_basis_points: u16,
    pub minimum_quality_score: Option<u8>,
    pub caption_basis_points: CaptionWeights,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptionWeights {
    pub tags_only: u16,
    pub short_caption: u16,
    pub long_caption: u16,
    pub tags_and_caption: u16,
    pub bbox_caption: u16,
    pub tags_caption_bbox: u16,
}

impl CaptionWeights {
    fn weighted_modes(self) -> [(CaptionMode, u16); 6] {
        [
            (CaptionMode::TagsOnly, self.tags_only),
            (CaptionMode::ShortCaption, self.short_caption),
            (CaptionMode::LongCaption, self.long_caption),
            (CaptionMode::TagsAndCaption, self.tags_and_caption),
            (CaptionMode::BboxCaption, self.bbox_caption),
            (CaptionMode::TagsCaptionBbox, self.tags_caption_bbox),
        ]
    }
}

// Store raw bytes so a million entries need no heap allocation per digest.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ContentHash([u8; 32]);

impl From<[u8; 32]> for ContentHash {
    fn from(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(output, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl Serialize for ContentHash {
    fn serialize<S: Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        output.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ContentHash {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct ExactSha;
        impl de::Visitor<'_> for ExactSha {
            type Value = ContentHash;
            fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.write_str("a lowercase 64-digit hexadecimal SHA-256")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                let nibble = |value| match value {
                    b'0'..=b'9' => Some(value - b'0'),
                    b'a'..=b'f' => Some(value - b'a' + 10),
                    _ => None,
                };
                let bad = || E::custom("expected a lowercase 64-digit hexadecimal SHA-256");
                if value.len() != 64 {
                    return Err(bad());
                }
                let mut digest = [0_u8; 32];
                for (output, pair) in digest.iter_mut().zip(value.as_bytes().as_chunks::<2>().0) {
                    *output = (nibble(pair[0]).ok_or_else(bad)? << 4)
                        | nibble(pair[1]).ok_or_else(bad)?;
                }
                Ok(ContentHash(digest))
            }
        }
        input.deserialize_str(ExactSha)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestAsset {
    pub asset_id: i64,
    pub image_sha256: ContentHash,
    pub approved: bool,
    pub quality_score: Option<u8>,
    pub annotation: Option<PinnedAnnotation>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedAnnotation {
    pub valid: bool,
    pub for_image_sha256: ContentHash,
    pub hashes: CaptionHashes,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptionHashes {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<ContentHash>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_caption: Option<ContentHash>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_caption: Option<ContentHash>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<ContentHash>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptionMode {
    TagsOnly,
    ShortCaption,
    LongCaption,
    TagsAndCaption,
    BboxCaption,
    TagsCaptionBbox,
}

impl CaptionHashes {
    fn select(self, mode: CaptionMode) -> Option<Self> {
        use CaptionMode::*;
        let mut selected = Self::default();
        if matches!(mode, TagsOnly | TagsAndCaption | TagsCaptionBbox) {
            selected.tags = Some(self.tags?);
        }
        if matches!(mode, LongCaption | TagsAndCaption | TagsCaptionBbox)
            && self.long_caption.is_some()
        {
            selected.long_caption = self.long_caption;
        } else if matches!(mode, ShortCaption | TagsAndCaption | TagsCaptionBbox) {
            selected.short_caption = Some(self.short_caption?);
        } else if mode == LongCaption {
            return None;
        }
        if matches!(mode, BboxCaption | TagsCaptionBbox) {
            selected.bbox = Some(self.bbox?);
        }
        Some(selected)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Exclusion {
    NotApproved,
    QualityUnknown,
    BelowMinimumQuality,
    AnnotationNotValid,
    StaleAnnotation,
    NoWeightedCaption,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RecipeAssignment {
    #[serde(flatten)]
    pub split: Assignment,
    pub image_sha256: ContentHash,
    pub caption_mode: CaptionMode,
    pub caption_hashes: CaptionHashes,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExcludedAsset {
    pub asset_id: i64,
    pub reason: Exclusion,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Plan {
    pub assignments: Vec<RecipeAssignment>,
    pub excluded: Vec<ExcludedAsset>,
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum RecipeError {
    #[error(
        "recipe name must be 1 to 128 bytes with no control characters; version must be positive"
    )]
    BadRecipeIdentity,
    #[error("caption basis points must sum to 10000")]
    BadCaptionWeights,
    #[error("minimum quality score is outside 0..=100")]
    BadQualityThreshold,
    #[error("quality score of asset {0} is outside 0..=100")]
    BadQualityScore(i64),
    #[error(transparent)]
    Split(#[from] SplitError),
}

fn choose(
    asset: &ManifestAsset,
    recipe: &Recipe,
) -> Result<(CaptionMode, CaptionHashes), Exclusion> {
    if !asset.approved {
        return Err(Exclusion::NotApproved);
    }
    if let Some(minimum) = recipe.minimum_quality_score {
        if asset.quality_score.ok_or(Exclusion::QualityUnknown)? < minimum {
            return Err(Exclusion::BelowMinimumQuality);
        }
    }
    let annotation = asset
        .annotation
        .as_ref()
        .filter(|annotation| annotation.valid)
        .ok_or(Exclusion::AnnotationNotValid)?;
    if annotation.for_image_sha256 != asset.image_sha256 {
        return Err(Exclusion::StaleAnnotation);
    }
    let modes = recipe.caption_basis_points.weighted_modes();
    let available = modes.into_iter().filter_map(|(mode, weight)| {
        if weight == 0 {
            return None;
        }
        annotation
            .hashes
            .select(mode)
            .map(|hashes| (mode, u32::from(weight), hashes))
    });
    let total: u32 = available.clone().map(|(_, weight, _)| weight).sum();
    if total == 0 {
        return Err(Exclusion::NoWeightedCaption);
    }
    // Deliberately independent of cohort partitioning, which uses a different input domain.
    let hash = mix((asset.asset_id as u64) ^ recipe.seed ^ 0xf013_caa9_13ee_ab55);
    let mut ticket = ((u128::from(hash) * u128::from(total)) >> 64) as u32;
    for (mode, weight, hashes) in available {
        if ticket < weight {
            return Ok((mode, hashes));
        }
        ticket -= weight;
    }
    unreachable!("ticket is below the sum of weights")
}

/// Partitions the entire supplied graph before filtering, including identical
/// image hashes. Thus exclusions cannot separate an eligible linked cohort.
/// Caller must supply any relationship not inferable from exact image hashes.
pub fn plan_recipe(
    recipe: &Recipe,
    mut assets: Vec<ManifestAsset>,
    links: impl IntoIterator<Item = [i64; 2]>,
) -> Result<Plan, RecipeError> {
    if recipe.name.trim().is_empty()
        || recipe.name.len() > 128
        || recipe.name.chars().any(char::is_control)
        || recipe.version == 0
    {
        return Err(RecipeError::BadRecipeIdentity);
    }
    if recipe
        .caption_basis_points
        .weighted_modes()
        .into_iter()
        .map(|(_, weight)| u32::from(weight))
        .sum::<u32>()
        != SHARE
    {
        return Err(RecipeError::BadCaptionWeights);
    }
    if recipe
        .minimum_quality_score
        .is_some_and(|score| score > 100)
    {
        return Err(RecipeError::BadQualityThreshold);
    }
    if let Some(asset) = assets
        .iter()
        .find(|asset| asset.quality_score.is_some_and(|score| score > 100))
    {
        return Err(RecipeError::BadQualityScore(asset.asset_id));
    }
    assets.sort_unstable_by_key(|asset| asset.asset_id);
    let mut by_image: Vec<_> = (0..assets.len()).collect();
    by_image.sort_unstable_by_key(|&index| assets[index].image_sha256);
    let identical = by_image.windows(2).filter_map(|pair| {
        let (left, right) = (&assets[pair[0]], &assets[pair[1]]);
        (left.image_sha256 == right.image_sha256).then_some([left.asset_id, right.asset_id])
    });
    let splits = partition_assets(
        assets.iter().map(|asset| asset.asset_id).collect(),
        links.into_iter().chain(identical),
        recipe.seed,
        recipe.validation_basis_points,
    )?;
    drop(by_image);
    let mut output = Plan {
        assignments: Vec::new(),
        excluded: Vec::new(),
    };
    for (asset, split) in assets.into_iter().zip(splits) {
        match choose(&asset, recipe) {
            Ok((caption_mode, caption_hashes)) => output.assignments.push(RecipeAssignment {
                split,
                image_sha256: asset.image_sha256,
                caption_mode,
                caption_hashes,
            }),
            Err(reason) => output.excluded.push(ExcludedAsset {
                asset_id: asset.asset_id,
                reason,
            }),
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe() -> Recipe {
        Recipe {
            schema: RecipeSchema::V1,
            name: "foundation".to_owned(),
            version: 3,
            seed: 42,
            validation_basis_points: 2000,
            minimum_quality_score: Some(75),
            caption_basis_points: CaptionWeights {
                tags_only: 4000,
                short_caption: 2000,
                long_caption: 1000,
                tags_and_caption: 1000,
                bbox_caption: 1000,
                tags_caption_bbox: 1000,
            },
        }
    }

    fn hash(id: i64) -> ContentHash {
        let mut bytes = [0; 32];
        bytes[..8].copy_from_slice(&id.to_be_bytes());
        ContentHash(bytes)
    }

    fn asset(id: i64) -> ManifestAsset {
        ManifestAsset {
            asset_id: id,
            image_sha256: hash(id),
            approved: true,
            quality_score: Some(80),
            annotation: Some(PinnedAnnotation {
                valid: true,
                for_image_sha256: hash(id),
                hashes: CaptionHashes {
                    tags: Some(hash(9001)),
                    short_caption: Some(hash(9002)),
                    long_caption: Some(hash(9003)),
                    bbox: Some(hash(9004)),
                },
            }),
        }
    }

    #[test]
    fn filters_before_sampling_but_not_before_cohort_union() {
        let mut input: Vec<_> = (1..=8).map(asset).collect();
        input[1].approved = false;
        input[2].image_sha256 = hash(2);
        input[2].annotation.as_mut().unwrap().for_image_sha256 = hash(2);
        input[3].quality_score = Some(74);
        input[4].quality_score = None;
        input[5].annotation.as_mut().unwrap().valid = false;
        input[6].annotation.as_mut().unwrap().for_image_sha256 = hash(1);
        input[7].annotation.as_mut().unwrap().hashes = CaptionHashes::default();

        let result = plan_recipe(&recipe(), input, [[1, 2]]).unwrap();
        let [a, b]: [_; 2] = result.assignments.try_into().unwrap();
        assert_eq!((a.split.asset_id, b.split.asset_id), (1, 3));
        assert_eq!(a.split.cohort_id, 1);
        assert_eq!(a.split.cohort_id, b.split.cohort_id);
        assert_eq!(a.split.partition, b.split.partition);
        assert_eq!(
            result.excluded.iter().map(|x| x.reason).collect::<Vec<_>>(),
            [
                Exclusion::NotApproved,
                Exclusion::BelowMinimumQuality,
                Exclusion::QualityUnknown,
                Exclusion::AnnotationNotValid,
                Exclusion::StaleAnnotation,
                Exclusion::NoWeightedCaption,
            ]
        );
    }

    #[test]
    fn weighted_modes_are_seeded_and_permutation_invariant() {
        let input: Vec<_> = (1..=80).map(asset).collect();
        let source_recipe = recipe();
        let expected = plan_recipe(&source_recipe, input.clone(), [[10, 70], [60, 10]]).unwrap();
        let reordered = plan_recipe(
            &source_recipe,
            input.iter().rev().cloned().collect(),
            [[10, 60], [70, 10]],
        )
        .unwrap();
        assert_eq!(expected, reordered);
        let mut changed_recipe = source_recipe.clone();
        changed_recipe.seed += 1;
        assert_ne!(
            expected,
            plan_recipe(&changed_recipe, input, [[10, 70], [60, 10]]).unwrap()
        );
        assert_eq!(
            expected.assignments[..5]
                .iter()
                .map(|x| x.caption_mode)
                .collect::<Vec<_>>(),
            [
                CaptionMode::TagsOnly,
                CaptionMode::TagsOnly,
                CaptionMode::ShortCaption,
                CaptionMode::ShortCaption,
                CaptionMode::LongCaption,
            ]
        );
    }

    #[test]
    fn incomplete_modes_are_not_sampled_and_mixed_modes_pin_exactly_one_caption() {
        let mut source_recipe = recipe();
        source_recipe.caption_basis_points = CaptionWeights {
            tags_caption_bbox: 1,
            long_caption: 9_999,
            ..Default::default()
        };
        let mut item = asset(1);
        item.annotation.as_mut().unwrap().hashes.long_caption = None;
        let result = plan_recipe(&source_recipe, vec![item.clone()], []).unwrap();
        let row = &result.assignments[0];
        assert_eq!(row.caption_mode, CaptionMode::TagsCaptionBbox);
        assert_eq!(
            row.caption_hashes,
            CaptionHashes {
                tags: Some(hash(9001)),
                short_caption: Some(hash(9002)),
                long_caption: None,
                bbox: Some(hash(9004)),
            }
        );
        item.annotation.as_mut().unwrap().hashes.bbox = None;
        assert_eq!(
            plan_recipe(&source_recipe, vec![item], [])
                .unwrap()
                .excluded[0]
                .reason,
            Exclusion::NoWeightedCaption
        );
    }

    #[test]
    fn invalid_schema_values_never_produce_plan() {
        let mut source_recipe = recipe();
        source_recipe.caption_basis_points.tags_only -= 1;
        assert_eq!(
            plan_recipe(&source_recipe, vec![asset(1)], []),
            Err(RecipeError::BadCaptionWeights)
        );
        assert_eq!(
            plan_recipe(&recipe(), vec![asset(1), asset(1)], []),
            Err(RecipeError::Split(SplitError::DuplicateAsset(1)))
        );
        assert_eq!(
            plan_recipe(&recipe(), vec![asset(1)], [[2, 1]]),
            Err(RecipeError::Split(SplitError::MissingLinkedAsset(2)))
        );
    }
}
