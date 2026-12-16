use serde::{Deserialize, Serialize};

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum SourceProvider {
    #[default]
    Danbooru,
    Gelbooru,
    Pixiv,
}

impl SourceProvider {
    pub fn key(self) -> &'static str {
        match self {
            Self::Danbooru => "danbooru",
            Self::Gelbooru => "gelbooru",
            Self::Pixiv => "pixiv",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Danbooru => "Danbooru",
            Self::Gelbooru => "Gelbooru",
            Self::Pixiv => "Pixiv",
        }
    }
}

/// A provider-scoped source, never a local media row or a content hash.
/// Keep the v7 integer intact: job cursors, outcomes and old JSON refer to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceItemKey {
    provider: SourceProvider,
    post_id: i64,
}

impl SourceItemKey {
    /// Existing v7 Pixiv IDs pack the zero-based page in four decimal places.
    pub const PIXIV_PAGE_STRIDE: i64 = 10_000;

    /// Zero is the historical local-file sentinel, not a Danbooru identity.
    pub fn from_post_id(provider: SourceProvider, post_id: i64) -> Option<Self> {
        (post_id > 0).then_some(Self { provider, post_id })
    }

    pub fn pixiv_page(work_id: i64, page: usize) -> Option<Self> {
        if work_id <= 0 || page >= Self::PIXIV_PAGE_STRIDE as usize {
            return None;
        }
        let post_id = work_id
            .checked_mul(Self::PIXIV_PAGE_STRIDE)?
            .checked_add(page as i64)?;
        Self::from_post_id(SourceProvider::Pixiv, post_id)
    }

    pub fn provider(self) -> SourceProvider {
        self.provider
    }

    pub fn post_id(self) -> i64 {
        self.post_id
    }

    /// Opaque legacy Pixiv rows stay addressable but cannot identify a page.
    pub fn work_page(self) -> Option<(i64, usize)> {
        match self.provider {
            SourceProvider::Danbooru | SourceProvider::Gelbooru => Some((self.post_id, 0)),
            SourceProvider::Pixiv => {
                let work = self.post_id / Self::PIXIV_PAGE_STRIDE;
                let page = self.post_id % Self::PIXIV_PAGE_STRIDE;
                (work > 0).then_some((work, page as usize))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadSource {
    #[default]
    Automatic,
    Danbooru,
    #[serde(alias = "SafeDanbooru", alias = "safedanbooru", alias = "safebooru")]
    Safebooru,
    Gelbooru,
    Pixiv,
}

impl DownloadSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "自动：Danbooru → Gelbooru",
            Self::Danbooru => "仅 Danbooru",
            Self::Safebooru => "仅 Safebooru（General）",
            Self::Gelbooru => "仅 Gelbooru",
            Self::Pixiv => "仅 Pixiv",
        }
    }

    pub fn initial_provider(self, saved: SourceProvider) -> SourceProvider {
        match self {
            Self::Automatic => saved,
            Self::Danbooru | Self::Safebooru => SourceProvider::Danbooru,
            Self::Gelbooru => SourceProvider::Gelbooru,
            Self::Pixiv => SourceProvider::Pixiv,
        }
    }

    pub fn danbooru_base_url(self) -> &'static str {
        if self == Self::Safebooru {
            "https://safebooru.donmai.us"
        } else {
            "https://danbooru.donmai.us"
        }
    }

    pub fn active_label(self, provider: SourceProvider) -> &'static str {
        if self == Self::Safebooru && provider == SourceProvider::Danbooru {
            "Safebooru"
        } else {
            provider.label()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn safe_entry_keeps_the_danbooru_identity_namespace_and_persists_its_route() {
        let mode = DownloadSource::Safebooru;
        assert_eq!(
            mode.initial_provider(SourceProvider::Gelbooru),
            SourceProvider::Danbooru
        );
        assert_eq!(mode.danbooru_base_url(), "https://safebooru.donmai.us");
        assert_eq!(mode.active_label(SourceProvider::Danbooru), "Safebooru");
        assert_eq!(
            DownloadSource::Automatic.initial_provider(SourceProvider::Gelbooru),
            SourceProvider::Gelbooru
        );
    }

    #[test]
    fn same_number_is_scoped_to_its_provider_and_pixiv_page() {
        let page = SourceItemKey::pixiv_page(42, 2).unwrap();
        let dan = SourceItemKey::from_post_id(SourceProvider::Danbooru, 420_002).unwrap();
        let gel = SourceItemKey::from_post_id(SourceProvider::Gelbooru, 420_002).unwrap();
        assert_eq!(dan.work_page(), Some((420_002, 0)));
        assert_eq!(page.work_page(), Some((42, 2)));
        assert_eq!(page.post_id(), dan.post_id());
        let keys = std::collections::BTreeSet::from([
            dan,
            gel,
            page,
            SourceItemKey::pixiv_page(42, 0).unwrap(),
        ]);
        assert_eq!(keys.len(), 4);
        for key in keys {
            assert_eq!(
                SourceItemKey::from_post_id(key.provider(), key.post_id()),
                Some(key)
            );
        }
    }

    #[test]
    fn invalid_and_opaque_legacy_ids_never_alias_a_valid_page() {
        for id in [i64::MIN, -1, 0] {
            assert!(SourceItemKey::from_post_id(SourceProvider::Danbooru, id).is_none());
            assert!(SourceItemKey::pixiv_page(id, 0).is_none());
        }
        let opaque = SourceItemKey::from_post_id(SourceProvider::Pixiv, 100).unwrap();
        assert_eq!(opaque.work_page(), None);
        assert!(SourceItemKey::pixiv_page(1, 10_000).is_none());
        assert!(SourceItemKey::pixiv_page(i64::MAX, 0).is_none());
        let last = i64::MAX / 10_000;
        let page = (i64::MAX % 10_000) as usize;
        assert_eq!(
            SourceItemKey::pixiv_page(last, page).unwrap().post_id(),
            i64::MAX
        );
        assert!(SourceItemKey::pixiv_page(last, page + 1).is_none());
    }
}
