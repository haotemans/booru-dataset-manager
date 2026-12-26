//! Bounded, display-only encoded previews. No library files are written here.
//! The optional disk tier never persists a native crop or an inspection receipt.
pub(super) mod composition;
pub(super) mod disk;
mod sheet_hint;
use super::{
    service::{ServiceImage, ServiceReply},
    Settings,
};
use bdm_ports::IngestError;
use image::{DynamicImage, GenericImageView, ImageFormat};
use rmcp::schemars;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, sync::Arc};

pub(super) const MAX_ENTRIES: usize = 32;
pub(super) const DISK_ENTRIES: usize = 256;
const ENCODER_VERSION: u32 = 1;
const JPEG_QUALITY: u8 = 90;
const SLOTS: usize = 32;
static FLIGHTS: [std::sync::Mutex<()>; SLOTS] = [const { std::sync::Mutex::new(()) }; SLOTS];

#[derive(Clone, Copy, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewFormat {
    #[default]
    Png,
    Jpeg,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PreviewOptions {
    /// Longest display edge, 256..2048; default 1024. Never upscale small images.
    #[schemars(range(min = 256, max = 2048))]
    pub max_edge: u16,
    /// PNG is lossless; JPEG quality 90 is for viewing only, never saved crops.
    pub format: PreviewFormat,
    /// Reuse only a preview actually retained/inspected by this client. Omit if
    /// the client lost the image. First full view of a lease always sends pixels.
    pub known_preview_token: Option<String>,
}

#[cfg(test)]
mod large_jpeg_tests;
#[cfg(test)]
mod large_png_tests;
#[cfg(test)]
mod large_webp_tests;
#[cfg(test)]
mod persistent_tests;

impl Default for PreviewOptions {
    fn default() -> Self {
        Self {
            max_edge: 1024,
            format: PreviewFormat::Png,
            known_preview_token: None,
        }
    }
}
impl PreviewOptions {
    pub fn compact() -> Self {
        Self {
            format: PreviewFormat::Jpeg,
            ..Self::default()
        }
    }
    pub fn validate(&self) -> Result<(), IngestError> {
        if !(256..=2048).contains(&self.max_edge)
            || self
                .known_preview_token
                .as_ref()
                .is_some_and(|t| t.len() != 64 || !t.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(super::contract::feedback("invalid_preview","max_edge must be 256..2048; known_preview_token must be the exact returned 64-character token",None));
        }
        Ok(())
    }
}

#[derive(Clone)]
struct Cached {
    image: ServiceImage,
    native: (u32, u32),
    display: (u32, u32),
    sha256: String,
    token: String,
    facts: Value,
}
#[derive(Clone, Copy, Default, Serialize)]
struct Stats {
    memory_hits: u64,
    disk_hits: u64,
    renders: u64,
    disk_writes: u64,
    disk_skipped: u64,
}

pub(super) struct Cache {
    disk_bytes: usize,
    stats: Stats,
    max_bytes: usize,
    entries: VecDeque<(String, Cached)>,
    bytes: usize,
}
impl Default for Cache {
    fn default() -> Self {
        Self::new(
            bdm_config::AgentResources::default().preview_cache_max_bytes(),
            0,
        )
    }
}
impl Cache {
    pub(super) fn new(max_bytes: usize, disk_bytes: usize) -> Self {
        Self {
            disk_bytes,
            stats: Stats::default(),
            max_bytes,
            entries: VecDeque::new(),
            bytes: 0,
        }
    }

    fn get(&mut self, key: &str) -> Option<Cached> {
        let index = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(index)?;
        let result = entry.1.clone();
        self.entries.push_back(entry);
        Some(result)
    }
    fn insert(&mut self, key: String, value: Cached) {
        if let Some(index) = self.entries.iter().position(|(k, _)| k == &key) {
            if let Some((_, old)) = self.entries.remove(index) {
                self.bytes -= old.image.bytes.len();
            }
        }
        let len = value.image.bytes.len();
        if self.max_bytes == 0 || len > self.max_bytes {
            return;
        }
        while self.bytes + len > self.max_bytes || self.entries.len() >= MAX_ENTRIES {
            if let Some((_, old)) = self.entries.pop_front() {
                self.bytes -= old.image.bytes.len();
            } else {
                break;
            }
        }
        self.bytes += len;
        self.entries.push_back((key, value));
    }
}

pub(super) struct Prepared {
    value: Cached,
    tier: &'static str,
    stats: Stats,
}
impl Prepared {
    pub fn facts(&self) -> &Value {
        &self.value.facts
    }
    pub fn reply(
        self,
        mut metadata: Value,
        options: &PreviewOptions,
        allow_reuse: bool,
    ) -> ServiceReply {
        let same = allow_reuse && options.known_preview_token.as_deref() == Some(&self.value.token);
        metadata["native_view_dimensions"] = json!(self.value.native);
        metadata["display_dimensions"] = json!(self.value.display);
        metadata["display_preview"] = json!({"mime_type":self.value.image.mime_type,"max_edge":options.max_edge,"byte_length":self.value.image.bytes.len(),"sha256":self.value.sha256,"token":self.value.token,"cache_hit":self.tier!="render","cache_tier":self.tier,"cache_stats":self.stats,"not_modified":same,"stored_pixels_unchanged":true});
        if same {
            metadata["display_preview"]["hint"]=json!("Reuse this exact previously inspected preview; omit known_preview_token to request pixels again if no longer available.");
        }
        ServiceReply {
            metadata,
            image: if same { None } else { Some(self.value.image) },
            is_error: false,
            vision_tag_vocabulary: None,
        }
    }
}

pub(super) fn prepare(
    settings: &Settings,
    source: &str,
    options: &PreviewOptions,
    load: impl FnOnce() -> Result<(DynamicImage, Value), IngestError>,
) -> Result<Prepared, IngestError> {
    prepare_sized(settings, source, options, None, load)
}

pub(super) fn prepare_view(
    settings: &Settings,
    source: &str,
    options: &PreviewOptions,
    path: &std::path::Path,
    source_sha: &str,
    dims: (u32, u32),
    selection: bdm_domain::editing::CropRect,
) -> Result<Prepared, IngestError> {
    use crate::ingest::{large_jpeg, large_png, large_webp, read_capped_bytes, storage};
    use image::{ImageDecoder, ImageReader};
    use std::io::Seek;

    if !selection.valid(dims) {
        return Err(IngestError::Integrity);
    }
    let native = (selection.width, selection.height);
    let source = json!([source, dims, selection]).to_string();
    prepare_sized(settings, &source, options, Some(native), || {
        let mut file = std::io::BufReader::new(storage(std::fs::File::open(path))?);
        let mut reader = storage(ImageReader::new(&mut file).with_guessed_format())?;
        let format = reader.format().ok_or(IngestError::InvalidMedia)?;
        // The JPEG reader buffers all encoded bytes before exposing dimensions.
        if format != ImageFormat::Png && storage(std::fs::metadata(path))?.len() > 64 * 1024 * 1024
        {
            return Err(IngestError::InvalidMedia);
        }
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(large_png::MAX_EDGE);
        limits.max_image_height = Some(large_png::MAX_EDGE);
        limits.max_alloc = Some(large_png::FULL_DECODE_BUDGET);
        reader.limits(limits);
        let mut decoder = reader
            .into_decoder()
            .map_err(|_| IngestError::InvalidMedia)?;
        if decoder.dimensions() != dims || !selection.valid(dims) {
            return Err(IngestError::Integrity);
        }
        let full_decode_bytes = decoder.total_bytes();
        let reduced = large_png::oversized(dims, full_decode_bytes);
        if reduced
            && !(matches!(format, ImageFormat::Png | ImageFormat::WebP)
                || (format == ImageFormat::Jpeg && native == dims))
        {
            return Err(super::contract::feedback("preview_decode_limit",
                "Over-budget images require static non-interlaced PNG, simple opaque lossy WebP or whole-view sequential JPEG. No JPEG tiles or native JPEG crops.", None));
        }
        let orientation = decoder
            .orientation()
            .map_err(|_| IngestError::InvalidMedia)?
            .to_exif();
        let (display, method) = if reduced {
            drop(decoder);
            let edge = u32::from(options.max_edge);
            if format == ImageFormat::Jpeg {
                let bytes = read_capped_bytes(path)?;
                (large_jpeg::render(&bytes, dims, edge)?, "jpeg_scaled_idct")
            } else if format == ImageFormat::WebP {
                let bytes = read_capped_bytes(path)?;
                let display = large_webp::render(&bytes, dims, selection, edge).map_err(|e| match e {
                    IngestError::InvalidMedia => super::contract::feedback("preview_decode_limit",
                        "Require an intact simple opaque VP8 WebP; odd-origin tiles must fit a 64 MiB unscaled RGB buffer.", None),
                    other => other,
                })?;
                (display, "webp_vp8_region")
            } else {
                storage(file.rewind())?;
                (
                    large_png::render(file, dims, selection, edge, false)?,
                    "png_rows",
                )
            }
        } else {
            let image =
                DynamicImage::from_decoder(decoder).map_err(|_| IngestError::InvalidMedia)?;
            (
                if native == dims {
                    image
                } else {
                    image.crop_imm(selection.x, selection.y, selection.width, selection.height)
                },
                "full",
            )
        };
        // A long render can overlap an external edit. Never bind the newly
        // rendered pixels to an old source digest in either cache.
        if crate::editing::hash(path)? != source_sha {
            return Err(IngestError::Integrity);
        }
        Ok((
            display,
            json!({
                "source_dimensions":dims, "native_selection":selection,
                "exif_orientation":orientation,"orientation_applied":false,
                "full_decode_bytes":full_decode_bytes,
                "decoder":method
            }),
        ))
    })
}

fn identity(key: &str, bytes: &[u8]) -> (String, String) {
    let sha256 = format!("{:x}", Sha256::digest(bytes));
    let token = format!(
        "{:x}",
        Sha256::digest(json!([key, sha256]).to_string().as_bytes())
    );
    (sha256, token)
}

fn prepare_sized(
    settings: &Settings,
    source: &str,
    options: &PreviewOptions,
    native_override: Option<(u32, u32)>,
    load: impl FnOnce() -> Result<(DynamicImage, Value), IngestError>,
) -> Result<Prepared, IngestError> {
    options.validate()?;
    let key = format!(
        "{:x}",
        Sha256::digest(
            json!([
                ENCODER_VERSION,
                source,
                options.max_edge,
                options.format,
                JPEG_QUALITY
            ])
            .to_string()
            .as_bytes()
        )
    );
    let slot = usize::from(u8::from_str_radix(&key[..2], 16).expect("SHA hex")) % SLOTS;
    let _flight = FLIGHTS[slot].lock().map_err(|_| IngestError::Storage)?;
    let cache = || {
        settings
            .preview_cache
            .lock()
            .map_err(|_| IngestError::Storage)
    };
    let disk_bytes = {
        let mut cache = cache()?;
        if let Some(value) = cache.get(&key) {
            cache.stats.memory_hits += 1;
            return Ok(Prepared {
                value,
                tier: "memory",
                stats: cache.stats,
            });
        }
        cache.disk_bytes
    };
    // Only ordinary/tile views have a native_override. Never reconstruct
    // native crop previews or their SHA evidence from persistent data.
    let disk = native_override.and_then(|native| {
        disk::Flight::begin(settings, disk_bytes, slot).map(|flight| (flight, native))
    });
    if let Some(value) = disk
        .as_ref()
        .and_then(|(flight, native)| flight.read(&key, options, *native))
    {
        let mut cache = cache()?;
        cache.insert(key, value.clone());
        cache.stats.disk_hits += 1;
        return Ok(Prepared {
            value,
            tier: "disk",
            stats: cache.stats,
        });
    }
    let (image, mut facts) = load()?;
    let native = native_override.unwrap_or_else(|| image.dimensions());
    let edge = u32::from(options.max_edge);
    let display = if image.width() > edge || image.height() > edge {
        image.thumbnail(edge, edge)
    } else {
        image
    };
    let dimensions = display.dimensions();
    if native_override.is_some() && facts.get("source_dimensions") == Some(&json!(native)) {
        if let Some(candidate) = sheet_hint::detect(&display) {
            facts["grid_candidate"] = candidate;
        }
    }
    let mut buffer = std::io::Cursor::new(Vec::new());
    let mime_type = match options.format {
        PreviewFormat::Png => {
            display
                .write_to(&mut buffer, ImageFormat::Png)
                .map_err(|_| IngestError::InvalidMedia)?;
            "image/png"
        }
        PreviewFormat::Jpeg => {
            // Keep transparent artwork interpretable on a white display canvas.
            let rgba = display.to_rgba8();
            let rgb = image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
                let p = rgba.get_pixel(x, y).0;
                let a = u16::from(p[3]);
                image::Rgb(
                    [0, 1, 2].map(|i| ((u16::from(p[i]) * a + 255 * (255 - a) + 127) / 255) as u8),
                )
            });
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buffer, JPEG_QUALITY)
                .encode_image(&rgb)
                .map_err(|_| IngestError::InvalidMedia)?;
            "image/jpeg"
        }
    };
    let bytes = buffer.into_inner();
    let (sha256, token) = identity(&key, &bytes);
    let value = Cached {
        image: ServiceImage {
            bytes: Arc::from(bytes),
            mime_type,
        },
        native,
        display: dimensions,
        sha256,
        token,
        facts,
    };
    let saved = disk
        .as_ref()
        .is_some_and(|(flight, _)| flight.write(&key, &value).is_ok());
    let mut cache = cache()?;
    cache.stats.renders += 1;
    if disk_bytes > 0 && native_override.is_some() {
        if saved {
            cache.stats.disk_writes += 1;
        } else {
            cache.stats.disk_skipped += 1;
        }
    }
    cache.insert(key, value.clone());
    Ok(Prepared {
        value,
        tier: "render",
        stats: cache.stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(bytes: Arc<[u8]>) -> Cached {
        Cached {
            image: ServiceImage {
                bytes,
                mime_type: "image/png",
            },
            native: (1, 1),
            display: (1, 1),
            sha256: String::new(),
            token: String::new(),
            facts: Value::Null,
        }
    }
    #[test]
    fn cache_evicts_old_entries_and_stays_within_encoded_memory_budget() {
        let mut cache = Cache::default();
        for i in 0..MAX_ENTRIES {
            cache.insert(i.to_string(), entry(Arc::from([0_u8; 16])));
        }
        assert!(cache.get("0").is_some());
        cache.insert("new".into(), entry(Arc::from([0_u8; 16])));
        assert_eq!(cache.entries.len(), MAX_ENTRIES);
        assert!(cache.get("1").is_none());
        assert!(cache.get("0").is_some());
        let bytes: Arc<[u8]> = Arc::from(vec![0; 4 * 1024 * 1024]);
        for i in 0..12 {
            cache.insert(format!("large-{i}"), entry(bytes.clone()));
            assert!(cache.bytes <= cache.max_bytes);
            assert!(cache.entries.len() <= MAX_ENTRIES);
        }
        assert!(cache.get("large-0").is_none());
        assert!(cache.get("large-11").is_some());
    }
}
