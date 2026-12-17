//! Narrow safe boundary around the bundled libwebp decoder. The ordinary
//! image decoder has no scaled-output interface. Do not admit VP8L, ALPH or
//! animation: their transient storage can scale with the entire canvas.
use libwebp_sys::{
    VP8StatusCode::VP8_STATUS_OK, WebPDecode, WebPDecoderConfig, WebPFreeDecBuffer,
    WebPGetFeatures, WebPRGBABuffer, WEBP_CSP_MODE::MODE_RGB,
};

/// Decode a static, simple VP8 container into packed RGB. The origin must
/// be even: libwebp would otherwise silently round a crop down to a different
/// region. All coordinates are native pixels; output never upscales.
pub fn decode(
    bytes: &[u8],
    source: (u32, u32),
    [x, y, width, height]: [u32; 4],
    (w, h): (u32, u32),
) -> Option<Vec<u8>> {
    if !(30..=64 * 1024 * 1024).contains(&bytes.len())
        || &bytes[..4] != b"RIFF"
        || &bytes[8..16] != b"WEBPVP8 "
        || u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize != bytes.len() - 8
        || source.0.max(source.1) > 16383
        || x % 2 != 0
        || y % 2 != 0
        || x.checked_add(width)? > source.0
        || y.checked_add(height)? > source.1
        || w.min(h) == 0
        || w > width
        || h > height
        || w * h * 3 > 64 * 1024 * 1024
    {
        return None;
    }
    let chunk = u32::from_le_bytes(bytes[16..20].try_into().ok()?);
    if chunk < 10 || chunk.checked_add(chunk % 2)? as usize != bytes.len() - 20 {
        return None;
    }
    let mut config = WebPDecoderConfig::new().ok()?;
    // SAFETY: a nonempty live byte slice and initialized, writable features
    // structure are valid throughout this synchronous call. No pointers escape.
    let status = unsafe { WebPGetFeatures(bytes.as_ptr(), bytes.len(), &mut config.input) };
    if status != VP8_STATUS_OK
        || config.input.has_alpha != 0
        || config.input.has_animation != 0
        || config.input.format != 1
        || (config.input.width, config.input.height) != (source.0 as i32, source.1 as i32)
    {
        return None;
    }
    config.options.use_cropping = i32::from((width, height) != source);
    config.options.crop_left = x as i32;
    config.options.crop_top = y as i32;
    config.options.crop_width = width as i32;
    config.options.crop_height = height as i32;
    config.options.use_scaling = i32::from((w, h) != (width, height));
    config.options.scaled_width = w as i32;
    config.options.scaled_height = h as i32;
    config.options.use_threads = 0;
    let mut pixels = vec![0; (w * h * 3) as usize];
    config.output.colorspace = MODE_RGB;
    config.output.is_external_memory = 1;
    config.output.u.RGBA = WebPRGBABuffer {
        rgba: pixels.as_mut_ptr(),
        stride: (3 * w) as i32,
        size: pixels.len(),
    };
    // SAFETY: bounds above guarantee exact RGB stride/size with no overflow.
    // The initialized external output stays live, exclusively borrowed and
    // unmoved through decode and cleanup. WebPFreeDecBuffer never frees external
    // memory and is valid on either return path per webp/decode.h.
    let ok = unsafe {
        let status = WebPDecode(bytes.as_ptr(), bytes.len(), &mut config);
        let dims = (config.output.width, config.output.height);
        WebPFreeDecBuffer(&mut config.output);
        status == VP8_STATUS_OK && dims == (w as i32, h as i32)
    };
    ok.then_some(pixels)
}
