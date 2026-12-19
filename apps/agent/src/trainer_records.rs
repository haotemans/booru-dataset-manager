use bdm_domain::{dataset_recipe::ContentHash, dataset_split::Partition};
use bdm_infrastructure::export::trainer_records::verify;
use std::{error::Error, path::Path};

const USAGE: &str = "Usage: bdm trainer-records --frozen-export ABS_DIR --manifest-sha256 SHA256 --partition train|validation --resolution 768|1024|1536|2048";

pub(crate) fn run(mut args: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let (mut root, mut manifest, mut partition, mut resolution) = (None, None, None, None);
    while let Some(flag) = args.next() {
        let slot = match flag.as_str() {
            "--frozen-export" => &mut root,
            "--manifest-sha256" => &mut manifest,
            "--partition" => &mut partition,
            "--resolution" => &mut resolution,
            _ => return Err(USAGE.into()),
        };
        if slot.is_some() {
            return Err(USAGE.into());
        }
        *slot = Some(args.next().ok_or(USAGE)?);
    }
    let root = root.ok_or(USAGE)?;
    let digest: ContentHash = serde_json::from_value(manifest.ok_or(USAGE)?.into())?;
    let partition: Partition = serde_json::from_value(partition.ok_or(USAGE)?.into())?;
    let resolution = resolution.ok_or(USAGE)?;
    let receipt = verify(Path::new(&root), digest, partition, resolution.parse()?)?;
    println!("{}", serde_json::to_string(&receipt)?);
    Ok(())
}
