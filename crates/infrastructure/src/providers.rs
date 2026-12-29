use bdm_domain::ingest::SourcePost;
use bdm_domain::sources::DownloadSource;
use bdm_ports::{CatalogError, IngestError, MediaProvider};

pub mod x;

pub struct SourceTagCategories {
    mode: DownloadSource,
    danbooru: Result<crate::danbooru::DanbooruProvider, CatalogError>,
    gelbooru: Result<crate::gelbooru::GelbooruProvider, CatalogError>,
}
impl SourceTagCategories {
    pub fn new(
        mode: DownloadSource,
        danbooru: Result<Option<bdm_ports::SourceCredentials>, CatalogError>,
        gelbooru: Result<Option<bdm_ports::SourceCredentials>, CatalogError>,
    ) -> Self {
        Self {
            mode,
            danbooru: danbooru.and_then(|credentials| {
                crate::danbooru::DanbooruProvider::for_source(credentials, mode)
            }),
            gelbooru: gelbooru.and_then(crate::gelbooru::GelbooruProvider::new),
        }
    }
}
impl bdm_ports::TagCategoryProvider for SourceTagCategories {
    fn lookup_categories(
        &self,
        names: &[String],
    ) -> Result<std::collections::BTreeMap<String, u8>, CatalogError> {
        let primary = if self.mode == DownloadSource::Gelbooru {
            Err(CatalogError::Network)
        } else {
            self.danbooru
                .as_ref()
                .map_err(|e| *e)
                .and_then(|provider| provider.lookup_many(names))
        };
        if self.mode == DownloadSource::Gelbooru
            || (self.mode == DownloadSource::Automatic
                && matches!(
                    primary,
                    Err(CatalogError::Network | CatalogError::Timeout | CatalogError::Service)
                ))
        {
            self.gelbooru.as_ref().map_err(|e| *e)?.lookup_many(names)
        } else {
            primary
        }
    }
}

pub struct UnavailableProvider(pub CatalogError);
impl MediaProvider for UnavailableProvider {
    fn posts(&self, _: &str, _: Option<i64>) -> Result<Vec<SourcePost>, IngestError> {
        Err(self.0.into())
    }
    fn download(
        &self,
        _: &SourcePost,
        _: &std::path::Path,
        _: &std::sync::atomic::AtomicBool,
    ) -> Result<(), IngestError> {
        Err(self.0.into())
    }
}

/// Start requests at the provider's normal cadence even with several desktop
/// downloads. The lock covers scheduling only, never I/O or the transfer itself.
pub(crate) fn pace(provider: bdm_domain::sources::SourceProvider) {
    use bdm_domain::sources::SourceProvider;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static DANBOORU: Mutex<Option<Instant>> = Mutex::new(None);
    static GELBOORU: Mutex<Option<Instant>> = Mutex::new(None);
    static PIXIV: Mutex<Option<Instant>> = Mutex::new(None);
    let (gate, ms) = match provider {
        SourceProvider::Danbooru => (&DANBOORU, 250),
        SourceProvider::Gelbooru => (&GELBOORU, 350),
        SourceProvider::Pixiv => (&PIXIV, 200),
    };
    let now = Instant::now();
    let mut next = gate
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let slot = next.unwrap_or(now).max(now);
    *next = Some(slot + Duration::from_millis(ms));
    drop(next);
    std::thread::sleep(slot.saturating_duration_since(Instant::now()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdm_ports::TagCategoryProvider;
    #[test]
    fn category_fallback_routes_availability_errors_but_keeps_authentication_failures() {
        let names = vec!["synthetic_visual_tag".into()];
        let fallback = SourceTagCategories {
            mode: DownloadSource::Automatic,
            danbooru: Err(CatalogError::Service),
            gelbooru: Err(CatalogError::GelbooruCredentials),
        };
        assert_eq!(
            fallback.lookup_categories(&names),
            Err(CatalogError::GelbooruCredentials)
        );
        let blocked = SourceTagCategories {
            mode: DownloadSource::Automatic,
            danbooru: Err(CatalogError::Authentication),
            gelbooru: Err(CatalogError::GelbooruCredentials),
        };
        assert_eq!(
            blocked.lookup_categories(&names),
            Err(CatalogError::Authentication)
        );
    }

    #[test]
    fn safe_category_lookup_does_not_fall_back_to_gelbooru() {
        let provider = SourceTagCategories {
            mode: DownloadSource::Safebooru,
            danbooru: Err(CatalogError::Service),
            gelbooru: Err(CatalogError::GelbooruCredentials),
        };
        assert_eq!(
            provider.lookup_categories(&["scenery".into()]),
            Err(CatalogError::Service)
        );
    }
}
