use thiserror::Error;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MediaId(pub i64);

/// Content identity, independent of provider, path and user-visible media ID.
/// A matching digest and length identify candidates, not permission to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlobId {
    sha256: [u8; 32],
    bytes: std::num::NonZeroU64,
}

impl BlobId {
    pub fn from_sha256_hex(hex: &str, bytes: u64) -> Option<Self> {
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut sha256 = [0; 32];
        for (i, octet) in sha256.iter_mut().enumerate() {
            *octet = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Self {
            sha256,
            bytes: std::num::NonZeroU64::new(bytes)?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dimensions {
    pub width: u32,
    pub height: u32,
}
impl Dimensions {
    pub const MINIMUM_SIDE: u32 = 800;
    pub fn meets_minimum(self) -> bool {
        self.width >= 800 && self.height >= 800
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DimensionDecision {
    Accept(Dimensions),
    RejectTooSmall(Dimensions),
    Unknown,
}
pub fn gate_dimensions(d: Option<Dimensions>) -> DimensionDecision {
    match d {
        Some(x) if x.meets_minimum() => DimensionDecision::Accept(x),
        Some(x) => DimensionDecision::RejectTooSmall(x),
        None => DimensionDecision::Unknown,
    }
}

/// Normalized original-media type, established from provider metadata or file decoding.
/// A thumbnail, filename extension or the first decoded frame is not proof of a static image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    StaticImage,
    Gif,
    AnimatedImage,
    Video,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaTypeDecision {
    Accept,
    SkipGif,
    SkipAnimation,
    SkipVideo,
    Unknown,
}

/// Default acquisition policy: only confirmed static images are eligible.
pub fn gate_media_type(media_type: MediaType) -> MediaTypeDecision {
    match media_type {
        MediaType::StaticImage => MediaTypeDecision::Accept,
        MediaType::Gif => MediaTypeDecision::SkipGif,
        MediaType::AnimatedImage => MediaTypeDecision::SkipAnimation,
        MediaType::Video => MediaTypeDecision::SkipVideo,
        MediaType::Unknown => MediaTypeDecision::Unknown,
    }
}
#[derive(Debug, Error, PartialEq, Eq)]
pub enum MediaError {
    #[error("dimensions unknown; review or explicit override required")]
    UnknownDimensions,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn minimum_is_inclusive_for_both_dimensions() {
        assert!(Dimensions {
            width: 800,
            height: 800
        }
        .meets_minimum());
        assert!(!Dimensions {
            width: 799,
            height: 1000
        }
        .meets_minimum());
        assert!(!Dimensions {
            width: 1000,
            height: 799
        }
        .meets_minimum());
    }
    #[test]
    fn unknown_is_not_accepted() {
        assert_eq!(gate_dimensions(None), DimensionDecision::Unknown);
    }

    #[test]
    fn only_confirmed_static_images_pass_the_default_type_gate() {
        assert_eq!(
            gate_media_type(MediaType::StaticImage),
            MediaTypeDecision::Accept
        );
        for (media_type, expected) in [
            (MediaType::Gif, MediaTypeDecision::SkipGif),
            (MediaType::AnimatedImage, MediaTypeDecision::SkipAnimation),
            (MediaType::Video, MediaTypeDecision::SkipVideo),
            (MediaType::Unknown, MediaTypeDecision::Unknown),
        ] {
            assert_eq!(gate_media_type(media_type), expected);
            assert_ne!(gate_media_type(media_type), MediaTypeDecision::Accept);
        }
    }

    #[test]
    fn content_identity_checks_both_sha256_and_byte_length() {
        let digest = "ab".repeat(32);
        let id = BlobId::from_sha256_hex(&digest, 123).unwrap();
        assert_eq!(
            BlobId::from_sha256_hex(&digest.to_uppercase(), 123),
            Some(id)
        );
        assert_ne!(BlobId::from_sha256_hex(&digest, 124), Some(id));
        assert_ne!(BlobId::from_sha256_hex(&"bb".repeat(32), 123), Some(id));
        assert!(BlobId::from_sha256_hex(&digest, 0).is_none());
        for malformed in ["ab".repeat(16), "+a".repeat(32), "啊".repeat(21) + "a"] {
            assert!(BlobId::from_sha256_hex(&malformed, 123).is_none());
        }
    }
}
