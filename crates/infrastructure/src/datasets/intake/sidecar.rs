//! Read raw managed Caption/Tag bytes from an already checked regular file.
//! Only a genuinely missing directory entry is absent. Never hash a prefix
//! or decode UTF-8 when comparing a human-edited sidecar.
use super::{err, open_caption_input, storage, Result};
use std::{fs, io::Read, path::Path};

pub(crate) const BYTE_LIMIT: usize = 64 * 1024;

fn too_large() -> bdm_ports::IngestError {
    err(
        "sidecar_too_large",
        "The selected Caption or Tag sidecar exceeds 64 KiB. No truncated text is accepted.",
    )
}

fn read_limited(reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    storage(reader.take(BYTE_LIMIT as u64 + 1).read_to_end(&mut bytes))?;
    if bytes.len() > BYTE_LIMIT {
        return Err(too_large());
    }
    Ok(bytes)
}

pub(crate) fn optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => {
            if !storage(other)?.is_file() {
                return Err(bdm_ports::IngestError::Integrity);
            }
        }
    }
    let file = open_caption_input(path)?;
    if storage(file.metadata())?.len() > BYTE_LIMIT as u64 {
        return Err(too_large());
    }
    // The handle can still grow after metadata(); the stream cap is authoritative.
    read_limited(file).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_budget_limits_consumption_even_if_reported_length_is_stale() {
        use std::io::{Cursor, Seek};
        let limit = BYTE_LIMIT;
        for n in [0, 47, limit] {
            let expected = vec![0xfe; n]; // raw bytes, not necessarily UTF-8
            assert_eq!(read_limited(Cursor::new(&expected)).unwrap(), expected);
        }
        let mut stream = Cursor::new(vec![b'x'; limit * 2]);
        assert!(matches!(
            read_limited(&mut stream),
            Err(bdm_ports::IngestError::Feedback {
                code: "sidecar_too_large",
                ..
            })
        ));
        assert_eq!(stream.stream_position().unwrap(), limit as u64 + 1);
    }

    #[test]
    fn sidecar_budget_distinguishes_absent_empty_exact_and_oversize_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("synthetic.txt");
        assert_eq!(optional(&file).unwrap(), None);
        fs::write(&file, []).unwrap();
        assert_eq!(optional(&file).unwrap(), Some(vec![]));
        let raw = vec![0xfc; BYTE_LIMIT];
        fs::write(&file, &raw).unwrap();
        assert_eq!(optional(&file).unwrap().unwrap(), raw);
        let large = vec![b'z'; BYTE_LIMIT + 1];
        fs::write(&file, &large).unwrap();
        assert!(matches!(
            optional(&file),
            Err(bdm_ports::IngestError::Feedback {
                code: "sidecar_too_large",
                ..
            })
        ));
        assert_eq!(fs::read(&file).unwrap(), large);
    }
}
