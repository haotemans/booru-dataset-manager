//! The gallery changes card layout, not application DPI or image bytes.
//! One session setting follows the user between Grid, Masonry and the editor.
use eframe::egui;

#[derive(Clone, Copy, Debug)]
pub(super) struct ThumbnailZoom(f32);

impl ThumbnailZoom {
    fn key() -> egui::Id {
        egui::Id::new("bdm-gallery-thumbnail-zoom")
    }

    pub(super) fn load(ctx: &egui::Context) -> Self {
        ctx.data(|data| data.get_temp(Self::key()))
            .unwrap_or(Self(1.0))
    }

    fn set(&mut self, ctx: &egui::Context, value: f32) {
        if !value.is_finite() || value <= 0.0 {
            return;
        }
        let value = value.clamp(0.6, 2.0);
        if (self.0 - value).abs() > f32::EPSILON {
            self.0 = value;
            ctx.data_mut(|data| data.insert_temp(Self::key(), *self));
            ctx.request_repaint();
        }
    }

    pub(super) fn columns(self, available_width: f32) -> usize {
        let base = (available_width / 5.0).clamp(148.0, 205.0);
        ((available_width + 14.0) / (base * self.0))
            .floor()
            .max(1.0) as usize
    }

    pub(super) fn controls(&mut self, ui: &mut egui::Ui) {
        ui.menu_button(format!("{:.0}%", 100.0 * self.0), |ui| {
            ui.label("缩略图大小");
            for percent in [60, 80, 100, 125, 160, 200] {
                let value = percent as f32 / 100.0;
                if ui
                    .selectable_label((self.0 - value).abs() < 0.005, format!("{percent}%"))
                    .clicked()
                {
                    self.set(ui.ctx(), value);
                    ui.close_menu();
                }
            }
        })
        .response
        .on_hover_text("缩略图大小 · 也可在图片上按住 Ctrl 滚动");
    }

    pub(super) fn apply_viewport_gesture(&mut self, ctx: &egui::Context) {
        // egui already converts platform Ctrl+wheel and trackpad pinch into this
        // factor. Ordinary scrolling leaves it at 1.0 and needs no interception.
        self.set(ctx, self.0 * ctx.input(|input| input.zoom_delta()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, MouseWheelUnit, RawInput, Vec2};

    #[test]
    fn gallery_uses_native_zoom_signals_without_changing_page_scale() {
        let ctx = egui::Context::default();
        let page_scale = ctx.zoom_factor();
        let frame = |events| {
            let _ = ctx.run(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    ThumbnailZoom::load(ctx).apply_viewport_gesture(ctx);
                },
            );
            ThumbnailZoom::load(&ctx)
        };
        let scroll = |modifiers| Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: Vec2::new(0.0, 4.0),
            modifiers,
        };
        assert_eq!(frame(vec![scroll(egui::Modifiers::NONE)]).0, 1.0);
        assert!(frame(vec![scroll(egui::Modifiers::CTRL)]).0 > 1.0);
        let smallest = frame(vec![Event::Zoom(0.01)]);
        let largest = frame(vec![Event::Zoom(100.0)]);
        assert_eq!(smallest.0, 0.6);
        assert_eq!(largest.0, 2.0);
        assert_eq!(ThumbnailZoom(1.0).columns(1024.0), 5);
        assert_eq!(smallest.columns(1024.0), 8);
        assert_eq!(largest.columns(1024.0), 2);
        assert_eq!(largest.columns(80.0), 1);
        assert_eq!(ctx.zoom_factor(), page_scale);
    }
}
