use super::*;

const GAP: f32 = 8.;
#[derive(Default)]
pub(super) struct Wall {
    key: Option<(u32, usize, bool, usize, usize)>,
    lanes: Vec<Vec<(usize, Rect)>>,
    height: f32,
}

impl Wall {
    fn build(&mut self, width: f32, cols: usize, grid: bool, start: usize, cards: &[GalleryCard]) {
        let cell = ((width - GAP * (cols - 1) as f32) / cols as f32).max(1.);
        let mut bottoms = vec![0.0_f32; cols];
        self.lanes = vec![vec![]; cols];
        for (index, item) in cards.iter().enumerate() {
            let lane = if grid {
                index % cols
            } else {
                (0..cols)
                    .min_by(|&a, &b| bottoms[a].total_cmp(&bottoms[b]))
                    .unwrap_or(0)
            };
            let height = if grid {
                cell
            } else {
                cell * item.height.max(1) as f32 / item.width.max(1) as f32
            };
            let r = Rect::from_min_size(
                egui::pos2((cell + GAP) * lane as f32, bottoms[lane]),
                vec2(cell, height.max(1.)),
            );
            self.lanes[lane].push((index + start, r));
            bottoms[lane] = r.bottom() + GAP;
        }
        self.height = (bottoms.into_iter().fold(0.0, f32::max) - GAP).max(1.);
        self.key = Some((width.to_bits(), cols, grid, start, cards.len()));
    }
    fn inside(&self, viewport: Rect) -> Vec<(usize, Rect)> {
        let mut out = vec![];
        for lane in &self.lanes {
            let from = lane.partition_point(|(_, r)| r.bottom() < viewport.top());
            out.extend(
                lane[from..]
                    .iter()
                    .take_while(|(_, r)| r.top() <= viewport.bottom())
                    .filter(|(_, r)| r.intersects(viewport))
                    .copied(),
            );
        }
        out.sort_unstable_by_key(|(i, _)| *i);
        out
    }
    fn y(&self, index: usize) -> Option<f32> {
        self.lanes.iter().find_map(|lane| {
            lane.binary_search_by_key(&index, |(i, _)| *i)
                .ok()
                .map(|i| lane[i].1.top())
        })
    }
}

impl BdmApp {
    fn card_for(&self, id: usize) -> GalleryCard {
        let p = self
            .ingest
            .dashboard
            .index
            .data
            .get(id)
            .copied()
            .unwrap_or_default();
        GalleryCard {
            id,
            width: p.width as usize,
            height: p.height as usize,
            keep: p.review == KEPT,
        }
    }

    pub(super) fn gallery_wall(&mut self, ui: &mut Ui, ids: &[usize], zoom: &mut ThumbnailZoom) {
        let paged = self.prefs.gallery_paged;
        let size = self.prefs.page_size.clamp(1, 100);
        let wanted = self
            .surface
            .desired
            .take()
            .and_then(|id| ids.iter().position(|i| *i == id));
        if let Some(i) = wanted {
            self.page_number = i / size
        }
        self.page_number = self.page_number.min(ids.len().saturating_sub(1) / size);
        let start = if paged { self.page_number * size } else { 0 };
        let end = if paged {
            (start + size).min(ids.len())
        } else {
            ids.len()
        };
        let height = (ui.available_height() - if paged { 51.0 } else { 0.0 }).max(92.);
        let width = (ui.available_width() - 14.0).max(64.);
        let cols = zoom.columns(width);
        let grid = self.prefs.layout == GalleryLayout::Grid;
        let mut restore = self.browse.restore_scroll.take();
        if self.surface.layout.key != Some((width.to_bits(), cols, grid, start, end - start)) {
            let old_key = self.surface.layout.key;
            let anchor = if old_key.is_some_and(|old| old.3 == start) && restore.is_none() {
                self.surface
                    .visible
                    .first()
                    .and_then(|first| ids.iter().position(|id| id == first))
            } else {
                None
            };
            let cards: Vec<_> = ids[start..end]
                .iter()
                .map(|&id| self.card_for(id))
                .collect();
            self.surface.layout.build(width, cols, grid, start, &cards);
            if paged {
                self.surface.page = ids[start..end].to_vec();
                self.bind_range_page(&cards);
            } else {
                self.surface.page.clear();
            }
            if let Some(i) = anchor {
                restore = self.surface.layout.y(i)
            }
            if old_key.is_some_and(|old| old.3 != start) {
                restore = Some(0.)
            }
        }
        if let Some(i) = wanted {
            restore = self.surface.layout.y(i);
        }
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt(("photos", self.context, self.prefs.page as u8))
            .auto_shrink([false, false])
            .max_height(height)
            .drag_to_scroll(false)
            .animated(false);
        if let Some(y) = restore {
            scroll = scroll.vertical_scroll_offset(y.max(0.));
        }
        let out = scroll.show_viewport(ui, |ui, view| {
            let origin = ui.cursor().min;
            ui.set_min_size(vec2(width, self.surface.layout.height));
            let near = self.surface.layout.inside(view.expand2(vec2(0., 160.)));
            self.surface.visible = near
                .iter()
                .filter(|(_, rect)| rect.intersects(view))
                .map(|(i, _)| ids[*i])
                .collect();
            let loading: Vec<_> = near.iter().map(|(i, _)| ids[*i]).collect();
            if let Err(e) = self.cache_rows(&loading) {
                ui.colored_label(DANGER, e);
                return;
            }
            for (i, local) in near {
                let rect = local.translate(origin.to_vec2());
                if ui.is_rect_visible(rect) {
                    self.thumbnail_card(ui, &self.card_for(ids[i]), rect);
                }
            }
            let region = Rect::from_min_size(origin, vec2(width, self.surface.layout.height))
                .intersect(ui.clip_rect());
            if self.dialog.is_none()
                && !ui.ctx().wants_keyboard_input()
                && ui.rect_contains_pointer(region)
            {
                zoom.apply_viewport_gesture(ui.ctx());
            }
            self.box_select(ui, origin, region, ids);
        });
        self.browse.scroll = out.state.offset.y;
        if paged {
            let before = (self.page_number, self.prefs.page_size);
            self.pagination(ui, ids.len(), "media_pagination");
            if before != (self.page_number, self.prefs.page_size) {
                self.browse.restore_scroll = Some(0.);
                self.surface.drag = None;
            }
        }
        if self.dialog.is_none() && !ui.ctx().wants_keyboard_input() {
            if ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A)) {
                if ui.input(|i| i.modifiers.shift) {
                    self.selected_media
                        .extend(self.surface.visible.iter().copied())
                } else {
                    self.select_gallery_results()
                }
            }
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.surface.drag = None;
                self.surface.anchor = None;
                self.selected_media.clear();
            }
        }
    }

    fn box_select(&mut self, ui: &mut Ui, origin: Pos2, region: Rect, ids: &[usize]) {
        if self.dialog.is_some() || !ui.is_enabled() {
            self.surface.drag = None;
            return;
        }
        let (pressed, down, released, pos, additive) = ui.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.primary_released(),
                i.pointer.interact_pos(),
                i.modifiers.command || i.modifiers.shift,
            )
        });
        let Some(pos) = pos else {
            self.surface.drag = None;
            return;
        };
        if pressed && region.contains(pos) && ui.rect_contains_pointer(region) {
            self.surface.drag = Some((pos - origin.to_vec2(), additive));
        }
        let Some((anchor, additive)) = self.surface.drag else {
            return;
        };
        if released || !down {
            self.surface.drag = None;
        }
        let current = pos - origin.to_vec2();
        if anchor.distance(current) < 5. {
            return;
        }
        let area = Rect::from_two_pos(anchor, current);
        if down {
            let rect = area.translate(origin.to_vec2()).intersect(ui.clip_rect());
            if rect.is_positive() {
                ui.painter()
                    .rect_filled(rect, 4., ACCENT.linear_multiply(0.14));
                ui.painter()
                    .rect_stroke(rect, 4., Stroke::new(1.2_f32, ACCENT));
            }
        }
        if released {
            if !additive {
                self.selected_media.clear();
            }
            self.selected_media.extend(
                self.surface
                    .layout
                    .inside(area)
                    .into_iter()
                    .map(|(i, _)| ids[i]),
            );
            self.surface.anchor = None;
            ui.ctx().request_repaint();
        }
    }

    pub(in crate::gallery) fn thumbnail_card(&mut self, ui: &mut Ui, m: &GalleryCard, rect: Rect) {
        let id = m.id;
        let response = ui.interact(rect, ui.id().with(("media", id)), Sense::click_and_drag());
        self.paint_media(ui, rect, id);
        let selected = self.selected_media.contains(&id);
        let hover = response.hovered() || response.has_focus();
        if selected || hover {
            ui.painter().rect_stroke(
                rect.shrink(1.),
                6.,
                Stroke::new(
                    if selected { 2.5_f32 } else { 1.5_f32 },
                    if selected { ACCENT } else { HOVER_LINE },
                ),
            );
        }
        let check = Rect::from_min_size(rect.min + vec2(6., 6.), vec2(21., 21.));
        if (hover || !self.selected_media.is_empty()) && rect.height() > 30. {
            ui.painter().rect_filled(
                check,
                6.,
                if selected {
                    ACCENT
                } else {
                    Color32::from_white_alpha(236)
                },
            );
            ui.painter().rect_stroke(
                check,
                6.,
                Stroke::new(1.0_f32, if selected { ACCENT } else { LINE }),
            );
            if selected {
                icon(ui, check.shrink(3.), "check", Color32::WHITE);
            }
        }
        let p = self.ingest.dashboard.index.data.get(id);
        let rejected =
            self.pending_deletion.contains(&id) || p.is_some_and(|p| p.review == REJECTED);
        let (symbol, color, status) = if rejected {
            ("trash", DANGER, "待删除")
        } else if m.keep {
            ("check", ACCENT, "已保留")
        } else {
            ("clock", AMBER, "待审核")
        };
        if rect.height() > 30. {
            let dot = Rect::from_center_size(rect.right_top() + vec2(-16., 16.), vec2(21., 21.));
            ui.painter()
                .circle_filled(dot.center(), 10.5, Color32::from_white_alpha(238));
            icon(ui, dot.shrink(3.), symbol, color);
        }
        if response.clicked() {
            let point = response.interact_pointer_pos();
            let (ctrl, shift) =
                ui.input(|i| (i.modifiers.ctrl || i.modifiers.command, i.modifiers.shift));
            let check_click = point.is_some_and(|p| check.contains(p));
            if ctrl
                || shift
                || check_click
                || (!self.selected_media.is_empty() && self.surface.results.is_some())
            {
                if self.prefs.gallery_paged || self.surface.results.is_none() {
                    self.card_selection(id, shift, !selected);
                } else {
                    let ids = self.surface.ids().unwrap_or_default();
                    if let (true, Some(start), Some(end)) = (
                        shift,
                        self.surface
                            .anchor
                            .and_then(|a| ids.iter().position(|v| *v == a)),
                        ids.iter().position(|v| *v == id),
                    ) {
                        self.selected_media
                            .extend(ids[start.min(end)..=start.max(end)].iter().copied());
                    } else if selected {
                        self.selected_media.remove(&id);
                    } else {
                        self.selected_media.insert(id);
                    }
                }
                self.surface.anchor = Some(id);
            } else {
                self.open_media(id);
            }
            return;
        }
        if self.surface.drag.is_none() {
            response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_ui(|ui| {
                    let provider = self
                        .ingest
                        .stored
                        .get(&id)
                        .map(|s| s.post.provider.label())
                        .unwrap_or("本地");
                    ui.label(format!(
                        "{} × {}  ·  {provider}  ·  {status}",
                        m.width, m.height
                    ));
                    if let Some(p) = p {
                        let label = |v| match v {
                            1 => "已完成",
                            2 => "待复核",
                            _ => "未标注",
                        };
                        ui.weak(format!(
                            "优化标签 {}    自然语言 {}",
                            label(p.tags),
                            label(p.caption)
                        ));
                        ui.weak(
                            p.score
                                .map(|v| format!("美学评分 {v:.1} / 10"))
                                .unwrap_or_else(|| "美学未评分".into()),
                        );
                    }
                });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dragging_across_photos_never_opens_the_editor_and_actions_freeze_the_selection() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Default::default(), true, None);
        app.open_global_gallery(Some(0));
        let before = app.library.media.iter().map(|m| m.keep).collect::<Vec<_>>();
        let frame = |app: &mut BdmApp, events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1050., 720.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.gallery_page(ui));
                },
            );
        };
        frame(&mut app, vec![]);
        let from = egui::pos2(80., 139.);
        let to = egui::pos2(330., 166.);
        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Default::default(),
        };
        frame(
            &mut app,
            vec![egui::Event::PointerMoved(from), click(from, true)],
        );
        frame(&mut app, vec![egui::Event::PointerMoved(to)]);
        assert!(app.selected_media.is_empty());
        frame(&mut app, vec![click(to, false)]);
        assert_eq!(app.selected_media, BTreeSet::from([22, 23]));
        assert!(app.dialog.is_none());
        assert!(app.pending_deletion.is_empty());
        assert_eq!(
            before,
            app.library.media.iter().map(|m| m.keep).collect::<Vec<_>>()
        );
        app.open_action("优化");
        assert_eq!(app.action_ids(), vec![23, 22]);
        app.dialog = None;
        app.selected_media.clear();
        app.review_filter = 2;
        frame(&mut app, vec![]);
        app.open_action("导出");
        assert_eq!(app.action_ids().len(), 6);
        assert!(app.action_ids().iter().all(|i| i % 4 == 0));
    }

    #[test]
    fn masonry_preserves_ratio_and_queries_only_intersecting_tiles() {
        let mut wall = Wall::default();
        let cards = (0..30000)
            .map(|id| GalleryCard {
                id,
                width: 400,
                height: if id == 1 { 1200 } else { 300 },
                keep: false,
            })
            .collect::<Vec<_>>();
        wall.build(1032., 5, false, 0, &cards);
        let r = wall.lanes[1][0].1;
        assert_eq!(r.height(), r.width() * 3.);
        let visible = wall.inside(Rect::from_min_max(
            egui::pos2(0., 45000.),
            egui::pos2(1032., 45600.),
        ));
        assert!(!visible.is_empty() && visible.len() < 32);
        let selected = wall.inside(Rect::from_min_max(
            egui::pos2(190., 12.),
            egui::pos2(251., 97.),
        ));
        assert_eq!(
            selected.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec![0, 1]
        );
    }
}
