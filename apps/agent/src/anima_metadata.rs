use bdm_domain::{dataset_recipe::ContentHash, dataset_split::Partition};
use bdm_infrastructure::export::anima_metadata::convert;
use std::{error::Error, path::Path};

const USAGE: &str = "Usage: bdm anima-metadata --frozen-export ABS_DIR --manifest-sha256 SHA256 --partition train|validation --output ABS_FILE.json";

pub(crate) fn run(mut args: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let (mut root, mut manifest, mut partition, mut output) = (None, None, None, None);
    while let Some(flag) = args.next() {
        let slot = match flag.as_str() {
            "--frozen-export" => &mut root,
            "--manifest-sha256" => &mut manifest,
            "--partition" => &mut partition,
            "--output" => &mut output,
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
    let output = output.ok_or(USAGE)?;
    let receipt = convert(Path::new(&root), digest, partition, Path::new(&output))?;
    println!("{}", serde_json::to_string(&receipt)?);
    Ok(())
}
