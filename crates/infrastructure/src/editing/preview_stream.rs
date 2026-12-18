//! Windows source preview has no staging pathname, file, ACL or deletion step.
//! Only eligible transports can open a stream. The caller verifies its digest.
use super::{AtomicBool, IngestError, MediaProvider, Ordering, StoredMedia};
use bdm_ports::CatalogError;
use std::io::Read;

const MAX: usize = 64 << 20;

pub(super) fn read(
    media: &StoredMedia,
    provider: &dyn MediaProvider,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, IngestError> {
    if media.post.file_size > MAX as u64 {
        return Err(IngestError::InvalidMedia);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(IngestError::Cancelled);
    }
    let response = provider.open_preview_stream(&media.post, cancel)?;
    collect(response, media.post.file_size as usize, MAX, cancel)
}

fn collect(
    mut reader: impl Read,
    expected: usize,
    maximum: usize,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, IngestError> {
    if expected > maximum {
        return Err(IngestError::InvalidMedia);
    }
    let budget = if expected == 0 { maximum } else { expected };
    let mut bytes = Vec::new();
    let mut chunk = [0; 32 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(IngestError::Cancelled);
        }
        // Read at most one byte beyond the remaining budget to discriminate
        // EOF from a lying server. Never allocate or expose the excess byte.
        let window = chunk.len().min(budget - bytes.len() + 1);
        let n = reader
            .read(&mut chunk[..window])
            .map_err(|_| CatalogError::Network)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(IngestError::Cancelled);
        }
        if n == 0 {
            break;
        }
        let used = bytes.len() + n;
        if used > budget {
            return Err(IngestError::InvalidMedia);
        }
        if used > bytes.capacity() {
            let capacity = used.max(bytes.capacity().saturating_mul(2)).min(budget);
            bytes
                .try_reserve_exact(capacity - bytes.len())
                .map_err(|_| IngestError::Storage)?;
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
    if bytes.is_empty() || (expected != 0 && bytes.len() != expected) {
        return Err(IngestError::Integrity);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_stream_rejects_short_overlong_empty_and_unknown_oversize_bodies() {
        let flag = AtomicBool::new(false);
        let read = |b: &[u8], expected, max| collect(b, expected, max, &flag);
        assert_eq!(read(b"abc", 3, 3).unwrap(), b"abc");
        assert_eq!(read(b"abc", 0, 3).unwrap(), b"abc");
        assert!(matches!(read(b"ab", 3, 4), Err(IngestError::Integrity)));
        assert!(matches!(
            read(b"abcd", 3, 4),
            Err(IngestError::InvalidMedia)
        ));
        assert!(matches!(
            read(b"abcd", 0, 3),
            Err(IngestError::InvalidMedia)
        ));
        assert!(matches!(read(b"", 0, 3), Err(IngestError::Integrity)));
    }

    #[test]
    fn preview_stream_drops_partial_body_on_mid_read_cancel() {
        struct Stop<'a>(&'a AtomicBool);
        impl Read for Stop<'_> {
            fn read(&mut self, dst: &mut [u8]) -> std::io::Result<usize> {
                dst[0] = 1;
                self.0.store(true, Ordering::Relaxed);
                Ok(1)
            }
        }
        let cancel = AtomicBool::new(false);
        assert!(matches!(
            collect(Stop(&cancel), 1, 4, &cancel),
            Err(IngestError::Cancelled)
        ));
    }
}
