//! Small, separate review window. A gallery thumbnail is only a placeholder,
//! not a frame on which W/S are allowed. The worker retires invalidated tickets.
use super::*;
use crate::thumbnails::Thumbnails;
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct Previews {
    decoder: Option<Thumbnails>,
    textures: BTreeMap<usize, egui::TextureHandle>,
    window: Vec<usize>,
    current: Option<usize>,
    edge: u32,
}

impl Previews {
    pub(crate) fn invalidate(&mut self, id: usize) {
        self.textures.remove(&id);
        if let Some(worker) = &mut self.decoder {
            worker.invalidate(id);
        }
        if self.window.contains(&id) {
            self.current = None;
        }
    }

    pub(super) fn failed(&self, id: usize) -> bool {
        self.decoder
            .as_ref()
            .is_some_and(|worker| worker.failed(id))
    }
}

impl BdmApp {
    pub(super) fn review_preview(
        &mut self,
        ctx: &egui::Context,
        id: usize,
        stage: Rect,
        detail_ready: bool,
    ) -> Option<egui::TextureHandle> {
        if self.demo || self.is_capture() {
            return None;
        }
        if self.media_review.session.newer == Some(id) {
            // Resizing or zooming must not decode a replaced path before consent.
            return self.media_review.previews.textures.get(&id).cloned();
        }
        let edge = ((stage.width().max(stage.height()) * ctx.pixels_per_point()).ceil() as u32)
            .clamp(768, 2048);
        if self.media_review.previews.edge + 256 < edge {
            self.media_review.previews = Previews {
                edge,
                decoder: Some(Thumbnails::for_review(edge)),
                ..Default::default()
            };
        }
        if self.media_review.previews.current != Some(id) {
            let mut ids = vec![id];
            if let Some(at) = self.review_position(id) {
                for index in [at + 1, at + 2, at.wrapping_sub(1)] {
                    if let Some(&other) = self.review_order.get(index) {
                        if self.can_display(other) {
                            ids.push(other);
                        }
                    }
                }
            }
            // A neighbor disappearing during prefetch must not block this frame.
            let _ = self.cache_rows(&ids);
            ids.retain(|id| self.can_display(*id));
            let cache = &mut self.media_review.previews;
            for old in std::mem::take(&mut cache.window) {
                if !ids.contains(&old) {
                    cache.invalidate(old);
                }
            }
            // Keep the actual review order so the next frame decodes first.
            cache.window = ids;
            cache.current = Some(id);
        }
        let cache = &mut self.media_review.previews;
        let worker = cache.decoder.as_mut()?;
        worker.poll(ctx, &mut cache.textures);
        let mut request = |key| {
            if !cache.textures.contains_key(&key) {
                if let Some(media) = self.ingest.stored.get(&key) {
                    worker.request_preview(ctx, key, media.path.clone());
                }
            }
        };
        if !detail_ready && self.ingest.detail_requested != Some(id) {
            request(id);
        }
        for &key in cache.window.iter().skip(1) {
            request(key);
        }
        cache.textures.get(&id).cloned()
    }

    pub(super) fn preview_failure(&mut self, ui: &mut egui::Ui, stage: Rect, id: usize) {
        let area = Rect::from_center_size(stage.center(), vec2(270.0, 42.0));
        if ui
            .put(area, egui::Button::new("预览加载失败 · 重试或按 D 跳过"))
            .clicked()
        {
            self.media_review.previews.invalidate(id);
            self.load_review_original(ui.ctx(), id);
        }
    }
}
