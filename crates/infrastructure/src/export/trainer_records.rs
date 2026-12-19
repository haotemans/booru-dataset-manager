//! Verify a completed scoped freeze before emitting trainer inputs. No destination files.
use super::offline_snapshot;
use crate::ingest::storage;
use bdm_domain::{
    dataset_recipe::{ContentHash, RECIPE_ALGORITHM},
    dataset_split::{Partition, SPLIT_ALGORITHM},
};
use bdm_ports::IngestError;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Cursor, Read},
    path::Path,
};

const LIMIT: usize = 64 * 1024 * 1024;
const STREAM_LIMIT: u64 = 8 * 1024 * 1024 * 1024;
const HEADER_LIMIT: u64 = 4 * 1024 * 1024;
const MAX_ASSETS: usize = 100_000;
type Result<T> = std::result::Result<T, IngestError>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    id: i64,
    expected_revision: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    schema: String,
    dataset: Scope,
    summary: Value,
    recipe: Value,
    parts: Vec<Part>,
    plan_sha256: ContentHash,
    part_layout: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    schema: String,
    dataset: Scope,
    summary: Value,
    recipe: Value,
    part_fingerprints: Vec<ContentHash>,
    split_algorithm: String,
    sample_algorithm: String,
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Part {
    ordinal: usize,
    asset_count: usize,
    snapshot_sha256: ContentHash,
    receipt_sha256: ContentHash,
    index_sha256: ContentHash,
    index_receipt_sha256: ContentHash,
}

#[derive(Deserialize)]
struct Receipt {
    schema: String,
    dataset: Scope,
    recipe: Value,
    snapshot: Snapshot,
    sample_algorithm: String,
    split_algorithm: String,
    selection_sha256: ContentHash,
    samples: Vec<Sample>,
}

#[derive(Deserialize)]
struct Snapshot {
    snapshot_sha256: ContentHash,
    asset_count: usize,
}

#[derive(Deserialize)]
struct Sample {
    assignment: Assignment,
    image: String,
    // Require the field to be present, even when its value is null.
    #[serde(deserialize_with = "Option::deserialize")]
    annotation_sha256: Option<ContentHash>,
    text: String,
    #[serde(default)]
    dataset_caption: bool,
    member_text_revisions: MemberRevisions,
}

#[derive(Deserialize)]
struct Assignment {
    asset_id: i64,
    cohort_id: i64,
    partition: Partition,
    image_sha256: ContentHash,
}

#[derive(Deserialize)]
struct MemberRevisions {
    tags: ContentHash,
    caption: ContentHash,
}

#[derive(Serialize)]
pub struct Record {
    pub id: i64,
    pub cohort_id: i64,
    pub dataset_caption: bool,
    pub image: String,
    pub image_sha256: ContentHash,
    pub image_size: [u32; 2],
    pub caption: String,
    pub regions: Vec<Region>,
    pub bucket: Option<bdm_domain::training::TrainingCrop>,
}
#[derive(Serialize)]
pub struct Region {
    kind: &'static str,
    bbox_1000_xyxy: [i64; 4],
    text: String,
}
#[derive(Serialize)]
pub struct Bundle {
    pub schema: &'static str,
    pub manifest_sha256: ContentHash,
    pub dataset: Scope,
    pub partition: Partition,
    pub samples: Vec<Record>,
}

fn problem(reason: &'static str) -> IngestError {
    IngestError::StorageDetails(format!("Scoped trainer records: {reason}"))
}

fn finish(hash: Sha256) -> ContentHash {
    ContentHash::from(<[u8; 32]>::from(hash.finalize()))
}

fn doc<T: DeserializeOwned>(path: &Path, expected: Option<ContentHash>) -> Result<T> {
    let mut input = Vec::new();
    storage(
        offline_snapshot::read_file(path)?
            .take((LIMIT + 1) as u64)
            .read_to_end(&mut input),
    )?;
    if input.len() > LIMIT {
        return Err(problem("metadata document exceeded its size limit"));
    }
    if expected
        .is_some_and(|sha| sha != ContentHash::from(<[u8; 32]>::from(Sha256::digest(&input))))
    {
        return Err(problem("metadata digest mismatch"));
    }
    storage(serde_json::from_slice(&input))
}

fn hash_file(path: &Path) -> Result<ContentHash> {
    let input = offline_snapshot::read_file(path)?;
    let mut hash = Sha256::new();
    if storage(std::io::copy(&mut input.take(STREAM_LIMIT + 1), &mut hash))? > STREAM_LIMIT {
        return Err(problem("verified file exceeded its stream limit"));
    }
    Ok(finish(hash))
}

fn add_cohort(
    cohorts: &mut BTreeMap<i64, Partition>,
    cohort: i64,
    partition: Partition,
) -> Result<()> {
    if cohorts
        .insert(cohort, partition)
        .is_some_and(|prior| prior != partition)
    {
        return Err(problem("one cohort appears in different partitions"));
    }
    Ok(())
}

fn count(summary: &Value, key: &str) -> Result<usize> {
    summary[key]
        .as_u64()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| problem("invalid package counts"))
}

fn image_format(id: i64, name: &str) -> Result<image::ImageFormat> {
    for (ext, format) in [
        ("png", image::ImageFormat::Png),
        ("jpg", image::ImageFormat::Jpeg),
        ("jpeg", image::ImageFormat::Jpeg),
        ("webp", image::ImageFormat::WebP),
    ] {
        if id > 0 && name == format!("media_{id}.{ext}") {
            return Ok(format);
        }
    }
    Err(problem("not an exact supported filename for this media ID"))
}

fn verified_dimensions(sample: &Sample, path: &Path) -> Result<[u32; 2]> {
    let expected_format = image_format(sample.assignment.asset_id, &sample.image)?;
    let mut file = offline_snapshot::read_file(path)?;
    // Parse exactly the prefix included in the SHA. Rewinding could decode a
    // header changed after the digest pass, even through the same handle.
    let mut prefix = Vec::new();
    storage((&mut file).take(HEADER_LIMIT).read_to_end(&mut prefix))?;
    let mut hash = Sha256::new();
    hash.update(&prefix);
    let remaining = STREAM_LIMIT - prefix.len() as u64;
    if storage(std::io::copy(&mut file.take(remaining + 1), &mut hash))? > remaining
        || finish(hash) != sample.assignment.image_sha256
    {
        return Err(problem(
            "existing training image changed or exceeded its stream limit",
        ));
    }
    let reader = storage(image::ImageReader::new(Cursor::new(prefix)).with_guessed_format())?;
    if reader.format() != Some(expected_format) {
        return Err(problem("image encoding does not match its filename"));
    }
    let (width, height) = storage(reader.into_dimensions())?;
    if width == 0 || height == 0 {
        return Err(problem("invalid image dimensions"));
    }
    Ok([width, height])
}

fn check_names(dir: &Path, mut expected: BTreeSet<String>) -> Result<()> {
    for entry in storage(fs::read_dir(dir))? {
        let entry = storage(entry)?;
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| expected.remove(name))
        {
            return Err(problem(
                "missing, unexpected, or ambiguously named part output",
            ));
        }
    }
    if !expected.is_empty() {
        return Err(problem("part files are missing"));
    }
    Ok(())
}

#[derive(Deserialize)]
struct Index {
    schema: String,
    media_id: i64,
    image: String,
    image_sha256: ContentHash,
    source_current_sha256: ContentHash,
    source_current_dimensions: [u32; 2],
    coordinate_space: String,
    coordinate_sha256: Option<ContentHash>,
    annotation_sha256: Option<ContentHash>,
    export_transform: Option<Value>,
    annotation_details: Option<crate::ai::AnnotationDetails>,
}
impl Index {
    fn regions(self, sample: &Sample, dims: [u32; 2]) -> Result<Vec<Region>> {
        if self.schema != "bdm-annotations-v1"
            || self.image != sample.image
            || self.coordinate_space != "source_current_image"
            || self.image_sha256 != sample.assignment.image_sha256
            || self.source_current_sha256 != self.image_sha256
            || self.source_current_dimensions != dims
            || self.export_transform.is_some()
            || self.annotation_sha256 != sample.annotation_sha256
        {
            return Err(problem(
                "region index does not describe the exact untransformed training image",
            ));
        }
        let mut regions = Vec::new();
        if let Some(details) = self.annotation_details {
            for r in details.text_regions {
                if !r.is_valid() {
                    return Err(problem("invalid OCR"));
                }
                regions.push(Region {
                    kind: "ocr",
                    bbox_1000_xyxy: r.bbox_1000_xyxy,
                    text: r.text,
                });
            }
            for r in details.visual_regions {
                if !r.is_valid() {
                    return Err(problem("invalid visual region"));
                }
                regions.push(Region {
                    kind: "visual",
                    bbox_1000_xyxy: r.bbox_1000_xyxy,
                    text: format!("{}: {}", r.description, r.relation),
                });
            }
            for r in details.training.into_iter().flat_map(|t| t.instances) {
                if !r.valid_bbox() {
                    return Err(problem("invalid subject box"));
                }
                regions.push(Region {
                    kind: "subject",
                    bbox_1000_xyxy: r.bbox_1000_xyxy,
                    text: r.caption,
                });
            }
            if !regions.is_empty()
                && (self.coordinate_sha256 != Some(self.image_sha256)
                    || details.image_sha256.as_deref() != Some(&self.image_sha256.to_string()))
            {
                return Err(problem("OCR or box is not bound to the current image"));
            }
        }
        Ok(regions)
    }
}
fn check_part(
    root: &Path,
    package: &Package,
    plan: &Plan,
    part: &Part,
    mut receive: impl FnMut(String, Sample, [u32; 2], Vec<Region>) -> Result<()>,
) -> Result<()> {
    let folder = format!("part-{:06}", part.ordinal);
    let dir = root.join(&folder);
    let flat = dir.join("images");
    let snapshot = dir.join("snapshot");
    if doc::<Part>(&dir.join("part.json"), None)? != *part {
        return Err(problem("part receipt disagrees with completed manifest"));
    }
    let receipt: Receipt = doc(
        &snapshot.join(format!("recipe-{}.json", part.receipt_sha256)),
        Some(part.receipt_sha256),
    )?;
    if receipt.schema != "bdm-gallery-package-v1"
        || receipt.dataset != package.dataset
        || receipt.recipe != package.recipe
        || receipt.sample_algorithm != RECIPE_ALGORITHM
        || receipt.split_algorithm != SPLIT_ALGORITHM
        || Some(&receipt.selection_sha256) != plan.part_fingerprints.get(part.ordinal)
        || receipt.snapshot.snapshot_sha256 != part.snapshot_sha256
        || receipt.snapshot.asset_count != part.asset_count
        || receipt.samples.len() != part.asset_count
        || hash_file(&flat.join(".bdm-manifests/annotations-index.json"))?
            != part.index_receipt_sha256
    {
        return Err(problem("part, recipe and snapshot do not agree"));
    }
    // Hash the same bounded bytes from which we read the coordinates, not a
    // previous pass over a mutable pathname.
    let mut index = Vec::new();
    storage(
        offline_snapshot::read_file(&flat.join("annotations.jsonl"))?
            .take((LIMIT + 1) as u64)
            .read_to_end(&mut index),
    )?;
    if index.len() > LIMIT
        || ContentHash::from(<[u8; 32]>::from(Sha256::digest(&index))) != part.index_sha256
    {
        return Err(problem("annotation index digest or size mismatch"));
    }
    let mut annotations = BTreeMap::new();
    for line in index
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let row: Index = storage(serde_json::from_slice(line))?;
        if annotations.insert(row.media_id, row).is_some() || annotations.len() > part.asset_count {
            return Err(problem("duplicate or excess annotation index record"));
        }
    }
    let mut samples = BTreeMap::new();
    let mut names = BTreeSet::from(["annotations.jsonl".to_owned(), ".bdm-manifests".to_owned()]);
    for sample in receipt.samples {
        let id = sample.assignment.asset_id;
        image_format(id, &sample.image)?;
        let _revisions = (
            sample.member_text_revisions.tags,
            sample.member_text_revisions.caption,
        );
        if sample.assignment.cohort_id <= 0
            || sample.text.contains('\0')
            || !names.insert(sample.image.clone())
            || !names.insert(format!("media_{id}.txt"))
            || samples.insert(id, sample).is_some()
        {
            return Err(problem(
                "duplicate identity or invalid sample in recipe receipt",
            ));
        }
    }
    check_names(&flat, names)?;
    let info = offline_snapshot::verify_bound(
        &snapshot,
        part.snapshot_sha256,
        |id, name, sha, text, annotation| {
            let sample = samples
                .remove(&id)
                .ok_or_else(|| problem("snapshot has an unexpected member"))?;
            if sample.image != name
                || sample.assignment.image_sha256 != sha
                || sample.annotation_sha256 != annotation
                || hash_file(&flat.join(format!("media_{id}.txt")))? != text
            {
                return Err(problem("snapshot asset and frozen recipe sample differ"));
            }
            let dims = verified_dimensions(&sample, &flat.join(name))?;
            let regions = annotations
                .remove(&id)
                .ok_or_else(|| problem("missing region index entry"))?
                .regions(&sample, dims)?;
            receive(format!("{folder}/images/{name}"), sample, dims, regions)
        },
    )?;
    if !samples.is_empty() || info.asset_count != part.asset_count {
        return Err(problem("verified snapshot has incomplete membership"));
    }
    Ok(())
}

pub fn verify(
    frozen_export: &Path,
    manifest_sha256: ContentHash,
    partition: Partition,
    resolution: u32,
) -> Result<Bundle> {
    if !bdm_domain::training::RESOLUTIONS.contains(&resolution) {
        return Err(problem("unsupported trainer bucket resolution"));
    }
    let root = offline_snapshot::directory(frozen_export)?;
    let input_identity = storage(offline_snapshot::directory_identity(&root))?;
    let package: Package = doc(&root.join("manifest.json"), Some(manifest_sha256))?;
    let plan: Plan = doc(&root.join("plan.json"), Some(package.plan_sha256))?;
    let planned = count(&package.summary, "planned")?;
    let validation = count(&package.summary, "validation")?;
    let batch_size = count(&package.summary, "batch_size")?;
    if package.schema != "bdm-global-package-v1"
        || package.part_layout != "part-{ordinal:06}/images + snapshot/recipe-{receipt_sha256}.json"
        || plan.schema != "bdm-batch-plan-v1"
        || plan.sample_algorithm != RECIPE_ALGORITHM
        || plan.split_algorithm != SPLIT_ALGORITHM
        || package.recipe != plan.recipe
        || package.summary != plan.summary
        || package.dataset != plan.dataset
        || package.dataset.id <= 0
        || package.dataset.expected_revision <= 0
        || !(1..=MAX_ASSETS).contains(&planned)
        || validation > planned
        || !(1..=256).contains(&batch_size)
        || package.parts.len() != count(&package.summary, "parts")?
        || plan.part_fingerprints.len() > MAX_ASSETS
    {
        return Err(problem("not a supported completed scoped recipe package"));
    }
    let headers = package
        .parts
        .iter()
        .map(|part| format!("part-{:06}", part.ordinal))
        .collect::<BTreeSet<_>>();
    for entry in storage(fs::read_dir(&root))? {
        let entry = storage(entry)?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| problem("unrecognized package entry"))?;
        if name.to_ascii_lowercase().starts_with("part-") && !headers.contains(name) {
            return Err(problem("unexpected or ambiguously named part directory"));
        }
    }
    let mut ids = BTreeSet::new();
    let mut hashes = BTreeSet::new();
    let mut cohorts = BTreeMap::new();
    let mut rows = BTreeMap::new();
    let mut seen_validation = 0;
    let mut last = None;
    let mut bytes = 0usize;
    for part in &package.parts {
        if last.is_some_and(|old| part.ordinal <= old)
            || !(1..=batch_size).contains(&part.asset_count)
            || part.ordinal >= plan.part_fingerprints.len()
        {
            return Err(problem("invalid or duplicate part ordinal"));
        }
        last = Some(part.ordinal);
        check_part(
            &root,
            &package,
            &plan,
            part,
            |path, sample, dims, regions| {
                let assignment = sample.assignment;
                if !ids.insert(assignment.asset_id)
                    || !hashes.insert(assignment.image_sha256)
                    || ids.len() > planned
                {
                    return Err(problem(
                        "ambiguous media identity or cross-partition cohort",
                    ));
                }
                add_cohort(&mut cohorts, assignment.cohort_id, assignment.partition)?;
                seen_validation += usize::from(assignment.partition == Partition::Validation);
                if assignment.partition == partition {
                    // Bound resident/output bytes, conservatively allowing JSON escaping.
                    let row = Record {
                        id: assignment.asset_id,
                        cohort_id: assignment.cohort_id,
                        dataset_caption: sample.dataset_caption,
                        image: path,
                        image_sha256: assignment.image_sha256,
                        image_size: dims,
                        caption: sample.text,
                        regions,
                        bucket: bdm_domain::training::plan(dims[0], dims[1], resolution).ok(),
                    };
                    bytes = bytes.saturating_add(storage(serde_json::to_vec(&row))?.len() + 1);
                    if bytes > LIMIT {
                        return Err(problem("result exceeds 64 MiB"));
                    }
                    rows.insert(row.id, row);
                }
                Ok(())
            },
        )?;
    }
    if ids.len() != planned || seen_validation != validation || rows.is_empty() {
        return Err(problem("incomplete package or empty requested partition"));
    }
    if storage(offline_snapshot::directory_identity(&root))? != input_identity
        || hash_file(&root.join("manifest.json"))? != manifest_sha256
    {
        return Err(problem("input package changed during verification"));
    }
    Ok(Bundle {
        schema: "bdm-trainer-records-v1",
        dataset: package.dataset,
        partition,
        manifest_sha256,
        samples: rows.into_values().collect(),
    })
}
