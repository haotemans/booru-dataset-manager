//! Offline, read-only conversion of a completed scoped recipe into sd-scripts JSON.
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
    path::{Path, PathBuf},
};

pub const SD_SCRIPTS_REVISION: &str = "88ff6b5391e89822d0463df8769591273d0d28b1";
const LIMIT: usize = 64 * 1024 * 1024;
const STREAM_LIMIT: u64 = 8 * 1024 * 1024 * 1024;
const HEADER_LIMIT: u64 = 4 * 1024 * 1024;
const MAX_ASSETS: usize = 100_000;
type Result<T> = std::result::Result<T, IngestError>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Scope {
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
struct Entry {
    caption: String,
    image_size: [u32; 2],
}

#[derive(Serialize)]
pub struct Conversion {
    pub package_sha256: ContentHash,
    pub metadata_sha256: ContentHash,
    pub image_dir: PathBuf,
    pub metadata_file: PathBuf,
    pub partition: Partition,
    pub images: usize,
    pub sd_scripts_revision: &'static str,
}

fn problem(reason: &'static str) -> IngestError {
    IngestError::StorageDetails(format!("Anima metadata: {reason}"))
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

#[cfg(target_os = "linux")]
fn file_identity(file: &fs::File) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = storage(file.metadata())?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(target_os = "linux")]
fn open_output_directory(parent: &Path) -> Result<fs::File> {
    use rustix::fs::{open, openat, Mode, OFlags};
    use std::path::Component;
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut held = storage(open("/", dir_flags, Mode::empty()))?;
    for part in parent.components() {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => {
                held = storage(openat(&held, name, dir_flags, Mode::empty()))?
            }
            _ => return Err(problem("output directory traversal is not supported")),
        }
    }
    Ok(fs::File::from(held))
}

#[cfg(target_os = "linux")]
fn open_metadata_entry(dir: &fs::File, leaf: &std::ffi::OsStr) -> Result<fs::File> {
    use rustix::fs::{openat, Mode, OFlags};
    Ok(fs::File::from(storage(openat(
        dir,
        leaf,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ))?))
}

#[cfg(target_os = "linux")]
fn publish_metadata(
    output: &Path,
    expected_parent: (u64, u64),
    bytes: &[u8],
    expected_sha: ContentHash,
) -> Result<()> {
    use rustix::fs::{openat, Mode, OFlags};
    use std::{io::Write, os::unix::fs::MetadataExt};
    let parent = output.parent().ok_or(IngestError::Integrity)?;
    let leaf = output.file_name().ok_or(IngestError::Integrity)?;
    let held = open_output_directory(parent)?;
    if file_identity(&held)? != expected_parent
        || storage(offline_snapshot::directory_identity(parent))? != expected_parent
    {
        return Err(problem("output directory changed before writing"));
    }
    // The only mutation is creation of this final file, under the held
    // directory. No pathname rename or unlink; an aborted write can leave
    // a new partial file but can never replace an existing one.
    let mut file = fs::File::from(storage(openat(
        &held,
        leaf,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    ))?);
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| held.sync_all())
        .map_err(|_| {
            problem("output write failed; the new file may be partial and was not removed")
        })?;

    let mut readback = open_metadata_entry(&held, leaf)?;
    let metadata = storage(readback.metadata())?;
    let id = file_identity(&file)?;
    let mut digest = Sha256::new();
    let matched = metadata.is_file()
        && metadata.nlink() == 1
        && file_identity(&readback)? == id
        && storage(std::io::copy(
            &mut (&mut readback).take(LIMIT as u64 + 1),
            &mut digest,
        ))? == bytes.len() as u64
        && finish(digest) == expected_sha
        && {
            let current_directory = open_output_directory(parent)?;
            let current_entry = open_metadata_entry(&current_directory, leaf)?;
            let current_metadata = storage(current_entry.metadata())?;
            file_identity(&current_directory)? == expected_parent
                && current_metadata.is_file()
                && current_metadata.nlink() == 1
                && file_identity(&current_entry)? == id
        };
    if !matched {
        return Err(problem("published metadata could not be confirmed; inspect the output path, no file was removed"));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn publish_metadata(
    _output: &Path,
    _expected_parent: (u64, u64),
    _bytes: &[u8],
    _expected_sha: ContentHash,
) -> Result<()> {
    Err(problem(
        "only Linux loader and output publication are supported by this build",
    ))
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

fn check_part(
    root: &Path,
    package: &Package,
    plan: &Plan,
    part: &Part,
    mut receive: impl FnMut(String, Sample, [u32; 2]) -> Result<()>,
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
        || hash_file(&flat.join("annotations.jsonl"))? != part.index_sha256
        || hash_file(&flat.join(".bdm-manifests/annotations-index.json"))?
            != part.index_receipt_sha256
    {
        return Err(problem("part, recipe and snapshot do not agree"));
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
            let relative = Path::new(&folder).join("images").join(name);
            let key = relative
                .to_str()
                .ok_or_else(|| problem("image path is not Unicode"))?;
            receive(key.to_owned(), sample, dims)
        },
    )?;
    if !samples.is_empty() || info.asset_count != part.asset_count {
        return Err(problem("verified snapshot has incomplete membership"));
    }
    Ok(())
}

fn destination(root: &Path, output: &Path) -> Result<PathBuf> {
    let parent = output
        .parent()
        .ok_or_else(|| problem("an absolute output path is required"))?;
    let base = output
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| problem("a valid output filename is required"))?;
    if output.extension().and_then(|ext| ext.to_str()) != Some("json")
        || base.len() > 150
        || !base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        || base.starts_with('.')
        || base.split('.').next().is_some_and(|s| {
            let s = s.to_ascii_uppercase();
            matches!(s.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || ["COM", "LPT"].iter().any(|p| {
                    s.strip_prefix(*p)
                        .is_some_and(|n| n.len() == 1 && n.bytes().all(|b| b.is_ascii_digit()))
                })
        })
    {
        return Err(problem("output needs a portable .json filename"));
    }
    let dir = offline_snapshot::directory(parent)?;
    if offline_snapshot::nested(&dir, root)?
        || offline_snapshot::nested(root, &dir)?
        || dir.components().any(|component| {
            component.as_os_str().to_str().is_some_and(|s| {
                matches!(
                    s.to_ascii_lowercase().as_str(),
                    "originals" | ".bdm-manifests"
                )
            })
        })
        || storage(fs::read_dir(&dir))?.next().is_some()
    {
        return Err(problem(
            "choose a separate empty directory outside the frozen package and library",
        ));
    }
    Ok(dir.join(base))
}

pub fn convert(
    frozen_export: &Path,
    manifest_sha256: ContentHash,
    partition: Partition,
    output: &Path,
) -> Result<Conversion> {
    if !cfg!(target_os = "linux") {
        return Err(problem("Windows loader/verbatim path and other non-Linux validation are pending; no file was written"));
    }
    let root = offline_snapshot::directory(frozen_export)?;
    let output = destination(&root, output)?;
    let parent = output.parent().ok_or(IngestError::Integrity)?;
    let input_identity = storage(offline_snapshot::directory_identity(&root))?;
    let output_identity = storage(offline_snapshot::directory_identity(parent))?;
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
        check_part(&root, &package, &plan, part, |path, sample, dims| {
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
                bytes =
                    bytes.saturating_add(sample.text.len().saturating_mul(6) + path.len() + 100);
                if bytes > LIMIT {
                    return Err(problem("metadata output exceeded its size limit"));
                }
                if rows
                    .insert(
                        path,
                        Entry {
                            caption: sample.text,
                            image_size: dims,
                        },
                    )
                    .is_some()
                {
                    return Err(problem("one pathname maps to multiple captions"));
                }
            }
            Ok(())
        })?;
    }
    if ids.len() != planned || seen_validation != validation || rows.is_empty() {
        return Err(problem("incomplete package or empty requested partition"));
    }
    let checked_output = destination(&root, &output)?;
    if checked_output != output
        || storage(offline_snapshot::directory_identity(parent))? != output_identity
        || storage(offline_snapshot::directory_identity(&root))? != input_identity
        || hash_file(&root.join("manifest.json"))? != manifest_sha256
    {
        return Err(problem(
            "input package or output directory changed during verification",
        ));
    }
    let mut encoded = storage(serde_json::to_vec(&rows))?;
    encoded.push(b'\n');
    if encoded.len() > LIMIT {
        return Err(problem("metadata output exceeded its size limit"));
    }
    let metadata_sha256 = ContentHash::from(<[u8; 32]>::from(Sha256::digest(&encoded)));
    publish_metadata(&output, output_identity, &encoded, metadata_sha256)?;
    Ok(Conversion {
        package_sha256: manifest_sha256,
        metadata_sha256,
        image_dir: root,
        metadata_file: output,
        partition,
        images: rows.len(),
        sd_scripts_revision: SD_SCRIPTS_REVISION,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_one_cohort_crossing_training_and_validation() {
        let mut cohorts = BTreeMap::new();
        add_cohort(&mut cohorts, 1, Partition::Train).unwrap();
        add_cohort(&mut cohorts, 1, Partition::Train).unwrap();
        add_cohort(&mut cohorts, 2, Partition::Validation).unwrap();
        assert!(add_cohort(&mut cohorts, 1, Partition::Validation).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_refuses_conversion_pending_exact_loader_acceptance() {
        let root = tempfile::tempdir().unwrap();
        let error = convert(
            root.path(),
            ContentHash::from([0; 32]),
            Partition::Train,
            &root.path().join("not-written.json"),
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("Windows loader"));
        assert!(root.path().read_dir().unwrap().next().is_none());
    }
}
