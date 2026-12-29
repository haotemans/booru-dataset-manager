use super::cover_selection;
use crate::{app::BdmApp, model::*, theme::*};
use bdm_infrastructure::{catalog::projection::inventory::PENDING, export::full::NEW_SIZE};
use eframe::egui::{self, vec2, Color32, Rect, Sense, Ui};

const GAP: f32 = 5.;
const TRACK: f32 = 3.;

fn progress(kept: usize) -> f32 {
    kept.min(NEW_SIZE) as f32 / NEW_SIZE as f32
}

fn placeholder(ui: &Ui, rect: Rect, tag: &str, missing: bool) {
    let (paper, ink) = if missing {
        (NAV, MUTED)
    } else {
        match egui::Id::new(tag).value() % 4 {
            0 => (SOFT, ACCENT),
            1 => (
                Color32::from_rgb(228, 244, 241),
                Color32::from_rgb(34, 123, 103),
            ),
            2 => (
                Color32::from_rgb(240, 237, 252),
                Color32::from_rgb(115, 91, 170),
            ),
            _ => (
                Color32::from_rgb(249, 242, 232),
                Color32::from_rgb(151, 101, 44),
            ),
        }
    };
    let initials: String = tag
        .split(['_', ' ', '-'])
        .filter_map(|word| word.chars().next())
        .take(2)
        .collect();
    ui.painter().rect_filled(rect, 7., paper);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initials.to_uppercase(),
        medium((rect.width() * 0.19).clamp(18., 42.)),
        ink,
    );
}

impl BdmApp {
    pub(super) fn artist_card(&mut self, ui: &mut Ui, artist: &Collection, width: f32) {
        let (_, tile) = ui.allocate_space(vec2(width, width + GAP + TRACK));
        let key = ui.id().with(("artist", artist.id));
        let response = ui.interact(tile, key, Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &artist.tag)
        });
        let stock = self.ingest.dashboard.index.stock(Page::Artist, artist.id);
        let cover = if self.sfw {
            stock.safe_cover
        } else {
            stock.cover
        };
        let cover = cover.filter(|id| self.can_display(*id));
        let rect = Rect::from_min_size(tile.min, vec2(width, width));
        if ui.is_rect_visible(tile) {
            if let Some(id) = cover {
                self.paint_thumbnail(ui, rect, id, true);
            } else {
                placeholder(ui, rect, &artist.tag, stock.total == 0);
            }
            let bar = Rect::from_min_size(tile.left_bottom() - vec2(0., TRACK), vec2(width, TRACK));
            ui.painter().rect_filled(bar, TRACK / 2., LINE);
            let kept = stock.kept();
            if kept > 0 {
                let fill = Rect::from_min_size(bar.min, vec2(width * progress(kept), TRACK));
                let ink = if kept >= NEW_SIZE {
                    Color32::from_rgb(34, 123, 103)
                } else {
                    ACCENT
                };
                ui.painter().rect_filled(fill, TRACK / 2., ink);
            }
        }

        let selected = self.selected.contains(&artist.id);
        let multi = self.collection_delete_mode || !self.selected.is_empty();
        let check = cover_selection(
            ui,
            rect,
            response.hovered() || response.has_focus(),
            selected,
            multi,
        );
        if response.clicked() {
            let toggle = response
                .interact_pointer_pos()
                .is_some_and(|p| check.contains(p))
                || ui.input(|i| i.modifiers.command || i.modifiers.ctrl);
            if self.collection_delete_mode || toggle {
                if !self.selected.remove(&artist.id) {
                    self.selected.insert(artist.id);
                }
            } else {
                self.enter_collection_gallery(artist.id);
            }
            return;
        }
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_ui(|ui| {
                ui.strong(&artist.tag);
                ui.label(format!("已保留 {} 张 · 目标 {NEW_SIZE} 张", stock.kept()));
                let mut stats = format!(
                    "本地 {}    待审 {}",
                    stock.total, stock.review[PENDING as usize]
                );
                if let Some(remote) = artist.api_count {
                    stats.push_str(&format!("    API {remote}"));
                }
                ui.weak(stats);
                if self.sfw && cover.is_none() && stock.total > 0 {
                    ui.weak("SFW 下没有可见封面");
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdm_infrastructure::catalog::projection::inventory::{KEPT, REJECTED};

    #[test]
    fn progress_tracks_reviewed_keeps_once_and_stops_at_fifty() {
        assert_eq!(progress(0), 0.);
        assert_eq!(progress(1), 0.02);
        assert_eq!(progress(38), 0.76);
        assert_eq!(progress(49), 0.98);
        assert_eq!(progress(50), 1.);
        assert_eq!(progress(184), 1.);

        let ctx = egui::Context::default();
        let mut app = BdmApp::from_preferences(Default::default(), true, None);
        app.navigate(Page::Artist);
        app.library.media.truncate(1);
        let photo = &mut app.library.media[0];
        photo.artist = Some(0);
        photo.keep = false;
        let id = photo.id;
        app.poll_inventory(&ctx);
        let kept = |app: &BdmApp| app.ingest.dashboard.index.stock(Page::Artist, 0).kept();
        assert_eq!(kept(&app), 0);
        for (state, count) in [(KEPT, 1), (KEPT, 1), (REJECTED, 0)] {
            app.selected_media.insert(id);
            app.mark_selected(&ctx, state);
            app.poll_inventory(&ctx);
            assert_eq!(kept(&app), count);
        }
        app.undo_selected(&ctx);
        app.poll_inventory(&ctx);
        assert_eq!(kept(&app), 1);
    }

    #[test]
    fn idle_artist_card_paints_only_cover_and_one_goal_track() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Default::default(), true, None);
        app.navigate(Page::Artist);
        app.poll_inventory(&ctx);
        let artist = app.library.artists[0].clone();
        let counts = app
            .ingest
            .dashboard
            .index
            .stocks
            .get_mut(&(Page::Artist as u8, artist.id))
            .unwrap();
        counts.review[KEPT as usize] = 38;
        counts.total = 38;
        let output = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                app.collection_card(ui, &artist, 200.);
            });
        });
        let mut tracks = Vec::new();
        for item in output.shapes {
            match item.shape {
                egui::Shape::Text(t) => panic!("unexpected card label {}", t.galley.text()),
                egui::Shape::Rect(r) if r.rect.height() == TRACK => tracks.push(r.rect.width()),
                _ => {}
            }
        }
        assert_eq!(tracks, vec![200., 152.]);
    }
}
