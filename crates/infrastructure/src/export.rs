use crate::{catalog::SqliteCatalog, ingest::storage, workflows::WorkflowJob};
use bdm_ports::IngestError;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Seek, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const WAIT_SPACE: &str = "磁盘空间预留不足，请释放空间或等待其他任务完成后再继续导出。";

fn budget<T>(result: std::io::Result<T>) -> Result<T, IngestError> {
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::StorageFull => {
            Err(IngestError::StorageDetails(WAIT_SPACE.into()))
        }
        other => storage(other),
    }
}

mod annotations;
pub mod gallery_recipe;
mod guard;
pub mod offline_snapshot;
mod report;
pub use report::{preview, Preview};
#[cfg(test)]
mod tests;

fn validate_layout(job: &WorkflowJob, destination: &Path) -> Result<(), IngestError> {
    guard::directory(destination)?;
    if !destination.exists() {
        return Ok(());
    }
    if job.export_layout == "multi-resolution" {
        for entry in storage(fs::read_dir(destination))? {
            let path = storage(entry)?.path();
            if path.is_file() && is_image_path(&path) {
                return Err(IngestError::StorageDetails(
                    "多分辨率副本请使用独立目录，避免与原分辨率训练集混合。".into(),
                ));
            }
        }
    } else if job.export_layout == "flat"
        && bdm_domain::training::RESOLUTIONS
            .into_iter()
            .any(|resolution| {
                destination
                    .join(resolution.to_string())
                    .join(".bdm-manifests/training-config.json")
                    .is_file()
            })
    {
        return Err(IngestError::StorageDetails(
            "此目录已有多分辨率副本，请为原分辨率扁平导出选择独立目录。".into(),
        ));
    }
    Ok(())
}

pub fn run(
    repo: &mut SqliteCatalog,
    job: &mut WorkflowJob,
    destination: &Path,
    cancel: &AtomicBool,
    mut report: impl FnMut(&WorkflowJob),
) -> Result<(), IngestError> {
    if !destination.is_absolute() || !matches!(job.mode.as_str(), "tags" | "caption") {
        return Err(IngestError::Storage);
    }
    job.state = "running".into();
    job.error = None;
    job.export_summary.clear();
    if job.cursor == 0 {
        job.accepted.clear();
    }
    #[cfg(feature = "freeze-diagnostics")]
    let register = crate::freeze_diagnostics::phase("export_catalog_register");
    repo.save_workflow(job)?;
    #[cfg(feature = "freeze-diagnostics")]
    drop(register);
    let result: Result<(), IngestError> = (|| {
        guard::directory(destination)?;
        let mut plan = report::Plan::build(job, destination, repo)?;
        if !job.export_fingerprint.is_empty() {
            if job.export_fingerprint != plan.fingerprint()? {
                return Err(IngestError::StorageDetails(
                    "导出内容已变化，请返回导出窗口重新检查。".into(),
                ));
            }
            job.export_fingerprint.clear();
        }
        if job.cursor > 0 {
            // A cursor is not proof that an earlier output pair still exists.
            plan.verify_checkpoint(destination, job)?;
        }
        storage(fs::create_dir_all(destination))?;
        validate_layout(job, destination)?;
        while job.cursor < job.ids.len() {
            if cancel.load(Ordering::Relaxed) {
                job.state = "paused".into();
                break;
            }
            let id = job.ids[job.cursor];
            let Some(report::Input {
                media,
                text,
                annotation_sha256,
            }) = plan.input(repo, job, job.cursor)?
            else {
                job.cursor += 1;
                continue;
            };
            let content = text.as_str();
            let base = format!("media_{id}");
            let directory = destination.join(&base);
            let image_name = format!("{base}.{}", media.current_extension());
            // The current input and a preserved manual TXT may differ. Bind
            // both so that a stale request cannot validate a resumed pair.
            let requested_text_sha256 = (!content.trim().is_empty())
                .then(|| format!("{:x}", Sha256::digest(content.as_bytes())));
            if matches!(job.export_layout.as_str(), "flat" | "multi-resolution") {
                let manifest = serde_json::json!({
                    "schema":"bdm-export-v1",
                    "media_id":id,
                    "image":image_name,
                    "sha256":media.sha256,
                    "source":media.post,
                    "current_dimensions":media.dimensions(),
                    "edit":media.edit,
                    "collections":media.collections,
                    "review":"keep",
                    "text_kind":job.mode,
                    "text_sha256":requested_text_sha256,
                    "requested_text_sha256":requested_text_sha256,
                    "requested_annotation_sha256":annotation_sha256,
                    "layout":"flat"
                });
                if job.export_layout == "multi-resolution" {
                    let original = crate::ingest::read_capped_bytes(&media.path)?;
                    if format!("{:x}", Sha256::digest(&original)) != media.sha256 {
                        return Err(IngestError::Integrity);
                    }
                    // Share the static decoder's limits. Large originals remain
                    // exportable at native size without a full decode.
                    let (_, image) = crate::ingest::decode_static_image(&original, None, 1)?;
                    drop(original);
                    let mut exported = false;
                    for resolution in bdm_domain::training::RESOLUTIONS {
                        let Ok(plan) =
                            bdm_domain::training::plan(image.width(), image.height(), resolution)
                        else {
                            continue;
                        };
                        let bytes = training_variant(&image, &plan)?;
                        let variant_name = format!("{base}.png");
                        let variant_root = destination.join(resolution.to_string());
                        let txt = variant_root.join(format!("{base}.txt"));
                        if content.trim().is_empty() && !txt.is_file() {
                            continue;
                        }
                        guard::directory(&variant_root)?;
                        storage(fs::create_dir_all(&variant_root))?;
                        let mut variant = manifest.clone();
                        variant["source_sha256"] = media.sha256.clone().into();
                        variant["image"] = variant_name.clone().into();
                        variant["sha256"] = format!("{:x}", Sha256::digest(&bytes)).into();
                        variant["current_dimensions"] = serde_json::json!(plan.output);
                        variant["training"] = serde_json::json!(plan);
                        variant["layout"] = "multi-resolution".into();
                        write_flat_pair(
                            &variant_root,
                            &base,
                            &variant_name,
                            std::io::Cursor::new(&bytes),
                            content,
                            &variant,
                        )?;
                        exported = true;
                    }
                    if !exported {
                        return Err(IngestError::StorageDetails(format!(
                            "图片 {id} 不满足任何训练档位的尺寸下限；原文件未修改。"
                        )));
                    }
                } else {
                    // Default export is an exact copy, independent of automatic
                    // crop tier and the resolution used by the eventual trainer.
                    write_flat_pair(
                        destination,
                        &base,
                        &image_name,
                        storage(fs::File::open(&media.path))?,
                        content,
                        &manifest,
                    )?;
                }
                job.accepted.insert(id);
                job.cursor += 1;
                repo.save_workflow(job)?;
                report(job);
                continue;
            }
            let manifest = serde_json::json!({"schema":"bdm-export-v1","media_id":id,"image":image_name,"sha256":media.sha256,"source":media.post,"current_dimensions":media.dimensions(),"edit":media.edit,"collections":media.collections,"review":"keep","text_kind":job.mode,"text_sha256":requested_text_sha256,"requested_text_sha256":requested_text_sha256,"requested_annotation_sha256":annotation_sha256});
            guard::directory(&directory)?;
            storage(fs::create_dir_all(&directory))?;
            write_managed_pair(
                &directory,
                &base,
                &image_name,
                storage(fs::File::open(&media.path))?,
                content,
                &manifest,
                &directory.join("manifest.json"),
            )?;
            job.accepted.insert(id);
            job.cursor += 1;
            repo.save_workflow(job)?;
            report(job);
        }
        if job.cursor == job.ids.len() {
            annotations::write_index(repo, job, destination, &mut plan)?;
            if job.export_layout == "flat" && !job.accepted.is_empty() {
                write_training_config(destination, 1024, false)?;
            } else if job.export_layout == "multi-resolution" {
                for resolution in bdm_domain::training::RESOLUTIONS {
                    let variant = destination.join(resolution.to_string());
                    if variant.is_dir() {
                        write_training_config(&variant, resolution, true)?;
                    }
                }
            }
            plan.finish(destination, job)?;
            job.state = "completed".into();
        }
        Ok(())
    })();
    if let Err(error) = &result {
        job.state = if matches!(error, IngestError::DiskFull)
            || matches!(error, IngestError::StorageDetails(reason) if reason == WAIT_SPACE)
        {
            "paused"
        } else {
            "failed"
        }
        .into();
        job.error = Some(error.to_string());
    }
    repo.save_workflow(job)?;
    report(job);
    result
}

fn write_training_config(
    destination: &Path,
    resolution: u32,
    fixed_geometry: bool,
) -> Result<(), IngestError> {
    let mut dimensions = Vec::new();
    for entry in storage(fs::read_dir(destination))? {
        let path = storage(entry)?.path();
        if !path.is_file() || !is_image_path(&path) {
            continue;
        }
        guard::open(&path)?.ok_or(IngestError::Integrity)?;
        guard::open(&path.with_extension("txt"))?;
        let (w, h) = storage(image::image_dimensions(&path))?;
        if fixed_geometry {
            let plan = bdm_domain::training::plan(w, h, resolution).map_err(|reason| {
                IngestError::StorageDetails(format!("训练配置未生成：{}：{reason}", path.display()))
            })?;
            if plan.resized != [w, h] || plan.output != [w, h] {
                return Err(IngestError::StorageDetails(format!(
                    "训练配置未生成：{} 尚未对齐 32／当前分辨率上限。",
                    path.display()
                )));
            }
        }
        dimensions.push([w, h]);
    }
    if dimensions.is_empty() {
        return Ok(());
    }
    dimensions.sort_unstable();
    let image_dir = serde_json::to_string(&destination.to_string_lossy().replace('\\', "/"))
        .map_err(|_| IngestError::Storage)?;
    let max_bucket = dimensions
        .iter()
        .flatten()
        .copied()
        .max()
        .unwrap_or(resolution)
        .max(resolution);
    let policy = if fixed_geometry {
        "Validated training variants; no further geometry change with this config."
    } else {
        "Native-size flat export. This 1024 training reference may resize/crop in the trainer; exported images are unchanged."
    };
    let config = format!("# Generated by Booru Dataset Manager.\n# {policy}\n[general]\ncaption_extension = \".txt\"\nshuffle_caption = false\n\n[[datasets]]\nresolution = [{resolution}, {resolution}]\nenable_bucket = true\nbucket_no_upscale = true\nbucket_reso_steps = 32\nmin_bucket_reso = 576\nmax_bucket_reso = {max_bucket}\n\n[[datasets.subsets]]\nimage_dir = {image_dir}\nnum_repeats = 1\nrandom_crop = false\nflip_aug = false\ncolor_aug = false\n");
    let config_path = destination.join("dataset.toml");
    let manifest_directory = destination.join(".bdm-manifests");
    guard::directory(&manifest_directory)?;
    storage(fs::create_dir_all(&manifest_directory))?;
    let manifest_path = manifest_directory.join("training-config.json");
    guard::open(&manifest_path)?;
    if guard::open(&config_path)?.is_some() {
        let existing = storage(fs::read(&config_path))?;
        if existing != config.as_bytes() {
            let previous: serde_json::Value =
                storage(serde_json::from_slice(&storage(fs::read(&manifest_path))?))?;
            if previous["sha256"].as_str()
                != Some(format!("{:x}", Sha256::digest(&existing)).as_str())
            {
                return Err(IngestError::Integrity);
            }
        }
    }
    atomic_write(&config_path, config.as_bytes())?;
    let manifest = serde_json::json!({"schema":"bdm-training-32-v1","sha256":format!("{:x}",Sha256::digest(config.as_bytes())),"resolution":resolution,"dimensions":dimensions,"training_may_resize":!fixed_geometry});
    atomic_write(
        &manifest_path,
        &storage(serde_json::to_vec_pretty(&manifest))?,
    )?;
    Ok(())
}

fn is_image_path(path: &Path) -> bool {
    path.extension().and_then(|v| v.to_str()).is_some_and(|v| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "jpg" | "jpeg" | "png" | "webp" | "bmp"
        )
    })
}

fn training_variant(
    image: &image::DynamicImage,
    plan: &bdm_domain::training::TrainingCrop,
) -> Result<Vec<u8>, IngestError> {
    let resized;
    let current = if [image.width(), image.height()] == plan.resized {
        image
    } else {
        resized = image.resize_exact(
            plan.resized[0],
            plan.resized[1],
            image::imageops::FilterType::Lanczos3,
        );
        &resized
    };
    let cropped;
    let output = if plan.resized == plan.output && plan.offset == [0, 0] {
        current
    } else {
        cropped = current.crop_imm(
            plan.offset[0],
            plan.offset[1],
            plan.output[0],
            plan.output[1],
        );
        &cropped
    };
    let mut bytes = std::io::Cursor::new(Vec::new());
    storage(output.write_to(&mut bytes, image::ImageFormat::Png))?;
    Ok(bytes.into_inner())
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<(), IngestError> {
    guard::open(path)?;
    let mut temp = storage(tempfile::NamedTempFile::new_in(
        path.parent().ok_or(IngestError::Storage)?,
    ))?;
    storage(temp.write_all(data))?;
    storage(temp.as_file().sync_all())?;
    storage(temp.persist(path))?;
    Ok(())
}

/// Flat exports contain one current image/TXT pair; existing text is immutable.
fn write_flat_pair(
    root: &Path,
    base: &str,
    image_name: &str,
    image_reader: impl Read + Seek,
    content: &str,
    manifest: &serde_json::Value,
) -> Result<(), IngestError> {
    let manifest_dir = root.join(".bdm-manifests");
    guard::directory(&manifest_dir)?;
    storage(fs::create_dir_all(&manifest_dir))?;
    write_managed_pair(
        root,
        base,
        image_name,
        image_reader,
        content,
        manifest,
        &manifest_dir.join(format!("{base}.json")),
    )
}

fn valid_image_name(base: &str, name: &str) -> bool {
    ["png", "jpg", "jpeg", "webp"]
        .into_iter()
        .any(|ext| name == format!("{base}.{ext}"))
}

fn file_sha(path: &Path) -> Result<String, IngestError> {
    let mut file = guard::open(path)?.ok_or(IngestError::Integrity)?;
    let mut digest = Sha256::new();
    storage(std::io::copy(&mut file, &mut digest))?;
    Ok(format!("{:x}", digest.finalize()))
}

fn cleanup_export_images(
    root: &Path,
    base: &str,
    previous: Option<&serde_json::Value>,
    next: &serde_json::Value,
) -> Result<(), IngestError> {
    let name = next["image"].as_str().ok_or(IngestError::Integrity)?;
    if !valid_image_name(base, name)
        || file_sha(&root.join(name))? != next["sha256"].as_str().ok_or(IngestError::Integrity)?
    {
        return Err(IngestError::Integrity);
    }
    if let Some(old) = previous {
        let old_name = old["image"].as_str().ok_or(IngestError::Integrity)?;
        if !valid_image_name(base, old_name)
            || old["media_id"] != next["media_id"]
            || old["source"] != next["source"]
        {
            return Err(IngestError::Integrity);
        }
        let old_path = root.join(old_name);
        if old_name != name && old_path.is_file() {
            if file_sha(&old_path)? != old["sha256"].as_str().ok_or(IngestError::Integrity)? {
                return Err(IngestError::Integrity);
            }
            storage(fs::remove_file(old_path))?;
        }
    }
    // Legacy backups are read only as cleanup evidence. Never create new ones.
    let backups = root.join(".bdm-manifests/replaced-images");
    if backups.is_dir() {
        for entry in storage(fs::read_dir(&backups))? {
            let entry = storage(entry)?;
            if !storage(entry.file_type())?.is_file() {
                continue;
            }
            let filename = entry.file_name();
            let Some((sha, image)) = filename.to_str().and_then(|v| v.split_once('-')) else {
                continue;
            };
            let Some(image) = image.strip_suffix(".bak") else {
                continue;
            };
            if sha.len() == 64
                && sha.bytes().all(|v| v.is_ascii_hexdigit())
                && valid_image_name(base, image)
            {
                if file_sha(&entry.path())? != sha {
                    return Err(IngestError::Integrity);
                }
                storage(fs::remove_file(entry.path()))?;
            }
        }
        if storage(fs::read_dir(&backups))?.next().is_none() {
            storage(fs::remove_dir(backups))?;
        }
    }
    Ok(())
}

/// A metadata intent makes image replacement restartable without storing old
/// image bytes. It covers both same-name PNG updates and JPEG->PNG migration.
fn recover_export_update(
    root: &Path,
    base: &str,
    manifest_path: &Path,
    intent: &Path,
) -> Result<(), IngestError> {
    if !intent.is_file() {
        return Ok(());
    }
    let pending: serde_json::Value = storage(serde_json::from_slice(&storage(fs::read(intent))?))?;
    let old = &pending["previous"];
    let mut next = pending["next"].clone();
    let old_name = old["image"].as_str().ok_or(IngestError::Integrity)?;
    let next_name = next["image"].as_str().ok_or(IngestError::Integrity)?;
    if !valid_image_name(base, old_name)
        || !valid_image_name(base, next_name)
        || old["media_id"] != next["media_id"]
        || old["source"] != next["source"]
    {
        return Err(IngestError::Integrity);
    }
    let existing: serde_json::Value =
        storage(serde_json::from_slice(&storage(fs::read(manifest_path))?))?;
    let same_image = |receipt: &serde_json::Value| {
        ["media_id", "source", "image", "sha256"]
            .into_iter()
            .all(|key| existing[key] == receipt[key])
    };
    if !same_image(old) && !same_image(&next) {
        return Err(IngestError::Integrity);
    }
    let new_path = root.join(next_name);
    if new_path.is_file()
        && file_sha(&new_path)? == next["sha256"].as_str().ok_or(IngestError::Integrity)?
    {
        cleanup_export_images(root, base, Some(old), &next)?;
        let text = root.join(format!("{base}.txt"));
        if text.is_file() {
            let actual = file_sha(&text)?;
            if next["text_sha256"].as_str() != Some(actual.as_str()) {
                next["text_kind"] = "unknown".into();
            }
            next["text_sha256"] = actual.into();
        }
        atomic_write(manifest_path, &storage(serde_json::to_vec(&next))?)?;
    } else {
        // No image promotion occurred: discard only metadata and retry.
        if file_sha(&root.join(old_name))?
            != old["sha256"].as_str().ok_or(IngestError::Integrity)?
            || (old_name != next_name && new_path.exists())
        {
            return Err(IngestError::Integrity);
        }
    }
    storage(fs::remove_file(intent))?;
    Ok(())
}

fn write_managed_pair(
    root: &Path,
    base: &str,
    image_name: &str,
    mut image_reader: impl Read + Seek,
    content: &str,
    manifest: &serde_json::Value,
    manifest_path: &Path,
) -> Result<(), IngestError> {
    guard::pair(root, base, manifest_path)?;
    let expected_image_sha = manifest["sha256"].as_str().ok_or(IngestError::Integrity)?;
    let mut digest = Sha256::new();
    let image_len = storage(std::io::copy(&mut image_reader, &mut digest))?;
    if !valid_image_name(base, image_name)
        || format!("{:x}", digest.finalize()) != expected_image_sha
    {
        return Err(IngestError::Integrity);
    }
    let metadata_dir = root.join(".bdm-manifests");
    storage(fs::create_dir_all(&metadata_dir))?;
    let intent = metadata_dir.join(format!("{base}.image-update.json"));
    recover_export_update(root, base, manifest_path, &intent)?;
    let image_path = root.join(image_name);
    let text_path = root.join(format!("{base}.txt"));
    let prior_manifest = if manifest_path.is_file() {
        Some(storage(serde_json::from_slice::<serde_json::Value>(
            &storage(fs::read(manifest_path))?,
        ))?)
    } else {
        None
    };
    if let Some(previous) = &prior_manifest {
        let old_name = previous["image"].as_str().ok_or(IngestError::Integrity)?;
        if !valid_image_name(base, old_name)
            || previous["media_id"] != manifest["media_id"]
            || previous["source"] != manifest["source"]
        {
            return Err(IngestError::Integrity);
        }
        if old_name != image_name
            && root.join(old_name).is_file()
            && file_sha(&root.join(old_name))?
                != previous["sha256"].as_str().ok_or(IngestError::Integrity)?
        {
            return Err(IngestError::Integrity);
        }
    }
    for ext in ["png", "jpg", "jpeg", "webp"] {
        let name = format!("{base}.{ext}");
        if name != image_name
            && root.join(&name).exists()
            && !prior_manifest
                .as_ref()
                .is_some_and(|p| p["image"].as_str() == Some(name.as_str()))
        {
            return Err(IngestError::Integrity);
        }
    }
    let existing_sha = if image_path.is_file() {
        Some(file_sha(&image_path)?)
    } else {
        None
    };
    if let Some(sha) = &existing_sha {
        if sha != expected_image_sha
            && !prior_manifest.as_ref().is_some_and(|p| {
                p["image"].as_str() == Some(image_name)
                    && p["sha256"].as_str() == Some(sha.as_str())
            })
        {
            return Err(IngestError::Integrity);
        }
    }
    let mut next = manifest.clone();
    let write_text = !storage(text_path.try_exists())?;
    if !write_text {
        let actual = file_sha(&text_path)?;
        next["text_preserved"] = true.into();
        let kind = prior_manifest
            .as_ref()
            .filter(|prior| prior["text_sha256"].as_str() == Some(actual.as_str()))
            .and_then(|prior| prior["text_kind"].as_str())
            .unwrap_or("unknown");
        next["text_kind"] = kind.into();
        next["text_sha256"] = actual.into();
    } else if content.trim().is_empty() {
        return Err(IngestError::Integrity);
    }
    let write_image = existing_sha.as_deref() != Some(expected_image_sha);
    let receipt = (prior_manifest.as_ref() != Some(&next))
        .then(|| storage(serde_json::to_vec(&next)))
        .transpose()?;
    let intent_bytes = prior_manifest
        .as_ref()
        .map(|previous| {
            storage(serde_json::to_vec(
                &serde_json::json!({"previous":previous,"next":next}),
            ))
        })
        .transpose()?;

    // Admission precedes any new image, TXT, update intent or receipt. Retain
    // the old image's allocation until cleanup; never anticipate its deletion.
    let lease = budget(crate::volume_budget::reserve_files(
        root,
        &metadata_dir,
        &[
            if write_text { content.len() as u64 } else { 0 },
            if write_image { image_len } else { 0 },
            receipt.as_ref().map_or(0, |bytes| bytes.len() as u64),
            intent_bytes.as_ref().map_or(0, |bytes| bytes.len() as u64),
        ],
    ))?;
    // Stream native images and recheck the staged copy before creating any
    // visible TXT or update intent. A source changed mid-copy cannot publish.
    let mut staged_image = None;
    if write_image {
        storage(image_reader.rewind())?;
        let mut temp = storage(tempfile::NamedTempFile::new_in(root))?;
        #[cfg(feature = "freeze-diagnostics")]
        let copy = crate::freeze_diagnostics::phase("export_image_copy");
        let copied = storage(std::io::copy(&mut image_reader.take(image_len), &mut temp))?;
        #[cfg(feature = "freeze-diagnostics")]
        drop(copy);
        #[cfg(feature = "freeze-diagnostics")]
        let sync = crate::freeze_diagnostics::phase("export_image_sync");
        storage(temp.as_file().sync_all())?;
        #[cfg(feature = "freeze-diagnostics")]
        drop(sync);
        #[cfg(feature = "freeze-diagnostics")]
        let _hash = crate::freeze_diagnostics::phase("export_image_sha");
        if copied != image_len || file_sha(temp.path())? != expected_image_sha {
            return Err(IngestError::Integrity);
        }
        staged_image = Some(temp);
    }
    if write_text {
        let mut temp = storage(tempfile::NamedTempFile::new_in(root))?;
        storage(temp.write_all(content.as_bytes()))?;
        #[cfg(feature = "freeze-diagnostics")]
        let sync = crate::freeze_diagnostics::phase("export_txt_sync");
        storage(temp.as_file().sync_all())?;
        #[cfg(feature = "freeze-diagnostics")]
        drop(sync);
        budget(lease.check(root))?;
        storage(temp.persist_noclobber(&text_path).map_err(|e| e.error))?;
    }
    if let Some(bytes) = intent_bytes {
        budget(lease.check(root))?;
        atomic_write(&intent, &bytes)?;
    }
    if let Some(temp) = staged_image {
        budget(lease.check(root))?;
        if existing_sha.is_some() {
            if file_sha(&image_path)?.as_str()
                != existing_sha.as_deref().ok_or(IngestError::Integrity)?
            {
                return Err(IngestError::Integrity);
            }
            storage(temp.persist(&image_path).map_err(|e| e.error))?;
        } else {
            storage(temp.persist_noclobber(&image_path).map_err(|e| e.error))?;
        }
    }
    budget(lease.check(root))?;
    cleanup_export_images(root, base, prior_manifest.as_ref(), &next)?;
    if let Some(bytes) = receipt {
        atomic_write(manifest_path, &bytes)?;
    }
    if intent.is_file() {
        storage(fs::remove_file(intent))?;
    }
    Ok(())
}
