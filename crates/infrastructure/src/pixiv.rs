//! Pixiv public illustrations, indexed by artist user ID and artwork page.
use bdm_domain::{
    catalog::SourceTag,
    ingest::{IngestJob, SourcePost},
    sources::{SourceItemKey, SourceProvider},
};
use bdm_ports::{CatalogError, IngestError, MediaProvider};
use reqwest::{
    blocking::{Client, Response},
    header::{ACCEPT, REFERER, RETRY_AFTER},
    Url,
};
use serde::Deserialize;
use std::{
    cell::{OnceCell, RefCell},
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const ORIGIN: &str = "https://www.pixiv.net";
const PAGE_FACTOR: i64 = SourceItemKey::PIXIV_PAGE_STRIDE;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

pub struct PixivProvider {
    client: Client,
    user_id: i64,
    tag: String,
    max_works: Option<u32>,
    works: OnceCell<Vec<i64>>,
    cancel: Option<std::sync::Arc<AtomicBool>>,
    interrupted_work: Option<i64>,
    issued: RefCell<Option<IssuedPages>>,
    #[cfg(test)]
    offline: Option<offline::Transport>,
}

// One listing only, never serialized. A saved URL is not evidence that a
// previously failed page is still visible or even the same image.
struct IssuedPages {
    expires: Instant,
    targets: BTreeMap<i64, (String, u32, u32)>,
}

impl IssuedPages {
    fn new(pages: &[SourcePost]) -> Self {
        Self {
            expires: Instant::now() + Duration::from_secs(60),
            targets: pages
                .iter()
                .filter_map(|p| Some((p.id, (p.file_url.clone()?, p.image_width, p.image_height))))
                .collect(),
        }
    }

    fn consume(&mut self, post: &SourcePost) -> bool {
        Instant::now() < self.expires
            && self
                .targets
                .remove(&post.id)
                .is_some_and(|(url, width, height)| {
                    post.file_url.as_ref() == Some(&url)
                        && (width, height) == (post.image_width, post.image_height)
                })
    }
}

#[derive(Deserialize)]
struct Ajax<T> {
    error: bool,
    body: Option<T>,
}

#[derive(Deserialize)]
struct Profile {
    name: String,
}

#[derive(Deserialize, Default)]
struct Works {
    #[serde(default, deserialize_with = "id_map")]
    illusts: BTreeMap<String, serde::de::IgnoredAny>,
    #[serde(default, deserialize_with = "id_map")]
    manga: BTreeMap<String, serde::de::IgnoredAny>,
}

fn id_map<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<BTreeMap<String, serde::de::IgnoredAny>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Ids {
        Map(BTreeMap<String, serde::de::IgnoredAny>),
        Empty(Vec<serde::de::IgnoredAny>),
    }
    match Ids::deserialize(input)? {
        Ids::Map(ids) => Ok(ids),
        Ids::Empty(items) if items.is_empty() => Ok(BTreeMap::new()),
        Ids::Empty(_) => Err(serde::de::Error::custom("expected Pixiv artwork IDs")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Work {
    id: String,
    user_id: String,
    page_count: usize,
    illust_type: u8,
    x_restrict: u8,
    restrict: Option<u8>,
    is_unlisted: Option<bool>,
    is_masked: Option<bool>,
    is_login_only: Option<bool>,
    width: u32,
    height: u32,
    urls: Option<Urls>,
    tags: Option<Tags>,
}

#[derive(Deserialize)]
struct Tags {
    tags: Vec<Tag>,
}
#[derive(Deserialize)]
struct Tag {
    tag: String,
}
#[derive(Deserialize)]
struct Urls {
    original: Option<String>,
}
#[derive(Deserialize)]
struct Page {
    width: u32,
    height: u32,
    urls: Urls,
}

impl PixivProvider {
    pub fn for_job(
        repo: &crate::catalog::SqliteCatalog,
        job: &IngestJob,
        cancel: std::sync::Arc<AtomicBool>,
    ) -> Result<Self, IngestError> {
        let user_id = crate::ingest::storage(repo.connection.query_row(
            "SELECT source_tag_id FROM collections WHERE id=?1 AND provider='pixiv'",
            [job.collection_id],
            |row| row.get(0),
        ))?;
        let mut provider =
            Self::new(user_id, job.tag.clone(), job.pixiv_max_works)?.with_cancel(cancel);
        if let Some(cursor) = job.before_id.filter(|id| id % PAGE_FACTOR != 0) {
            // A later upload may push the interrupted work beyond max_works.
            // Only an actual persisted outcome authorizes finishing that work.
            let recorded: bool = crate::ingest::storage(repo.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM ingest_outcomes o JOIN ingest_jobs j ON j.id=o.job_id
                    WHERE j.id=?1 AND j.collection_id=?2 AND o.provider='pixiv' AND o.post_id=?3)",
                [job.id, job.collection_id, cursor],
                |row| row.get(0),
            ))?;
            if recorded {
                provider.interrupted_work = Some(cursor / PAGE_FACTOR);
            }
        }
        Ok(provider)
    }

    pub fn new(user_id: i64, tag: String, max_works: Option<u32>) -> Result<Self, CatalogError> {
        let client = crate::net_proxy::apply(Client::builder())
            .https_only(true)
            .connect_timeout(Duration::from_secs(12))
            .timeout(Duration::from_secs(45))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("BooruDatasetManager/0.1")
            .build()
            .map_err(|_| CatalogError::Network)?;
        Ok(Self {
            client,
            user_id,
            tag,
            max_works,
            works: OnceCell::new(),
            cancel: None,
            interrupted_work: None,
            issued: RefCell::new(None),
            #[cfg(test)]
            offline: None,
        })
    }

    fn with_cancel(mut self, cancel: std::sync::Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    fn get(
        &self,
        request: reqwest::blocking::RequestBuilder,
        limit: u64,
    ) -> Result<Box<dyn Read>, IngestError> {
        #[cfg(test)]
        if let Some(offline) = &self.offline {
            return offline.open(request);
        }
        crate::providers::pace(bdm_domain::sources::SourceProvider::Pixiv);
        let response = status(request.send().map_err(network)?)?;
        if response
            .content_length()
            .is_some_and(|length| length > limit)
        {
            return Err(if limit == MAX_BYTES {
                IngestError::InvalidMedia
            } else {
                CatalogError::InvalidResponse.into()
            });
        }
        Ok(Box::new(response))
    }

    fn ajax<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, IngestError> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
        {
            return Err(IngestError::Cancelled);
        }
        let request = self
            .client
            .get(format!("{ORIGIN}/ajax/{path}?lang=en"))
            .header(ACCEPT, "application/json");
        const LIMIT: u64 = 4 * 1024 * 1024;
        let mut response = self.get(request, LIMIT)?.take(LIMIT + 1);
        let decoded: Ajax<T> =
            serde_json::from_reader(&mut response).map_err(|_| CatalogError::InvalidResponse)?;
        if response.limit() == 0 {
            return Err(CatalogError::InvalidResponse.into());
        }
        if decoded.error {
            return Err(CatalogError::AccessDenied.into());
        }
        decoded
            .body
            .ok_or_else(|| CatalogError::InvalidResponse.into())
    }

    fn ids(&self) -> Result<&[i64], IngestError> {
        if self.works.get().is_none() {
            let works: Works = self.ajax(&format!("user/{}/profile/all", self.user_id))?;
            let mut ids = works
                .illusts
                .keys()
                .chain(works.manga.keys())
                .map(|id| {
                    id.parse::<i64>()
                        .ok()
                        .filter(|id| *id > 0 && *id < i64::MAX / PAGE_FACTOR)
                        .ok_or(CatalogError::InvalidResponse)
                })
                .collect::<Result<Vec<_>, _>>()?;
            ids.sort_unstable_by(|a, b| b.cmp(a));
            ids.dedup();
            let _ = self.works.set(ids);
        }
        Ok(self.works.get().ok_or(CatalogError::InvalidResponse)?)
    }

    pub fn artist(&self) -> Result<SourceTag, IngestError> {
        let profile: Profile = self.ajax(&format!("user/{}", self.user_id))?;
        let name = profile
            .name
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("_");
        let name = if bdm_domain::catalog::normalize_download_query(&name).as_deref() == Some(&name)
        {
            name
        } else {
            format!("pixiv_{}", self.user_id)
        };
        Ok(SourceTag {
            provider: SourceProvider::Pixiv,
            id: self.user_id,
            category: 1,
            name,
            post_count: self.ids()?.len() as i64,
        })
    }

    fn pages(&self, id: i64) -> Result<Vec<SourcePost>, IngestError> {
        std::thread::sleep(Duration::from_millis(200));
        let work: Work = self.ajax(&format!("illust/{id}"))?;
        let uid = work
            .user_id
            .parse::<i64>()
            .map_err(|_| CatalogError::InvalidResponse)?;
        if work.id.parse::<i64>().ok() != Some(id)
            || uid <= 0
            || (self.user_id != 0 && uid != self.user_id)
        {
            return Err(CatalogError::InvalidResponse.into());
        }
        if work.restrict.is_none() || work.is_unlisted.is_none() {
            return Err(CatalogError::InvalidResponse.into());
        }
        if work.x_restrict != 0
            || work.illust_type > 1
            || work.restrict != Some(0)
            || work.is_unlisted != Some(false)
            || work.is_masked == Some(true)
            || work.is_login_only == Some(true)
        {
            return Ok(Vec::new());
        }
        if work.page_count == 0 || work.page_count >= PAGE_FACTOR as usize {
            return Err(CatalogError::InvalidResponse.into());
        }
        let pages: Vec<Page> = if work.page_count == 1 {
            vec![Page {
                width: work.width,
                height: work.height,
                urls: work.urls.ok_or(CatalogError::InvalidResponse)?,
            }]
        } else {
            self.ajax(&format!("illust/{id}/pages"))?
        };
        if pages.len() != work.page_count {
            return Err(CatalogError::InvalidResponse.into());
        }
        let mut raw = vec![self.tag.clone()];
        if let Some(tags) = work.tags {
            raw.extend(
                tags.tags
                    .into_iter()
                    .map(|t| t.tag.split_whitespace().collect::<Vec<_>>().join("_")),
            );
        }
        // Guard against multiplying a large response's tags by every page.
        let tag_string = raw.join(" ");
        if tag_string.len().saturating_mul(pages.len()) > 4 * 1024 * 1024 {
            return Err(CatalogError::InvalidResponse.into());
        }
        pages
            .into_iter()
            .enumerate()
            .rev()
            .map(|(index, page)| {
                let key =
                    SourceItemKey::pixiv_page(id, index).ok_or(CatalogError::InvalidResponse)?;
                let page_id = key.post_id();
                let original = page.urls.original.ok_or(CatalogError::InvalidResponse)?;
                let (_, ext, _) = original_url(&original, page_id)?;
                Ok(SourcePost {
                    created_at: None,
                    provider: SourceProvider::Pixiv,
                    id: page_id,
                    md5: String::new(),
                    file_url: Some(original),
                    file_ext: ext,
                    file_size: 0,
                    image_width: page.width,
                    image_height: page.height,
                    tag_string: tag_string.clone(),
                    tag_string_artist: self.tag.clone(),
                    tag_string_character: String::new(),
                    tag_string_general: String::new(),
                    tag_string_copyright: String::new(),
                    tag_string_meta: String::new(),
                    rating: "g".into(),
                    is_deleted: false,
                })
            })
            .collect()
    }
}

fn original_url(raw: &str, page_id: i64) -> Result<(Url, String, i64), IngestError> {
    let (work_id, page_index) = SourceItemKey::from_post_id(SourceProvider::Pixiv, page_id)
        .and_then(SourceItemKey::work_page)
        .ok_or(IngestError::InvalidUrl)?;
    let url = Url::parse(raw).map_err(|_| IngestError::InvalidUrl)?;
    let (stem, ext) = url
        .path()
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .ok_or(IngestError::InvalidUrl)?;
    let (artwork, page) = stem.rsplit_once("_p").ok_or(IngestError::InvalidUrl)?;
    let expected_artwork = work_id.to_string();
    // Pixiv publishes both historic ID-only names and newer ID-digest names.
    let artwork_matches = artwork == expected_artwork
        || artwork.split_once('-').is_some_and(|(id, digest)| {
            id == expected_artwork
                && digest.len() == 32
                && digest.bytes().all(|b| b.is_ascii_hexdigit())
        });
    if url.scheme() != "https"
        || url.host_str() != Some("i.pximg.net")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.path().starts_with("/img-original/img/")
        || !artwork_matches
        || page != page_index.to_string()
    {
        return Err(IngestError::InvalidUrl);
    }
    let ext = ext.to_ascii_lowercase();
    Ok((url, ext, work_id))
}

fn network(error: reqwest::Error) -> IngestError {
    if error.is_timeout() {
        CatalogError::Timeout.into()
    } else {
        CatalogError::Network.into()
    }
}

fn status(response: Response) -> Result<Response, IngestError> {
    match response.status().as_u16() {
        200 => Ok(response),
        401 | 403 => Err(CatalogError::AccessDenied.into()),
        404 => Err(CatalogError::NotFound.into()),
        429 => Err(IngestError::RateLimited(
            response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse().ok())
                .unwrap_or(30),
        )),
        500..=599 => Err(CatalogError::Service.into()),
        _ => Err(CatalogError::InvalidResponse.into()),
    }
}

impl MediaProvider for PixivProvider {
    fn posts(&self, tag: &str, before: Option<i64>) -> Result<Vec<SourcePost>, IngestError> {
        if self.user_id <= 0 || tag != self.tag {
            return Err(CatalogError::InvalidQuery.into());
        }
        self.issued.take();
        let resume = before
            .filter(|id| id % PAGE_FACTOR != 0)
            .map(|id| id / PAGE_FACTOR);
        let before = before.unwrap_or(i64::MAX);
        let ids = self.ids()?;
        let start = ids.partition_point(|id| id * PAGE_FACTOR >= before);
        let end = ids.len().min(self.max_works.unwrap_or(u32::MAX) as usize);
        if let Some(work) = resume {
            if ids.get(start) != Some(&work) {
                return Err(CatalogError::NotFound.into());
            }
            if start >= end && Some(work) != self.interrupted_work {
                return Err(CatalogError::AccessDenied.into());
            }
        }
        let window = end.saturating_sub(start).max(usize::from(resume.is_some()));
        for &id in ids[start..].iter().take(window) {
            let mut pages = match self.pages(id) {
                Err(IngestError::Catalog(CatalogError::NotFound)) if Some(id) != resume => continue,
                result => result?,
            };
            if Some(id) == resume {
                if pages.is_empty() {
                    return Err(CatalogError::AccessDenied.into());
                }
                if !pages.iter().any(|p| p.id == before) {
                    return Err(CatalogError::InvalidResponse.into());
                }
            }
            pages.retain(|page| page.id < before);
            if !pages.is_empty() {
                self.issued.replace(Some(IssuedPages::new(&pages)));
                return Ok(pages);
            }
        }
        Ok(Vec::new())
    }

    fn download(
        &self,
        post: &SourcePost,
        path: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), IngestError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(IngestError::Cancelled);
        }
        if post.provider != SourceProvider::Pixiv {
            return Err(IngestError::InvalidUrl);
        }
        let (url, ext, work_id) = original_url(
            post.file_url.as_deref().ok_or(IngestError::InvalidUrl)?,
            post.id,
        )?;
        if ext != post.file_ext {
            return Err(IngestError::InvalidUrl);
        }
        if post.is_deleted
            || post.rating != "g"
            || (self.user_id > 0 && self.tag != post.tag_string_artist)
        {
            return Err(CatalogError::AccessDenied.into());
        }
        if !self
            .issued
            .borrow_mut()
            .as_mut()
            .is_some_and(|batch| batch.consume(post))
        {
            // Failed posts are retried *before* posts() runs. Explicit desktop
            // original recovery also reaches here without a fresh listing.
            self.issued.take();
            let current = self.pages(work_id)?;
            if current.is_empty() {
                return Err(CatalogError::AccessDenied.into());
            }
            if !IssuedPages::new(&current).consume(post) {
                return Err(CatalogError::InvalidResponse.into());
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(IngestError::Cancelled);
        }
        let request = self
            .client
            .get(url)
            .header(REFERER, format!("{ORIGIN}/artworks/{work_id}"));
        let mut source = self
            .get(request, MAX_BYTES)
            .inspect_err(|_| {
                self.issued.take();
            })?
            .take(MAX_BYTES + 1);
        let mut target = File::create_new(path).map_err(|_| IngestError::Storage)?;
        let mut buffer = [0u8; 32 * 1024];
        let mut total = 0;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(IngestError::Cancelled);
            }
            let count = source
                .read(&mut buffer)
                .map_err(|_| CatalogError::Network)?;
            if count == 0 {
                break;
            }
            total += count as u64;
            if total > MAX_BYTES {
                return Err(IngestError::InvalidMedia);
            }
            target
                .write_all(&buffer[..count])
                .map_err(|_| IngestError::Storage)?;
        }
        target.sync_all().map_err(|_| IngestError::Storage)
    }
}

#[cfg(test)]
mod offline;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixiv_index_accepts_maps_and_empty_arrays() {
        let works: Ajax<Works> = serde_json::from_str(
            r#"{"error":false,"body":{"illusts":{"123":null,"125":{}},"manga":[]}}"#,
        )
        .unwrap();
        let ids = works.body.unwrap();
        assert_eq!(
            ids.illusts.keys().map(String::as_str).collect::<Vec<_>>(),
            ["123", "125"]
        );
        assert!(ids.manga.is_empty());
    }

    #[test]
    fn original_url_is_bound_to_the_exact_artwork_page_and_host() {
        let original = "https://i.pximg.net/img-original/img/2026/01/01/00/00/00/123_p2.png";
        assert_eq!(
            original_url(original, 123 * PAGE_FACTOR + 2).unwrap().1,
            "png"
        );
        assert!(original_url(original, 123 * PAGE_FACTOR + 1).is_err());
        assert_eq!(
            original_url(original, 123 * PAGE_FACTOR + 2).unwrap().2,
            123
        );
        assert!(original_url(&original.replace("123_p2", "0_p2"), 2).is_err());
        let with_digest = original.replace("123_p2", "123-868c126d5cd6603cb1c1e292f80922e6_p2");
        assert!(original_url(&with_digest, 123 * PAGE_FACTOR + 2).is_ok());
        assert!(original_url(&with_digest, 12 * PAGE_FACTOR + 2).is_err());
        assert!(original_url(
            &original.replace("i.pximg.net", "i.pximg.net.example.org"),
            123 * PAGE_FACTOR + 2
        )
        .is_err());
    }
}
