//! Conservative same-camera signal check; never infer an edit type from color.
//! No auto-registration, geometric warping, interpolation of training images,
//! or use of the absolute difference image as a supervision mask.
use super::*;
use bdm_domain::{editing::CropRect, training};
use image::{ImageDecoder, ImageFormat, Rgb, RgbImage};
use std::io::{Cursor, Read};

const MAX_PIXELS: u64 = 12 * 1024 * 1024;
const MAX_FILE: u64 = 32 * 1024 * 1024;
const STRONG: u8 = 40;
const TILE: u32 = 8;
const MIN_TILE_PIXELS: usize = 8;

fn limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 << 20);
    limits
}
fn convert(mut decoder: impl ImageDecoder, media: &StoredMedia) -> Result<RgbImage> {
    storage(decoder.set_limits(limits()))?;
    if decoder.dimensions() != media.dimensions()
        || storage(decoder.orientation())?.to_exif() != 1
        || storage(decoder.icc_profile())?.is_some()
        || !matches!(
            decoder.color_type(),
            image::ColorType::Rgb8 | image::ColorType::Rgba8 | image::ColorType::L8
        )
    {
        return Err(invalid(
            "Require matching native dimensions, unrotated unprofiled 8-bit images.",
        ));
    }
    let image = storage(image::DynamicImage::from_decoder(decoder))?;
    if image
        .as_rgba8()
        .is_some_and(|img| img.pixels().any(|p| p[3] != 255))
    {
        return Err(invalid(
            "Resolve transparency before proposing an edit pair.",
        ));
    }
    Ok(image.into_rgb8())
}
fn decode(media: &StoredMedia) -> Result<RgbImage> {
    let mut bytes = Vec::new();
    storage(
        storage(fs::File::open(&media.path))?
            .take(MAX_FILE + 1)
            .read_to_end(&mut bytes),
    )?;
    if bytes.len() as u64 > MAX_FILE || sha(&bytes) != media.sha256 {
        return Err(conflict());
    }
    let reader = Cursor::new(bytes.as_slice());
    match storage(image::guess_format(&bytes))? {
        ImageFormat::Png => {
            let decoder = storage(image::codecs::png::PngDecoder::with_limits(
                reader,
                limits(),
            ))?;
            if storage(decoder.is_apng())? {
                return Err(IngestError::InvalidMedia);
            }
            convert(decoder, media)
        }
        ImageFormat::Jpeg => convert(
            storage(image::codecs::jpeg::JpegDecoder::new(reader))?,
            media,
        ),
        ImageFormat::WebP => {
            let decoder = storage(image::codecs::webp::WebPDecoder::new(reader))?;
            if decoder.has_animation() {
                return Err(IngestError::InvalidMedia);
            }
            convert(decoder, media)
        }
        _ => Err(IngestError::InvalidMedia),
    }
}
fn diff(a: &Rgb<u8>, b: &Rgb<u8>) -> Rgb<u8> {
    Rgb([
        a[0].abs_diff(b[0]),
        a[1].abs_diff(b[1]),
        a[2].abs_diff(b[2]),
    ])
}
fn magnitude(a: &Rgb<u8>, b: &Rgb<u8>) -> u8 {
    let d = diff(a, b);
    d[0].max(d[1]).max(d[2])
}

/// A sparse ±2 px translation sanity check. A substantial lower residual at
/// another offset invalidates the identity transform, not a license to resample.
fn shifted(a: &RgbImage, b: &RgbImage) -> bool {
    let (w, h) = a.dimensions();
    let step = usize::try_from(w.max(h) / 128 + 1).unwrap();
    let mut costs = [0u64; 25];
    for y in (2..h - 2).step_by(step) {
        for x in (2..w - 2).step_by(step) {
            let p = a.get_pixel(x, y);
            for (i, cost) in costs.iter_mut().enumerate() {
                let q = b.get_pixel(x - 2 + i as u32 % 5, y - 2 + i as u32 / 5);
                *cost += u64::from(magnitude(p, q));
            }
        }
    }
    costs.iter().any(|&c| c * 3 < costs[12])
}

fn evidence(a: &RgbImage, b: &RgbImage, crop: CropRect, review: Option<&Review>) -> Result<Value> {
    let (w, h) = a.dimensions();
    let mut bounds = [crop.width, crop.height, 0, 0];
    let mut strong = 0u64;
    let mut supported = 0u64;
    let mut residual = 0u64;
    let mut hits = [0u64; 16];
    for top in (0..h).step_by(TILE as usize) {
        for left in (0..w).step_by(TILE as usize) {
            let mut tile = [(0u32, 0u32); (TILE * TILE) as usize];
            let mut n = 0;
            for y in top..h.min(top + TILE) {
                for x in left..w.min(left + TILE) {
                    let d = magnitude(a.get_pixel(x, y), b.get_pixel(x, y));
                    if d >= STRONG {
                        tile[n] = (x, y);
                        n += 1;
                    } else {
                        residual += u64::from(d);
                    }
                }
            }
            strong += n as u64;
            if n < MIN_TILE_PIXELS {
                continue;
            }
            supported += n as u64;
            for &(x, y) in &tile[..n] {
                if x < crop.x || y < crop.y || x >= crop.x + crop.width || y >= crop.y + crop.height
                {
                    return Err(invalid(
                        "The shared crop cuts through a supported change. Replan both sides.",
                    ));
                }
                let (x, y) = (x - crop.x, y - crop.y);
                bounds[0] = bounds[0].min(x);
                bounds[1] = bounds[1].min(y);
                bounds[2] = bounds[2].max(x + 1);
                bounds[3] = bounds[3].max(y + 1);
                if let Some(review) = review {
                    let mut covered = false;
                    for (slot, region) in review.changed_regions.iter().enumerate() {
                        let [l, t, r, b] = region.bbox;
                        // Require containment of the visible pixel, not just
                        // its center. Floor starts / ceil ends on conversion.
                        if x * 1000 >= l * crop.width
                            && y * 1000 >= t * crop.height
                            && (x + 1) * 1000 <= r * crop.width
                            && (y + 1) * 1000 <= b * crop.height
                        {
                            covered = true;
                            hits[slot] += 1;
                        }
                    }
                    if !covered {
                        return Err(invalid(
                            "Reviewed regions must cover the observed changes on the shared crop.",
                        ));
                    }
                }
            }
        }
    }
    let pixels = u64::from(w) * u64::from(h);
    let output = u64::from(crop.width) * u64::from(crop.height);
    if supported < 64
        || supported * 100 > output * 45
        || strong - supported > pixels / 1000
        || residual > (pixels - strong) * 6
        || review.is_some_and(|r| hits[..r.changed_regions.len()].contains(&0))
    {
        return Err(invalid("No reliable local change, unstable background or unsupported region. Do not auto-classify or export."));
    }
    let bbox = [
        bounds[0] * 1000 / crop.width,
        bounds[1] * 1000 / crop.height,
        (bounds[2] * 1000).div_ceil(crop.width),
        (bounds[3] * 1000).div_ceil(crop.height),
    ];
    Ok(
        json!({"algorithm":"rgb_tile_v1","channel_threshold":STRONG,"tile_px":TILE,"minimum_tile_support":MIN_TILE_PIXELS,
        "supported_pixels":supported,"strong_pixels":strong,"bbox":bbox,"bbox_pixels_xyxy":bounds,
        "weak_residual_sum":residual,"mask_verified":false}),
    )
}

pub(super) struct Images {
    pub(super) source: RgbImage,
    pub(super) target: RgbImage,
    pub(super) difference: Value,
    pub(super) geometry: Value,
}
struct Probe {
    left: RgbImage,
    right: RgbImage,
    crop: CropRect,
    difference: Value,
    geometry: Value,
}

fn probe(a: &StoredMedia, b: &StoredMedia, pair: &Pair, review: Option<&Review>) -> Result<Probe> {
    let (w, h) = a.dimensions();
    if (w, h) != b.dimensions() || w.max(h) > 8192 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(invalid(
            "Require equal-size aligned inputs, at most 12 MiPixels and 8192 per edge.",
        ));
    }
    let mut choice = training::best_bucket(w, h, pair.ratio.as_deref().unwrap_or("original"))
        .map_err(invalid)?;
    if let Some([x, y]) = pair.origin {
        choice.native_crop[0] = x;
        choice.native_crop[1] = y
    }
    let [x, y, width, height] = choice.native_crop;
    let crop = CropRect {
        x,
        y,
        width,
        height,
    };
    if !crop.valid((w, h)) {
        return Err(invalid(
            "The common native crop must fit both current images.",
        ));
    }
    let left = decode(a)?;
    let right = decode(b)?;
    if shifted(&left, &right) {
        return Err(invalid(
            "A nonzero translation fits better. Pair requires registration.",
        ));
    }
    let difference = evidence(&left, &right, crop, review)?;
    Ok(Probe {
        left,
        right,
        crop,
        difference,
        geometry: json!(choice),
    })
}

/// Discovery has no image output. Drop the originals without ever allocating
/// the two native crop buffers or generating the comparison strip.
pub(super) fn signal(a: &StoredMedia, b: &StoredMedia, pair: &Pair) -> Result<Value> {
    let probe = probe(a, b, pair, None)?;
    Ok(json!({"difference":probe.difference,"geometry":probe.geometry}))
}

fn cut(image: RgbImage, crop: CropRect) -> RgbImage {
    if crop.x == 0 && crop.y == 0 && image.dimensions() == (crop.width, crop.height) {
        return image;
    }
    image::imageops::crop_imm(&image, crop.x, crop.y, crop.width, crop.height).to_image()
}

pub(super) fn analyze(
    a: &StoredMedia,
    b: &StoredMedia,
    pair: &Pair,
    review: Option<&Review>,
) -> Result<Images> {
    let probe = probe(a, b, pair, review)?;
    Ok(Images {
        source: cut(probe.left, probe.crop),
        target: cut(probe.right, probe.crop),
        difference: probe.difference,
        geometry: probe.geometry,
    })
}

impl Images {
    pub(super) fn comparison(&self) -> Result<Vec<u8>> {
        let (width, height) = self.source.dimensions();
        let edge = width.max(height).max(1024);
        let w = width * 1024 / edge;
        let h = height * 1024 / edge;
        let left = image::imageops::thumbnail(&self.source, w, h);
        let right = image::imageops::thumbnail(&self.target, w, h);
        let sheet = RgbImage::from_fn(3 * w, h, |x, y| {
            let a = left.get_pixel(x % w, y);
            let b = right.get_pixel(x % w, y);
            match x / w {
                0 => *a,
                1 => *b,
                _ => diff(a, b),
            }
        });
        let mut bytes = Cursor::new(Vec::new());
        storage(sheet.write_to(&mut bytes, ImageFormat::Png))?;
        Ok(bytes.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_frame_reuses_decoded_storage() {
        let image = RgbImage::from_pixel(768, 768, Rgb([10, 20, 30]));
        let ptr = image.as_raw().as_ptr();
        let full = CropRect {
            x: 0,
            y: 0,
            width: 768,
            height: 768,
        };
        let result = cut(image, full);
        assert_eq!(result.as_raw().as_ptr(), ptr);
        assert_eq!(result.dimensions(), (768, 768));
    }
    #[test]
    fn real_jpeg_round_trip_and_single_pixel_are_not_automatically_promoted() {
        let a = RgbImage::from_fn(768, 768, |x, y| Rgb([(x / 4) as u8, (y / 4) as u8, 190]));
        let mut encoded = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 78)
            .encode_image(&a)
            .unwrap();
        let mut b = image::load_from_memory(&encoded).unwrap().into_rgb8();
        assert_ne!(a, b);
        let crop = CropRect {
            x: 0,
            y: 0,
            width: 768,
            height: 768,
        };
        assert!(evidence(&a, &b, crop, None).is_err());
        b.put_pixel(2, 17, Rgb([255, 255, 255]));
        assert!(evidence(&a, &b, crop, None).is_err());
    }
    #[test]
    fn a_coherent_translation_requires_registration() {
        let make = |x: u32, y: u32| {
            Rgb([
                ((x + 2 * y) * 17 % 251) as u8,
                ((x * 3 + y) * 9 % 241) as u8,
                36,
            ])
        };
        let a = RgbImage::from_fn(768, 768, make);
        let b = RgbImage::from_fn(768, 768, |x, y| make(x + 1, y + 2));
        assert!(shifted(&a, &b));
        assert!(!shifted(&a, &a));
    }
    #[test]
    fn multiple_regions_require_support_and_a_crop_cannot_discard_changes() {
        let a = RgbImage::from_pixel(1024, 768, Rgb([55, 42, 42]));
        let mut b = a.clone();
        for x in (128..144).chain(640..656) {
            for y in 120..160 {
                b.put_pixel(x, y, Rgb([55, 42, 200]));
            }
        }
        let mut review = Review {
            reviewer: "fixture".into(),
            model: "unknown".into(),
            inspected_and_aligned: true,
            edit_types: vec![EditType::ColorChange],
            instruction_short: "Blue.".into(),
            instruction_long: "Turn the two blocks blue.".into(),
            preserve: vec!["background".into()],
            changed_regions: vec![
                Region {
                    bbox: [100, 120, 180, 250],
                    description: "left".into(),
                },
                Region {
                    bbox: [600, 120, 700, 250],
                    description: "right".into(),
                },
            ],
        };
        let mut crop = CropRect {
            x: 0,
            y: 0,
            width: 1024,
            height: 768,
        };
        assert!(evidence(&a, &b, crop, Some(&review)).is_ok());
        review.changed_regions.pop();
        assert!(evidence(&a, &b, crop, Some(&review)).is_err());
        crop.width = 640;
        assert!(evidence(&a, &b, crop, None).is_err());
    }
}
