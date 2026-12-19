//! Explicit metadata-only CLI; never exposed on the automatic MCP tool surface.
use bdm_infrastructure::danbooru::standard::Dictionary;
use std::path::PathBuf;
pub(super) fn run(
    mut args: impl Iterator<Item = String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let op = args
        .next()
        .ok_or("Expected status, lookup, sync, or abandon")?;
    let (mut root, mut name, mut pages, mut writes, mut full) = (None, None, None, false, false);
    while let Some(k) = args.next() {
        match k.as_str() {
            "--root" if root.is_none() => {
                root = Some(PathBuf::from(args.next().ok_or("Missing root")?))
            }
            "--name" if name.is_none() && op == "lookup" => {
                name = Some(args.next().ok_or("Missing name")?)
            }
            "--pages" if pages.is_none() && op == "sync" => {
                pages = Some(args.next().ok_or("Missing page limit")?.parse::<usize>()?)
            }
            "--allow-writes" if !writes && matches!(op.as_str(), "sync" | "abandon") => {
                writes = true
            }
            "--full" if !full && op == "sync" => full = true,
            _ => return Err("Invalid or duplicate dictionary option".into()),
        }
    }
    let root = root.ok_or("Missing --root ABS_APP_DIR")?;
    if !root.is_absolute() || !root.is_dir() {
        return Err("Pass an existing absolute application directory".into());
    }
    match op.as_str() {
        "status" => println!(
            "{}",
            serde_json::to_string(&Dictionary::open(&root, false)?.progress()?)?
        ),
        "lookup" => println!(
            "{}",
            serde_json::to_string(
                &Dictionary::open(&root, false)?.lookup(&name.ok_or("Missing --name TAG")?)?
            )?
        ),
        "sync" if writes && (1..=32).contains(&pages.unwrap_or(1)) => println!(
            "{}",
            serde_json::to_string(&Dictionary::open(&root, true)?.sync(pages.unwrap_or(1), full)?)?
        ),
        "abandon" if writes => {
            let mut d = Dictionary::open(&root, true)?;
            d.abandon_staging()?;
            println!("{}", serde_json::to_string(&d.progress()?)?)
        }
        _ => {
            return Err("sync/abandon require --allow-writes, and sync accepts 1..32 pages".into())
        }
    }
    Ok(())
}
