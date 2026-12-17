//! Read caller-frozen manifests and plan reproducible assignments, without a catalog.
use crate::dataset_split::bounded_vec;
use bdm_domain::{
    dataset_recipe::{plan_recipe, ManifestAsset, Plan, Recipe, RECIPE_ALGORITHM},
    dataset_split::{Partition, SPLIT_ALGORITHM},
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
};

const RECIPE_BYTES: u64 = 64 * 1024;
const MANIFEST_BYTES: u64 = 640 * 1024 * 1024;
const MAX_ASSETS: usize = 1_000_000;
const MAX_LINKS: usize = 4_000_000;
const USAGE: &str = "Usage: bdm dataset-recipe --recipe FILE|- --manifest FILE|- (only one stdin)";

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
enum ManifestSchema {
    #[serde(rename = "bdm-frozen-manifest-v1")]
    V1,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: ManifestSchema,
    manifest_id: String,
    #[serde(deserialize_with = "bounded_vec::<_, _, MAX_ASSETS>")]
    assets: Vec<ManifestAsset>,
    #[serde(deserialize_with = "bounded_vec::<_, _, MAX_LINKS>")]
    links: Vec<[i64; 2]>,
}

#[derive(Serialize)]
struct Report {
    schema: &'static str,
    recipe_algorithm: &'static str,
    split_algorithm: &'static str,
    recipe_sha256: String,
    manifest_schema: ManifestSchema,
    manifest_id: String,
    manifest_sha256: String,
    recipe: Recipe,
    train_count: usize,
    validation_count: usize,
    #[serde(flatten)]
    plan: Plan,
}

pub(crate) fn run(mut args: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let mut recipe = None;
    let mut manifest = None;
    while let Some(flag) = args.next() {
        let target = match flag.as_str() {
            "--recipe" => &mut recipe,
            "--manifest" => &mut manifest,
            _ => return Err(USAGE.into()),
        };
        if target.is_some() {
            return Err(USAGE.into());
        }
        *target = Some(args.next().ok_or(USAGE)?);
    }
    let recipe = recipe.ok_or(USAGE)?;
    let manifest = manifest.ok_or(USAGE)?;
    if recipe == "-" && manifest == "-" {
        return Err(USAGE.into());
    }
    let open = |path: &str| -> io::Result<Box<dyn Read>> {
        if path == "-" {
            Ok(Box::new(io::stdin().lock()))
        } else {
            Ok(Box::new(File::open(path)?))
        }
    };
    write_report(open(&recipe)?, open(&manifest)?, io::stdout().lock())
}

fn write_report(
    recipe: impl Read,
    manifest: impl Read,
    output: impl Write,
) -> Result<(), Box<dyn Error>> {
    let (recipe, recipe_sha256) = read_hashed::<Recipe>(recipe, RECIPE_BYTES, "recipe")?;
    let (manifest, manifest_sha256) =
        read_hashed::<Manifest>(manifest, MANIFEST_BYTES, "manifest")?;
    if manifest.manifest_id.trim().is_empty()
        || manifest.manifest_id.len() > 128
        || manifest.manifest_id.chars().any(char::is_control)
    {
        return Err("Manifest ID must be 1 to 128 bytes with no control characters".into());
    }
    let plan = plan_recipe(&recipe, manifest.assets, manifest.links)?;
    let validation_count = plan
        .assignments
        .iter()
        .filter(|item| item.split.partition == Partition::Validation)
        .count();
    let report = Report {
        schema: "bdm-dataset-recipe-plan-v1",
        recipe_algorithm: RECIPE_ALGORITHM,
        split_algorithm: SPLIT_ALGORITHM,
        recipe_sha256,
        manifest_schema: manifest.schema,
        manifest_id: manifest.manifest_id,
        manifest_sha256,
        recipe,
        train_count: plan.assignments.len() - validation_count,
        validation_count,
        plan,
    };
    let mut output = BufWriter::new(output);
    serde_json::to_writer(&mut output, &report)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

fn read_hashed<T: DeserializeOwned>(
    input: impl Read,
    cap: u64,
    kind: &str,
) -> Result<(T, String), Box<dyn Error>> {
    let mut stream = BufReader::new(DigestReader(input.take(cap + 1), Sha256::new()));
    let parsed = serde_json::from_reader(&mut stream);
    let DigestReader(bytes, digest) = stream.into_inner();
    if bytes.limit() == 0 {
        return Err(format!("Dataset {kind} exceeds {cap} bytes").into());
    }
    let value = parsed.map_err(|error| {
        format!(
            "Invalid dataset {kind} at line {}, column {}",
            error.line(),
            error.column()
        )
    })?;
    Ok((value, format!("{:x}", digest.finalize())))
}

struct DigestReader<R>(R, Sha256);

impl<R: Read> Read for DigestReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let count = self.0.read(bytes)?;
        self.1.update(&bytes[..count]);
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_limit_includes_trailing_whitespace_and_sha_is_exact() {
        let input = b"{\"valid\":true}\n";
        let (_, sha) =
            read_hashed::<serde_json::Value>(&input[..], input.len() as u64, "test").unwrap();
        assert_eq!(sha, format!("{:x}", Sha256::digest(input)));
        assert!(
            read_hashed::<serde_json::Value>(&input[..], input.len() as u64 - 1, "test")
                .unwrap_err()
                .to_string()
                .contains("exceeds")
        );
    }
}
