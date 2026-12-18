//! Offline engineering preview. Does not modify or publish the source/candidate.
use bdm_infrastructure::ingest::png_projection::{with_png_projection, ProjectionStaging};
use std::{env, error::Error, fs::File, path::PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let path = args
        .next()
        .ok_or("usage: png_projection INPUT.png EXISTING_PRIVATE_STAGING_DIR")?;
    let staging = PathBuf::from(
        args.next()
            .ok_or("choose an existing private staging directory")?,
    );
    let staging = ProjectionStaging::open(&std::path::absolute(staging)?)?;
    if args.next().is_some() {
        return Err("no output path is accepted".into());
    }
    let preview = with_png_projection(File::open(path)?, &staging, |_, _| Ok(()))?;
    println!("source={:?}", preview.source);
    println!("temporary_candidate={:?}", preview.candidate);
    Ok(())
}
