use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::PathBuf};

pub const MAXIMUM_SHORT_SIDE: u32 = 16384;

pub fn default_minimum_short_side() -> u32 {
    crate::media::Dimensions::MINIMUM_SIDE
}

pub fn valid_minimum_short_side(value: u32) -> bool {
    (1..=MAXIMUM_SHORT_SIDE).contains(&value)
}

pub fn default_flatten_transparency() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourcePost {
    #[serde(default)]
    pub provider: crate::sources::SourceProvider,
    /// Provider upload timestamp, never inferred from the local download date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    pub id: i64,
    #[serde(default, deserialize_with = "nullable_string")]
    pub md5: String,
    pub file_url: Option<String>,
    #[serde(default, deserialize_with = "nullable_string")]
    pub file_ext: String,
    pub file_size: u64,
    pub image_width: u32,
    pub image_height: u32,
    pub tag_string: String,
    pub tag_string_artist: String,
    pub tag_string_character: String,
    #[serde(default)]
    pub tag_string_general: String,
    #[serde(default)]
    pub tag_string_copyright: String,
    #[serde(default)]
    pub tag_string_meta: String,
    pub rating: String,
    pub is_deleted: bool,
}
fn nullable_string<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

impl SourcePost {
    pub fn source_key(&self) -> Option<crate::sources::SourceItemKey> {
        crate::sources::SourceItemKey::from_post_id(self.provider, self.id)
    }

    pub fn skip_reason(&self) -> Option<&'static str> {
        self.skip_reason_with_minimum(default_minimum_short_side())
    }

    pub fn skip_reason_with_minimum(&self, minimum_short_side: u32) -> Option<&'static str> {
        if self.is_deleted || self.file_url.is_none() {
            Some("source_unavailable")
        } else if !matches!(self.file_ext.as_str(), "jpg" | "jpeg" | "png" | "webp") {
            Some("unsupported_media_type")
        } else if self.tag_string.split_whitespace().any(|tag| {
            matches!(
                tag,
                "animated" | "animated_png" | "animated_webp" | "animation"
            )
        }) {
            Some("animated_media")
        } else if !valid_minimum_short_side(minimum_short_side)
            || self.image_width < minimum_short_side
            || self.image_height < minimum_short_side
        {
            Some("resolution_below_minimum")
        } else if (self.file_size == 0 && self.provider == crate::sources::SourceProvider::Danbooru)
            || self.file_size > 64 * 1024 * 1024
        {
            Some("file_size_limit")
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CharacterHierarchyOverride {
    /// Base character tags explicitly kept on this image even when a verified
    /// variant is also present (e.g. base + variant depicted separately).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub keep_bases: BTreeSet<String>,
    /// Base character tags explicitly confirmed redundant on this image even when
    /// multi-person count tags are present.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub drop_bases: BTreeSet<String>,
}

impl CharacterHierarchyOverride {
    pub fn is_empty(&self) -> bool {
        self.keep_bases.is_empty() && self.drop_bases.is_empty()
    }
}

/// Scope of the user's per-import choice. Neither variant promises a remote
/// backup. Local intake never removes the outside file.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MasterRetention {
    LocalSourceUntouched,
    RemoteSourceNotArchived,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TrainingMaster {
    pub version: u32,
    pub retention: MasterRetention,
    pub source_sha256: String,
    pub source_bytes: u64,
    pub source_dimensions: [u32; 2],
    pub master_sha256: String,
    pub master_bytes: u64,
    pub master_dimensions: [u32; 2],
    pub jpeg_quality: u8,
}
impl TrainingMaster {
    pub fn valid_for(&self, media: &StoredMedia) -> bool {
        let hex = |s: &str| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        };
        self.version == 1
            && self.jpeg_quality == 92
            && hex(&self.source_sha256)
            && hex(&self.master_sha256)
            && self.source_sha256 == media.source_sha256
            && self.master_sha256 == media.sha256
            && self.source_sha256 != self.master_sha256
            && self.master_bytes > 0
            && self.master_bytes < self.source_bytes
            && self.source_bytes == media.post.file_size
            && self.source_dimensions == [media.post.image_width, media.post.image_height]
            && crate::training::master_downscale_projection(self.source_dimensions)
                == Some(self.master_dimensions)
            && media.current_extension() == "jpg"
            && match self.retention {
                MasterRetention::LocalSourceUntouched => {
                    media.post.id == 0 && media.post.file_url.is_none()
                }
                MasterRetention::RemoteSourceNotArchived => {
                    media.post.source_key().is_some() && media.post.file_url.is_some()
                }
            }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoredMedia {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub training_master: Option<TrainingMaster>,
    pub id: i64,
    pub post: SourcePost,
    pub path: PathBuf,
    pub thumbnail: PathBuf,
    pub sha256: String,
    /// SHA-256 of the downloaded source bytes, before optional normalization.
    #[serde(default)]
    pub source_sha256: String,
    pub collections: BTreeSet<i64>,
    /// Explicit artist download targets. Empty keeps source-driven attribution
    /// for character/query imports. Raw source artist metadata is never replaced.
    #[serde(default)]
    pub artist_scope: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "CharacterHierarchyOverride::is_empty")]
    pub character_override: CharacterHierarchyOverride,
    pub keep: bool,
    #[serde(default = "default_minimum_short_side")]
    pub minimum_short_side: u32,
    #[serde(default = "default_flatten_transparency")]
    pub flatten_transparency: bool,
    #[serde(default)]
    pub edit: Option<crate::editing::EditRecord>,
}

impl StoredMedia {
    /// The source before normalization or edits. Never infer original bytes
    /// from a working image if an edit discarded the original archive.
    pub fn source_digest(&self) -> Option<&str> {
        if let Some(edit) = &self.edit {
            let archive = edit.source_archive.as_ref()?;
            // A preserved earlier crop is not necessarily the download.
            if !archive.downloaded_original
                || (!self.source_sha256.is_empty() && self.source_sha256 != archive.sha256)
            {
                return None;
            }
            return Some(&archive.sha256);
        }
        Some(if self.source_sha256.is_empty() {
            &self.sha256
        } else {
            &self.source_sha256
        })
    }

    /// Legacy records may lack the original byte length. Do not substitute
    /// the current path's length, which could be a crop or normalized image.
    pub fn source_blob_id(&self) -> Option<crate::media::BlobId> {
        crate::media::BlobId::from_sha256_hex(self.source_digest()?, self.post.file_size)
    }

    /// The working image format can differ from the immutable source post.
    pub fn current_extension(&self) -> &str {
        self.path
            .extension()
            .and_then(|extension| extension.to_str())
            .filter(|extension| matches!(*extension, "png" | "jpg" | "jpeg" | "webp"))
            .unwrap_or(&self.post.file_ext)
    }

    pub fn dimensions(&self) -> (u32, u32) {
        self.edit
            .as_ref()
            .and_then(|e| e.dimensions)
            .or_else(|| {
                self.training_master
                    .as_ref()
                    .filter(|r| r.master_sha256 == self.sha256)
                    .map(|r| r.master_dimensions)
            })
            .map_or((self.post.image_width, self.post.image_height), |d| {
                (d[0], d[1])
            })
    }
}

/// One opt-in refresh of a completed, single-source download. The floor is
/// exclusive and never moves while descending pages or retrying individual posts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RefreshWindow {
    pub parent_download_id: i64,
    pub after_post_id: i64,
}

fn no_deleted_skips(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct IngestProgress {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<RefreshWindow>,
    /// One completed download may have at most one successor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_refresh_id: Option<i64>,
    pub examined: u64,
    pub imported: u64,
    pub duplicates: u64,
    pub skipped: u64,
    /// A named subset of skipped, excluded from failure retries.
    #[serde(default, skip_serializing_if = "no_deleted_skips")]
    pub previously_deleted: u64,
    pub failed: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestJob {
    /// First job ID of one explicit multi-selection. Never infer a group by tag or time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub batch_paused: bool,
    #[serde(default)]
    pub training_master_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixiv_max_works: Option<u32>,
    #[serde(default)]
    pub provider: crate::sources::SourceProvider,
    #[serde(default)]
    pub source_mode: crate::sources::DownloadSource,
    #[serde(default)]
    pub primary_before_id: Option<i64>,
    #[serde(default)]
    pub fallback_reason: Option<String>,
    #[serde(default)]
    pub dismissed: bool,
    pub id: i64,
    pub collection_id: i64,
    pub tag: String,
    pub root: PathBuf,
    #[serde(default = "default_minimum_short_side")]
    pub minimum_short_side: u32,
    #[serde(default = "default_flatten_transparency")]
    pub flatten_transparency: bool,
    pub before_id: Option<i64>,
    pub state: String,
    pub progress: IngestProgress,
    pub error: Option<String>,
    #[serde(default)]
    pub failed_posts: Vec<SourcePost>,
}

impl IngestJob {
    pub fn source_label(&self) -> &'static str {
        self.source_mode.active_label(self.provider)
    }
}
