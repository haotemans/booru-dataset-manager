//! Pack separately approved RGBA renders, never resample one illustration as
//! an assumed replacement for intentionally simplified small icons.
use std::{fs, io, path::Path};

pub const SIZES: [u32; 6] = [16, 32, 48, 64, 128, 256];

pub fn pack(dir: &Path) -> io::Result<Option<Vec<u8>>> {
    let files = SIZES.map(|n| dir.join(format!("{n}.png")));
    if !files.iter().any(|p| p.exists()) {
        return Ok(None);
    }
    let mut header = vec![0, 0, 1, 0, SIZES.len() as u8, 0];
    let mut data = Vec::new();
    for (edge, path) in SIZES.into_iter().zip(files) {
        let info = fs::symlink_metadata(&path)?;
        if !info.is_file() || info.len() > 1_048_576 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                path.display().to_string(),
            ));
        }
        let png = fs::read(&path)?;
        if png.len() < 33
            || &png[..16] != b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
            || png[16..20] != edge.to_be_bytes()
            || png[20..24] != edge.to_be_bytes()
            || png[24..26] != [8, 6]
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Expected a {edge}x{edge} RGBA8 PNG: {}", path.display()),
            ));
        }
        // ICO encodes a 256-pixel edge as zero.
        header.extend([edge as u8, edge as u8, 0, 0, 1, 0, 32, 0]);
        header.extend((png.len() as u32).to_le_bytes());
        header.extend(((6 + 16 * SIZES.len() + data.len()) as u32).to_le_bytes());
        data.extend(png);
    }
    header.extend(data);
    Ok(Some(header))
}
