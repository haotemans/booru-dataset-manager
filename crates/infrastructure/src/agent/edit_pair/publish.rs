//! A new immutable package in a pre-existing isolated output parent. The
//! library never donates a file or hard link and there are no in-place updates.
use super::*;
use crate::{editing, ingest::publication, volume_budget};
use std::io::{BufWriter, Read, Write};

pub(super) struct Staged {
    dir: tempfile::TempDir,
    lease: volume_budget::VolumeLease,
    package: String,
    manifest_sha: String,
    image_shas: [String; 2],
}
fn write(path: &Path, image: &image::RgbImage) -> Result<String> {
    let mut writer = BufWriter::new(storage(fs::File::create_new(path))?);
    storage(image.write_to(&mut writer, image::ImageFormat::Png))?;
    storage(writer.flush())?;
    storage(writer.get_ref().sync_all())?;
    drop(writer);
    editing::hash(path)
}
pub(super) fn stage(
    store: &Path,
    plan: &Value,
    review: &Review,
    images: &pixels::Images,
    resume: bool,
) -> Result<Staged> {
    let package = format!("edit-{}", jobs::digest(&json!([plan, review])));
    if !resume
        && store
            .join(&package)
            .try_exists()
            .map_err(|_| IngestError::Storage)?
    {
        return Err(feedback(
            "idempotency_conflict",
            "This package name exists. Verify the previous output; no files replaced.",
            Some(json!({"package":package})),
        ));
    }
    let upper = images.source.as_raw().len() as u64 * 2 + (1 << 20);
    let lease = storage(volume_budget::reserve_files(
        store,
        store,
        &[upper, upper, 65536],
    ))?;
    let dir = storage(
        tempfile::Builder::new()
            .prefix(".bdm-pair-")
            .tempdir_in(store),
    )?;
    let source = write(&dir.path().join("source.png"), &images.source)?;
    let target = write(&dir.path().join("target.png"), &images.target)?;
    let row = json!({
        "schema":"bdm-edit-pair-v1",
        "source":"source.png","target":"target.png","source_sha256":source,"target_sha256":target,
        "proof":plan,"instruction_short":review.instruction_short,"instruction_long":review.instruction_long,
        "edit_types":review.edit_types,"changed_regions":review.changed_regions,"preserve":review.preserve,
        "coordinates":"shared_output_crop_xyxy_1000",
        "alignment":"identity_host_confirmed","validation":"local_checks_plus_host_review",
        "review":{"reviewer":review.reviewer,"model":review.model,"provenance":"host_reported"},
        "mask":null
    });
    let mut bytes = storage(serde_json::to_vec(&row))?;
    bytes.push(b'\n');
    let manifest_sha = sha(&bytes);
    let mut file = storage(fs::File::create_new(dir.path().join("edit_pairs.jsonl")))?;
    storage(file.write_all(&bytes))?;
    storage(file.sync_all())?;
    #[cfg(unix)]
    storage(fs::File::open(dir.path()).and_then(|d| d.sync_all()))?;
    Ok(Staged {
        dir,
        lease,
        package,
        manifest_sha,
        image_shas: [source, target],
    })
}
impl Staged {
    fn verify(&self, dir: &Path) -> Result<()> {
        if storage(fs::read_dir(dir))?.take(4).count() != 3 {
            return Err(conflict());
        }
        for (name, expected) in [
            ("source.png", &self.image_shas[0]),
            ("target.png", &self.image_shas[1]),
            ("edit_pairs.jsonl", &self.manifest_sha),
        ] {
            let mut digest = Sha256::new();
            let file = offline_snapshot::read_file(&dir.join(name))?;
            const MAX: u64 = 64 * 1024 * 1024;
            let size = storage(std::io::copy(&mut file.take(MAX + 1), &mut digest))?;
            if size > MAX || format!("{:x}", digest.finalize()) != *expected {
                return Err(conflict());
            }
        }
        Ok(())
    }

    pub(super) fn publish(
        self,
        repo: &SqliteCatalog,
        store: &Path,
        fingerprint: &str,
        ids: [i64; 2],
        resume: bool,
    ) -> Result<Value> {
        let mut receipt = json!({"package":self.package,"manifest_sha256":self.manifest_sha,
            "plan_sha256":fingerprint,"media_ids":ids,"files_exported":3,"originals_modified":false});
        if resume && storage(store.join(&self.package).try_exists())? {
            // Re-encoded both images and the approved manifest. Never trust
            // a previous attempt based only on its name or its own checksums.
            let existing = offline_snapshot::directory(&store.join(&self.package))?;
            self.verify(&existing)?;
            receipt["reused"] = json!(true);
            receipt["files_exported"] = json!(0);
            repo.audit("edit_pair_reuse", &receipt.to_string())?;
            return Ok(receipt);
        }
        self.verify(self.dir.path())?;
        // Record only the package identity, not the user's training text.
        repo.audit("edit_pair_export", &receipt.to_string())?;
        storage(self.lease.check(store))?;
        publication::promote(self.dir.path(), &store.join(&self.package))?;
        let _ = self.dir.keep();
        #[cfg(unix)]
        fs::File::open(store)
            .and_then(|d| d.sync_all())
            .map_err(|_| {
                feedback(
                    "recovery_required",
                    "Package promoted, directory sync failed; verify files and catalog.",
                    Some(receipt.clone()),
                )
            })?;
        Ok(receipt)
    }
}

#[cfg(test)]
#[test]
fn tampered_staging_is_not_promoted() {
    let store = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir_in(store.path()).unwrap();
    for file in ["source.png", "target.png", "edit_pairs.jsonl"] {
        fs::write(dir.path().join(file), b"approved bytes").unwrap();
    }
    let staged = Staged {
        dir,
        lease: volume_budget::reserve_files(store.path(), store.path(), &[1024]).unwrap(),
        package: "test".into(),
        image_shas: [sha(b"approved bytes"), sha(b"approved bytes")],
        manifest_sha: sha(b"approved bytes"),
    };
    staged.verify(staged.dir.path()).unwrap();
    fs::write(staged.dir.path().join("source.png"), b"not approved").unwrap();
    assert!(staged.verify(staged.dir.path()).is_err());
}
