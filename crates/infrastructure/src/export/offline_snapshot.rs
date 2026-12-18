//! Content-addressed pinning for a user-selected, approved flat export.
//! Never copies by linking existing input files and never rewrites published blobs.
use super::{budget, guard, storage, valid_image_name, IngestError};
use crate::volume_budget;
use bdm_domain::dataset_recipe::ContentHash;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const INDEX: &str = "annotations.jsonl";
const INDEX_RECEIPT: &str = ".bdm-manifests/annotations-index.json";
const DOCUMENT_LIMIT: usize = 4 * 1024 * 1024;
const STREAM_LIMIT: u64 = 8 * 1024 * 1024 * 1024;
const MAX_ASSETS: usize = 1_000_000;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
enum Schema {
    #[serde(rename = "bdm-offline-snapshot-v1")]
    V1,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Header {
    schema: Schema,
    index_sha256: ContentHash,
    index_receipt_sha256: ContentHash,
}

#[derive(Debug, Deserialize)]
struct IndexReceipt {
    schema: String,
    sha256: ContentHash,
    pending_sha256: Option<ContentHash>,
}

impl IndexReceipt {
    fn check(&self) -> Result<(), IngestError> {
        if self.schema != "bdm-annotation-index-receipt-v1" || self.pending_sha256.is_some() {
            return Err(problem("annotation index is not finalized"));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct IndexRow {
    schema: String,
    media_id: i64,
    image: String,
    image_sha256: ContentHash,
    source_current_sha256: ContentHash,
    exported_text_kind: String,
    exported_text_sha256: ContentHash,
    // Use the producer's frozen digest, not a reserialization of typed
    // annotation details (which can drift with float parsing or schema changes).
    #[serde(deserialize_with = "Option::deserialize")]
    annotation_sha256: Option<ContentHash>,
}

impl IndexRow {
    fn check(&self) -> Result<(), IngestError> {
        if self.schema != "bdm-annotations-v1"
            || self.media_id <= 0
            || !valid_image_name(&format!("media_{}", self.media_id), &self.image)
            || self.image_sha256 != self.source_current_sha256
            || !matches!(self.exported_text_kind.as_str(), "tags" | "caption")
        {
            return Err(problem(
                "only final flat exports with known current text are supported",
            ));
        }
        Ok(())
    }

    fn receipt_path(&self) -> String {
        format!(".bdm-manifests/media_{}.json", self.media_id)
    }

    fn text_path(&self) -> String {
        format!("media_{}.txt", self.media_id)
    }
}

#[derive(Deserialize)]
struct ExportReceipt {
    schema: String,
    layout: String,
    review: String,
    media_id: i64,
    image: String,
    sha256: ContentHash,
    text_kind: String,
    text_sha256: ContentHash,
    requested_text_sha256: ContentHash,
    #[serde(deserialize_with = "Option::deserialize")]
    requested_annotation_sha256: Option<ContentHash>,
}

impl ExportReceipt {
    fn check(&self, entry: &IndexRow) -> Result<(), IngestError> {
        if self.schema != "bdm-export-v1"
            || self.layout != "flat"
            || self.review != "keep"
            || self.media_id != entry.media_id
            || self.image != entry.image
            || self.sha256 != entry.image_sha256
            || self.text_kind != entry.exported_text_kind
            || self.text_sha256 != entry.exported_text_sha256
            || self.requested_text_sha256 != self.text_sha256
            || self.requested_annotation_sha256 != entry.annotation_sha256
        {
            return Err(problem(
                "approval, image, text or annotation receipt does not match the flat index",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ImagePair {
    media_id: i64,
    image: String,
    image_sha256: ContentHash,
    text_sha256: ContentHash,
    receipt_sha256: ContentHash,
}

impl ImagePair {
    fn check(&self, entry: &IndexRow) -> Result<(), IngestError> {
        if self.media_id != entry.media_id
            || self.image != entry.image
            || self.image_sha256 != entry.image_sha256
            || self.text_sha256 != entry.exported_text_sha256
        {
            return Err(problem("snapshot entry differs from the pinned index"));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct SnapshotInfo {
    pub snapshot_sha256: ContentHash,
    pub asset_count: usize,
}

fn problem(reason: &'static str) -> IngestError {
    IngestError::StorageDetails(format!("offline snapshot: {reason}"))
}

pub(crate) fn directory(path: &Path) -> Result<PathBuf, IngestError> {
    guard::directory(path)?;
    let full = storage(fs::canonicalize(path))?;
    guard::directory(&full)?;
    if !full.is_dir() {
        return Err(problem("existing directory required"));
    }
    Ok(full)
}

#[cfg(unix)]
pub(super) fn directory_identity(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let data = fs::metadata(path)?;
    Ok((data.dev(), data.ino()))
}

#[cfg(windows)]
pub(super) fn directory_identity(path: &Path) -> io::Result<(u64, u64)> {
    let handle = winapi_util::Handle::from_path_any(path)?;
    let data = winapi_util::file::information(handle.as_file())?;
    Ok((data.volume_serial_number(), data.file_index()))
}

pub(crate) fn nested(path: &Path, parent: &Path) -> Result<bool, IngestError> {
    let expected = storage(directory_identity(parent))?;
    for candidate in path.ancestors().filter(|path| path.has_root()) {
        if storage(directory_identity(candidate))? == expected {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn read_file(path: &Path) -> Result<File, IngestError> {
    guard::open(path)?.ok_or_else(|| problem("required file is missing"))
}

fn read_small(path: &Path) -> Result<Vec<u8>, IngestError> {
    let mut bytes = Vec::new();
    storage(
        read_file(path)?
            .take(DOCUMENT_LIMIT as u64 + 1)
            .read_to_end(&mut bytes),
    )?;
    if bytes.len() > DOCUMENT_LIMIT {
        return Err(problem("metadata document exceeds 4 MiB"));
    }
    Ok(bytes)
}

/// Hash exactly the records consumed during parsing. A prior pass plus a
/// rewind would not protect against a concurrent in-place rewrite.
struct CheckedLines {
    input: BufReader<File>,
    bytes: Vec<u8>,
    digest: Sha256,
    length: u64,
}

impl CheckedLines {
    fn new(path: &Path) -> Result<Self, IngestError> {
        Ok(Self {
            input: BufReader::new(read_file(path)?),
            bytes: Vec::new(),
            digest: Sha256::new(),
            length: 0,
        })
    }

    fn read<T: DeserializeOwned>(&mut self) -> Result<Option<T>, IngestError> {
        self.bytes.clear();
        let count = storage(
            (&mut self.input)
                .take(DOCUMENT_LIMIT as u64 + 1)
                .read_until(b'\n', &mut self.bytes),
        )?;
        if count == 0 {
            return Ok(None);
        }
        self.length += count as u64;
        if count > DOCUMENT_LIMIT || self.length > STREAM_LIMIT {
            return Err(problem("metadata record or stream exceeds its byte limit"));
        }
        self.digest.update(&self.bytes);
        storage(serde_json::from_slice(&self.bytes)).map(Some)
    }

    // Call only after the parser has reached the end of the checked stream.
    fn finish(self, expected: ContentHash) -> Result<(), IngestError> {
        let actual = ContentHash::from(<[u8; 32]>::from(self.digest.finalize()));
        if actual != expected {
            return Err(problem("parsed stream does not match its pinned SHA-256"));
        }
        Ok(())
    }
}

fn doc_digest(bytes: &[u8]) -> ContentHash {
    ContentHash::from(<[u8; 32]>::from(Sha256::digest(bytes)))
}

fn object_path(store: &Path, digest: ContentHash) -> PathBuf {
    let hash = digest.to_string();
    store.join("blobs").join(&hash[..2]).join(&hash[2..])
}

fn snapshot_path(store: &Path, snapshot: ContentHash) -> PathBuf {
    store.join("snapshots").join(format!("{snapshot}.jsonl"))
}

fn copy_digest(
    mut input: impl Read,
    output: impl Write,
    limit: u64,
) -> Result<ContentHash, IngestError> {
    if limit > STREAM_LIMIT {
        return Err(problem("object exceeds the 8 GiB stream limit"));
    }
    let mut sink = Hasher::new(output);
    let count = budget(io::copy(&mut input.by_ref().take(limit), &mut sink))?;
    if count == limit && storage(input.read(&mut [0_u8; 1]))? != 0 {
        return Err(problem(
            "object exceeded the expected byte limit while reading",
        ));
    }
    Ok(sink.finish())
}

fn verify_file(path: &Path, digest: ContentHash) -> Result<(), IngestError> {
    if copy_digest(read_file(path)?, io::sink(), STREAM_LIMIT)? != digest {
        return Err(problem("stored content does not match its SHA-256 name"));
    }
    Ok(())
}

fn staging_directory(path: &Path) -> Result<(), IngestError> {
    guard::directory(path)?;
    budget(fs::create_dir_all(path))?;
    guard::directory(path)
}

fn publish(temp: NamedTempFile, target: &Path, digest: ContentHash) -> Result<(), IngestError> {
    #[cfg(feature = "freeze-diagnostics")]
    let sync = crate::freeze_diagnostics::phase("snapshot_file_sync");
    budget(temp.as_file().sync_all())?;
    #[cfg(feature = "freeze-diagnostics")]
    drop(sync);
    #[cfg(feature = "freeze-diagnostics")]
    let _publish = crate::freeze_diagnostics::phase("snapshot_publish_and_verify");
    match temp.persist_noclobber(target) {
        Ok(_) => {
            #[cfg(unix)]
            budget(budget(File::open(target.parent().ok_or(IngestError::Integrity)?))?.sync_all())?;
        }
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
            // Competing writers may have stored these bytes first; never adopt
            // an existing file by name without verifying it again.
            verify_file(target, digest)?;
        }
        Err(err) => budget(Err(err.error))?,
    }
    Ok(())
}

fn pin(store: &Path, input: impl Read, size: u64, digest: ContentHash) -> Result<(), IngestError> {
    let path = object_path(store, digest);
    if size > STREAM_LIMIT {
        return Err(problem("object exceeds the 8 GiB stream limit"));
    }
    if guard::open(&path)?.is_some() {
        if copy_digest(input, io::sink(), size)? != digest {
            return Err(problem("input bytes do not match the approved digest"));
        }
        verify_file(&path, digest)?;
        return Ok(());
    }
    let parent = path.parent().ok_or(IngestError::Integrity)?;
    staging_directory(parent)?;
    let lease = budget(volume_budget::reserve_files(parent, parent, &[size]))?;
    let mut temp = budget(NamedTempFile::new_in(parent))?;
    #[cfg(feature = "freeze-diagnostics")]
    let copy = crate::freeze_diagnostics::phase("snapshot_copy_and_hash");
    if copy_digest(input, &mut temp, size)? != digest {
        return Err(problem("input bytes do not match the approved digest"));
    }
    #[cfg(feature = "freeze-diagnostics")]
    drop(copy);
    budget(lease.check(parent))?;
    publish(temp, &path, digest)
}

fn pin_file(store: &Path, path: &Path, digest: ContentHash) -> Result<u64, IngestError> {
    let file = read_file(path)?;
    let size = storage(file.metadata())?.len();
    pin(store, file, size, digest)?;
    Ok(size)
}

fn pin_small(store: &Path, bytes: &[u8], digest: ContentHash) -> Result<(), IngestError> {
    pin(store, bytes, bytes.len() as u64, digest)
}

struct Hasher<W> {
    output: W,
    digest: Sha256,
}

impl<W> Hasher<W> {
    fn new(output: W) -> Self {
        Self {
            output,
            digest: Sha256::new(),
        }
    }

    fn finish(self) -> ContentHash {
        ContentHash::from(<[u8; 32]>::from(self.digest.finalize()))
    }
}

impl<W: Write> Write for Hasher<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.output.write(bytes)?;
        self.digest.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

fn write_line(output: &mut impl Write, entry: &impl Serialize) -> Result<(), IngestError> {
    storage(serde_json::to_writer(&mut *output, entry))?;
    budget(output.write_all(b"\n"))
}

fn remember_id(seen: &mut HashSet<i64>, row: &IndexRow) -> Result<(), IngestError> {
    row.check()?;
    if seen.len() >= MAX_ASSETS || !seen.insert(row.media_id) {
        return Err(problem(
            "flat index has a duplicate ID or more than 1,000,000 entries",
        ));
    }
    Ok(())
}

/// The caller explicitly confirms these export bytes are approved. The created
/// snapshot never uses the source as a backing file and has no catalog access.
pub fn create(approved_export: &Path, store: &Path) -> Result<SnapshotInfo, IngestError> {
    let source = directory(approved_export)?;
    let store = directory(store)?;
    if nested(&store, &source)? || nested(&source, &store)? {
        return Err(problem("source and store must be disjoint directories"));
    }

    let marker_path = source.join(INDEX_RECEIPT);
    let marker = read_small(&marker_path)?;
    let receipt: IndexReceipt = storage(serde_json::from_slice(&marker))?;
    receipt.check()?;
    let header = Header {
        schema: Schema::V1,
        index_sha256: receipt.sha256,
        index_receipt_sha256: doc_digest(&marker),
    };
    pin_small(&store, &marker, header.index_receipt_sha256)?;
    let index_size = pin_file(&store, &source.join(INDEX), header.index_sha256)?;

    let folder = store.join("snapshots");
    staging_directory(&folder)?;
    // A pair line is smaller than twice its index line (media ID, short
    // generated filename and three digests). Include ample header space and
    // verify the bound before publishing.
    let plan_size = (index_size.saturating_mul(2).saturating_add(512)).min(STREAM_LIMIT);
    let lease = budget(volume_budget::reserve_files(&folder, &folder, &[plan_size]))?;
    let mut temp = budget(NamedTempFile::new_in(&folder))?;
    let mut output = Hasher::new(BufWriter::new(&mut temp));
    write_line(&mut output, &header)?;

    let mut index = CheckedLines::new(&object_path(&store, header.index_sha256))?;
    let mut seen = HashSet::new();
    while let Some(row) = index.read::<IndexRow>()? {
        remember_id(&mut seen, &row)?;
        let receipt_bytes = read_small(&source.join(row.receipt_path()))?;
        let receipt: ExportReceipt = storage(serde_json::from_slice(&receipt_bytes))?;
        receipt.check(&row)?;
        let receipt_sha256 = doc_digest(&receipt_bytes);
        pin_small(&store, &receipt_bytes, receipt_sha256)?;
        pin_file(&store, &source.join(&row.image), row.image_sha256)?;
        pin_file(
            &store,
            &source.join(row.text_path()),
            row.exported_text_sha256,
        )?;
        write_line(
            &mut output,
            &ImagePair {
                media_id: row.media_id,
                image: row.image,
                image_sha256: row.image_sha256,
                text_sha256: row.exported_text_sha256,
                receipt_sha256,
            },
        )?;
    }
    index.finish(header.index_sha256)?;
    if seen.is_empty() || read_small(&marker_path)? != marker {
        return Err(problem(
            "index is empty or the finalized index changed during pinning",
        ));
    }
    budget(output.flush())?;
    let snapshot_sha256 = output.finish();
    if storage(temp.as_file().metadata())?.len() > plan_size {
        return Err(problem("snapshot manifest exceeded its disk reservation"));
    }
    budget(lease.check(&folder))?;
    publish(
        temp,
        &snapshot_path(&store, snapshot_sha256),
        snapshot_sha256,
    )?;
    Ok(SnapshotInfo {
        snapshot_sha256,
        asset_count: seen.len(),
    })
}

/// Verify the manifest's own digest, the complete index/receipt, and every
/// referenced image, TXT and media receipt, without using the source directory.
pub fn verify(store: &Path, snapshot: ContentHash) -> Result<SnapshotInfo, IngestError> {
    verify_bound(store, snapshot, |_, _, _, _, _| Ok(()))
}

pub(super) fn verify_bound(
    store: &Path,
    snapshot: ContentHash,
    mut check: impl FnMut(
        i64,
        &str,
        ContentHash,
        ContentHash,
        Option<ContentHash>,
    ) -> Result<(), IngestError>,
) -> Result<SnapshotInfo, IngestError> {
    let store = directory(store)?;
    let mut manifest = CheckedLines::new(&snapshot_path(&store, snapshot))?;
    let header = manifest
        .read::<Header>()?
        .ok_or_else(|| problem("snapshot header is missing"))?;
    let receipt_path = object_path(&store, header.index_receipt_sha256);
    let marker = read_small(&receipt_path)?;
    let receipt: IndexReceipt = storage(serde_json::from_slice(&marker))?;
    receipt.check()?;
    if doc_digest(&marker) != header.index_receipt_sha256 || receipt.sha256 != header.index_sha256 {
        return Err(problem(
            "stored index receipt does not match the snapshot header",
        ));
    }

    let mut index = CheckedLines::new(&object_path(&store, header.index_sha256))?;
    let mut seen = HashSet::new();
    while let Some(row) = index.read::<IndexRow>()? {
        remember_id(&mut seen, &row)?;
        let pair = manifest
            .read::<ImagePair>()?
            .ok_or_else(|| problem("snapshot omits a pinned index entry"))?;
        pair.check(&row)?;
        check(
            row.media_id,
            &row.image,
            row.image_sha256,
            row.exported_text_sha256,
            row.annotation_sha256,
        )?;
        let receipt = read_small(&object_path(&store, pair.receipt_sha256))?;
        if doc_digest(&receipt) != pair.receipt_sha256 {
            return Err(problem("stored media receipt digest differs"));
        }
        storage(serde_json::from_slice::<ExportReceipt>(&receipt))?.check(&row)?;
        verify_file(&object_path(&store, pair.image_sha256), pair.image_sha256)?;
        verify_file(&object_path(&store, pair.text_sha256), pair.text_sha256)?;
    }
    if seen.is_empty() || manifest.read::<ImagePair>()?.is_some() {
        return Err(problem("snapshot has missing or extraneous assets"));
    }
    index.finish(header.index_sha256)?;
    manifest.finish(snapshot)?;
    Ok(SnapshotInfo {
        snapshot_sha256: snapshot,
        asset_count: seen.len(),
    })
}
