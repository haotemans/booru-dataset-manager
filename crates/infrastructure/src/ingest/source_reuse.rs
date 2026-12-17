//! A historical provider binding is not proof of a healthy original.
//! This check runs before either the download-free path or a raced promotion
//! can change a collection, artist scope or text sidecar.
use super::{
    local_preflight, pixiv_without_source_md5, storage, IngestError, SourcePost, SqliteCatalog,
    StoredMedia,
};
use md5::{Digest, Md5};
use sha2::Sha256;
use std::{fs::File, io::Read};

pub(super) fn verify(
    repo: &SqliteCatalog,
    media: &StoredMedia,
    source: &SourcePost,
    post: &SourcePost,
    incoming: Option<&[u8]>,
) -> Result<(), IngestError> {
    let same_source = if pixiv_without_source_md5(post) {
        post.file_url.is_some() && post.file_url == source.file_url
    } else {
        post.md5 == source.md5
    };
    if !same_source
        || source.is_deleted
        || post.is_deleted
        || source.image_width != media.post.image_width
        || source.image_height != media.post.image_height
        || post.image_width != source.image_width
        || post.image_height != source.image_height
        || post.file_ext != source.file_ext
    {
        return Err(IngestError::Integrity);
    }
    // has_source has no destination argument. Use the registered library,
    // not the next job's download directory, and validate its managed layout.
    let root = media
        .path
        .ancestors()
        .nth(3)
        .ok_or(IngestError::Integrity)?;
    let expected = media.source_digest().ok_or(IngestError::Integrity)?;
    if media.training_master.is_some() {
        let source_len = media.post.file_size;
        crate::agent::recycle::require_active(&repo.connection, media.id)?;
        super::publication::target(media)?;
        if !(1..=64 * 1024 * 1024).contains(&source_len)
            || [post.file_size, source.file_size]
                .into_iter()
                .any(|n| n != 0 && n != source_len)
            || storage(repo.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM deletion_journal WHERE media_id=?1)",
                [media.id],
                |row| row.get::<_, bool>(0),
            ))?
            || incoming.is_some_and(|bytes| {
                bytes.len() as u64 != source_len
                    || format!("{:x}", Sha256::digest(bytes)) != expected
                    || format!("{:x}", Md5::digest(bytes)) != source.md5
            })
        {
            return Err(IngestError::Integrity);
        }
        return super::training_master::verify(media, &media.path);
    }
    let path = local_preflight::managed_source(repo, root, media, expected, &source.md5)?;
    let mut file = storage(File::open(path))?;
    let len = storage(file.metadata())?.len();
    if !(1..=64 * 1024 * 1024).contains(&len)
        || [post.file_size, source.file_size, media.post.file_size]
            .into_iter()
            .any(|n| n != 0 && n != len)
        || incoming.is_some_and(|bytes| bytes.len() as u64 != len)
    {
        return Err(IngestError::Integrity);
    }

    // Source SHA-256 is authoritative. MD5 only cross-checks the v7 lookup
    // key (including legacy records with no separate source hash). If another
    // importer won during this download, also compare the actual rival bytes.
    let mut sha = Sha256::new();
    let mut md5 = Md5::new();
    let mut buffer = [0u8; 16 * 1024];
    let mut offset = 0;
    while offset < len as usize {
        let end = (offset + buffer.len()).min(len as usize);
        let chunk = &mut buffer[..end - offset];
        storage(file.read_exact(chunk))?;
        if incoming.is_some_and(|bytes| bytes[offset..end] != *chunk) {
            return Err(IngestError::Integrity);
        }
        sha.update(&*chunk);
        md5.update(&*chunk);
        offset = end;
    }
    if storage(file.read(&mut buffer[..1]))? != 0
        || format!("{:x}", sha.finalize()) != expected
        || format!("{:x}", md5.finalize()) != source.md5
    {
        return Err(IngestError::Integrity);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
