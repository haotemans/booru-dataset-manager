use crate::{
    catalog::SqliteCatalog,
    ingest::{publication::present, storage},
};
use bdm_domain::{
    editing::{CropRect, EditRecord, MaskRegion},
    ingest::StoredMedia,
};
use bdm_ports::{IngestError, MediaProvider};
use image::{GenericImageView, ImageFormat};
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

const WORKER: &str = include_str!("../../../scripts/inpainting_worker.py");
mod blend;
pub mod fill;
mod mask;
mod overwrite;
#[cfg(any(windows, all(test, target_os = "linux")))]
mod preview_stream;
mod worker;

pub fn model_directory(root: &Path) -> PathBuf {
    root.join("models/inpainting")
}

pub fn runtime(root: &Path) -> PathBuf {
    root.join(if cfg!(windows) {
        "target/analysis-runtime/Scripts/python.exe"
    } else {
        "target/analysis-runtime/bin/python"
    })
}
pub fn model_ready(root: &Path, model: &str) -> bool {
    runtime(root).is_file() && model_directory(root).join(format!("{model}.pt")).is_file()
}
pub fn hash(path: &Path) -> Result<String, IngestError> {
    let mut sha = Sha256::new();
    storage(std::io::copy(&mut storage(fs::File::open(path))?, &mut sha))?;
    Ok(format!("{:x}", sha.finalize()))
}

fn run(mut command: Command, cancel: &AtomicBool) -> Result<(), IngestError> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = storage(command.stdout(Stdio::null()).stderr(Stdio::piped()).spawn())?;
    let error = child.stderr.take().ok_or(IngestError::Storage)?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut message = String::new();
        let _ = error.take(8192).read_to_string(&mut message);
        let _ = sender.send(message);
    });
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(IngestError::Cancelled);
        }
        if let Some(status) = storage(child.try_wait())? {
            if status.success() {
                return Ok(());
            }
            let message = receiver
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or_default();
            return Err(IngestError::StorageDetails(
                message
                    .chars()
                    .rev()
                    .take(900)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect(),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn install(root: &Path, model: &str, cancel: &AtomicBool) -> Result<(), IngestError> {
    if !matches!(model, "anime-lama" | "lama") {
        return Err(IngestError::InvalidMedia);
    }
    let mut command = Command::new(runtime(root));
    command
        .args(["-c", WORKER, "--model", model, "--model-dir"])
        .arg(model_directory(root))
        .arg("--download");
    run(command, cancel)
}

pub struct RepairPreview {
    pub directory: tempfile::TempDir,
    pub image: PathBuf,
    pub mask: PathBuf,
    pub parent_sha256: String,
    pub model: String,
    pub regions: Vec<MaskRegion>,
    pub crop: Option<CropRect>,
    pub training: Option<bdm_domain::training::TrainingCrop>,
}

/// Compose a new edit in *native* coordinates without inferring a transform
/// from a thumbnail, normalized rounding, or incomplete historical metadata.
fn source_crop(parent: &StoredMedia, preview: &RepairPreview) -> Option<CropRect> {
    let dims = (parent.post.image_width, parent.post.image_height);
    let frame = match &parent.edit {
        None => crate::ingest::large_png::full(dims),
        Some(edit) if edit.output_sha256 == parent.sha256 && parent.source_digest().is_some() => {
            edit.source_crop?
        }
        Some(_) => return None,
    };
    if (frame.width, frame.height) != parent.dimensions() || !frame.valid(dims) {
        return None;
    }
    // Inpainting preserves spatial coordinates, but never the visual claims.
    let Some(region) = preview.crop else {
        return Some(frame);
    };
    if !region.valid(parent.dimensions()) {
        return None;
    }
    let mut selection = region;
    if let Some(plan) = &preview.training {
        if !plan.native || plan.resized != [region.width, region.height] {
            return None;
        }
        selection.x = region.x.checked_add(plan.offset[0])?;
        selection.y = region.y.checked_add(plan.offset[1])?;
        [selection.width, selection.height] = plan.output;
    }
    selection.x = selection.x.checked_add(frame.x)?;
    selection.y = selection.y.checked_add(frame.y)?;
    selection.valid(dims).then_some(selection)
}

pub fn crop_preview(
    media: &StoredMedia,
    crop: CropRect,
    cancel: &AtomicBool,
) -> Result<RepairPreview, IngestError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(IngestError::StorageDetails("任务已取消。".into()));
    }
    let parent_sha256 = hash(&media.path)?;
    if parent_sha256 != media.sha256 {
        return Err(IngestError::Integrity);
    }
    if !crop.valid(media.dimensions()) {
        return Err(IngestError::InvalidMedia);
    }
    let streamed = if media.current_extension() == "png" {
        crate::ingest::large_png::native_crop(&media.path, media.dimensions(), crop, cancel)?
    } else if media.current_extension() == "webp" {
        crate::ingest::large_webp::native_crop(&media.path, media.dimensions(), crop)?
    } else {
        None
    };
    let selected = if let Some(image) = streamed {
        image
    } else {
        let decoded = crate::ingest::open_bounded(&media.path)?;
        if decoded.dimensions() != media.dimensions() {
            return Err(IngestError::InvalidMedia);
        }
        decoded.crop_imm(crop.x, crop.y, crop.width, crop.height)
    };
    let directory = storage(tempfile::Builder::new().prefix("bdm-crop-").tempdir())?;
    let output = directory.path().join("preview.png");
    storage(selected.save(&output))?;
    if cancel.load(Ordering::Relaxed) {
        return Err(IngestError::StorageDetails("任务已取消。".into()));
    }
    Ok(RepairPreview {
        directory,
        image: output,
        mask: PathBuf::new(),
        parent_sha256,
        model: "local-crop-v1".into(),
        regions: Vec::new(),
        crop: Some(crop),
        training: None,
    })
}

pub fn training_crop_preview(
    media: &StoredMedia,
    crop: CropRect,
    resolution: u32,
    cancel: &AtomicBool,
) -> Result<RepairPreview, IngestError> {
    let plan = bdm_domain::training::plan(crop.width, crop.height, resolution)
        .map_err(|error| IngestError::StorageDetails(error.into()))?;
    planned_crop_preview(media, crop, plan, cancel)
}

pub fn native_crop_preview(
    media: &StoredMedia,
    crop: bdm_domain::editing::CropRect,
    cancel: &AtomicBool,
) -> Result<RepairPreview, IngestError> {
    let plan = bdm_domain::training::automatic_plan(crop.width, crop.height)
        .map_err(|error| IngestError::StorageDetails(error.into()))?;
    planned_crop_preview(media, crop, plan, cancel)
}

fn planned_crop_preview(
    media: &StoredMedia,
    crop: bdm_domain::editing::CropRect,
    plan: bdm_domain::training::TrainingCrop,
    cancel: &AtomicBool,
) -> Result<RepairPreview, IngestError> {
    // For native plans trim only once in source coordinates. Preserve the
    // untrimmed request in the receipt for later verification and recovery.
    if plan.native {
        if !crop.valid(media.dimensions()) {
            return Err(IngestError::InvalidMedia);
        }
        let aligned = CropRect {
            x: crop.x + plan.offset[0],
            y: crop.y + plan.offset[1],
            width: plan.output[0],
            height: plan.output[1],
        };
        let mut preview = crop_preview(media, aligned, cancel)?;
        preview.crop = Some(crop);
        preview.model = "local-training-crop-kohya32-v1".into();
        preview.training = Some(plan);
        return Ok(preview);
    }
    let mut preview = crop_preview(media, crop, cancel)?;
    let image = storage(image::open(&preview.image))?;
    let resized = if image.dimensions() == (plan.resized[0], plan.resized[1]) {
        image
    } else {
        image.resize_exact(
            plan.resized[0],
            plan.resized[1],
            image::imageops::FilterType::Lanczos3,
        )
    };
    let output = resized.crop_imm(
        plan.offset[0],
        plan.offset[1],
        plan.output[0],
        plan.output[1],
    );
    storage(output.save(&preview.image))?;
    if cancel.load(Ordering::Relaxed) {
        return Err(IngestError::Cancelled);
    }
    preview.model = "local-training-crop-kohya32-v1".into();
    preview.training = Some(plan);
    Ok(preview)
}

pub fn preview(
    root: &Path,
    media: &StoredMedia,
    model: &str,
    regions: Vec<MaskRegion>,
    cancel: &AtomicBool,
) -> Result<RepairPreview, IngestError> {
    if !matches!(model, "anime-lama" | "lama") || !model_ready(root, model) {
        return Err(IngestError::StorageDetails(
            "请先安装所选 LaMa 模型。".into(),
        ));
    }
    let parent_sha256 = hash(&media.path)?;
    if parent_sha256 != media.sha256 {
        return Err(IngestError::Integrity);
    }
    let decoded = crate::ingest::open_bounded(&media.path)?;
    let (width, height) = decoded.dimensions();
    let mask_image = mask::rasterize(width, height, &regions, cancel)?;
    if !mask_image.pixels().any(|p| p[0] > 0) {
        return Err(IngestError::InvalidMedia);
    }
    let directory = storage(tempfile::Builder::new().prefix("bdm-inpaint-").tempdir())?;
    let mask = directory.path().join("mask.png");
    let output = directory.path().join("preview.png");
    storage(mask_image.save(&mask))?;
    worker::infer(root, model, &media.path, &mask, &output, cancel)?;
    let result = storage(image::open(&output))?;
    if result.dimensions() != (width, height) {
        return Err(IngestError::Integrity);
    }
    // Match each repair to its clean border and preserve unselected pixels/alpha.
    let mut composed = decoded.to_rgba8();
    let repair = result.to_rgba8();
    if !repair_quality_ok(&composed, &repair, &mask_image) {
        return Err(IngestError::StorageDetails(
            "模型预览出现异常噪声，已阻止替换原图；请缩小选区或切换修复模型后重试。".into(),
        ));
    }
    blend::compose(&mut composed, &repair, &mask_image, cancel)?;
    storage(composed.save(&output))?;
    Ok(RepairPreview {
        directory,
        image: output,
        mask,
        parent_sha256,
        model: if model == "anime-lama" {
            "anime-lama@b592884b2b6589e57df6916db6bcac7a6307fc58:sha256-95d4bf7eb2f13729351ac0a0693c9b9b469b264fc1542ca3fa551b59b464a160:crop128-max1024-v1:interior-tone-feather16-v4".into()
        } else {
            "lama:md5-e3aa4aaa15225a33ec84f9f4bc47e500:crop128-max1024-v1:interior-tone-feather16-v4"
                .into()
        },
        regions,
        crop: None,
        training: None,
    })
}

fn repair_quality_ok(
    original: &image::RgbaImage,
    repaired: &image::RgbaImage,
    mask: &image::GrayImage,
) -> bool {
    let mut original_gradient = 0u64;
    let mut repaired_gradient = 0u64;
    let mut samples = 0u64;
    for y in 1..original.height() {
        for x in 1..original.width() {
            if mask.get_pixel(x, y)[0] == 0 {
                continue;
            }
            let left = mask.get_pixel(x - 1, y)[0] > 0;
            let above = mask.get_pixel(x, y - 1)[0] > 0;
            if !left && !above {
                continue;
            }
            for channel in 0..3 {
                let original_pixel = original.get_pixel(x, y)[channel] as i32;
                let repaired_pixel = repaired.get_pixel(x, y)[channel] as i32;
                if left {
                    original_gradient += (original_pixel
                        - original.get_pixel(x - 1, y)[channel] as i32)
                        .unsigned_abs() as u64;
                    repaired_gradient += (repaired_pixel
                        - repaired.get_pixel(x - 1, y)[channel] as i32)
                        .unsigned_abs() as u64;
                }
                if above {
                    original_gradient += (original_pixel
                        - original.get_pixel(x, y - 1)[channel] as i32)
                        .unsigned_abs() as u64;
                    repaired_gradient += (repaired_pixel
                        - repaired.get_pixel(x, y - 1)[channel] as i32)
                        .unsigned_abs() as u64;
                }
                samples += (if left { 1 } else { 0 }) + (if above { 1 } else { 0 });
            }
        }
    }
    if samples < 32 {
        return true;
    }
    let original_average = original_gradient as f32 / samples as f32;
    let repaired_average = repaired_gradient as f32 / samples as f32;
    repaired_average <= original_average * 3.5 + 35.0
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Journal {
    media: StoredMedia,
    #[serde(default)]
    desktop_review: bool,
    image: PathBuf,
    thumbnail: PathBuf,
    mask: PathBuf,
    source: PathBuf,
    #[serde(default)]
    parent: Option<StoredMedia>,
}

fn stage_in(directory: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile, IngestError> {
    let mut file = storage(tempfile::NamedTempFile::new_in(directory))?;
    storage(file.write_all(bytes))?;
    storage(file.as_file().sync_all())?;
    Ok(file)
}

// Metadata and reports may be updated, but never truncate through an existing
// link. Publish a fresh, fully written file in the destination directory.
fn staged(path: &Path, bytes: &[u8]) -> Result<(), IngestError> {
    persist_atomic(path.parent().ok_or(IngestError::InvalidMedia)?, path, bytes)
}

fn pending_edit() -> IngestError {
    IngestError::StorageDetails(
        "编辑暂存文件或恢复日志已存在，未覆盖。请先重启恢复；若仍提示冲突，请保留原文件并检查媒体目录。".into(),
    )
}

// Keep the legacy journal filenames, but never take ownership of an existing
// entry. Even a dangling link must block publication. A separate preflight
// check is not enough: another process can save between the check and rename.
fn publish_new(path: &Path, bytes: &[u8]) -> Result<(), IngestError> {
    let file = stage_in(path.parent().ok_or(IngestError::InvalidMedia)?, bytes)?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => Err(pending_edit()),
        Err(err) => storage(Err(err.error)),
    }
}

// Until the intent lands, only this call's newly published parts may be
// cleaned up. A changed file is evidence for manual recovery, not our scratch.
#[derive(Default)]
struct RepairStaging<'a>(Vec<(PathBuf, &'a [u8])>);

impl<'a> RepairStaging<'a> {
    fn add(&mut self, target: &Path, bytes: &'a [u8]) -> Result<(), IngestError> {
        publish_new(target, bytes)?;
        self.0.push((target.to_owned(), bytes));
        Ok(())
    }

    fn publish(mut self, intent: &Path, bytes: &[u8]) -> Result<(), IngestError> {
        publish_new(intent, bytes)?;
        self.0.clear(); // The durable journal now owns recovery.
        Ok(())
    }
}

impl Drop for RepairStaging<'_> {
    fn drop(&mut self) {
        use std::io::Read;
        let mut buffer = [0; 8192];
        for (path, bytes) in self.0.iter().rev() {
            if !fs::symlink_metadata(path)
                .is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
            {
                continue;
            }
            let Ok(mut file) = fs::File::open(path) else {
                continue;
            };
            let same = bytes.chunks(buffer.len()).all(|chunk| {
                let part = &mut buffer[..chunk.len()];
                file.read_exact(part).is_ok() && part == chunk
            }) && matches!(file.read(&mut buffer[..1]), Ok(0));
            drop(file);
            if same {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn preserve_source(
    media: &StoredMedia,
    directory: &Path,
) -> Result<bdm_domain::editing::SourceArchive, IngestError> {
    if let Some(archive) = media
        .edit
        .as_ref()
        .and_then(|edit| edit.source_archive.clone())
    {
        if archive.path.parent() != Some(directory) || hash(&archive.path)? != archive.sha256 {
            return Err(IngestError::Integrity);
        }
        return Ok(archive);
    }
    let downloaded = directory.join(format!("downloaded-original.{}", media.post.file_ext));
    let bytes = storage(fs::read(if downloaded.is_file() {
        &downloaded
    } else {
        &media.path
    }))?;
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    let downloaded_original = format!("{:x}", md5::Md5::digest(&bytes)) == media.post.md5;
    if downloaded.is_file() {
        if !downloaded_original {
            return Err(IngestError::Integrity);
        }
        return Ok(bdm_domain::editing::SourceArchive {
            path: downloaded,
            sha256,
            downloaded_original: true,
        });
    }
    let path = directory.join(format!(
        ".original-preserved-{sha256}.{}",
        media.current_extension()
    ));
    if path.is_file() {
        if hash(&path)? != sha256 {
            return Err(IngestError::Integrity);
        }
    } else {
        let mut file = storage(tempfile::NamedTempFile::new_in(directory))?;
        storage(file.write_all(&bytes))?;
        storage(file.as_file().sync_all())?;
        storage(file.persist_noclobber(&path).map_err(|error| error.error))?;
    }
    Ok(bdm_domain::editing::SourceArchive {
        path,
        sha256,
        downloaded_original,
    })
}

fn validate_png_destination(media: &StoredMedia, parent: &StoredMedia) -> Result<(), IngestError> {
    if media.path == parent.path || !media.path.exists() || hash(&media.path)? == media.sha256 {
        return Ok(());
    }
    let receipt = media
        .path
        .parent()
        .ok_or(IngestError::Storage)?
        .join(".png-output.json");
    if receipt.is_file() {
        let owned: serde_json::Value =
            storage(serde_json::from_slice(&storage(fs::read(receipt))?))?;
        if owned["media_id"] == media.id
            && owned["path"] == serde_json::json!(media.path)
            && owned["sha256"].as_str() == Some(hash(&media.path)?.as_str())
        {
            return Ok(());
        }
    }
    Err(IngestError::StorageDetails(
        "同名 PNG 已存在且不属于已确认的编辑结果，已保留文件并停止保存。".into(),
    ))
}

#[derive(Debug, serde::Serialize)]
pub struct CropPngRepair {
    pub media_id: i64,
    pub state: String,
    pub reason: String,
}

pub fn write_crop_png_report(path: &Path, report: &[CropPngRepair]) -> Result<(), IngestError> {
    staged(path, &storage(serde_json::to_vec_pretty(report))?)
}

fn verified_crop_parent(media: &StoredMedia, native: bool) -> Result<StoredMedia, IngestError> {
    let edit = media.edit.as_ref().ok_or(IngestError::InvalidMedia)?;
    let crop = edit.crop.ok_or(IngestError::InvalidMedia)?;
    let directory = media.path.parent().ok_or(IngestError::Storage)?;
    let archive = edit
        .source_archive
        .as_ref()
        .ok_or_else(|| IngestError::StorageDetails("缺少原始输入存档，未自动修改。".into()))?;
    let parent_bytes = storage(fs::read(directory.join(".edit-parent.json")))?;
    let parent: StoredMedia = storage(serde_json::from_slice(&parent_bytes))?;
    let undo = directory.join(".edit-source");
    if !archive.downloaded_original
        || archive.path.parent() != Some(directory)
        || parent.id != media.id
        || parent.post != media.post
        || parent.edit.is_some()
        || (parent.path != media.path
            && (!native || parent.path.with_extension("png") != media.path))
        || parent.sha256 != edit.parent_sha256
        || hash(if undo.is_file() { &undo } else { &archive.path })? != parent.sha256
        || archive.sha256 != parent.sha256
        || hash(&archive.path)? != parent.sha256
        || format!("{:x}", md5::Md5::digest(storage(fs::read(&archive.path))?)) != media.post.md5
        || hash(&media.path)? != media.sha256
        || !crop.valid(parent.dimensions())
    {
        return Err(IngestError::Integrity);
    }
    let expected = if let Some(plan) = &edit.training {
        let verified = bdm_domain::training::verify(crop.width, crop.height, plan)
            .map_err(|_| IngestError::Integrity)?;
        if &verified != plan {
            return Err(IngestError::Integrity);
        }
        (plan.output[0], plan.output[1])
    } else {
        (crop.width, crop.height)
    };
    let target = media.path.with_extension("png");
    if expected != media.dimensions() || (target.exists() && (!native || target != media.path)) {
        return Err(IngestError::Integrity);
    }
    Ok(parent)
}

impl SqliteCatalog {
    /// Offline, explicitly invoked remediation. Rebuild only a provable direct
    /// crop of the downloaded original, preserving its selection and dimensions.
    pub fn repair_jpeg_crops_as_png(
        &mut self,
        backup: &Path,
        apply: bool,
    ) -> Result<Vec<CropPngRepair>, IngestError> {
        self.rebuild_crop_png(backup, apply, None)
    }

    pub fn rebuild_native_crops_from_originals(
        &mut self,
        backup: &Path,
        apply: bool,
        originals: &Path,
    ) -> Result<Vec<CropPngRepair>, IngestError> {
        self.rebuild_crop_png(backup, apply, Some(originals))
    }

    fn rebuild_crop_png(
        &mut self,
        backup: &Path,
        apply: bool,
        originals: Option<&Path>,
    ) -> Result<Vec<CropPngRepair>, IngestError> {
        storage(fs::create_dir_all(backup))?;
        if apply && !backup.join("catalog-before.sqlite3").exists() {
            storage(self.connection.backup(
                rusqlite::DatabaseName::Main,
                backup.join("catalog-before.sqlite3"),
                None,
            ))?;
        }
        let mut report = Vec::new();
        for media in self.list_media()? {
            if !(if originals.is_some() {
                matches!(media.post.file_ext.as_str(), "jpg" | "jpeg")
            } else {
                matches!(media.current_extension(), "jpg" | "jpeg")
            }) || !media
                .edit
                .as_ref()
                .is_some_and(|edit| edit.operation == "crop")
            {
                continue;
            }
            let result = (|| -> Result<(), IngestError> {
                let mut source = verified_crop_parent(&media, originals.is_some())?;
                let verified_input = if let Some(originals) = originals {
                    let path = originals.join(format!("media_{}/original.jpg", media.id));
                    let bytes = storage(fs::read(&path))?;
                    if format!("{:x}", md5::Md5::digest(&bytes)) != media.post.md5
                        || hash(&path)? != source.sha256
                    {
                        return Err(IngestError::Integrity);
                    }
                    Some(path)
                } else {
                    None
                };
                if !apply {
                    return Ok(());
                }
                let edit = media.edit.as_ref().ok_or(IngestError::InvalidMedia)?;
                source.path = verified_input.clone().unwrap_or(
                    edit.source_archive
                        .as_ref()
                        .ok_or(IngestError::Integrity)?
                        .path
                        .clone(),
                );
                let crop = edit.crop.ok_or(IngestError::Integrity)?;
                let cancel = AtomicBool::new(false);
                let mut preview = if verified_input.is_some() {
                    native_crop_preview(&source, crop, &cancel)?
                } else if let Some(plan) = &edit.training {
                    if plan.native {
                        native_crop_preview(&source, crop, &cancel)?
                    } else {
                        training_crop_preview(&source, crop, plan.resolution, &cancel)?
                    }
                } else {
                    crop_preview(&source, crop, &cancel)?
                };
                preview.model = if verified_input.is_some() {
                    "local-native-crop-png-rebuilt-v3"
                } else {
                    "local-crop-png-rebuilt-v2"
                }
                .into();
                let saved = backup.join(format!("media_{}", media.id));
                storage(fs::create_dir_all(&saved))?;
                let previous = saved.join(format!("before.{}", media.current_extension()));
                if previous.exists() {
                    if hash(&previous)? != media.sha256 {
                        return Err(IngestError::Integrity);
                    }
                } else {
                    storage(fs::copy(&media.path, &previous))?;
                }
                staged(
                    &saved.join("metadata-before.json"),
                    &storage(serde_json::to_vec(&media))?,
                )?;
                let directory = media.path.parent().ok_or(IngestError::Storage)?;
                storage(fs::copy(
                    directory.join(".edit-parent.json"),
                    saved.join("parent-before.json"),
                ))?;
                let restored = self.restore_last_edit(media.id)?;
                if restored.sha256 != preview.parent_sha256 {
                    return Err(IngestError::Integrity);
                }
                let rebuilt = self.commit_repair(media.id, &preview)?;
                if rebuilt.dimensions() != storage(image::image_dimensions(&preview.image))?
                    || storage(image::open(&rebuilt.path))?.to_rgba8()
                        != storage(image::open(&preview.image))?.to_rgba8()
                {
                    return Err(IngestError::Integrity);
                }
                Ok(())
            })();
            report.push(CropPngRepair {
                media_id: media.id,
                state: if result.is_ok() {
                    if apply {
                        "rebuilt"
                    } else {
                        "ready"
                    }
                } else {
                    "unchanged"
                }
                .into(),
                reason: result
                    .err()
                    .map_or_else(String::new, |error| error.to_string()),
            });
        }
        Ok(report)
    }

    /// Read-only source preview. Bind to the record shown by the caller,
    /// not merely an ID that may have been reused in a different catalog.
    pub fn preview_source_original(
        &self,
        shown: &StoredMedia,
        provider: &dyn MediaProvider,
        cancel: &AtomicBool,
    ) -> Result<image::RgbaImage, IngestError> {
        check_source_original_preview(shown)?;
        let expected = original_download_digest(shown)?;
        let current_source = || -> Result<StoredMedia, IngestError> {
            crate::agent::recycle::require_active(&self.connection, shown.id)?;
            let media = self
                .media_by_id(shown.id)?
                .ok_or(IngestError::InvalidMedia)?;
            if media.post != shown.post
                || original_download_digest(&media).ok() != Some(expected)
                || media.sha256 != shown.sha256
                || media.path != shown.path
                || media.edit != shown.edit
            {
                return Err(IngestError::StorageDetails(
                    "来源原图身份已变化，请重新打开图片后再尝试。".into(),
                ));
            }
            Ok(media)
        };
        let current = current_source()?;
        let (_, _, decoded) = fetch_verified_original(&current, provider, cancel, None)?;
        let preview = if decoded.width().max(decoded.height()) > 1280 {
            decoded.thumbnail(1280, 1280)
        } else {
            decoded
        };
        if cancel.load(Ordering::Relaxed) {
            return Err(IngestError::Cancelled);
        }
        // A different process may have saved a new working version while
        // the provider was streaming, before the desktop observer refreshed.
        current_source()?;
        Ok(preview.into_rgba8())
    }

    pub fn redownload_original(
        &mut self,
        id: i64,
        provider: &dyn MediaProvider,
        cancel: &AtomicBool,
    ) -> Result<StoredMedia, IngestError> {
        self.redownload_original_checked(id, None, provider, cancel)
    }

    /// Restore only the working version the person actually confirmed.
    pub fn redownload_original_if_current(
        &mut self,
        id: i64,
        expected_working_sha256: &str,
        provider: &dyn MediaProvider,
        cancel: &AtomicBool,
    ) -> Result<StoredMedia, IngestError> {
        self.redownload_original_checked(id, Some(expected_working_sha256), provider, cancel)
    }

    fn redownload_original_checked(
        &mut self,
        id: i64,
        expected_working_sha256: Option<&str>,
        provider: &dyn MediaProvider,
        cancel: &AtomicBool,
    ) -> Result<StoredMedia, IngestError> {
        let media = {
            let lock = self.media_lock.clone();
            let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
            crate::agent::recycle::require_active(&self.connection, id)?;
            self.recover_overwrites_locked()?;
            let media = self.media_by_id(id)?.ok_or(IngestError::InvalidMedia)?;
            if media.training_master.is_some() {
                return Err(IngestError::Feedback {
                    code: "master_no_overwrite",
                    message: "训练母版不能被重下载覆盖；远程原图仅可单独核验查看。",
                    next: None,
                });
            }
            if expected_working_sha256.is_some_and(|digest| digest != media.sha256) {
                return Err(IngestError::StorageDetails(
                    "图片在打开确认框后已变化。请重新查看后再决定是否替换。".into(),
                ));
            }
            verify_restore_input(&media)?;
            media
        };
        let directory = media.path.parent().ok_or(IngestError::Storage)?;
        let (bytes, source_sha256, decoded) =
            fetch_verified_original(&media, provider, cancel, Some(directory))?;
        let (stored_image, stored_bytes) =
            if media.flatten_transparency && crate::ingest::has_transparency(&decoded) {
                let flattened = crate::ingest::flatten_on_white(&decoded);
                let format = match media.post.file_ext.as_str() {
                    "png" => ImageFormat::Png,
                    "webp" => ImageFormat::WebP,
                    _ => ImageFormat::Jpeg,
                };
                let mut encoded = std::io::Cursor::new(Vec::new());
                flattened
                    .write_to(&mut encoded, format)
                    .map_err(|_| IngestError::InvalidMedia)?;
                (flattened, std::borrow::Cow::Owned(encoded.into_inner()))
            } else {
                (decoded, std::borrow::Cow::Borrowed(bytes.as_slice()))
            };
        let mut thumb = std::io::Cursor::new(Vec::new());
        storage(
            stored_image
                .thumbnail(384, 384)
                .write_to(&mut thumb, ImageFormat::Png),
        )?;
        // Archive the verified bytes, never reopen the staging path after verification.
        let expected = format!("{:x}", Sha256::digest(&stored_bytes));
        let archived = (expected != source_sha256).then_some(bytes.as_slice());
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        crate::agent::recycle::require_active(&self.connection, id)?;
        self.recover_overwrites_locked()?;
        let current = self.media_by_id(id)?.ok_or(IngestError::InvalidMedia)?;
        if current.sha256 != media.sha256
            || current.source_sha256 != media.source_sha256
            || current.edit != media.edit
            || current.path != media.path
            || current.post != media.post
            || current.flatten_transparency != media.flatten_transparency
        {
            return Err(IngestError::StorageDetails(
                "图片在下载期间发生变化，请重新执行下载。".into(),
            ));
        }
        verify_restore_input(&current)?;
        let restored_path = current.path.with_extension(&current.post.file_ext);
        verify_restore_target(&current, &restored_path, &expected)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(IngestError::Cancelled);
        }

        // Keep review and collection changes made during the transfer.
        let mut updated = current.clone();
        updated.path = restored_path;
        updated.edit = None;
        updated.sha256 = expected;
        updated.source_sha256 = source_sha256;
        let tx = storage(rusqlite::Transaction::new_unchecked(
            &self.connection,
            rusqlite::TransactionBehavior::Immediate,
        ))?;
        crate::agent::recycle::require_active(&tx, id)?;
        if self.media_by_id(id)?.as_ref() != Some(&current) {
            return Err(IngestError::StorageDetails(
                "图片在确认恢复前发生变化，请重新检查。".into(),
            ));
        }
        storage(tx.execute(
            "UPDATE media SET metadata=?2 WHERE id=?1",
            params![updated.id, storage(serde_json::to_string(&updated))?],
        ))?;
        for table in ["visual_features", "visual_buckets", "media_quality"] {
            storage(tx.execute(
                &format!("DELETE FROM {table} WHERE media_id=?1"),
                [updated.id],
            ))?;
        }
        storage(tx.execute(
            "DELETE FROM duplicate_candidates WHERE first_id=?1 OR second_id=?1",
            [updated.id],
        ))?;
        storage(tx.execute(
            "UPDATE analysis_jobs SET state='pending',reason='original redownloaded' WHERE media_id=?1",
            [updated.id],
        ))?;
        storage(tx.execute(
            "INSERT INTO audit_log(action,metadata) VALUES('original_redownload',?1)",
            [format!(
                "media_id={};retention=original-and-current",
                updated.id
            )],
        ))?;
        overwrite::enqueue_restore(
            &tx,
            &current,
            &stored_bytes,
            thumb.get_ref(),
            true,
            archived,
        )?;
        storage(tx.commit())?;
        self.finish_committed_overwrite(id)?;
        Ok(updated)
    }

    pub fn commit_repair(
        &mut self,
        id: i64,
        preview: &RepairPreview,
    ) -> Result<StoredMedia, IngestError> {
        self.commit_repair_cancellable(id, preview, &AtomicBool::new(false))
    }

    pub fn commit_repair_cancellable(
        &mut self,
        id: i64,
        preview: &RepairPreview,
        cancel: &AtomicBool,
    ) -> Result<StoredMedia, IngestError> {
        self.commit_repair_checked(id, preview, cancel, None, false)
    }

    /// An explicit save in the review editor keeps that person's verdict.
    /// Batch rebuilds, external edits and Agent crops never inherit it.
    pub fn commit_review_edit(
        &mut self,
        id: i64,
        preview: &RepairPreview,
        cancel: &AtomicBool,
    ) -> Result<StoredMedia, IngestError> {
        self.commit_repair_checked(id, preview, cancel, None, true)
    }

    pub(crate) fn commit_repair_checked(
        &mut self,
        id: i64,
        preview: &RepairPreview,
        cancel: &AtomicBool,
        agent_fence: Option<&str>,
        desktop_review: bool,
    ) -> Result<StoredMedia, IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        crate::agent::recycle::require_active(&self.connection, id)?;
        self.recover_overwrites_locked()?;
        if cancel.load(Ordering::Relaxed) {
            return Err(IngestError::StorageDetails("任务已取消。".into()));
        }
        let mut media = self.media_by_id(id)?.ok_or(IngestError::InvalidMedia)?;
        self.check_pixel_fence(&media, agent_fence)?;
        if agent_fence.is_some() && preview.crop.is_some() {
            self.require_agent_crop(&media)?;
        }
        let parent = media.clone();
        if media.sha256 != preview.parent_sha256 || hash(&media.path)? != preview.parent_sha256 {
            return Err(IngestError::Integrity);
        }
        let directory = media.path.parent().ok_or(IngestError::Storage)?.to_owned();
        let intent = directory.join(".repair-journal.json");
        match fs::symlink_metadata(&intent) {
            Ok(_) => return Err(pending_edit()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return storage(Err(err)),
        }
        verify_preserved_originals(&media)?;
        let image = storage(image::open(&preview.image))?;
        if let Some(crop) = preview.crop {
            let expected = if let Some(plan) = &preview.training {
                let verified = bdm_domain::training::verify(crop.width, crop.height, plan)
                    .map_err(|_| IngestError::Integrity)?;
                if plan != &verified {
                    return Err(IngestError::Integrity);
                }
                (plan.output[0], plan.output[1])
            } else {
                (crop.width, crop.height)
            };
            if !crop.valid(media.dimensions()) || image.dimensions() != expected {
                return Err(IngestError::Integrity);
            }
        } else {
            if image.dimensions() != media.dimensions() {
                return Err(IngestError::Integrity);
            }
            let selected = storage(image::open(&preview.mask))?.to_luma8();
            if selected.dimensions() != image.dimensions() || !selected.pixels().any(|p| p[0] > 0) {
                return Err(IngestError::Integrity);
            }
        }
        let mut bytes = std::io::Cursor::new(Vec::new());
        storage(image.write_to(&mut bytes, ImageFormat::Png))?;
        let bytes = bytes.into_inner();
        storage(image::load_from_memory(&bytes))?;
        let pending = directory.join(".repair-output");
        let thumbnail = directory.join(".repair-thumbnail");
        // Keep only the immutable full download and current PNG. Durable intent
        // can recover a save without retaining another copy of its input.
        let source = PathBuf::new();
        let mask = if preview.crop.is_some() {
            PathBuf::new()
        } else {
            directory.join(".repair-mask")
        };
        let mut thumb_bytes = std::io::Cursor::new(Vec::new());
        storage(
            image
                .thumbnail(320, 320)
                .write_to(&mut thumb_bytes, ImageFormat::Png),
        )?;
        let mask_bytes = preview
            .crop
            .is_none()
            .then(|| storage(fs::read(&preview.mask)))
            .transpose()?;
        let mut staging = RepairStaging::default();
        staging.add(&pending, &bytes)?;
        staging.add(&thumbnail, thumb_bytes.get_ref())?;
        if let Some(ref data) = mask_bytes {
            staging.add(&mask, data)?;
        }
        let source_sha256 = media
            .edit
            .as_ref()
            .map_or_else(|| media.sha256.clone(), |e| e.source_sha256.clone());
        let source_archive = preserve_source(&media, &directory)?;
        media.path = media.path.with_extension("png");
        media.sha256 = format!("{:x}", Sha256::digest(&bytes));
        let training = preview.training.clone().or_else(|| {
            if preview.crop.is_none() {
                media.edit.as_ref().and_then(|edit| edit.training.clone())
            } else {
                None
            }
        });
        media.edit = Some(EditRecord {
            manual_crop: if preview.crop.is_some() {
                Some(agent_fence.is_none())
            } else {
                parent.edit.as_ref().map(EditRecord::protect_framing)
            },
            operation: if preview.crop.is_some() {
                "crop"
            } else {
                "inpainting"
            }
            .into(),
            model: preview.model.clone(),
            source_sha256,
            parent_sha256: preview.parent_sha256.clone(),
            output_sha256: media.sha256.clone(),
            mask: if preview.crop.is_some() {
                PathBuf::new()
            } else {
                directory.join("inpainting-mask.png")
            },
            regions: preview.regions.clone(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            dimensions: Some([image.width(), image.height()]),
            crop: preview.crop,
            source_crop: if source_archive.downloaded_original {
                source_crop(&parent, preview)
            } else {
                None
            },
            training,
            source_archive: Some(source_archive),
        });
        validate_png_destination(&media, &parent)?;
        let journal = Journal {
            media,
            desktop_review,
            image: pending,
            thumbnail,
            mask,
            source,
            parent: Some(parent),
        };
        // Cancellation is safe before durable intent. Once published, finish the journaled edit.
        if cancel.load(Ordering::Relaxed) {
            return Err(IngestError::StorageDetails("任务已取消。".into()));
        }
        // Persist intent before changing the current file; restart completes a confirmed edit.
        self.audit(
            if preview.crop.is_some() {
                "crop_commit_pending"
            } else {
                "inpainting_commit_pending"
            },
            &storage(serde_json::to_string(&journal))?,
        )?;
        staging.publish(&intent, &storage(serde_json::to_vec(&journal))?)?;
        self.finish_repair(&journal)?;
        Ok(journal.media)
    }

    fn finish_repair(&mut self, journal: &Journal) -> Result<(), IngestError> {
        let media = &journal.media;
        let directory = media.path.parent().ok_or(IngestError::Storage)?;
        let record = media.edit.as_ref().ok_or(IngestError::InvalidMedia)?;
        let input = journal.parent.as_ref().map_or(media, |parent| parent);
        if input.id != media.id
            || input.path.parent() != Some(directory)
            || (input.path != media.path && input.path.with_extension("png") != media.path)
        {
            return Err(IngestError::InvalidMedia);
        }
        if journal.image != directory.join(".repair-output")
            || journal.thumbnail != directory.join(".repair-thumbnail")
            || if record.operation == "crop" {
                !journal.mask.as_os_str().is_empty()
                    || !record.mask.as_os_str().is_empty()
                    || record.crop.is_none()
                    || record.dimensions.is_none()
            } else {
                record.operation != "inpainting"
                    || journal.mask != directory.join(".repair-mask")
                    || record.mask != directory.join("inpainting-mask.png")
            }
        {
            return Err(IngestError::InvalidMedia);
        }
        if journal.image.is_file() {
            if hash(&journal.image)? != media.sha256
                || (hash(&input.path)? != record.parent_sha256
                    && (input.path != media.path || hash(&input.path)? != media.sha256))
            {
                return Err(IngestError::Integrity);
            }
            validate_png_destination(media, input)?;
            let output = storage(image::load_from_memory(&storage(fs::read(&journal.image))?))?;
            if output.dimensions() != media.dimensions() {
                return Err(IngestError::Integrity);
            }
        } else if hash(&media.path)? != media.sha256 {
            return Err(IngestError::Integrity);
        }
        let mut promotions = vec![
            (&journal.image, &media.path),
            (&journal.thumbnail, &media.thumbnail),
        ];
        let source_target = directory.join(".edit-source");
        // Older journals may still contain a staged undo image.
        if !journal.source.as_os_str().is_empty() {
            promotions.push((&journal.source, &source_target));
        }
        if record.operation == "inpainting" {
            promotions.push((&journal.mask, &record.mask));
        }
        for (source, target) in promotions {
            if source.parent() != Some(directory) || target.parent() != Some(directory) {
                return Err(IngestError::InvalidMedia);
            }
            if source.is_file() {
                storage(
                    tempfile::NamedTempFile::new_in(directory).and_then(|mut file| {
                        file.write_all(&fs::read(source)?)?;
                        file.as_file().sync_all()?;
                        file.persist(target).map_err(|e| e.error)?;
                        Ok(())
                    }),
                )?;
                if source != target {
                    storage(fs::remove_file(source))?;
                }
            }
        }
        if hash(&media.path)? != media.sha256 {
            return Err(IngestError::Integrity);
        }
        if media.current_extension() == "png" {
            staged(
                &directory.join(".png-output.json"),
                &storage(serde_json::to_vec(
                    &serde_json::json!({"media_id":media.id,"path":media.path,"sha256":media.sha256}),
                ))?,
            )?;
        }
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        storage(tx.execute(
            "UPDATE media SET metadata=?2 WHERE id=?1",
            params![media.id, storage(serde_json::to_string(media))?],
        ))?;
        if journal.desktop_review && input.sha256 != media.sha256 {
            Self::carry_desktop_verdict(&tx, media.id, &input.sha256, &media.sha256)?;
        }
        for table in ["visual_features", "visual_buckets", "media_quality"] {
            storage(tx.execute(
                &format!("DELETE FROM {table} WHERE media_id=?1"),
                [media.id],
            ))?;
        }
        storage(tx.execute(
            "DELETE FROM duplicate_candidates WHERE first_id=?1 OR second_id=?1",
            [media.id],
        ))?;
        storage(tx.execute(
            "UPDATE analysis_jobs SET state='pending',reason='image edited' WHERE media_id=?1",
            [media.id],
        ))?;
        storage(tx.execute(
            "INSERT INTO audit_log(action,metadata) VALUES(?1,?2)",
            params![
                if record.operation == "crop" {
                    "crop_commit"
                } else {
                    "inpainting_commit"
                },
                storage(serde_json::to_string(&media.edit))?
            ],
        ))?;
        storage(tx.commit())?;
        if let Some(parent) = &journal.parent {
            staged(
                &directory.join(".edit-parent.json"),
                &storage(serde_json::to_vec(parent))?,
            )?;
        }
        let old_mask = directory.join("inpainting-mask.png");
        if record.operation == "crop" && old_mask.is_file() {
            storage(fs::remove_file(old_mask))?;
        }
        let intent = directory.join(".repair-journal.json");
        if intent.is_file() {
            storage(fs::remove_file(intent))?;
        }
        // A JPEG/WebP input has a separate filename from the new PNG. Once its
        // immutable archive and the committed output are verified, remove that
        // byte-identical extra working copy.
        if let Some(archive) = &record.source_archive {
            if input.path != media.path
                && input.path != archive.path
                && input.path.is_file()
                && hash(&archive.path)? == archive.sha256
                && hash(&input.path)? == archive.sha256
            {
                storage(fs::remove_file(&input.path))?;
            }
            if archive.downloaded_original && hash(&archive.path)? == archive.sha256 {
                let obsolete_undo = directory.join(".edit-source");
                if present(&obsolete_undo, false)? {
                    let digest = hash(&obsolete_undo)?;
                    if digest == record.parent_sha256
                        || input
                            .edit
                            .as_ref()
                            .is_some_and(|edit| edit.parent_sha256 == digest)
                    {
                        storage(fs::remove_file(obsolete_undo))?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn restore_last_edit(&mut self, id: i64) -> Result<StoredMedia, IngestError> {
        self.restore_edit(id, false, None)
    }

    /// Two-image retention: restore the immutable download, not an accumulated
    /// history of earlier crops or inpainting results.
    pub fn restore_downloaded_original(&mut self, id: i64) -> Result<StoredMedia, IngestError> {
        self.restore_edit(id, true, None)
    }

    pub(crate) fn restore_edit(
        &mut self,
        id: i64,
        original: bool,
        agent_fence: Option<&str>,
    ) -> Result<StoredMedia, IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        crate::agent::recycle::require_active(&self.connection, id)?;
        self.recover_overwrites_locked()?;
        let mut media = self.media_by_id(id)?.ok_or(IngestError::InvalidMedia)?;
        self.check_pixel_fence(&media, agent_fence)?;
        verify_restore_input(&media)?;
        let edit = media.edit.clone().ok_or(IngestError::InvalidMedia)?;
        let directory = media.path.parent().ok_or(IngestError::Storage)?.to_owned();
        let archive = edit.source_archive.as_ref().ok_or(IngestError::Integrity)?;
        if archive.path.parent() != Some(directory.as_path())
            || !present(&archive.path, false)?
            || hash(&archive.path)? != archive.sha256
        {
            return Err(IngestError::Integrity);
        }
        let undo = directory.join(".edit-source");
        let source = if !original && undo.is_file() {
            undo.clone()
        } else {
            archive.path.clone()
        };
        let expected_sha = if original {
            archive.sha256.clone()
        } else {
            edit.parent_sha256.clone()
        };
        if !present(&source, false)? || hash(&source)? != expected_sha {
            return Err(IngestError::StorageDetails(
                "历史编辑副本不再保留，请使用恢复完整原图。".into(),
            ));
        }
        let bytes = storage(fs::read(&source))?;
        if format!("{:x}", Sha256::digest(&bytes)) != expected_sha
            || (original
                && (!archive.downloaded_original
                    || format!("{:x}", md5::Md5::digest(&bytes)) != media.post.md5))
        {
            return Err(IngestError::Integrity);
        }
        // On large downloads only the thumbnail may be reduced. The archive
        // hash and original bytes, not a preview, govern the restored file.
        let dims = (media.post.image_width, media.post.image_height);
        let reduced = if archive.downloaded_original && source == archive.path {
            match media.post.file_ext.as_str() {
                "png" => crate::ingest::large_png::import_preview(&bytes, dims, 1, false)?,
                "jpg" | "jpeg" => crate::ingest::large_jpeg::import_preview(&bytes, dims, 1)?,
                "webp" => crate::ingest::large_webp::import_preview(&bytes, dims, 1)?,
                _ => None,
            }
        } else {
            None
        };
        let (restored_dims, thumbnail) = if let Some(preview) = reduced {
            (dims, preview.thumbnail(320, 320))
        } else {
            let decoded = storage(image::load_from_memory(&bytes))?;
            (decoded.dimensions(), decoded.thumbnail(320, 320))
        };
        let parent_path = directory.join(".edit-parent.json");
        let parent = if original {
            if restored_dims != (media.post.image_width, media.post.image_height) {
                return Err(IngestError::Integrity);
            }
            let mut parent = media.clone();
            parent.edit = None;
            parent.path = media.path.with_extension(&media.post.file_ext);
            parent.sha256 = expected_sha.clone();
            Some(parent)
        } else if parent_path.is_file() {
            let parent: StoredMedia =
                storage(serde_json::from_slice(&storage(fs::read(&parent_path))?))?;
            if parent.id != media.id
                || parent.sha256 != edit.parent_sha256
                || parent.dimensions() != restored_dims
            {
                return Err(IngestError::Integrity);
            }
            Some(parent)
        } else {
            if restored_dims != (media.post.image_width, media.post.image_height) {
                return Err(IngestError::Integrity);
            }
            None
        };
        let mut thumb = std::io::Cursor::new(Vec::new());
        storage(thumbnail.write_to(&mut thumb, ImageFormat::Png))?;
        let restored_path = parent
            .as_ref()
            .map_or_else(|| media.path.clone(), |parent| parent.path.clone());
        verify_restore_target(&media, &restored_path, &expected_sha)?;
        let previous = media.clone();
        media.sha256 = expected_sha;
        media.path = restored_path;
        media.edit = parent.and_then(|parent| parent.edit);
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        storage(tx.execute(
            "UPDATE media SET metadata=?2 WHERE id=?1",
            params![media.id, storage(serde_json::to_string(&media))?],
        ))?;
        for table in ["visual_features", "visual_buckets", "media_quality"] {
            storage(tx.execute(
                &format!("DELETE FROM {table} WHERE media_id=?1"),
                [media.id],
            ))?;
        }
        storage(tx.execute(
            "UPDATE analysis_jobs SET state='pending',reason='edit restored' WHERE media_id=?1",
            [media.id],
        ))?;
        storage(tx.execute(
            "INSERT INTO audit_log(action,metadata) VALUES('edit_restore',?1)",
            [format!("media_id={}", media.id)],
        ))?;
        overwrite::enqueue_restore(&tx, &previous, &bytes, thumb.get_ref(), original, None)?;
        storage(tx.commit())?;
        self.finish_committed_overwrite(id)?;
        Ok(media)
    }

    pub fn recover_repairs(&mut self) -> Result<(), IngestError> {
        self.recover_repairs_with_index(false)
    }

    /// The first V3 open retains the legacy full sweep. Later opens can use
    /// the durable audit of pre-publish intents written by both V2 and V3.
    pub fn recover_desktop_repairs(&mut self) -> Result<(), IngestError> {
        self.recover_repairs_with_index(true)
    }

    fn recover_repairs_with_index(&mut self, indexed: bool) -> Result<(), IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        self.recover_overwrites_locked()?;
        let bookmark = if indexed {
            storage(self.connection.execute_batch(
                "CREATE TABLE IF NOT EXISTS desktop_repair_cursor (
                     id INTEGER PRIMARY KEY CHECK(id=1), audit_id INTEGER NOT NULL CHECK(audit_id>=0));
                 CREATE INDEX IF NOT EXISTS desktop_repair_intents ON audit_log(id)
                   WHERE action IN ('crop_commit_pending','inpainting_commit_pending');",
            ))?;
            storage(
                self.connection
                    .query_row(
                        "SELECT audit_id FROM desktop_repair_cursor WHERE id=1",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional(),
            )?
        } else {
            None
        };
        // Hold the same cross-process media lock as publication. An intent
        // can never be recorded between the upper bound and bookmark commit.
        let through = if indexed {
            storage(self.connection.query_row(
                "SELECT COALESCE(max(id),0) FROM audit_log",
                [],
                |r| r.get::<_, i64>(0),
            ))?
        } else {
            0
        };
        let bookmark = bookmark.filter(|after| *after <= through);
        if bookmark.is_none() {
            let mut after = 0_i64;
            loop {
                let rows: Vec<(i64, String)> = {
                    let mut query = storage(self.connection.prepare_cached(
                        "SELECT id,metadata FROM media WHERE id>?1 ORDER BY id LIMIT 128",
                    ))?;
                    storage(
                        query
                            .query_map([after], |r| Ok((r.get(0)?, r.get(1)?)))
                            .and_then(|rows| rows.collect()),
                    )?
                };
                if rows.is_empty() {
                    break;
                }
                for (id, row) in rows {
                    after = id;
                    let media: StoredMedia = storage(serde_json::from_str(&row))?;
                    self.recover_one_repair(&media, false)?;
                }
            }
        }
        if indexed {
            // A missing journal only proves publication finished if its parent
            // was reachable. Check audited intents even after the legacy sweep:
            // a removable library may be offline at the very first V3 open.
            // Keep the earliest unresolved intent in the next replay window.
            let mut after = bookmark.unwrap_or(0);
            let mut checkpoint = through;
            loop {
                let rows: Vec<(i64, i64)> = {
                    let mut query = storage(self.connection.prepare_cached(
                        "SELECT id,json_extract(metadata,'$.media.id') FROM audit_log
                         WHERE action IN ('crop_commit_pending','inpainting_commit_pending')
                           AND id>?1 AND id<=?2 ORDER BY id LIMIT 128",
                    ))?;
                    storage(
                        query
                            .query_map(params![after, through], |r| Ok((r.get(0)?, r.get(1)?)))
                            .and_then(|rows| rows.collect()),
                    )?
                };
                if rows.is_empty() {
                    break;
                }
                for (audit_id, id) in rows {
                    after = audit_id;
                    if let Some(media) = self.media_by_id(id)? {
                        if !self.recover_one_repair(&media, true)? {
                            checkpoint = checkpoint.min(audit_id - 1);
                        }
                    }
                }
            }
            storage(self.connection.execute(
                "INSERT INTO desktop_repair_cursor VALUES(1,?1)
                 ON CONFLICT(id) DO UPDATE SET audit_id=excluded.audit_id
                 WHERE audit_id IS NOT excluded.audit_id",
                [checkpoint],
            ))?;
        }
        Ok(())
    }

    fn recover_one_repair(
        &mut self,
        media: &StoredMedia,
        audited: bool,
    ) -> Result<bool, IngestError> {
        let parent = media.path.parent().ok_or(IngestError::Storage)?;
        let intent = parent.join(".repair-journal.json");
        match fs::symlink_metadata(&intent) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Err(IngestError::Integrity),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(!audited || storage(parent.try_exists())?);
            }
            Err(error) => return storage(Err(error)),
        }
        // Legacy catalogs may contain both intents. Do not publish an edit
        // into a held folder, and do not advance the desktop cursor past it.
        if storage(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=?1)",
            [media.id],
            |row| row.get::<_, bool>(0),
        ))? {
            return Ok(false);
        }
        let journal: Journal = storage(serde_json::from_slice(&storage(fs::read(&intent))?))?;
        if journal.media.id != media.id
            || (journal.media.path != media.path
                && journal.parent.as_ref().map(|parent| &parent.path) != Some(&media.path))
        {
            return Err(IngestError::Integrity);
        }
        self.finish_repair(&journal)?;
        Ok(true)
    }

    pub fn commit_current_edit_overwrite(
        &mut self,
        id: i64,
        expected_sha256: &str,
    ) -> Result<StoredMedia, IngestError> {
        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        crate::agent::recycle::require_active(&self.connection, id)?;
        self.recover_overwrites_locked()?;
        let mut media = self.media_by_id(id)?.ok_or(IngestError::InvalidMedia)?;
        let directory = media.path.parent().ok_or(IngestError::Storage)?.to_owned();
        if directory.join(".repair-journal.json").exists() {
            return Err(IngestError::StorageDetails(
                "存在未完成的修复日志，请先恢复或重启后再试。".into(),
            ));
        }
        if media.sha256 != expected_sha256
            || !present(&media.path, false)?
            || hash(&media.path)? != expected_sha256
        {
            return Err(IngestError::Integrity);
        }
        verify_preserved_originals(&media)?;
        let downloaded = directory.join(format!("downloaded-original.{}", media.post.file_ext));
        if media.edit.is_none() && !downloaded.is_file() {
            return Err(IngestError::InvalidMedia);
        }
        let image = crate::ingest::open_bounded(&media.path)?;
        let mut thumb_bytes = std::io::Cursor::new(Vec::new());
        storage(
            image
                .thumbnail(320, 320)
                .write_to(&mut thumb_bytes, ImageFormat::Png),
        )?;
        let previous = media.clone();
        media.source_sha256 = media.sha256.clone();
        if let Some(edit) = &mut media.edit {
            edit.source_archive = None;
            edit.source_crop = None;
        }
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        storage(tx.execute(
            "UPDATE media SET metadata=?2 WHERE id=?1",
            params![media.id, storage(serde_json::to_string(&media))?],
        ))?;
        storage(tx.execute(
            "INSERT INTO audit_log(action,metadata) VALUES('media_overwrite',?1)",
            [format!("media_id={};mode=commit_current_edit", media.id)],
        ))?;
        overwrite::enqueue(&tx, &previous, None, thumb_bytes.get_ref())?;
        storage(tx.commit())?;
        self.finish_committed_overwrite(id)?;
        Ok(media)
    }

    pub fn overwrite_media_from_file(
        &mut self,
        id: i64,
        expected_sha256: &str,
        source_path: &Path,
        minimum_short_side: u32,
        flatten_transparency: bool,
    ) -> Result<StoredMedia, IngestError> {
        self.overwrite_media_from_file_checked(
            id,
            expected_sha256,
            source_path,
            minimum_short_side,
            flatten_transparency,
            None,
        )
    }

    pub(crate) fn overwrite_media_from_file_checked(
        &mut self,
        id: i64,
        expected_sha256: &str,
        source_path: &Path,
        minimum_short_side: u32,
        flatten_transparency: bool,
        agent_fence: Option<&str>,
    ) -> Result<StoredMedia, IngestError> {
        let raw_bytes = crate::ingest::read_capped_bytes(source_path)?;
        let (format, decoded) =
            crate::ingest::decode_static_image(&raw_bytes, None, minimum_short_side)?;
        let file_ext = match format {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::WebP => "webp",
            _ => return Err(IngestError::InvalidMedia),
        };
        let (stored_image, stored_bytes) =
            if flatten_transparency && crate::ingest::has_transparency(&decoded) {
                let flattened = crate::ingest::flatten_on_white(&decoded);
                let mut encoded = std::io::Cursor::new(Vec::new());
                flattened
                    .write_to(&mut encoded, format)
                    .map_err(|_| IngestError::InvalidMedia)?;
                (flattened, encoded.into_inner())
            } else {
                (decoded, raw_bytes)
            };
        let new_sha256 = format!("{:x}", Sha256::digest(&stored_bytes));
        let dimensions = [stored_image.width(), stored_image.height()];
        let mut thumb_bytes = std::io::Cursor::new(Vec::new());
        storage(
            stored_image
                .thumbnail(384, 384)
                .write_to(&mut thumb_bytes, ImageFormat::Png),
        )?;

        let lock = self.media_lock.clone();
        let _guard = lock.lock().map_err(|_| IngestError::Storage)?;
        crate::agent::recycle::require_active(&self.connection, id)?;
        self.recover_overwrites_locked()?;
        let mut media = self.media_by_id(id)?.ok_or(IngestError::InvalidMedia)?;
        self.check_pixel_fence(&media, agent_fence)?;
        let directory = media.path.parent().ok_or(IngestError::Storage)?.to_owned();
        if directory.join(".repair-journal.json").exists() {
            return Err(IngestError::StorageDetails(
                "存在未完成的修复日志，请先恢复或重启后再试。".into(),
            ));
        }
        if media.sha256 != expected_sha256
            || !present(&media.path, false)?
            || hash(&media.path)? != expected_sha256
        {
            return Err(IngestError::Integrity);
        }
        verify_preserved_originals(&media)?;
        let target_path = directory.join(format!("original.{file_ext}"));
        if target_path != media.path && present(&target_path, false)? {
            return Err(IngestError::Integrity);
        }
        let previous = media.clone();
        media.path = target_path;
        media.sha256 = new_sha256.clone();
        media.source_sha256 = new_sha256.clone();
        media.flatten_transparency = flatten_transparency;
        media.edit = Some(EditRecord {
            manual_crop: None,
            operation: "overwrite".into(),
            model: "local-overwrite-v1".into(),
            source_sha256: new_sha256.clone(),
            parent_sha256: expected_sha256.to_owned(),
            output_sha256: new_sha256,
            mask: PathBuf::new(),
            regions: Vec::new(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            dimensions: Some(dimensions),
            crop: None,
            source_crop: None,
            training: None,
            source_archive: None,
        });
        let tx = storage(
            self.connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate),
        )?;
        storage(tx.execute(
            "UPDATE media SET metadata=?2 WHERE id=?1",
            params![media.id, storage(serde_json::to_string(&media))?],
        ))?;
        for table in ["visual_features", "visual_buckets", "media_quality"] {
            storage(tx.execute(
                &format!("DELETE FROM {table} WHERE media_id=?1"),
                [media.id],
            ))?;
        }
        storage(tx.execute(
            "DELETE FROM duplicate_candidates WHERE first_id=?1 OR second_id=?1",
            [media.id],
        ))?;
        storage(tx.execute(
            "UPDATE analysis_jobs SET state='pending',reason='image overwritten' WHERE media_id=?1",
            [media.id],
        ))?;
        storage(tx.execute(
            "UPDATE text_artifacts SET state='needs_review' WHERE media_id=?1 AND is_current=1",
            [media.id],
        ))?;
        storage(tx.execute(
            "INSERT INTO audit_log(action,metadata) VALUES('media_overwrite',?1)",
            [format!("media_id={};mode=source_file", media.id)],
        ))?;
        overwrite::enqueue(&tx, &previous, Some(&stored_bytes), thumb_bytes.get_ref())?;
        storage(tx.commit())?;
        self.finish_committed_overwrite(id)?;
        Ok(media)
    }
}

fn persist_atomic(directory: &Path, target: &Path, bytes: &[u8]) -> Result<(), IngestError> {
    if target.parent() != Some(directory) {
        return Err(IngestError::InvalidMedia);
    }
    storage(
        stage_in(directory, bytes)?
            .persist(target)
            .map_err(|e| e.error),
    )?;
    Ok(())
}

/// The working hash alone is not proof of the downloaded original once edited.
/// An explicitly recognized legacy archive can supply a missing source hash.
fn original_download_digest(media: &StoredMedia) -> Result<&str, IngestError> {
    let digest = if !media.source_sha256.is_empty() {
        if let Some(archive) = media.edit.as_ref().and_then(|e| e.source_archive.as_ref()) {
            if archive.downloaded_original && archive.sha256 != media.source_sha256 {
                return Err(IngestError::Integrity);
            }
        }
        media.source_sha256.as_str()
    } else {
        // For an unedited legacy record the fallback only succeeds if the actual
        // downloaded bytes match BOTH the working SHA-256 and the provider MD5.
        media.source_digest().ok_or_else(|| {
            IngestError::StorageDetails(
                "旧记录缺少可验证的来源 SHA-256。为保护现有编辑，未替换图片。".into(),
            )
        })?
    };
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(IngestError::Integrity);
    }
    Ok(digest)
}

/// Check whether this recorded source can be previewed without credentials or
/// follow-up provider requests. The original restore path is independent.
pub fn check_source_original_preview(media: &StoredMedia) -> Result<(), IngestError> {
    if !cfg!(any(target_os = "linux", windows)) {
        return Err(preview_platform_unsupported());
    }
    if !matches!(
        media.post.provider,
        bdm_domain::sources::SourceProvider::Danbooru
            | bdm_domain::sources::SourceProvider::Gelbooru
    ) {
        return Err(IngestError::StorageDetails(
            "该来源暂不支持单次、可取消的原图预览。".into(),
        ));
    }
    if media.post.is_deleted
        || media.post.source_key().is_none()
        || media
            .post
            .file_url
            .as_ref()
            .is_none_or(|url| url.trim().is_empty())
    {
        return Err(IngestError::StorageDetails(
            "记录没有可用的来源原图地址。".into(),
        ));
    }
    if media.post.md5.len() != 32 || !media.post.md5.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(IngestError::StorageDetails(
            "缺少有效的来源 MD5，未尝试下载。".into(),
        ));
    }
    original_download_digest(media).map_err(|_| {
        IngestError::StorageDetails("缺少可信的来源原图 SHA-256，未尝试下载。".into())
    })?;
    Ok(())
}

fn preview_platform_unsupported() -> IngestError {
    IngestError::StorageDetails(
        if cfg!(target_os = "linux") {
            "未能确认私有暂存权限，未开始下载。"
        } else {
            "当前平台不支持安全的来源原图临时预览，未开始下载。"
        }
        .into(),
    )
}

type OriginalStaging = (tempfile::TempDir, PathBuf, Option<fs::File>);

#[cfg(target_os = "linux")]
fn private_preview_staging() -> Result<OriginalStaging, IngestError> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = storage(
        tempfile::Builder::new()
            .prefix("bdm-source-preview-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir(),
    )?;
    let output = dir.path().join("original");
    let file = storage(
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&output),
    )?;
    if storage(dir.path().metadata())?.permissions().mode() & 0o777 != 0o700
        || storage(file.metadata())?.permissions().mode() & 0o777 != 0o600
    {
        return Err(preview_platform_unsupported());
    }
    // The direct Booru adapters open with truncate and preserve this inode and
    // mode. Read the already-owned file descriptor after the transfer.
    Ok((dir, output, Some(file)))
}

#[cfg(not(target_os = "linux"))]
fn private_preview_staging() -> Result<OriginalStaging, IngestError> {
    Err(preview_platform_unsupported())
}

fn fetch_verified_original(
    media: &StoredMedia,
    provider: &dyn MediaProvider,
    cancel: &AtomicBool,
    staging_parent: Option<&Path>,
) -> Result<(Vec<u8>, String, image::DynamicImage), IngestError> {
    let expected_source = original_download_digest(media)?;
    if media.post.file_size > 64 << 20
        || !matches!(
            media.post.file_ext.as_str(),
            "png" | "jpg" | "jpeg" | "webp"
        )
    {
        return Err(IngestError::InvalidMedia);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(IngestError::Cancelled);
    }
    let bytes = match staging_parent {
        #[cfg(windows)]
        None => preview_stream::read(media, provider, cancel)?,
        directory => read_original_through_file(media, provider, cancel, directory)?,
    };
    if media.post.file_size != 0 && bytes.len() as u64 != media.post.file_size {
        return Err(IngestError::InvalidMedia);
    }
    let source_sha256 = format!("{:x}", Sha256::digest(&bytes));
    if source_sha256 != expected_source
        || format!("{:x}", md5::Md5::digest(&bytes)) != media.post.md5
    {
        return Err(IngestError::Integrity);
    }
    let decoded = crate::ingest::validate(&bytes, &media.post, media.minimum_short_side)?;
    Ok((bytes, source_sha256, decoded))
}

fn read_original_through_file(
    media: &StoredMedia,
    provider: &dyn MediaProvider,
    cancel: &AtomicBool,
    staging_parent: Option<&Path>,
) -> Result<Vec<u8>, IngestError> {
    let (_directory, downloaded, preview_file) = match staging_parent {
        Some(path) => {
            let dir = storage(
                tempfile::Builder::new()
                    .prefix(".redownload-")
                    .tempdir_in(path),
            )?;
            let output = dir.path().join("original");
            (dir, output, None)
        }
        None => private_preview_staging()?,
    };
    provider.download(&media.post, &downloaded, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(IngestError::Cancelled);
    }
    match preview_file {
        Some(file) => crate::ingest::read_capped_image_stream(file),
        None => crate::ingest::read_capped_bytes(&downloaded),
    }
}

fn verify_restore_input(media: &StoredMedia) -> Result<(), IngestError> {
    let directory = media.path.parent().ok_or(IngestError::Integrity)?;
    if !present(directory, true)?
        || (present(&media.path, false)? && hash(&media.path)? != media.sha256)
    {
        return Err(IngestError::Integrity);
    }
    match fs::symlink_metadata(directory.join(".repair-journal.json")) {
        Ok(_) => return Err(pending_edit()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return storage(Err(e)),
    }
    verify_preserved_originals(media)
}

fn verify_restore_target(
    media: &StoredMedia,
    path: &Path,
    expected: &str,
) -> Result<(), IngestError> {
    if path.parent() != media.path.parent()
        || (path != media.path && present(path, false)? && hash(path)? != expected)
    {
        return Err(IngestError::Integrity);
    }
    Ok(())
}

pub(crate) fn verify_preserved_originals(media: &StoredMedia) -> Result<(), IngestError> {
    verify_recovery_files(media, None)
}

/// Recovery files may already be absent after cleanup. If present, require a
/// verifiable identity before touching them. A redownload may already have
/// published the newly validated source archive before an interruption.
fn verify_recovery_files(
    media: &StoredMedia,
    downloaded_after: Option<&str>,
) -> Result<(), IngestError> {
    let dir = media.path.parent().ok_or(IngestError::Integrity)?;
    if !present(dir, true)? {
        return Err(IngestError::Integrity);
    }
    let downloaded = dir.join(format!("downloaded-original.{}", media.post.file_ext));
    if present(&downloaded, false)? {
        let digest = hash(&downloaded)?;
        if media.source_digest() != Some(digest.as_str())
            && downloaded_after != Some(digest.as_str())
        {
            return Err(IngestError::Integrity);
        }
    }
    if let Some(archive) = media
        .edit
        .as_ref()
        .and_then(|edit| edit.source_archive.as_ref())
    {
        if archive.path.parent() != Some(dir)
            || archive.path == media.path
            || (archive.path != downloaded
                && present(&archive.path, false)?
                && hash(&archive.path)? != archive.sha256)
        {
            return Err(IngestError::Integrity);
        }
    }
    let undo = dir.join(".edit-source");
    if present(&undo, false)?
        && media
            .edit
            .as_ref()
            .ok_or(IngestError::Integrity)?
            .parent_sha256
            != hash(&undo)?
    {
        return Err(IngestError::Integrity);
    }
    let parent = dir.join(".edit-parent.json");
    if present(&parent, false)? {
        let entry: StoredMedia =
            storage(serde_json::from_reader(storage(fs::File::open(parent))?))?;
        if entry.id != media.id
            || entry.path.parent() != Some(dir)
            || entry.post.md5 != media.post.md5
            || entry.sha256
                != media
                    .edit
                    .as_ref()
                    .ok_or(IngestError::Integrity)?
                    .parent_sha256
        {
            return Err(IngestError::Integrity);
        }
    }
    Ok(())
}

fn cleanup_after_overwrite(
    previous: &StoredMedia,
    keep_path: &Path,
    keep_archives: bool,
    downloaded_after: Option<&str>,
) -> Result<(), IngestError> {
    verify_recovery_files(previous, downloaded_after)?;
    let dir = previous.path.parent().ok_or(IngestError::Integrity)?;
    let downloaded = dir.join(format!("downloaded-original.{}", previous.post.file_ext));
    if !keep_archives {
        if let Some(archive) = previous
            .edit
            .as_ref()
            .and_then(|e| e.source_archive.as_ref())
        {
            let retained_download = archive.path == downloaded && downloaded_after.is_some();
            if !retained_download && archive.path != keep_path && present(&archive.path, false)? {
                storage(fs::remove_file(&archive.path))?;
            }
        }
        if downloaded_after.is_none() && downloaded != keep_path && present(&downloaded, false)? {
            storage(fs::remove_file(&downloaded))?;
        }
    }
    for name in [".edit-parent.json", ".edit-source"] {
        let path = dir.join(name);
        if present(&path, false)? {
            storage(fs::remove_file(path))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    mod deletion_hold;
    mod redownload_identity;
    use super::*;
    use bdm_ports::IngestRepository;
    fn imported() -> crate::workflow_tests::Fixture {
        let mut f = crate::workflow_tests::fixture();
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
        f
    }
    fn synthetic(media: &StoredMedia) -> RepairPreview {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("preview.png");
        let mask = directory.path().join("mask.png");
        let mut image = image::open(&media.path).unwrap().to_rgba8();
        for y in 100..120 {
            for x in 100..140 {
                image.put_pixel(x, y, image::Rgba([255, 0, 0, 255]));
            }
        }
        image.save(&output).unwrap();
        image::GrayImage::from_fn(image.width(), image.height(), |x, y| {
            image::Luma([if (100..140).contains(&x) && (100..120).contains(&y) {
                255
            } else {
                0
            }])
        })
        .save(&mask)
        .unwrap();
        RepairPreview {
            directory,
            image: output,
            mask,
            parent_sha256: media.sha256.clone(),
            model: "synthetic-test".into(),
            regions: vec![MaskRegion::Rectangle {
                start: [100.0, 100.0],
                end: [140.0, 120.0],
            }],
            crop: None,
            training: None,
        }
    }
    mod changed_files;
    #[test]
    fn repeated_crops_keep_one_original_and_one_current_image_and_restore_full_download() {
        for (extension, format) in [("png", ImageFormat::Png), ("jpg", ImageFormat::Jpeg)] {
            let mut f = crate::workflow_tests::fixture();
            let mut encoded = std::io::Cursor::new(Vec::new());
            image::load_from_memory(&f.provider.bytes)
                .unwrap()
                .write_to(&mut encoded, format)
                .unwrap();
            f.provider.bytes = encoded.into_inner();
            f.post.file_ext = extension.into();
            f.post.file_size = f.provider.bytes.len() as u64;
            f.post.md5 = format!("{:x}", md5::Md5::digest(&f.provider.bytes));
            let cancel = AtomicBool::new(false);
            f.repo
                .import(
                    &f.post,
                    &f.directory.path().join("library"),
                    f.collection,
                    800,
                    &cancel,
                    &f.provider,
                )
                .unwrap();
            let original = f.repo.list_media().unwrap().remove(0);
            let directory = original.path.parent().unwrap();
            let image_count = || {
                fs::read_dir(directory)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .filter(|p| {
                        p.file_name().unwrap() != "preview.png"
                            && matches!(
                                p.extension().and_then(|v| v.to_str()),
                                Some("png" | "jpg" | "jpeg" | "webp")
                            )
                    })
                    .count()
            };
            assert_eq!(image_count(), 1);
            let raw_tags = fs::read(original.path.with_extension("raw_tags.txt")).unwrap();
            let mut current = original.clone();
            for index in 0..3 {
                let preview = native_crop_preview(
                    &current,
                    CropRect {
                        x: if index == 0 { 16 } else { 0 },
                        y: if index == 0 { 16 } else { 0 },
                        width: 768,
                        height: 768,
                    },
                    &cancel,
                )
                .unwrap();
                current = f.repo.commit_repair(original.id, &preview).unwrap();
                assert_eq!(image_count(), 2);
                assert!(!directory.join(".edit-source").exists());
                let archive = current
                    .edit
                    .as_ref()
                    .unwrap()
                    .source_archive
                    .as_ref()
                    .unwrap();
                assert_eq!(fs::read(&archive.path).unwrap(), f.provider.bytes);
                assert_eq!(
                    image::open(&current.path).unwrap().to_rgba8(),
                    image::open(&preview.image).unwrap().to_rgba8()
                );
            }
            let restored = f.repo.restore_downloaded_original(original.id).unwrap();
            assert_eq!(restored.path, original.path);
            assert!(restored.edit.is_none());
            assert_eq!(fs::read(&restored.path).unwrap(), f.provider.bytes);
            assert_eq!(image_count(), 1);
            assert_eq!(
                fs::read(restored.path.with_extension("raw_tags.txt")).unwrap(),
                raw_tags
            );
            let preview = native_crop_preview(
                &restored,
                CropRect {
                    x: 16,
                    y: 16,
                    width: 768,
                    height: 768,
                },
                &cancel,
            )
            .unwrap();
            f.repo.commit_repair(original.id, &preview).unwrap();
            assert_eq!(image_count(), 2);
        }
    }
    #[test]
    fn training_crop_keeps_download_bytes_roundtrips_restore_and_exports_matching_config() {
        let mut f = crate::workflow_tests::fixture();
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            2000,
            1600,
            image::Rgb([30, 80, 150]),
        ))
        .write_to(&mut encoded, ImageFormat::Png)
        .unwrap();
        f.provider.bytes = encoded.into_inner();
        f.post.image_width = 2000;
        f.post.image_height = 1600;
        f.post.file_size = f.provider.bytes.len() as u64;
        f.post.md5 = format!("{:x}", md5::Md5::digest(&f.provider.bytes));
        let cancel = AtomicBool::new(false);
        f.repo
            .import(
                &f.post,
                &f.directory.path().join("library"),
                f.collection,
                800,
                &cancel,
                &f.provider,
            )
            .unwrap();
        let media = f.repo.list_media().unwrap().remove(0);
        let original = fs::read(&media.path).unwrap();
        let raw = fs::read(media.path.with_extension("raw_tags.txt")).unwrap();
        let preview = training_crop_preview(
            &media,
            CropRect {
                x: 100,
                y: 100,
                width: 1600,
                height: 1280,
            },
            1024,
            &cancel,
        )
        .unwrap();
        assert_eq!(
            image::open(&preview.image).unwrap().dimensions(),
            (1120, 896)
        );
        let first = f.repo.commit_repair(media.id, &preview).unwrap();
        let archive = first
            .edit
            .as_ref()
            .unwrap()
            .source_archive
            .as_ref()
            .unwrap();
        assert!(archive.downloaded_original);
        assert_eq!(fs::read(&archive.path).unwrap(), original);
        assert_eq!(first.post, media.post);
        assert_eq!(
            fs::read(first.path.with_extension("raw_tags.txt")).unwrap(),
            raw
        );
        let preview = training_crop_preview(
            &first,
            CropRect {
                x: 0,
                y: 0,
                width: 1120,
                height: 896,
            },
            768,
            &cancel,
        )
        .unwrap();
        let second = f.repo.commit_repair(media.id, &preview).unwrap();
        assert_eq!(
            second.edit.as_ref().unwrap().source_archive.as_ref(),
            Some(archive)
        );
        assert!(f.repo.restore_last_edit(media.id).is_err());
        let restored = f.repo.restore_downloaded_original(media.id).unwrap();
        assert_eq!(restored.dimensions(), media.dimensions());
        assert!(restored.edit.is_none());
        assert_eq!(fs::read(&restored.path).unwrap(), original);
        let preview = training_crop_preview(
            &restored,
            CropRect {
                x: 100,
                y: 100,
                width: 1600,
                height: 1280,
            },
            1024,
            &cancel,
        )
        .unwrap();
        let restored = f.repo.commit_repair(media.id, &preview).unwrap();
        f.repo.set_media_keep(media.id, true).unwrap();
        f.repo
            .write_artifact(
                &restored,
                "caption",
                "A blue training image.",
                "test",
                "complete",
            )
            .unwrap();
        let mut job = f.repo.new_workflow("export", vec![media.id]).unwrap();
        job.mode = "caption".into();
        job.export_layout = "flat".into();
        let destination = f.directory.path().join("training-export");
        crate::export::run(&mut f.repo, &mut job, &destination, &cancel, |_| {}).unwrap();
        let config = fs::read_to_string(destination.join("dataset.toml")).unwrap();
        assert!(config.contains("resolution = [1024, 1024]"));
        assert!(config.contains("bucket_no_upscale = true"));
        assert!(config.contains("bucket_reso_steps = 32"));
        assert_eq!(
            image::image_dimensions(destination.join(format!("media_{}.png", media.id))).unwrap(),
            (1120, 896)
        );
        let manual = format!("{config}\n# user modification\n");
        fs::write(destination.join("dataset.toml"), &manual).unwrap();
        let mut repeated = f.repo.new_workflow("export", vec![media.id]).unwrap();
        repeated.mode = "caption".into();
        repeated.export_layout = "flat".into();
        assert!(
            crate::export::run(&mut f.repo, &mut repeated, &destination, &cancel, |_| {}).is_err()
        );
        assert_eq!(
            fs::read_to_string(destination.join("dataset.toml")).unwrap(),
            manual
        );
    }

    #[test]
    fn redownload_restores_originals_without_retaining_old_edit_images() {
        for crop in [false, true] {
            let mut f = imported();
            let media = f.repo.list_media().unwrap().remove(0);
            let original = fs::read(&media.path).unwrap();
            let raw_tags = fs::read(media.path.with_extension("raw_tags.txt")).unwrap();
            let preview = if crop {
                crop_preview(
                    &media,
                    CropRect {
                        x: 5,
                        y: 6,
                        width: 300,
                        height: 200,
                    },
                    &AtomicBool::new(false),
                )
                .unwrap()
            } else {
                synthetic(&media)
            };
            let edited = f.repo.commit_repair(media.id, &preview).unwrap();
            assert_ne!(fs::read(&edited.path).unwrap(), original);
            let restored = f
                .repo
                .redownload_original(media.id, &f.provider, &AtomicBool::new(false))
                .unwrap();
            assert_eq!(restored, media);
            assert_eq!(f.repo.list_media().unwrap()[0], restored);
            assert_eq!(fs::read(&restored.path).unwrap(), original);
            assert_eq!(
                image::open(&restored.path).unwrap().dimensions(),
                restored.dimensions()
            );
            assert_eq!(
                fs::read(restored.path.with_extension("raw_tags.txt")).unwrap(),
                raw_tags
            );
            let backups: Vec<_> = fs::read_dir(restored.path.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(".redownload-backup-")
                })
                .collect();
            assert!(backups.is_empty());
            f.repo.recover_repairs().unwrap();
            assert_eq!(f.repo.list_media().unwrap()[0], restored);
        }
    }

    #[test]
    fn redownload_rejects_invalid_source_without_replacing_edited_file() {
        let mut f = imported();
        let media = f.repo.list_media().unwrap().remove(0);
        let edited = f.repo.commit_repair(media.id, &synthetic(&media)).unwrap();
        let bytes = fs::read(&edited.path).unwrap();
        let thumbnail = fs::read(&edited.thumbnail).unwrap();
        f.provider.bytes[0] ^= 1;
        assert!(matches!(
            f.repo
                .redownload_original(media.id, &f.provider, &AtomicBool::new(false)),
            Err(IngestError::Integrity)
        ));
        assert_eq!(f.repo.list_media().unwrap()[0], edited);
        assert_eq!(fs::read(&edited.path).unwrap(), bytes);
        assert_eq!(fs::read(&edited.thumbnail).unwrap(), thumbnail);
    }
    #[test]
    fn nested_native_crop_offsets_include_alignment_and_skip_unknown_history() {
        let mut f = imported();
        let original = f.repo.list_media().unwrap().remove(0);
        let cancel = AtomicBool::new(false);
        let first = CropRect {
            x: 3,
            y: 5,
            width: 793,
            height: 791,
        };
        let p1 = native_crop_preview(&original, first, &cancel).unwrap();
        let first_saved = f.repo.commit_repair(original.id, &p1).unwrap();
        assert_eq!(first_saved.dimensions(), (768, 768));
        let second = CropRect {
            x: 5,
            y: 11,
            width: 733,
            height: 710,
        };
        let p2 = crop_preview(&first_saved, second, &cancel).unwrap();
        let mut legacy = serde_json::to_value(&first_saved).unwrap();
        legacy["edit"]
            .as_object_mut()
            .unwrap()
            .remove("source_crop");
        let legacy: StoredMedia = serde_json::from_value(legacy).unwrap();
        assert!(source_crop(&legacy, &p2).is_none());
        let mut invalid = first_saved.clone();
        invalid
            .edit
            .as_mut()
            .unwrap()
            .source_crop
            .as_mut()
            .unwrap()
            .x = u32::MAX;
        assert!(source_crop(&invalid, &p2).is_none());

        let final_image = f.repo.commit_repair(original.id, &p2).unwrap();
        let expected = CropRect {
            x: 20,
            y: 27,
            width: 733,
            height: 710,
        };
        assert_eq!(
            final_image.edit.as_ref().unwrap().source_crop,
            Some(expected)
        );
        let reloaded = f.repo.media_by_id(original.id).unwrap().unwrap();
        assert_eq!(reloaded.edit.as_ref().unwrap().source_crop, Some(expected));
        let original_pixels = image::load_from_memory(&f.provider.bytes).unwrap();
        assert_eq!(
            original_pixels
                .crop_imm(expected.x, expected.y, expected.width, expected.height)
                .to_rgb8(),
            image::open(&final_image.path).unwrap().to_rgb8()
        );
        let restored = f.repo.restore_downloaded_original(original.id).unwrap();
        assert!(restored.edit.is_none());
        assert_eq!(restored.sha256, original.sha256);
    }

    #[test]
    fn crop_is_local_exact_and_repeated_edits_export_current_dimensions() {
        let mut f = imported();
        let media = f.repo.list_media().unwrap().remove(0);
        let original = image::open(&media.path).unwrap();
        let cancel = AtomicBool::new(false);
        let rect = CropRect {
            x: 50,
            y: 60,
            width: 600,
            height: 400,
        };
        assert!(crop_preview(&media, rect, &AtomicBool::new(true)).is_err());
        assert!(crop_preview(
            &media,
            CropRect {
                x: u32::MAX,
                ..rect
            },
            &cancel
        )
        .is_err());
        let preview = crop_preview(&media, rect, &cancel).unwrap();
        assert_eq!(
            image::open(&preview.image).unwrap().to_rgba8(),
            original.crop_imm(50, 60, 600, 400).to_rgba8()
        );
        assert_eq!(hash(&media.path).unwrap(), media.sha256);
        let edited = f.repo.commit_repair(media.id, &preview).unwrap();
        assert_eq!(edited.dimensions(), (600, 400));
        assert_eq!(edited.post, media.post);
        assert_eq!(edited.id, media.id);
        assert_eq!(edited.edit.as_ref().unwrap().crop, Some(rect));
        assert!(edited.edit.as_ref().unwrap().mask.as_os_str().is_empty());
        assert!(f.repo.commit_repair(media.id, &preview).is_err());
        let repair = synthetic(&edited);
        let repaired = f.repo.commit_repair(media.id, &repair).unwrap();
        assert_eq!(repaired.dimensions(), (600, 400));
        let preview = crop_preview(
            &repaired,
            CropRect {
                x: 5,
                y: 6,
                width: 300,
                height: 200,
            },
            &cancel,
        )
        .unwrap();
        let cropped = f.repo.commit_repair(media.id, &preview).unwrap();
        assert_eq!(cropped.dimensions(), (300, 200));
        assert_eq!(
            cropped.edit.as_ref().unwrap().source_crop,
            Some(CropRect {
                x: 55,
                y: 66,
                width: 300,
                height: 200
            })
        );
        assert_eq!(cropped.edit.as_ref().unwrap().source_sha256, media.sha256);
        f.repo.set_media_keep(media.id, true).unwrap();
        f.repo
            .write_artifact(&cropped, "caption", "A cropped scene.", "test", "complete")
            .unwrap();
        let mut job = f.repo.new_workflow("export", vec![media.id]).unwrap();
        job.mode = "caption".into();
        let destination = f.directory.path().join("export");
        crate::export::run(&mut f.repo, &mut job, &destination, &cancel, |_| {}).unwrap();
        let directory = destination.join(format!("media_{}", media.id));
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(directory.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(
            manifest["current_dimensions"],
            serde_json::json!([300, 200])
        );
        assert_eq!(manifest["source"]["image_width"], 800);
    }
    #[test]
    fn crop_recovery_finishes_confirmed_file_and_dimensions_after_database_failure() {
        let mut f = imported();
        f.repo.recover_desktop_repairs().unwrap();
        let media = f.repo.list_media().unwrap().remove(0);
        let preview = crop_preview(
            &media,
            CropRect {
                x: 20,
                y: 30,
                width: 300,
                height: 500,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        f.repo.connection.execute_batch("CREATE TRIGGER fail_crop BEFORE UPDATE OF metadata ON media BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;").unwrap();
        assert!(f.repo.commit_repair(media.id, &preview).is_err());
        f.repo
            .connection
            .execute_batch("DROP TRIGGER fail_crop;")
            .unwrap();
        // A hot startup must consume the audited pending-intent boundary and
        // must not reapply the crop after its next cursor step.
        f.repo.recover_desktop_repairs().unwrap();
        f.repo.recover_desktop_repairs().unwrap();
        let edited = f.repo.list_media().unwrap().remove(0);
        assert_eq!(edited.dimensions(), (300, 500));
        assert_eq!(
            image::open(&edited.path).unwrap().dimensions(),
            edited.dimensions()
        );
        assert_eq!(hash(&edited.path).unwrap(), edited.sha256);
        assert_eq!(edited.post, media.post);
    }
    #[test]
    fn repair_cursor_retries_temporarily_offline_media_after_cold_and_warm_open() {
        for warm in [false, true] {
            let mut f = imported();
            if warm {
                f.repo.recover_desktop_repairs().unwrap();
            }
            let media = f.repo.list_media().unwrap().remove(0);
            let preview = crop_preview(
                &media,
                CropRect {
                    x: 20,
                    y: 30,
                    width: 300,
                    height: 500,
                },
                &AtomicBool::new(false),
            )
            .unwrap();
            f.repo
                .connection
                .execute_batch(
                    "CREATE TRIGGER fail_crop BEFORE UPDATE OF metadata ON media
                 BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;",
                )
                .unwrap();
            assert!(f.repo.commit_repair(media.id, &preview).is_err());
            f.repo
                .connection
                .execute_batch("DROP TRIGGER fail_crop;")
                .unwrap();
            drop(preview);

            let directory = media.path.parent().unwrap();
            let journal = directory.join(".repair-journal.json");
            assert!(journal.is_file());
            let offline = f.directory.path().join("unmounted");
            fs::rename(directory, &offline).unwrap();
            f.repo.recover_desktop_repairs().unwrap();
            assert_eq!(
                f.repo.media_by_id(media.id).unwrap().unwrap().sha256,
                media.sha256
            );
            fs::rename(&offline, directory).unwrap();
            f.repo.recover_desktop_repairs().unwrap();
            f.repo.recover_desktop_repairs().unwrap();
            assert!(
                !journal.exists(),
                "recovery skipped a pending journal (warm={warm})"
            );
            let current = f.repo.media_by_id(media.id).unwrap().unwrap();
            assert_eq!(current.dimensions(), (300, 500));
            assert_eq!(hash(&current.path).unwrap(), current.sha256);
            let count: i64 = f
                .repo
                .connection
                .query_row(
                    "SELECT count(*) FROM audit_log WHERE action='crop_commit'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 1);
        }
    }

    #[test]
    fn cancellation_stale_preview_and_confirmed_edit_preserve_source_text_and_identity() {
        let mut f = imported();
        let media = f.repo.list_media().unwrap().remove(0);
        let raw = fs::read(media.path.with_extension("raw_tags.txt")).unwrap();
        let tags = f.repo.list_artifacts().unwrap()[0].content.clone();
        let original = fs::read(&media.path).unwrap();
        let cancelled = synthetic(&media);
        let temp = cancelled.directory.path().to_owned();
        drop(cancelled);
        assert!(!temp.exists());
        assert_eq!(fs::read(&media.path).unwrap(), original);
        let mut stale = synthetic(&media);
        stale.parent_sha256 = "stale".into();
        assert!(f.repo.commit_repair(media.id, &stale).is_err());
        assert_eq!(fs::read(&media.path).unwrap(), original);
        let preview = synthetic(&media);
        let edited = f.repo.commit_repair(media.id, &preview).unwrap();
        assert_eq!(edited.path, media.path);
        assert_eq!(edited.post, media.post);
        assert_eq!(edited.collections, media.collections);
        assert_ne!(edited.sha256, media.sha256);
        assert_eq!(edited.edit.as_ref().unwrap().source_sha256, media.sha256);
        assert_eq!(hash(&edited.path).unwrap(), edited.sha256);
        assert_eq!(
            fs::read(media.path.with_extension("raw_tags.txt")).unwrap(),
            raw
        );
        assert_eq!(f.repo.list_artifacts().unwrap()[0].content, tags);
        assert_eq!(f.repo.list_media().unwrap().len(), 1);
        f.repo.recover_repairs().unwrap();
        let preview = synthetic(&edited);
        let next = f.repo.commit_repair(media.id, &preview).unwrap();
        assert_eq!(next.edit.unwrap().source_sha256, media.sha256);
        assert!(!media
            .path
            .parent()
            .unwrap()
            .join(".repair-journal.json")
            .exists());
    }
    #[test]
    fn edited_jpeg_webp_and_png_save_lossless_png_with_matching_paths_and_exports() {
        for (extension, format) in [
            ("jpg", ImageFormat::Jpeg),
            ("webp", ImageFormat::WebP),
            ("png", ImageFormat::Png),
        ] {
            let mut f = crate::workflow_tests::fixture();
            let image = image::load_from_memory(&f.provider.bytes)
                .unwrap()
                .to_rgb8();
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgb8(image)
                .write_to(&mut bytes, format)
                .unwrap();
            f.provider.bytes = bytes.into_inner();
            f.post.md5 = format!("{:x}", md5::Md5::digest(&f.provider.bytes));
            f.post.file_ext = extension.into();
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
            let media = f.repo.list_media().unwrap().remove(0);
            let original_bytes = fs::read(&media.path).unwrap();
            let preview = synthetic(&media);
            let edited = f.repo.commit_repair(media.id, &preview).unwrap();
            assert_eq!(
                image::guess_format(&fs::read(&edited.path).unwrap()).unwrap(),
                ImageFormat::Png
            );
            assert_eq!(edited.current_extension(), "png");
            assert_eq!(edited.post, media.post);
            assert_eq!(
                image::open(&edited.path).unwrap().to_rgba8(),
                image::open(&preview.image).unwrap().to_rgba8()
            );
            let restored = f.repo.restore_last_edit(media.id).unwrap();
            assert_eq!(restored.path, media.path);
            assert_eq!(fs::read(&restored.path).unwrap(), original_bytes);
            let preview = synthetic(&restored);
            let edited = f.repo.commit_repair(media.id, &preview).unwrap();
            assert_eq!(image::open(&edited.path).unwrap().dimensions(), (800, 800));
            let cropped = crop_preview(
                &edited,
                CropRect {
                    x: 50,
                    y: 60,
                    width: 600,
                    height: 400,
                },
                &AtomicBool::new(false),
            )
            .unwrap();
            let edited = f.repo.commit_repair(media.id, &cropped).unwrap();
            assert_eq!(
                image::guess_format(&fs::read(&edited.path).unwrap()).unwrap(),
                ImageFormat::Png
            );
            assert_eq!(image::open(&edited.path).unwrap().dimensions(), (600, 400));
            assert_eq!(
                image::open(&edited.path).unwrap().to_rgba8(),
                image::open(&cropped.image).unwrap().to_rgba8()
            );
            f.repo.set_media_keep(edited.id, true).unwrap();
            f.repo
                .write_artifact(&edited, "caption", "A test image.", "test", "complete")
                .unwrap();
            let mut job = f.repo.new_workflow("export", vec![edited.id]).unwrap();
            job.mode = "caption".into();
            job.export_layout = "flat".into();
            let output = f.directory.path().join("png-export");
            crate::export::run(
                &mut f.repo,
                &mut job,
                &output,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
            assert_eq!(
                fs::read(output.join(format!("media_{}.png", edited.id))).unwrap(),
                fs::read(&edited.path).unwrap()
            );
            assert!(!output.join(format!("media_{}.jpg", edited.id)).exists());
            let downloaded = f
                .repo
                .redownload_original(edited.id, &f.provider, &AtomicBool::new(false))
                .unwrap();
            assert_eq!(downloaded.path, media.path);
            assert_eq!(fs::read(downloaded.path).unwrap(), original_bytes);
        }
    }

    #[test]
    fn legacy_jpeg_crop_rebuild_uses_verified_original_and_safely_migrates_flat_export() {
        let mut f = crate::workflow_tests::fixture();
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::load_from_memory(&f.provider.bytes)
            .unwrap()
            .write_to(&mut bytes, ImageFormat::Jpeg)
            .unwrap();
        f.provider.bytes = bytes.into_inner();
        f.post.file_ext = "jpg".into();
        f.post.file_size = f.provider.bytes.len() as u64;
        f.post.md5 = format!("{:x}", md5::Md5::digest(&f.provider.bytes));
        let cancel = AtomicBool::new(false);
        f.repo
            .import(
                &f.post,
                &f.directory.path().join("library"),
                f.collection,
                800,
                &cancel,
                &f.provider,
            )
            .unwrap();
        let original = f.repo.list_media().unwrap().remove(0);
        let crop = CropRect {
            x: 16,
            y: 16,
            width: 768,
            height: 768,
        };
        let preview = training_crop_preview(&original, crop, 2048, &cancel).unwrap();
        let mut legacy = f.repo.commit_repair(original.id, &preview).unwrap();
        let png_path = legacy.path.clone();
        let mut lossy = std::io::Cursor::new(Vec::new());
        image::open(&png_path)
            .unwrap()
            .write_to(&mut lossy, ImageFormat::Jpeg)
            .unwrap();
        fs::write(&original.path, lossy.get_ref()).unwrap();
        fs::remove_file(&png_path).unwrap();
        legacy.path = original.path.clone();
        legacy.sha256 = hash(&legacy.path).unwrap();
        legacy.edit.as_mut().unwrap().output_sha256 = legacy.sha256.clone();
        f.repo
            .connection
            .execute(
                "UPDATE media SET metadata=?2 WHERE id=?1",
                params![legacy.id, serde_json::to_string(&legacy).unwrap()],
            )
            .unwrap();
        f.repo.set_media_keep(legacy.id, true).unwrap();
        f.repo
            .write_artifact(&legacy, "caption", "A test crop.", "test", "complete")
            .unwrap();
        let export = f.directory.path().join("export");
        let mut job = f.repo.new_workflow("export", vec![legacy.id]).unwrap();
        job.mode = "caption".into();
        job.export_layout = "flat".into();
        crate::export::run(&mut f.repo, &mut job, &export, &cancel, |_| {}).unwrap();
        let backup = f.directory.path().join("repair-backup");
        assert_eq!(
            f.repo.repair_jpeg_crops_as_png(&backup, false).unwrap()[0].state,
            "ready"
        );
        assert_eq!(hash(&legacy.path).unwrap(), legacy.sha256);
        assert_eq!(
            f.repo.repair_jpeg_crops_as_png(&backup, true).unwrap()[0].state,
            "rebuilt"
        );
        let rebuilt = f.repo.list_media().unwrap().remove(0);
        assert_eq!(rebuilt.current_extension(), "png");
        assert!(rebuilt.keep);
        assert_eq!(rebuilt.post, original.post);
        assert_eq!(
            image::open(&rebuilt.path).unwrap().to_rgba8(),
            image::open(&preview.image).unwrap().to_rgba8()
        );
        assert_eq!(
            fs::read(backup.join(format!("media_{}/before.jpg", legacy.id))).unwrap(),
            lossy.into_inner()
        );
        assert!(backup.join("catalog-before.sqlite3").is_file());
        job.cursor = 0;
        crate::export::run(&mut f.repo, &mut job, &export, &cancel, |_| {}).unwrap();
        assert!(!export.join(format!("media_{}.jpg", legacy.id)).exists());
        assert_eq!(
            fs::read(export.join(format!("media_{}.png", legacy.id))).unwrap(),
            fs::read(&rebuilt.path).unwrap()
        );
        assert!(!export.join(".bdm-manifests/replaced-images").exists());
        assert!(f
            .repo
            .repair_jpeg_crops_as_png(&backup, false)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn verified_original_rebuild_restores_native_crop_pixels_above_2048_without_resizing() {
        let mut f = crate::workflow_tests::fixture();
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(3000, 2500, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 251) as u8, ((x + y) % 251) as u8])
        }))
        .write_to(&mut encoded, ImageFormat::Jpeg)
        .unwrap();
        f.provider.bytes = encoded.into_inner();
        f.post.image_width = 3000;
        f.post.image_height = 2500;
        f.post.file_ext = "jpg".into();
        f.post.file_size = f.provider.bytes.len() as u64;
        f.post.md5 = format!("{:x}", md5::Md5::digest(&f.provider.bytes));
        let cancel = AtomicBool::new(false);
        f.repo
            .import(
                &f.post,
                &f.directory.path().join("library"),
                f.collection,
                800,
                &cancel,
                &f.provider,
            )
            .unwrap();
        let original = f.repo.list_media().unwrap().remove(0);
        let crop = CropRect {
            x: 37,
            y: 53,
            width: 2880,
            height: 2304,
        };
        let small = training_crop_preview(&original, crop, 1024, &cancel).unwrap();
        let old = f.repo.commit_repair(original.id, &small).unwrap();
        assert!(old.dimensions().0 < crop.width);
        let downloads = f.directory.path().join("fresh");
        let fresh = downloads.join(format!("media_{}/original.jpg", old.id));
        fs::create_dir_all(fresh.parent().unwrap()).unwrap();
        fs::write(&fresh, b"not the original").unwrap();
        let backup = f.directory.path().join("native-rebuild");
        assert_eq!(
            f.repo
                .rebuild_native_crops_from_originals(&backup, false, &downloads)
                .unwrap()[0]
                .state,
            "unchanged"
        );
        assert_eq!(hash(&old.path).unwrap(), old.sha256);
        fs::write(&fresh, &f.provider.bytes).unwrap();
        assert_eq!(
            f.repo
                .rebuild_native_crops_from_originals(&backup, true, &downloads)
                .unwrap()[0]
                .state,
            "rebuilt"
        );
        let native = f.repo.list_media().unwrap().remove(0);
        assert_eq!(native.dimensions(), (2880, 2304));
        assert!(
            native
                .edit
                .as_ref()
                .unwrap()
                .training
                .as_ref()
                .unwrap()
                .native
        );
        let expected = image::load_from_memory(&f.provider.bytes)
            .unwrap()
            .crop_imm(crop.x, crop.y, crop.width, crop.height);
        assert_eq!(
            image::open(&native.path).unwrap().to_rgba8(),
            expected.to_rgba8()
        );
        assert_eq!(native.post, original.post);
        assert_eq!(
            hash(&backup.join(format!("media_{}/before.png", old.id))).unwrap(),
            old.sha256
        );
    }

    #[test]
    fn png_path_transition_recovers_after_catalog_failure_without_touching_source_jpeg() {
        let mut f = crate::workflow_tests::fixture();
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::load_from_memory(&f.provider.bytes)
            .unwrap()
            .write_to(&mut encoded, ImageFormat::Jpeg)
            .unwrap();
        f.provider.bytes = encoded.into_inner();
        f.post.file_ext = "jpg".into();
        f.post.md5 = format!("{:x}", md5::Md5::digest(&f.provider.bytes));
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
        let media = f.repo.list_media().unwrap().remove(0);
        let preview = synthetic(&media);
        f.repo.connection.execute_batch("CREATE TRIGGER fail_png BEFORE UPDATE OF metadata ON media BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;").unwrap();
        assert!(f.repo.commit_repair(media.id, &preview).is_err());
        assert_eq!(hash(&media.path).unwrap(), media.sha256);
        f.repo
            .connection
            .execute_batch("DROP TRIGGER fail_png;")
            .unwrap();
        f.repo.recover_repairs().unwrap();
        let edited = f.repo.list_media().unwrap().remove(0);
        assert_eq!(edited.current_extension(), "png");
        assert_eq!(
            image::open(&edited.path).unwrap().to_rgba8(),
            image::open(&preview.image).unwrap().to_rgba8()
        );
        assert!(!media.path.exists());
        assert_eq!(
            hash(
                &edited
                    .edit
                    .as_ref()
                    .unwrap()
                    .source_archive
                    .as_ref()
                    .unwrap()
                    .path
            )
            .unwrap(),
            media.sha256
        );
    }

    #[test]
    fn occupied_repair_slots_abort_without_touching_original_or_prior_files() {
        let mut f = imported();
        let media = f.repo.list_media().unwrap().remove(0);
        let directory = media.path.parent().unwrap();
        let thumb = fs::read(&media.thumbnail).unwrap();
        let preview = synthetic(&media);
        let sibling = f.directory.path().join("unrelated.txt");
        let prior = b"unrelated text, not an edit";
        fs::write(&sibling, prior).unwrap();
        let slots = [
            ".repair-output",
            ".repair-thumbnail",
            ".repair-mask",
            ".repair-journal.json",
        ];
        for name in slots {
            let occupied = directory.join(name);
            fs::hard_link(&sibling, &occupied).unwrap();
            let result = f.repo.commit_repair(media.id, &preview);
            assert!(
                matches!(result, Err(IngestError::StorageDetails(ref msg)) if msg.contains("未覆盖"))
            );
            assert_eq!(fs::read(&sibling).unwrap(), prior);
            assert_eq!(fs::read(&occupied).unwrap(), prior);
            assert_eq!(hash(&media.path).unwrap(), media.sha256);
            assert_eq!(fs::read(&media.thumbnail).unwrap(), thumb);
            assert_eq!(f.repo.list_media().unwrap(), vec![media.clone()]);
            for other in slots.into_iter().filter(|slot| *slot != name) {
                assert!(!directory.join(other).try_exists().unwrap());
            }
            fs::remove_file(occupied).unwrap();
        }
        let edited = f.repo.commit_repair(media.id, &preview).unwrap();
        assert_ne!(edited.sha256, media.sha256);
        assert_eq!(hash(&edited.path).unwrap(), edited.sha256);
        assert_eq!(fs::read(&sibling).unwrap(), prior);
        for name in slots {
            assert!(!directory.join(name).try_exists().unwrap());
        }
    }

    #[test]
    fn failed_audit_releases_only_uncommitted_parts_and_the_edit_can_retry() {
        let mut f = imported();
        let media = f.repo.list_media().unwrap().remove(0);
        let preview = synthetic(&media);
        let directory = media.path.parent().unwrap();
        f.repo
            .connection
            .execute_batch(
                "CREATE TRIGGER fail_pending BEFORE INSERT ON audit_log
             WHEN NEW.action='inpainting_commit_pending'
             BEGIN SELECT RAISE(ABORT,'synthetic audit failure'); END;",
            )
            .unwrap();
        assert!(f.repo.commit_repair(media.id, &preview).is_err());
        assert_eq!(hash(&media.path).unwrap(), media.sha256);
        assert_eq!(f.repo.list_media().unwrap(), vec![media.clone()]);
        for name in [
            ".repair-output",
            ".repair-thumbnail",
            ".repair-mask",
            ".repair-journal.json",
        ] {
            assert!(!directory.join(name).try_exists().unwrap());
        }
        f.repo
            .connection
            .execute_batch("DROP TRIGGER fail_pending;")
            .unwrap();
        let saved = f.repo.commit_repair(media.id, &preview).unwrap();
        assert_eq!(hash(&saved.path).unwrap(), saved.sha256);
        let restore = directory.join(".restore-output");
        let restore_thumb = directory.join(".restore-thumbnail");
        fs::write(&restore, b"prior").unwrap();
        fs::write(&restore_thumb, b"prior thumb").unwrap();
        let restored = f.repo.restore_downloaded_original(media.id).unwrap();
        assert_eq!(hash(&restored.path).unwrap(), media.sha256);
        assert_eq!(fs::read(restore).unwrap(), b"prior");
        assert_eq!(fs::read(restore_thumb).unwrap(), b"prior thumb");
    }

    #[test]
    fn failure_cleanup_does_not_remove_changed_uncommitted_parts() {
        let root = tempfile::tempdir().unwrap();
        let slot = root.path().join(".repair-mask");
        let mut staging = RepairStaging::default();
        staging.add(&slot, b"first").unwrap();
        fs::write(&slot, b"later").unwrap();
        drop(staging);
        assert_eq!(fs::read(&slot).unwrap(), b"later");
    }

    #[test]
    fn confirmed_edit_recovers_after_file_replacement_before_catalog_commit() {
        let mut f = imported();
        let media = f.repo.list_media().unwrap().remove(0);
        let preview = synthetic(&media);
        f.repo.connection.execute_batch("CREATE TRIGGER fail_edit BEFORE UPDATE OF metadata ON media BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;").unwrap();
        assert!(f.repo.commit_repair(media.id, &preview).is_err());
        assert!(media
            .path
            .parent()
            .unwrap()
            .join(".repair-journal.json")
            .is_file());
        f.repo
            .connection
            .execute_batch("DROP TRIGGER fail_edit;")
            .unwrap();
        f.repo.recover_repairs().unwrap();
        let edited = f.repo.list_media().unwrap().remove(0);
        assert_eq!(hash(&edited.path).unwrap(), edited.sha256);
        assert!(edited.edit.is_some());
        assert!(!media
            .path
            .parent()
            .unwrap()
            .join(".repair-journal.json")
            .exists());
    }
    #[test]
    #[ignore = "Runs installed Anime LaMa locally on a synthetic image; no image upload"]
    fn native_anime_lama_preview_preserves_unmasked_pixels_and_current_file() {
        let f = imported();
        let media = f.repo.list_media().unwrap().remove(0);
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let bytes = fs::read(&media.path).unwrap();
        let started = std::time::Instant::now();
        let preview = preview(
            &root,
            &media,
            "anime-lama",
            vec![MaskRegion::Rectangle {
                start: [100.0, 100.0],
                end: [150.0, 140.0],
            }],
            &AtomicBool::new(false),
        )
        .unwrap();
        let output = image::open(&preview.image).unwrap().to_rgba8();
        let original = image::open(&media.path).unwrap().to_rgba8();
        assert_eq!(output.dimensions(), original.dimensions());
        assert_eq!(fs::read(&media.path).unwrap(), bytes);
        for (x, y, p) in original.enumerate_pixels() {
            if !(100..150).contains(&x) || !(100..140).contains(&y) {
                assert_eq!(output.get_pixel(x, y), p);
            }
        }
        assert!(original
            .enumerate_pixels()
            .any(|(x, y, p)| output.get_pixel(x, y) != p));
        println!(
            "Real Anime LaMa preview completed in {:?}",
            started.elapsed()
        );
        let started = std::time::Instant::now();
        let brush = MaskRegion::Brush {
            points: (0..240)
                .map(|i| {
                    let angle = i as f32 * std::f32::consts::TAU / 239.0;
                    [630.0 + 40.0 * angle.cos(), 640.0 + 55.0 * angle.sin()]
                })
                .collect(),
            radius: 2.0,
        };
        let preview = super::preview(
            &root,
            &media,
            "anime-lama",
            vec![brush.clone()],
            &AtomicBool::new(false),
        )
        .unwrap();
        let output = image::open(&preview.image).unwrap().to_rgba8();
        assert_eq!(fs::read(&media.path).unwrap(), bytes);
        for (x, y, p) in original.enumerate_pixels() {
            if !brush.contains(x as f32 + 0.5, y as f32 + 0.5) {
                assert_eq!(output.get_pixel(x, y), p);
            }
        }
        assert!(original
            .enumerate_pixels()
            .any(|(x, y, p)| output.get_pixel(x, y) != p));
        println!(
            "Real Anime LaMa long-brush preview completed in {:?}",
            started.elapsed()
        );
    }

    #[test]
    #[ignore = "Measures full-resolution brush mask generation on synthetic pixels"]
    fn long_brush_mask_benchmark() {
        let regions = [MaskRegion::Brush {
            points: (0..240)
                .map(|i| {
                    let angle = i as f32 * std::f32::consts::TAU / 239.0;
                    [820.0 + 85.0 * angle.cos(), 800.0 + 110.0 * angle.sin()]
                })
                .collect(),
            radius: 2.0,
        }];
        let cancel = AtomicBool::new(false);
        for size in [(1024, 1024), (4000, 3000)] {
            let started = std::time::Instant::now();
            let selected = mask::rasterize(size.0, size.1, &regions, &cancel).unwrap();
            println!("Bounded brush mask {size:?}: {:?}", started.elapsed());
            assert!(selected.pixels().any(|p| p[0] > 0));
        }
    }
}
