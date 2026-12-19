//! Texture uploads that outlive the frame their owner drops them in.
//!
//! egui frees a texture at the end of the pass in which its last handle drops,
//! and the wgpu painter destroys it right after encoding that pass. A widget
//! that painted the texture earlier in the same frame then samples a destroyed
//! texture and the device is lost, which takes the app down with it. Closing
//! the review window is one such path: the canvas paints the original, then
//! the Escape key drops it.
//!
//! [`load`] keeps one more handle per upload and [`release_unused`] drops the
//! handles their owners let go of, at the start of the next frame. By then the
//! last frame that painted them has already been encoded.
//!
//! The painter also rejects a texture side above its limit. [`fit_side`] shrinks
//! a decoded original before it becomes an upload, and [`load`] shrinks whatever
//! still exceeds [`side_limit`]. The canvas maps a texture onto the rectangle of
//! the stored image dimensions either way, so crops never see the difference.

use std::{cell::RefCell, sync::Arc};

use eframe::egui;

struct Keeper {
    ctx: egui::Context,
    handle: egui::TextureHandle,
}

thread_local! {
    static KEEPERS: RefCell<Vec<Keeper>> = const { RefCell::new(Vec::new()) };
}

/// Upload `image` and keep it alive until the frame after the caller drops the
/// returned handle. Images above [`side_limit`] are shrunk to fit.
///
/// Call on the UI thread, like the rest of the frame.
pub(crate) fn load(
    ctx: &egui::Context,
    name: impl Into<String>,
    image: impl Into<egui::ImageData>,
    options: egui::TextureOptions,
) -> egui::TextureHandle {
    let mut image = image.into();
    let limit = side_limit(ctx);
    if let egui::ImageData::Color(color) = &mut image {
        if color.size[0].max(color.size[1]) > limit {
            *color = Arc::new(shrink(color, limit));
        }
    }
    let handle = ctx.load_texture(name, image, options);
    let keeper = Keeper {
        ctx: ctx.clone(),
        handle: handle.clone(),
    };
    KEEPERS.with(|keepers| keepers.borrow_mut().push(keeper));
    handle
}

/// Drop the handles their owners released since the previous frame.
///
/// Call once per frame before anything paints, on the UI thread.
pub(crate) fn release_unused(ctx: &egui::Context) {
    let manager = ctx.tex_manager();
    KEEPERS.with(|keepers| {
        let mut keepers = keepers.borrow_mut();
        let mut released = Vec::new();
        {
            let metas = manager.read();
            for keeper in keepers.iter() {
                let id = keeper.handle.id();
                // Released once only the keeper's own reference is left.
                let forgotten = metas.meta(id).is_some_and(|meta| meta.retain_count <= 1);
                if keeper.ctx == *ctx && forgotten {
                    released.push(id);
                }
            }
        }
        // Dropping a handle takes the write lock, so the read guard is gone first.
        if !released.is_empty() {
            keepers.retain(|keeper| !released.contains(&keeper.handle.id()));
        }
    });
}

/// Largest texture side the renderer accepts.
pub(crate) fn side_limit(ctx: &egui::Context) -> usize {
    ctx.input(|i| i.max_texture_side).max(1)
}

/// Shrink a decoded original to the largest texture the renderer accepts.
pub(crate) fn fit_side(image: image::DynamicImage, limit: usize) -> image::DynamicImage {
    let limit = limit.max(1) as u32;
    if image.width() <= limit && image.height() <= limit {
        image
    } else {
        image.thumbnail(limit, limit)
    }
}

/// Box-filter `source` down to `limit`, averaging the source pixels under
/// each target pixel.
fn shrink(source: &egui::ColorImage, limit: usize) -> egui::ColorImage {
    let [width, height] = source.size;
    let scale = limit as f32 / width.max(height) as f32;
    let size = [
        ((width as f32 * scale).round() as usize).max(1),
        ((height as f32 * scale).round() as usize).max(1),
    ];
    let mut pixels = Vec::with_capacity(size[0] * size[1]);
    for y in 0..size[1] {
        // The source rows and columns of each target pixel tile the source.
        let rows = y * height / size[1]..(y + 1) * height / size[1];
        for x in 0..size[0] {
            let columns = x * width / size[0]..(x + 1) * width / size[0];
            let mut sum = [0u64; 4];
            let mut count = 0;
            for row in rows.clone() {
                for column in columns.clone() {
                    let pixel = source.pixels[row * width + column];
                    sum[0] += u64::from(pixel.r());
                    sum[1] += u64::from(pixel.g());
                    sum[2] += u64::from(pixel.b());
                    sum[3] += u64::from(pixel.a());
                    count += 1;
                }
            }
            let count = count.max(1);
            let [red, green, blue, alpha] = sum.map(|value| (value / count) as u8);
            pixels.push(egui::Color32::from_rgba_unmultiplied(
                red, green, blue, alpha,
            ));
        }
    }
    egui::ColorImage { size, pixels }
}

/// Every texture the frame painted an image with.
#[cfg(test)]
pub(crate) fn painted_textures(shapes: &[egui::epaint::ClippedShape]) -> Vec<egui::TextureId> {
    fn visit(shape: &egui::Shape, textures: &mut Vec<egui::TextureId>) {
        match shape {
            egui::Shape::Mesh(mesh) => textures.push(mesh.texture_id),
            egui::Shape::Vec(inner) => inner.iter().for_each(|shape| visit(shape, textures)),
            _ => {}
        }
    }
    let mut textures = Vec::new();
    for clipped in shapes {
        visit(&clipped.shape, &mut textures);
    }
    textures
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ctx: &egui::Context, mut paint: impl FnMut(&egui::Context)) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 240.0),
                )),
                ..Default::default()
            },
            |ctx| {
                release_unused(ctx);
                paint(ctx);
            },
        )
    }

    fn paint(texture: egui::TextureId, ctx: &egui::Context) {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(64.0, 64.0));
        let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        ctx.debug_painter()
            .image(texture, rect, uv, egui::Color32::WHITE);
    }

    #[test]
    fn a_dropped_texture_outlives_the_frame_that_painted_it() {
        let ctx = egui::Context::default();
        let shown = load(
            &ctx,
            "kept",
            egui::ColorImage::example(),
            Default::default(),
        );
        let mut owner = Some(shown);
        let id = owner.as_ref().unwrap().id();

        let output = frame(&ctx, |ctx| paint(id, ctx));
        assert_eq!(painted_textures(&output.shapes), vec![id]);
        assert!(!output.textures_delta.free.contains(&id));

        // The owner lets go after painting, as closing the review window does.
        let output = frame(&ctx, |ctx| {
            paint(id, ctx);
            drop(owner.take());
        });
        assert_eq!(painted_textures(&output.shapes), vec![id]);
        assert!(!output.textures_delta.free.contains(&id));
        assert!(ctx.tex_manager().read().meta(id).is_some());

        // The next frame paints without it and is the first that may free it.
        let output = frame(&ctx, |_| {});
        assert!(painted_textures(&output.shapes).is_empty());
        assert!(output.textures_delta.free.contains(&id));
        assert!(ctx.tex_manager().read().meta(id).is_none());
    }

    #[test]
    fn a_texture_stays_until_its_owner_drops_it() {
        let ctx = egui::Context::default();
        let shown = load(
            &ctx,
            "held",
            egui::ColorImage::example(),
            Default::default(),
        );
        let id = shown.id();
        release_unused(&ctx);
        assert!(ctx.tex_manager().read().meta(id).is_some());
        drop(shown);
        release_unused(&ctx);
        assert!(ctx.tex_manager().read().meta(id).is_none());
    }

    #[test]
    fn oversized_uploads_are_shrunk_to_the_texture_limit() {
        let ctx = egui::Context::default();
        let limit = side_limit(&ctx);
        assert!(limit > 1);
        let color = egui::Color32::from_rgb(200, 100, 50);
        let source = egui::ColorImage::new([limit * 2, limit / 2], color);
        let shrunk = shrink(&source, limit);
        assert_eq!(shrunk.size, [limit, limit / 4]);
        assert!(shrunk.pixels.iter().all(|pixel| *pixel == color));

        let rgba = image::Rgba([10, 200, 30, 255]);
        let tall = image::RgbaImage::from_pixel(96, (limit * 2) as u32, rgba);
        let tall = image::DynamicImage::ImageRgba8(tall);
        let fitted = fit_side(tall, limit);
        assert_eq!(fitted.height(), limit as u32);
        assert!((fitted.width() as i64 - 48).abs() <= 1);
        let small = image::DynamicImage::ImageRgba8(image::RgbaImage::new(8, 8));
        let kept = fit_side(small, limit);
        assert_eq!((kept.width(), kept.height()), (8, 8));
    }
}
