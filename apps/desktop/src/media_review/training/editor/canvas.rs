use super::*;
use egui::{PointerButton, Pos2, Vec2};

pub(super) struct Drag {
    start: Pos2,
    bbox: [i64; 4],
    index: usize,
    corner: Option<usize>,
}

fn rect(b: [i64; 4], image: Rect) -> Rect {
    let point = |x: i64, y: i64| image.min + vec2(x as f32, y as f32) * image.size() / 1000.0;
    Rect::from_min_max(point(b[0], b[1]), point(b[2], b[3]))
}

fn corners(r: Rect) -> [Pos2; 4] {
    [
        r.left_top(),
        r.right_top(),
        r.left_bottom(),
        r.right_bottom(),
    ]
}

impl Drag {
    fn moved(&self, pointer: Pos2, image: Rect) -> [i64; 4] {
        let mut b = self.bbox;
        let delta = (pointer - self.start) / image.size() * 1000.0;
        let (x, y) = (delta.x.round() as i64, delta.y.round() as i64);
        if let Some(c) = self.corner {
            if c % 2 == 0 {
                b[0] = (b[0] + x).clamp(0, b[2] - 1);
            } else {
                b[2] = (b[2] + x).clamp(b[0] + 1, 1000);
            }
            if c < 2 {
                b[1] = (b[1] + y).clamp(0, b[3] - 1);
            } else {
                b[3] = (b[3] + y).clamp(b[1] + 1, 1000);
            }
        } else {
            let (dx, dy) = (x.clamp(-b[0], 1000 - b[2]), y.clamp(-b[1], 1000 - b[3]));
            b = [b[0] + dx, b[1] + dy, b[2] + dx, b[3] + dy];
        }
        b
    }
}

impl Editor {
    pub(super) fn canvas(
        &mut self,
        ui: &mut egui::Ui,
        stage: Rect,
        texture: egui::TextureId,
        dimensions: Vec2,
        ready: bool,
    ) {
        let response = ui.interact(
            stage,
            ui.id().with("instance-canvas"),
            Sense::click_and_drag(),
        );
        if response.hovered() && self.drag.is_none() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            self.view.zoom_at(
                stage,
                response.hover_pos().unwrap_or(stage.center()),
                (scroll * 0.005).exp(),
            );
        }
        if response.dragged_by(PointerButton::Secondary) {
            self.view.pan += ui.input(|i| i.pointer.delta());
        }
        self.view.constrain(stage, dimensions);
        let image = self.view.image_rect(stage, dimensions);
        let painter = ui.painter().with_clip_rect(stage);
        painter.image(
            texture,
            image,
            Rect::from_min_max(Pos2::ZERO, egui::pos2(1., 1.)),
            egui::Color32::WHITE,
        );
        if ready && (response.clicked() || response.drag_started_by(PointerButton::Primary)) {
            if let Some(start) = ui
                .input(|i| i.pointer.press_origin())
                .or_else(|| response.interact_pointer_pos())
            {
                let corner = self
                    .rows
                    .get(self.selected)
                    .filter(|r| r.valid_bbox())
                    .and_then(|r| {
                        corners(rect(r.bbox_1000_xyxy, image))
                            .iter()
                            .position(|p| p.distance(start) <= 10.0)
                    });
                let hit = corner.map(|_| self.selected).or_else(|| {
                    self.rows
                        .iter()
                        .enumerate()
                        .filter(|(_, r)| {
                            r.valid_bbox() && rect(r.bbox_1000_xyxy, image).contains(start)
                        })
                        .min_by_key(|(_, r)| {
                            let [l, t, r, b] = r.bbox_1000_xyxy;
                            (r - l) * (b - t)
                        })
                        .map(|(i, _)| i)
                });
                if let Some(index) = hit {
                    self.selected = index;
                    let row = &self.rows[index];
                    if response.drag_started() && !self.locks.contains(&row.instance_id) {
                        self.drag = Some(Drag {
                            start,
                            bbox: row.bbox_1000_xyxy,
                            index,
                            corner,
                        });
                    }
                }
            }
        }
        if ready {
            if let (Some(drag), Some(p)) = (&self.drag, response.interact_pointer_pos()) {
                if let Some(row) = self.rows.get_mut(drag.index) {
                    row.bbox_1000_xyxy = drag.moved(p, image);
                }
            }
        }
        if !ready || !response.dragged_by(PointerButton::Primary) {
            self.drag = None;
        }
        for (i, row) in self.rows.iter().enumerate().filter(|(_, r)| r.valid_bbox()) {
            let selected = i == self.selected;
            let r = rect(row.bbox_1000_xyxy, image);
            let color = if selected {
                ACCENT
            } else {
                egui::Color32::from_rgb(217, 121, 136)
            };
            painter.rect_stroke(
                r,
                1.0,
                egui::Stroke::new(if selected { 3.0_f32 } else { 1.5_f32 }, color),
            );
            if selected && !self.locks.contains(&row.instance_id) {
                for p in corners(r) {
                    painter.circle_filled(p, 5.0, color);
                }
            }
            painter.text(
                r.min + vec2(5.0, 5.0),
                egui::Align2::LEFT_TOP,
                &row.instance_id,
                egui::FontId::proportional(14.0),
                color,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn instance_drag_respects_zoom_and_exclusive_edges() {
        let image = Rect::from_min_size(egui::pos2(-350., 110.), vec2(1500., 500.));
        let start = rect([100, 200, 600, 900], image).min;
        let mut d = Drag {
            start,
            bbox: [100, 200, 600, 900],
            index: 0,
            corner: None,
        };
        assert_eq!(
            d.moved(start + vec2(150., 50.), image),
            [200, 300, 700, 1000]
        );
        assert_eq!(
            d.moved(start + vec2(-2000., -500.), image),
            [0, 0, 500, 700]
        );
        d.corner = Some(0);
        assert_eq!(
            d.moved(start + vec2(1500., 500.), image),
            [599, 899, 600, 900]
        );
        d.corner = Some(3);
        assert_eq!(
            d.moved(start + vec2(1500., 500.), image),
            [100, 200, 1000, 1000]
        );
    }
}
