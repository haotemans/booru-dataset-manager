//! Explicit offline entry points, separated from the catalog/write command table.
use bdm_infrastructure::export::offline_snapshot::{create, verify};
use std::{error::Error, path::Path};

const USAGE: &str = "Usage: bdm snapshot-create --approved-export ABS_DIR --store ABS_DIR\n       bdm snapshot-verify --store ABS_DIR --snapshot SHA256";

pub(crate) fn run(
    operation: &str,
    mut args: impl Iterator<Item = String>,
) -> Result<(), Box<dyn Error>> {
    let mut export = None;
    let mut store = None;
    let mut snapshot = None;
    while let Some(flag) = args.next() {
        let target = match flag.as_str() {
            "--approved-export" if operation == "snapshot-create" => &mut export,
            "--snapshot" if operation == "snapshot-verify" => &mut snapshot,
            "--store" => &mut store,
            _ => return Err(USAGE.into()),
        };
        if target.is_some() {
            return Err(USAGE.into());
        }
        *target = Some(args.next().ok_or(USAGE)?);
    }
    let store = store.ok_or(USAGE)?;
    let result = if operation == "snapshot-create" {
        create(Path::new(&export.ok_or(USAGE)?), Path::new(&store))?
    } else {
        let hash = serde_json::from_value(serde_json::Value::String(snapshot.ok_or(USAGE)?))?;
        verify(Path::new(&store), hash)?
    };
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}
