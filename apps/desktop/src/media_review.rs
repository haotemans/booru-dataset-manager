use crate::{
    app::{BdmApp, Dialog},
    image_editor::EditorTarget,
    model::Media,
    theme::*,
    widgets::*,
};
use bdm_domain::ingest::StoredMedia;
use eframe::egui::{self, vec2, Rect, RichText, Sense};
use std::sync::mpsc::Receiver;

pub(crate) mod hints;
mod previews;
mod session;
mod training;

pub(crate) fn pressed_once(ctx: &egui::Context, target: egui::Key) -> bool {
    ctx.input(|i| {
        !i.modifiers.any()
            && i.events.iter().any(|event| {
                matches!(event,
            egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. }
                if *key == target && !modifiers.any())
            })
    })
}

pub struct ReviewState {
    pub(crate) recycle: crate::review::RecyclePanel,
    pub(crate) order_hint: std::cell::Cell<usize>,
    pub tab: usize,
    pub(crate) complement: bdm_infrastructure::export::full::Text,
    pub auto_advance: bool,
    pub(crate) questions: std::collections::BTreeMap<usize, String>,
    pub(crate) session: session::Session,
    pub(crate) previews: previews::Previews,
    pub(crate) sidebar: bool,
    pub(crate) show_annotation_boxes: bool,
    region_editor: Option<training::editor::Editor>,
    history: Option<crate::agent_board::ReviewHistory>,
    canvas_id: Option<usize>,
    pub(crate) view: CanvasView,
    pub(crate) redownload: Option<(usize, Receiver<Result<StoredMedia, String>>)>,
    pub(crate) redownload_notice: Option<crate::redownload::RedownloadNotice>,
    #[cfg(test)]
    pub(crate) original_preview_provider: Option<crate::redownload::PreviewProvider>,
    #[cfg(test)]
    pub(crate) original_preview_button: Option<Rect>,
    #[cfg(test)]
    window: Option<Rect>,
    #[cfg(test)]
    footer: Option<Rect>,
    #[cfg(test)]
    keep_button: Option<Rect>,
    #[cfg(test)]
    reject_button: Option<Rect>,
    #[cfg(test)]
    next_button: Option<Rect>,
    #[cfg(test)]
    description_focus: Option<egui::Id>,
    #[cfg(test)]
    more_focus: Option<egui::Id>,
    #[cfg(test)]
    exit_crop_focus: Option<egui::Id>,
    #[cfg(test)]
    pub(crate) canvas: Option<Rect>,
    #[cfg(test)]
    pub(crate) load_original_button: Option<Rect>,
    #[cfg(test)]
    actual_pixels_focus: Option<egui::Id>,
    #[cfg(test)]
    fit_focus: Option<egui::Id>,
    #[cfg(test)]
    back_focus: Option<egui::Id>,
    #[cfg(test)]
    pub(crate) redownload_confirm_button: Option<Rect>,
    #[cfg(test)]
    pub(crate) redownload_cancel_button: Option<Rect>,
}

impl Default for ReviewState {
    fn default() -> Self {
        Self {
            recycle: Default::default(),
            order_hint: Default::default(),
            tab: 0,
            complement: bdm_infrastructure::export::full::Text::MixedShort,
            auto_advance: true,
            questions: Default::default(),
            session: Default::default(),
            previews: Default::default(),
            sidebar: false,
            show_annotation_boxes: false,
            region_editor: None,
            history: None,
            canvas_id: None,
            view: CanvasView::default(),
            redownload: None,
            redownload_notice: None,
            #[cfg(test)]
            original_preview_provider: None,
            #[cfg(test)]
            original_preview_button: None,
            #[cfg(test)]
            window: None,
            #[cfg(test)]
            footer: None,
            #[cfg(test)]
            keep_button: None,
            #[cfg(test)]
            reject_button: None,
            #[cfg(test)]
            next_button: None,
            #[cfg(test)]
            description_focus: None,
            #[cfg(test)]
            more_focus: None,
            #[cfg(test)]
            exit_crop_focus: None,
            #[cfg(test)]
            canvas: None,
            #[cfg(test)]
            load_original_button: None,
            #[cfg(test)]
            actual_pixels_focus: None,
            #[cfg(test)]
            fit_focus: None,
            #[cfg(test)]
            back_focus: None,
            #[cfg(test)]
            redownload_confirm_button: None,
            #[cfg(test)]
            redownload_cancel_button: None,
        }
    }
}

impl ReviewState {
    pub(crate) fn region_editor_open(&self) -> bool {
        self.region_editor.is_some()
    }

    pub(crate) fn reset_canvas(&mut self) {
        self.region_editor = None;
        self.canvas_id = None;
        self.session.ready = None;
        self.session.newer = None;
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CanvasView {
    pub(crate) zoom: f32,
    pan: egui::Vec2,
    actual_pixels: bool,
}

impl Default for CanvasView {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
            actual_pixels: false,
        }
    }
}

impl CanvasView {
    fn image_rect(self, stage: Rect, dimensions: egui::Vec2) -> Rect {
        Rect::from_center_size(
            stage.center() + self.pan,
            dimensions * self.fit(stage, dimensions) * self.zoom,
        )
    }

    fn fit(self, stage: Rect, dimensions: egui::Vec2) -> f32 {
        (stage.width() / dimensions.x).min(stage.height() / dimensions.y)
    }

    fn set_actual_pixels(&mut self, stage: Rect, dimensions: egui::Vec2, pixels_per_point: f32) {
        self.actual_pixels = true;
        self.pan = egui::Vec2::ZERO;
        self.match_actual_pixels(stage, dimensions, pixels_per_point);
    }

    fn match_actual_pixels(&mut self, stage: Rect, dimensions: egui::Vec2, pixels_per_point: f32) {
        // 1:1 is a display mode, not a multiplier tied to yesterday's fit box.
        // Folding the inspector, resizing or changing display scale must not zoom.
        if self.actual_pixels {
            self.zoom = 1.0 / (self.fit(stage, dimensions) * pixels_per_point);
        }
    }

    fn zoom_at(&mut self, stage: Rect, pointer: egui::Pos2, factor: f32) {
        self.actual_pixels = false;
        let zoom = (self.zoom * factor).clamp(0.1, 32.0);
        let offset = pointer - stage.center();
        self.pan = offset - (offset - self.pan) * (zoom / self.zoom);
        self.zoom = zoom;
    }

    fn constrain(&mut self, stage: Rect, dimensions: egui::Vec2) {
        let excess = ((self.image_rect(stage, dimensions).size() - stage.size()) * 0.5)
            .max(egui::Vec2::ZERO);
        self.pan = self.pan.clamp(-excess, excess);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewPixels {
    Detail,
    Preview,
    Thumbnail,
    Derived,
    Sample,
}

struct ReviewLayout {
    header: Rect,
    image: Rect,
    info: Option<Rect>,
    ratios: Rect,
    tools: Rect,
    footer: Rect,
}

impl ReviewLayout {
    fn new(rect: Rect, sidebar: bool) -> Self {
        let header = Rect::from_min_size(rect.min, vec2(rect.width(), 34.0));
        let footer = Rect::from_min_size(
            egui::pos2(rect.left(), rect.bottom() - 46.0),
            vec2(rect.width(), 46.0),
        );
        let tools = Rect::from_min_size(
            egui::pos2(rect.left(), footer.top() - 38.0),
            vec2(rect.width(), 34.0),
        );
        let ratios = Rect::from_min_size(
            egui::pos2(rect.left(), tools.top() - 36.0),
            vec2(rect.width(), 32.0),
        );
        let body = Rect::from_min_max(
            egui::pos2(rect.left(), header.bottom() + 6.0),
            egui::pos2(rect.right(), ratios.top() - 6.0),
        );
        let info_width = (body.width() * 0.28).clamp(280.0, 360.0);
        let info = sidebar.then(|| {
            Rect::from_min_max(egui::pos2(body.right() - info_width, body.top()), body.max)
        });
        let image = Rect::from_min_max(
            body.min,
            egui::pos2(
                info.map_or(body.right(), |r| r.left() - 10.0),
                body.bottom(),
            ),
        );
        Self {
            header,
            image,
            info,
            ratios,
            tools,
            footer,
        }
    }
}

impl BdmApp {
    pub(crate) fn capture_review_content(&mut self) {
        if !self.is_capture() {
            return;
        }
        let raw = "1girl bell blonde_hair blush bound commentary_request hair_between_eyes hair_ornament hairclip hands_up highres jingle_bell leotard long_hair looking_at_viewer low-tied_long_hair open_mouth phoenix_reffaella red_ribbon ribbon sh1zuki simple_background solo white_background white_leotard yellow_eyes zenless_zone_zero";
        if let Some(media) = self.library.media.iter_mut().find(|m| m.id == 3) {
            media.tags = raw.split_whitespace().map(str::to_owned).collect();
            media.width = 1930;
            media.height = 1849;
        }
        for tag in raw.split_whitespace() {
            self.workflows.rules.categories.insert(tag.into(), 0);
        }
        self.workflows.rules.categories.extend([
            ("sh1zuki".into(), 1),
            ("phoenix_reffaella".into(), 4),
            ("zenless_zone_zero".into(), 3),
        ]);
        self.workflows.artifacts.insert(
            (3, "tags".into()),
            bdm_infrastructure::workflows::TextArtifact {
                media_id: 3,
                kind: "tags".into(),
                content: raw
                    .split_whitespace()
                    .map(|tag| {
                        if tag == "sh1zuki" {
                            format!("@artist {tag}")
                        } else {
                            tag.into()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
                state: "complete".into(),
                reviewed: false,
                provenance: "synthetic-capture:tags:bdm-text-v1".into(),
            },
        );
    }

    pub(crate) fn show_media_review(&mut self, ctx: &egui::Context, id: usize) -> bool {
        if let Some(mut history) = self.media_review.history.take() {
            if history.show(self, ctx, id) {
                self.media_review.history = Some(history);
            }
            return false;
        }
        if !self.can_display(id) {
            let mut close = false;
            egui::Area::new("hidden_review".into())
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.weak("当前图片已隐藏");
                        if self.image_editor.has_draft(id) || self.media_review.region_editor_open()
                        {
                            ui.weak("已保留编辑草稿，恢复显示后可继续编辑。");
                        } else {
                            close = ui.button("返回图库").clicked()
                                || ctx.input(|i| i.key_pressed(egui::Key::Escape));
                        }
                    });
                });
            return close;
        }
        let Some(media) = self.review_media(id).cloned() else {
            return true;
        };
        if self.media_review.canvas_id != Some(id) {
            self.remember_review_position(id);
            self.clear_review_original();
            self.media_review.canvas_id = Some(id);
            self.media_review.view = CanvasView::default();
            self.form_error.clear();
            if self.prefs.auto_load_review_original {
                self.load_review_original(ctx, id);
            }
        }
        let redownload_blocks_review = self.redownload_blocks_review(id);
        if !redownload_blocks_review {
            if let Some(mut editor) = self.media_review.region_editor.take() {
                if editor.show(self, ctx, &media) {
                    self.media_review.region_editor = Some(editor);
                }
                return false;
            }
        }
        let screen = crate::window_chrome::content_rect(ctx);
        self.image_editor.reset(id);
        let was_editing = self.image_editor.visible || self.image_editor.active();
        self.editor_poll(ctx);
        if !was_editing
            && !redownload_blocks_review
            && !ctx.wants_keyboard_input()
            && !ctx.memory(|m| m.any_popup_open())
        {
            if pressed_once(ctx, egui::Key::C) {
                self.change_editor_tool(ctx, id, EditorTarget::Crop(self.image_editor.crop.ratio));
            } else if pressed_once(ctx, egui::Key::R) {
                self.change_editor_tool(ctx, id, EditorTarget::Repair);
            }
        }
        let size = screen.size() - vec2(16.0, 16.0);
        let mut close = false;
        let response = egui::Window::new("图片工作台")
            .id(egui::Id::new("media_review_dialog"))
            .order(egui::Order::Foreground)
            .enabled(!redownload_blocks_review)
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .movable(false)
            .fixed_pos(screen.min)
            .fixed_size(size)
            .frame(egui::Frame::none().fill(NAV).inner_margin(8.0))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                let inpainting = self.image_editor.visible && !self.image_editor.cropping;
                let mut layout = ReviewLayout::new(rect, self.media_review.sidebar || inpainting);
                if self.media_review.session.newer == Some(id) {
                    let banner =
                        Rect::from_min_size(layout.image.min, vec2(layout.image.width(), 28.0));
                    if ui
                        .put(banner, egui::Button::new("图片已更新 · 查看新版"))
                        .clicked()
                    {
                        if let Err(error) = self.refresh_single_media(id) {
                            self.form_error = error;
                        }
                        self.media_review.view = CanvasView::default();
                        ctx.request_repaint();
                        return;
                    }
                    layout.image.min.y += 30.0;
                }
                if let Some(reason) = self
                    .media_review
                    .questions
                    .get(&id)
                    .filter(|_| !media.keep && !self.pending_deletion.contains(&id))
                {
                    let banner =
                        Rect::from_min_size(layout.image.min, vec2(layout.image.width(), 28.0));
                    ui.put(
                        banner,
                        egui::Label::new(RichText::new(format!("待复核 · {reason}")).color(AMBER))
                            .truncate(),
                    )
                    .on_hover_text(reason);
                    layout.image.min.y += 30.0;
                }
                #[cfg(test)]
                {
                    self.media_review.footer = Some(layout.footer);
                }
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(layout.header), |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let from_gallery =
                            self.gallery && self.board.is_none() && self.quality.is_none();
                        let back = tool_button(
                            ui,
                            "back",
                            if from_gallery {
                                "返回图库"
                            } else {
                                "返回工作区"
                            },
                            false,
                        )
                        .on_hover_text("返回原位置 · Esc；未保存的编辑会先询问。");
                        #[cfg(test)]
                        {
                            self.media_review.back_focus = Some(back.id);
                        }
                        close |= back.clicked();
                        ui.separator();
                        ui.label(
                            RichText::new(if inpainting {
                                "修复工作台"
                            } else if self.image_editor.visible && self.image_editor.cropping {
                                "裁剪工作台"
                            } else {
                                "图片工作台"
                            })
                            .font(medium(16.0)),
                        );
                        badge(
                            ui,
                            if self.pending_deletion.contains(&id) {
                                "待删除"
                            } else if media.keep {
                                "已保留"
                            } else {
                                "未判断"
                            },
                            if self.pending_deletion.contains(&id) {
                                DANGER
                            } else if media.keep {
                                ACCENT
                            } else {
                                AMBER
                            },
                        );
                        let name_width = (ui.available_width() - 248.0).clamp(48.0, 340.0);
                        ui.add_sized(
                            [name_width, 28.0],
                            egui::Label::new(RichText::new(self.media_name(id)).size(13.0))
                                .truncate(),
                        )
                        .on_hover_text(self.media_name(id));
                        ui.label(
                            RichText::new(format!("{} × {}", media.width, media.height))
                                .size(12.0)
                                .color(MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !self.pending_deletion.is_empty()
                                && ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("核对待删除").color(DANGER),
                                        )
                                        .min_size(vec2(94.0, 36.0)),
                                    )
                                    .clicked()
                            {
                                self.open_deletion_review(Some(id));
                                close = true;
                            }
                        });
                    });
                });
                ui.painter().line_segment(
                    [layout.header.left_bottom(), layout.header.right_bottom()],
                    egui::Stroke::new(1.0_f32, LINE),
                );
                let pixels = ui
                    .allocate_new_ui(egui::UiBuilder::new().max_rect(layout.image), |ui| {
                        ui.set_clip_rect(layout.image);
                        self.review_canvas(ui, &media, layout.image)
                    })
                    .inner;
                if let Some(info_rect) = layout.info {
                    ui.painter().vline(
                        info_rect.left(),
                        info_rect.y_range(),
                        egui::Stroke::new(1.0_f32, LINE),
                    );
                    let info = info_rect.shrink(12.0);
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(info), |ui| {
                        ui.set_clip_rect(info);
                        if inpainting {
                            self.editor_panel(ui, id, info.height());
                        } else {
                            self.review_info(ui, &media, info.height());
                        }
                    });
                }
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(layout.ratios), |ui| {
                    self.crop_ratio_buttons(ui, id);
                });
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(layout.tools), |ui| {
                    self.review_toolbar(ui, &media, layout.image, pixels);
                });
                ui.painter().line_segment(
                    [layout.footer.left_top(), layout.footer.right_top()],
                    egui::Stroke::new(1.0_f32, LINE),
                );
                let showing = pixels != ReviewPixels::Thumbnail
                    && pixels != ReviewPixels::Derived
                    && !was_editing
                    && !self.image_editor.visible
                    && !self.image_editor.active()
                    && self.image_editor.pending_exit.is_none()
                    && !redownload_blocks_review
                    && self.media_review.session.newer != Some(id);
                let ready = showing && self.media_review.session.ready == Some(id);
                self.media_review.session.ready = showing.then_some(id);
                if showing && !ready {
                    ctx.request_repaint();
                }
                let mut decision = None;
                // egui counts rapid clicks across different controls as a
                // double click too. Moving from Reject to Keep is a correction.
                let previous_click = self.media_review.session.last_verdict_click;
                if ctx.input(|i| i.pointer.any_click()) {
                    self.media_review.session.last_verdict_click = None;
                }
                let mut navigation = None;
                let mut undo = false;
                ui.allocate_new_ui(
                    egui::UiBuilder::new().max_rect(layout.footer.shrink2(vec2(0.0, 4.0))),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.horizontal(|ui| {
                            for (keep, label, shortcut) in
                                [(true, "保留", "W"), (false, "待删除", "S")]
                            {
                                let pending = self.pending_deletion.contains(&id);
                                let selected = if keep {
                                    media.keep && !pending
                                } else {
                                    pending
                                };
                                let button = ui
                                    .add_enabled_ui(ready, |ui| {
                                        crate::review_ui::decision(
                                            ui, label, shortcut, selected, keep, !keep,
                                        )
                                    })
                                    .inner;
                                #[cfg(test)]
                                if keep {
                                    self.media_review.keep_button = Some(button.rect);
                                } else {
                                    self.media_review.reject_button = Some(button.rect);
                                }
                                if ready && button.clicked() {
                                    let repeated =
                                        button.double_clicked() || button.triple_clicked();
                                    if !repeated || previous_click == Some(!keep) {
                                        decision = Some(keep);
                                    }
                                    self.media_review.session.last_verdict_click = Some(keep);
                                }
                            }
                            ui.add_space(10.0);
                            let can_undo = !was_editing
                                && !self.image_editor.visible
                                && self.media_review.session.can_undo();
                            let back = crate::review_ui::add_enabled_button(
                                ui,
                                can_undo,
                                egui::Button::new("撤销 · Z"),
                            );
                            undo =
                                back.clicked() && !back.double_clicked() && !back.triple_clicked();
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let next = icon_button(
                                        ui,
                                        "forward",
                                        "跳过，不改变判定 · D / →",
                                        false,
                                    );
                                    #[cfg(test)]
                                    {
                                        self.media_review.next_button = Some(next.rect);
                                    }
                                    if next.clicked() {
                                        navigation = Some(true);
                                    }
                                    let position = self.review_position(id);
                                    ui.add_sized(
                                        [84.0, 40.0],
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{} / {}",
                                                position.map_or(0, |p| p + 1),
                                                self.review_order.len()
                                            ))
                                            .size(13.0),
                                        ),
                                    );
                                    if icon_button(ui, "back", "上一张 · A / ←", false).clicked()
                                    {
                                        navigation = Some(false);
                                    }
                                },
                            );
                        });
                    },
                );
                let review_keys = !was_editing
                    && !self.redownload_blocks_review(id)
                    && !self.image_editor.active()
                    && !self.image_editor.visible
                    && !self.image_editor.cropping
                    && self.image_editor.preview.is_none()
                    && !ctx.wants_keyboard_input()
                    && !ctx.memory(|m| m.any_popup_open());
                if review_keys && !ctx.input(|i| i.modifiers.any()) {
                    ctx.input_mut(|i| {
                        i.events.retain(|event| {
                            let egui::Event::Key {
                                key,
                                pressed: true,
                                repeat: false,
                                modifiers,
                                ..
                            } = event
                            else {
                                return true;
                            };
                            if modifiers.any() {
                                return true;
                            }
                            use egui::Key;
                            match key {
                                Key::W | Key::S => {
                                    if ready && decision.is_none() {
                                        decision = Some(*key == Key::W);
                                    }
                                }
                                Key::Z => undo = self.media_review.session.can_undo(),
                                Key::A | Key::ArrowLeft => navigation = Some(false),
                                Key::D | Key::ArrowRight => navigation = Some(true),
                                Key::Space => {
                                    if !self.selected_media.remove(&id) {
                                        self.selected_media.insert(id);
                                    }
                                }
                                _ => return true,
                            }
                            false
                        });
                    });
                }
                if review_keys
                    && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::A))
                {
                    self.selected_media
                        .extend(self.review_order.iter().copied());
                }
                if close || self.dialog.is_some() || self.image_editor.pending_exit.is_some() {
                    return;
                }
                if undo && !was_editing && !self.image_editor.visible && !redownload_blocks_review {
                    match self.undo_review(id) {
                        Ok(target) if target != id => {
                            self.dialog = Some(Dialog::Media(target));
                            close = true;
                        }
                        Ok(_) => {}
                        Err(error) => self.form_error = error,
                    }
                    return;
                }
                if let Some(keep) = decision.filter(|_| ready) {
                    if let Err(error) = self.save_review_decision(id, keep) {
                        self.form_error = error;
                        return;
                    }
                    navigation = None;
                    if self.media_review.auto_advance {
                        if self.review_order.last() == Some(&id) {
                            self.notify(ctx, "已到最后一张，可按 Z 撤销。");
                        } else {
                            navigation = Some(true);
                        }
                    }
                }
                if let Some(forward) = navigation {
                    if let Some(neighbor) = self.review_neighbor(id, forward) {
                        if neighbor != id {
                            self.dialog = Some(Dialog::Media(neighbor));
                            close = true;
                        }
                    }
                }
            });
        #[cfg(test)]
        {
            self.media_review.window = response.map(|r| r.response.rect);
        }
        #[cfg(not(test))]
        let _ = response;
        close
    }

    fn review_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        media: &Media,
        stage: Rect,
        pixels: ReviewPixels,
    ) {
        let id = media.id;
        let inpainting = self.image_editor.visible && !self.image_editor.cropping;
        let busy = self.image_editor.active();
        ui.horizontal_centered(|ui| {
            ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::NONE;
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.spacing_mut().interact_size.y = 28.0;
            ui.spacing_mut().button_padding = vec2(8.0, 4.0);
            self.crop_confirm_button(ui, id);
            let edit = ui
                .add_enabled_ui(!busy, |ui| tool_button(ui, "brush", "修复", inpainting))
                .inner
                .on_hover_text("局部修复 · R");
            #[cfg(test)]
            {
                self.image_editor.editor_button = Some(edit.rect);
                self.image_editor.repair_focus = Some(edit.id);
            }
            if edit.clicked() {
                let target = if inpainting { EditorTarget::Review } else { EditorTarget::Repair };
                self.change_editor_tool(ui.ctx(), id, target);
            }
            let inspecting = self.media_review.sidebar && !inpainting;
            let description = ui
                .add_enabled_ui(!busy || !inpainting, |ui| {
                    tool_button(ui, "text", "检查器", inspecting)
                })
                .inner
                .on_hover_text(if inspecting {
                    "收起检查器"
                } else {
                    "检查这张图的标签、Caption 与标注"
                });
            #[cfg(test)]
            {
                self.media_review.description_focus = Some(description.id);
            }
            if description.clicked() {
                if inpainting {
                    self.change_editor_tool(ui.ctx(), id, EditorTarget::Inspector);
                } else {
                    self.media_review.sidebar = !inspecting;
                }
                ui.ctx().request_repaint();
            }
            ui.separator();
            self.review_view_controls(ui, media, stage, pixels);
            let _more = ui.menu_button("更多", |ui| {
                if ui.checkbox(&mut self.media_review.auto_advance, "自动下一张").changed() {
                    if self.media_review.session.queue {
                        self.prefs.review_auto_advance = self.media_review.auto_advance;
                    } else {
                        self.prefs.browse_auto_advance = self.media_review.auto_advance;
                    }
                }
                if self.image_editor.visible && self.image_editor.cropping && !busy {
                    if ui.button("重新框选").clicked() {
                        self.image_editor.crop.selection = None;
                        ui.close_menu();
                    }
                    let exit_crop = ui.button("退出裁剪");
                    #[cfg(test)]
                    {
                        self.media_review.exit_crop_focus = Some(exit_crop.id);
                    }
                    if exit_crop.clicked() {
                        self.change_editor_tool(ui.ctx(), id, EditorTarget::Review);
                        ui.close_menu();
                    }
                }
                if self
                    .ingest
                    .stored
                    .get(&id)
                    .is_some_and(|stored| stored.edit.is_some() && stored.training_master.is_none())
                    && ui
                        .add_enabled(!busy, egui::Button::new("恢复完整原图"))
                        .clicked()
                {
                    if let Err(error) = self.restore_last_edit(ui.ctx(), id) {
                        self.form_error = error;
                    }
                    ui.close_menu();
                }
                ui.add_enabled_ui(!busy, |ui| {
                    ui.checkbox(&mut self.prefs.confirm_image_edits, "局部修复后二次确认");
                });
                ui.checkbox(&mut self.media_review.show_annotation_boxes, "显示标注框")
                    .on_hover_text(
                        "人物、文字、水印、贴纸等区域；仅显示与当前图片哈希一致的标注，不修改图片像素。",
                    );
                if !self.demo && !self.is_capture() &&
                    ui.add_enabled(!busy&&!self.image_editor.visible&&!self.image_editor.has_draft(id),egui::Button::new("标注历史与回退"))
                        .on_disabled_hover_text("请先处理当前图片编辑草稿。").clicked(){
                    self.media_review.history=crate::agent_board::ReviewHistory::open(self,ui.ctx(),id);
                    if self.media_review.history.is_none(){self.form_error="无法确认当前图库，请刷新。".into();}
                    ui.close_menu();
                }
                ui.label(
                    RichText::new("← → 切图 · 滚轮缩放 · 双击适应")
                        .size(11.0)
                        .color(MUTED),
                );
            });
            #[cfg(test)]
            {
                self.image_editor.more_button = Some(_more.response.rect);
                self.media_review.more_focus = Some(_more.response.id);
            }
            if !self.form_error.is_empty() {
                ui.label(RichText::new("操作失败").size(12.0).color(DANGER))
                    .on_hover_text(&self.form_error);
            }
        });
    }

    fn review_dimensions(&self, media: &Media) -> egui::Vec2 {
        if self.image_editor.visible && self.image_editor.show_preview {
            if let Some(preview) = &self.image_editor.preview {
                if let Some(plan) = &preview.training {
                    return vec2(plan.output[0] as f32, plan.output[1] as f32);
                }
                if let Some(crop) = preview.crop {
                    return vec2(crop.width as f32, crop.height as f32);
                }
            }
        }
        vec2(media.width.max(1) as f32, media.height.max(1) as f32)
    }

    fn review_view_controls(
        &mut self,
        ui: &mut egui::Ui,
        media: &Media,
        stage: Rect,
        pixels: ReviewPixels,
    ) {
        let master = self
            .ingest
            .stored
            .get(&media.id)
            .is_some_and(|m| m.training_master.is_some());
        let dimensions = self.review_dimensions(media);
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.spacing_mut().button_padding = vec2(10.0, 5.0);
        ui.spacing_mut().interact_size.y = 28.0;
        let open = ui
            .add_enabled_ui(
                !self.demo
                    && !self.is_capture()
                    && self
                        .ingest
                        .stored
                        .get(&media.id)
                        .is_some_and(|m| m.path.is_file()),
                |ui| tool_icon(ui, "external", "用系统查看器打开本地图片", false),
            )
            .inner;
        #[cfg(test)]
        {
            self.image_editor.open_button = Some(open.rect);
        }
        if open.clicked() {
            if let Err(error) = self.open_original(media.id) {
                if self.image_editor.visible {
                    self.image_editor.error = error;
                } else {
                    self.form_error = error;
                }
            }
        }
        let download = tool_icon(ui, "reset", "来源原图", false)
            .on_hover_text("从来源下载临时预览，或经确认后替换当前图片。");
        #[cfg(test)]
        {
            self.image_editor.redownload_button = Some(download.rect);
        }
        if download.clicked() {
            self.request_redownload(ui.ctx(), media.id);
        }
        let view = self.media_review.view;
        let fit = tool_icon(
            ui,
            "fit",
            "适应窗口",
            !view.actual_pixels && view.zoom == 1.0 && view.pan == egui::Vec2::ZERO,
        );
        #[cfg(test)]
        {
            self.media_review.fit_focus = Some(fit.id);
        }
        if fit.clicked() {
            self.media_review.view = CanvasView::default();
            ui.ctx().request_repaint();
        }
        let limit = crate::textures::side_limit(ui.ctx()) as f32;
        let within_texture_limit = dimensions.x <= limit && dimensions.y <= limit;
        let actual_pixels = crate::review_ui::add_enabled_button(
            ui,
            within_texture_limit,
            egui::Button::new("100%").selected(self.media_review.view.actual_pixels),
        );
        let actual_pixels = if within_texture_limit {
            actual_pixels.on_hover_text("按屏幕物理像素查看；需要时加载当前本地图，不联网。")
        } else {
            actual_pixels
                .on_disabled_hover_text("当前图片超过本设备的纹理尺寸上限；可用系统查看器查看。")
        };
        #[cfg(test)]
        {
            self.media_review.actual_pixels_focus = Some(actual_pixels.id);
        }
        if actual_pixels.clicked() {
            self.media_review.view.set_actual_pixels(
                stage,
                dimensions,
                ui.ctx().pixels_per_point(),
            );
            if matches!(pixels, ReviewPixels::Thumbnail | ReviewPixels::Preview)
                && self.ingest.detail_requested != Some(media.id)
            {
                self.load_review_original(ui.ctx(), media.id);
            }
            ui.ctx().request_repaint();
        }
        for (kind, label, factor) in [("minus", "缩小", 1.0 / 1.25), ("plus", "放大", 1.25)] {
            if tool_icon(ui, kind, label, false).clicked() {
                self.media_review
                    .view
                    .zoom_at(stage, stage.center(), factor);
                if factor > 1.0
                    && matches!(pixels, ReviewPixels::Thumbnail | ReviewPixels::Preview)
                    && self.ingest.detail_requested != Some(media.id)
                {
                    self.load_review_original(ui.ctx(), media.id);
                }
            }
        }
        let scale = self.media_review.view.fit(stage, dimensions)
            * self.media_review.view.zoom
            * ui.ctx().pixels_per_point();
        let source = match pixels {
            ReviewPixels::Thumbnail => " · 缩略图",
            ReviewPixels::Derived | ReviewPixels::Preview => " · 预览",
            ReviewPixels::Detail | ReviewPixels::Sample => "",
        };
        ui.label(
            RichText::new(format!("{:.0}%{source}", scale * 100.0))
                .size(12.0)
                .color(MUTED),
        );
        ui.separator();
        ui.spacing_mut().interact_size.y = 24.0;
        let requested = self.ingest.detail_requested == Some(media.id);
        let editing = self.image_editor.visible;
        let load = ui
            .add_enabled_ui(
                !self.demo
                    && !self.is_capture()
                    && !editing
                    && self.media_review.session.newer != Some(media.id)
                    && self
                        .ingest
                        .stored
                        .get(&media.id)
                        .is_some_and(|m| m.path.is_file()),
                |ui| tool_button(ui, "image", if master { "母版" } else { "原图" }, requested),
            )
            .inner
            .on_hover_text(if requested {
                "切换到整图预览"
            } else if master {
                "查看图库中的训练母版。"
            } else {
                "加载原图以查看完整细节"
            });
        #[cfg(test)]
        {
            self.media_review.load_original_button = Some(load.rect);
        }
        if load.clicked() {
            if requested {
                self.clear_review_original();
                self.media_review.view.actual_pixels = false;
            } else {
                self.load_review_original(ui.ctx(), media.id);
            }
        }
        let detail_ready = self
            .ingest
            .detail_texture
            .as_ref()
            .is_some_and(|(ready, _)| *ready == media.id);
        if requested && !detail_ready {
            if let Some((_, error)) = self
                .ingest
                .detail_error
                .as_ref()
                .filter(|(failed, _)| *failed == media.id)
            {
                ui.label(RichText::new("加载失败").color(DANGER))
                    .on_hover_text(error);
                if ui.button("重试").clicked() {
                    self.load_review_original(ui.ctx(), media.id);
                }
            } else {
                ui.spinner().on_hover_text("正在加载图像");
            }
        }
    }

    fn review_canvas(&mut self, ui: &mut egui::Ui, media: &Media, stage: Rect) -> ReviewPixels {
        let detail = self.review_texture(ui.ctx(), media.id);
        let detail_ready = detail.is_some();
        let stage_preview = self.review_preview(ui.ctx(), media.id, stage, detail_ready);
        let preview_ready = stage_preview.is_some();
        let texture = detail.or(stage_preview).or_else(|| {
            if self.is_capture() {
                self.ingest.textures.get(&media.id).cloned()
            } else {
                None
            }
        });
        let preview = if self.image_editor.visible && self.image_editor.show_preview {
            self.image_editor.texture.clone()
        } else {
            None
        };
        let dimensions = self.review_dimensions(media);
        self.media_review
            .view
            .match_actual_pixels(stage, dimensions, ui.ctx().pixels_per_point());
        ui.painter().rect_filled(stage, 0.0, PANEL);
        let response = ui.interact(
            stage,
            ui.id().with(("review-canvas", media.id)),
            Sense::click_and_drag(),
        );
        #[cfg(test)]
        {
            self.media_review.canvas = Some(stage);
        }
        let previous_zoom = self.media_review.view.zoom;
        // Smooth wheel deltas may outlive the pointer. Never apply the tail
        // around the canvas center after the cursor leaves the image area.
        let pointer = ui.input(|i| i.pointer.hover_pos());
        if let Some(pointer) = pointer.filter(|p| response.hovered() && stage.contains(*p)) {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.0 {
                self.media_review
                    .view
                    .zoom_at(stage, pointer, (scroll * 0.005).exp());
            }
            let pinch = ui.input(|i| i.zoom_delta());
            if (pinch - 1.0).abs() > f32::EPSILON {
                self.media_review.view.zoom_at(stage, pointer, pinch);
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
        if preview.is_none()
            && self.ingest.detail_requested != Some(media.id)
            && (self.media_review.view.zoom > previous_zoom || self.image_editor.visible)
        {
            self.load_review_original(ui.ctx(), media.id);
        }
        let selecting = self.image_editor.selecting();
        if response.dragged_by(egui::PointerButton::Secondary)
            || (!selecting && response.dragged_by(egui::PointerButton::Primary))
        {
            self.media_review.view.pan += ui.input(|i| i.pointer.delta());
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
        if response.double_clicked() && !selecting {
            self.media_review.view = CanvasView::default();
        }
        self.media_review.view.constrain(stage, dimensions);
        let image_rect = self.media_review.view.image_rect(stage, dimensions);
        let mut canvas_ui = ui.new_child(egui::UiBuilder::new().max_rect(stage));
        canvas_ui.set_clip_rect(stage);
        let pixels = if preview.is_some() {
            ReviewPixels::Derived
        } else if detail_ready {
            ReviewPixels::Detail
        } else if preview_ready {
            ReviewPixels::Preview
        } else if self.demo || self.is_capture() {
            ReviewPixels::Sample
        } else {
            ReviewPixels::Thumbnail
        };
        if let Some(texture) = preview.or(texture) {
            canvas_ui.painter().image(
                texture.id(),
                image_rect,
                Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            self.paint_media(&canvas_ui, image_rect, media.id);
        }
        if pixels != ReviewPixels::Derived && !self.image_editor.visible {
            self.paint_annotation_boxes(canvas_ui.painter(), image_rect, media.id);
        }
        self.editor_canvas(&canvas_ui, &response, image_rect, dimensions);
        if pixels == ReviewPixels::Thumbnail && self.media_review.previews.failed(media.id) {
            self.preview_failure(ui, stage, media.id);
        }
        pixels
    }
    fn paint_annotation_boxes(&self, painter: &egui::Painter, image: Rect, id: usize) {
        if !self.media_review.show_annotation_boxes {
            return;
        }
        let Some(details) = self.current_review_details(id) else {
            return;
        };
        let draw = |bbox: [i64; 4], label: &str, color: egui::Color32| {
            let rect = Rect::from_min_max(
                image.min + vec2(bbox[0] as f32, bbox[1] as f32) * image.size() / 1000.0,
                image.min + vec2(bbox[2] as f32, bbox[3] as f32) * image.size() / 1000.0,
            );
            painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.5_f32, color));
            let text =
                painter.layout_no_wrap(label.into(), egui::FontId::proportional(12.0), color);
            let at = rect.min + vec2(3.0, 3.0);
            painter.rect_filled(
                Rect::from_min_size(at, text.size() + vec2(4.0, 2.0)),
                2.0,
                egui::Color32::from_black_alpha(210),
            );
            painter.galley(at + vec2(2.0, 1.0), text, color);
        };
        for (bbox, label, color) in annotation_boxes(details) {
            draw(bbox, label, color);
        }
    }

    fn current_review_details(
        &self,
        id: usize,
    ) -> Option<&bdm_infrastructure::ai::AnnotationDetails> {
        if self.image_editor.visible
            && self.image_editor.show_preview
            && (self.image_editor.preview.is_some() || self.image_editor.texture.is_some())
        {
            return None;
        }
        let sha = &self.ingest.stored.get(&id)?.sha256;
        self.workflows
            .annotation_details
            .get(&id)
            .filter(|d| !sha.is_empty() && d.image_sha256.as_ref() == Some(sha))
    }

    fn review_info(&mut self, ui: &mut egui::Ui, media: &Media, height: f32) {
        let id = media.id;
        egui::Frame::none()
            .fill(NAV)
            .rounding(6.0)
            .inner_margin(3.0)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(3.0, 3.0);
                let width = (ui.available_width() - 6.0) / 3.0;
                for (row, labels) in training::TABS.chunks(3).enumerate() {
                    ui.horizontal(|ui| {
                        for (column, label) in labels.iter().enumerate() {
                            let index = row * 3 + column;
                            let selected = self.media_review.tab == index;
                            if crate::review_ui::choice(ui, label, selected, width).clicked() {
                                self.media_review.tab = index;
                            }
                        }
                    });
                }
            });
        ui.add_space(8.0);
        let tab = self.media_review.tab;
        if tab >= 3 {
            self.review_training_panel(ui, id, height);
            return;
        }
        let kind = if tab == 2 { "caption" } else { "tags" };
        let artifact = self.review_output(id, tab);
        let content = self.review_text(media, tab);
        let (empty_title, empty_hint) = self.review_empty_message(id, tab);
        let groups = if tab == 0 {
            raw_tag_groups(
                &content,
                self.ingest.stored.get(&id).map(|s| &s.post),
                &self.workflows.rules,
            )
        } else {
            grouped_tags(&content, &self.workflows.rules)
        };
        let needs_confirmation = tab != 0
            && !self.demo
            && !self.is_capture()
            && artifact
                .as_ref()
                .is_some_and(|a| !a.reviewed && a.state == "needs_review");
        let error_height = if self.form_error.is_empty() {
            0.0
        } else {
            64.0
        };
        let bottom = ui.max_rect().top() + height;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if tab == 0 {
                    "来源标签"
                } else if tab == 2 {
                    "自然语言"
                } else {
                    "优化标签"
                })
                .size(12.0)
                .color(MUTED),
            );
            if artifact.as_ref().is_some_and(|a| a.reviewed) && tab != 0 {
                badge(ui, "已确认", ACCENT);
            } else if artifact.as_ref().is_some_and(|a| a.state == "complete") {
                badge(ui, "已完成", ACCENT);
            } else if artifact.is_some() && tab != 0 {
                badge(ui, "待复核", AMBER);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(
                        !content.is_empty(),
                        egui::Button::new(RichText::new("复制").size(12.0))
                            .min_size(vec2(48.0, 28.0)),
                    )
                    .clicked()
                {
                    ui.output_mut(|o| o.copied_text = content.clone());
                }
                if tab != 2 && !content.is_empty() {
                    ui.label(
                        RichText::new(format!(
                            "{} 个标签",
                            groups.iter().map(|(_, tags)| tags.len()).sum::<usize>()
                        ))
                        .size(12.0)
                        .color(MUTED),
                    );
                }
            });
        });
        ui.add_space(8.0);
        let body_height = (bottom
            - ui.cursor().top()
            - if needs_confirmation { 48.0 } else { 0.0 }
            - error_height)
            .max(1.0);
        egui::ScrollArea::vertical()
            .id_salt(("review-text", id, tab))
            .max_height(body_height)
            .min_scrolled_height(body_height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if needs_confirmation {
                    if let Some(details) = self.current_review_details(id) {
                        for reason in &details.review_reasons {
                            ui.colored_label(AMBER, reason);
                        }
                    }
                }
                if content.is_empty() {
                    ui.add_space((body_height * 0.23).max(12.0));
                    ui.vertical_centered(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                        icon(ui, rect.shrink(6.0), "tag", MUTED);
                        ui.add_space(10.0);
                        ui.label(RichText::new(empty_title).font(medium(15.0)));
                        ui.label(RichText::new(empty_hint).size(12.0).color(MUTED));
                    });
                } else if tab == 0 {
                    crate::review_ui::section().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 8.0;
                        for index in [1, 2] {
                            let (name, tags) = &groups[index];
                            ui.horizontal_top(|ui| {
                                ui.add_sized(
                                    [52.0, 26.0],
                                    egui::Label::new(RichText::new(*name).size(12.0).color(MUTED)),
                                );
                                ui.vertical(|ui| {
                                    if tags.is_empty() {
                                        ui.label(RichText::new("无").size(12.0).color(MUTED));
                                    } else {
                                        raw_review_tags(ui, tags, Some(index - 1));
                                    }
                                });
                            });
                        }
                    });
                    ui.add_space(14.0);
                    for index in [0, 3, 4, 5] {
                        let (name, tags) = &groups[index];
                        if tags.is_empty() {
                            continue;
                        }
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(*name).font(medium(13.0)));
                            ui.label(
                                RichText::new(tags.len().to_string())
                                    .size(12.0)
                                    .color(MUTED),
                            );
                        });
                        ui.add_space(6.0);
                        if tags.is_empty() {
                            ui.label(RichText::new("无").size(12.0).color(MUTED));
                        } else {
                            raw_review_tags(
                                ui,
                                tags,
                                match index {
                                    1 => Some(0),
                                    2 => Some(1),
                                    _ => None,
                                },
                            );
                        }
                        ui.add_space(12.0);
                    }
                } else if tab == 2 {
                    egui::Frame::none()
                        .fill(NAV)
                        .rounding(6.0)
                        .inner_margin(12.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(RichText::new(&content).size(13.0))
                                    .wrap()
                                    .selectable(true),
                            );
                        });
                } else {
                    if groups.iter().take(3).any(|(_, tags)| !tags.is_empty()) {
                        egui::Frame::none()
                            .fill(NAV)
                            .rounding(6.0)
                            .inner_margin(12.0)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 10.0;
                                for (index, (name, tags)) in groups.iter().take(3).enumerate() {
                                    if tags.is_empty() {
                                        continue;
                                    }
                                    ui.horizontal_top(|ui| {
                                        ui.add_sized(
                                            [36.0, 22.0],
                                            egui::Label::new(
                                                RichText::new(*name).size(12.0).color(MUTED),
                                            ),
                                        );
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                            review_tags(ui, tags, Some(index));
                                        });
                                    });
                                }
                            });
                        ui.add_space(16.0);
                    }
                    for (name, tags) in groups.iter().skip(3) {
                        if tags.is_empty() {
                            continue;
                        }
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(*name).font(medium(13.0)));
                            ui.label(
                                RichText::new(tags.len().to_string())
                                    .size(12.0)
                                    .color(MUTED),
                            );
                        });
                        ui.add_space(6.0);
                        review_tags(ui, tags, None);
                        ui.add_space(16.0);
                    }
                }
                if tab != 0 && !self.demo && !self.is_capture() {
                    ui.add_space(10.0);
                    egui::Frame::none()
                        .fill(NAV)
                        .rounding(6.0)
                        .inner_margin(10.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new("补充提示重审 · 同步更新自然语言与标签")
                                    .size(12.0)
                                    .color(MUTED),
                            );
                            ui.add_space(4.0);
                            let Some(target)=hints::RefineTarget::current(self,id) else {
                                ui.weak("无法确认当前工作图版本。");
                                return;
                            };
                            let hint=hints::input(ui,&target);
                            ui.add_space(6.0);
                            if ui
                                .add_enabled(
                                    !self.workflow_active() && !self.ingest_active(),
                                    egui::Button::new(
                                        RichText::new("用补充提示重新优化此图").size(12.0),
                                    ),
                                )
                                .clicked()
                            {
                                match self.start_review_refinement(ui.ctx(), &target, &hint) {
                                    Ok(()) => {}
                                    Err(err) => self.form_error = err,
                                }
                            }
                        });
                }
                if let Some(stored) = self.ingest.stored.get(&id).cloned().filter(|_| tab != 2) {
                    let warnings =
                        bdm_domain::tags::normalize_media_tags(&stored, &self.workflows.rules)
                            .warnings;
                    if !warnings.is_empty() {
                        ui.separator();
                        egui::CollapsingHeader::new(format!("标签提示 · {}", warnings.len())).show(
                            ui,
                            |ui| {
                                for warning in warnings {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(warning).size(12.0).color(AMBER),
                                        )
                                        .wrap(),
                                    );
                                }
                            },
                        );
                    }
                    let check = self.workflows.rules.evaluate_media_characters(&stored);
                    if !check.ambiguous_bases.is_empty()
                        || !check.preserved_bases.is_empty()
                        || !check.forced_drop_bases.is_empty()
                        || !check.redundant_bases.is_empty()
                    {
                        ui.separator();
                        let header = if check.ambiguous_bases.is_empty() {
                            "角色消重核对".to_owned()
                        } else {
                            format!("角色消重核对 · 待确认 {}", check.ambiguous_bases.len())
                        };
                        let mut next_override: Option<(
                            std::collections::BTreeSet<String>,
                            std::collections::BTreeSet<String>,
                        )> = None;
                        egui::CollapsingHeader::new(header)
                            .default_open(!check.ambiguous_bases.is_empty())
                            .show(ui, |ui| {
                                let keep_now = &stored.character_override.keep_bases;
                                let drop_now = &stored.character_override.drop_bases;
                                for base in &check.ambiguous_bases {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "疑点：画面至少 {} 人，消重后仅剩 {} 人，暂保留 {base}",
                                                check.minimum_people,
                                                check.reduced_character_count
                                            ))
                                            .size(12.0)
                                            .color(AMBER),
                                        )
                                        .wrap(),
                                    );
                                    ui.horizontal_wrapped(|ui| {
                                        if ui.button(format!("此图同框，保留 {base}")).clicked() {
                                            let mut k = keep_now.clone();
                                            let mut d = drop_now.clone();
                                            d.remove(base);
                                            k.insert(base.clone());
                                            next_override = Some((k, d));
                                        }
                                        if ui.button(format!("确认仅子角色，删 {base}")).clicked() {
                                            let mut k = keep_now.clone();
                                            let mut d = drop_now.clone();
                                            k.remove(base);
                                            d.insert(base.clone());
                                            next_override = Some((k, d));
                                        }
                                    });
                                }
                                for base in &check.preserved_bases {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(format!("已显式保留母 Tag：{base}"))
                                                .size(12.0)
                                                .color(MUTED),
                                        );
                                        if ui.button("恢复默认").clicked() {
                                            let mut k = keep_now.clone();
                                            k.remove(base);
                                            next_override = Some((k, drop_now.clone()));
                                        }
                                    });
                                }
                                for base in &check.redundant_bases {
                                    ui.horizontal_wrapped(|ui| {
                                        let forced = check.forced_drop_bases.contains(base);
                                        ui.label(
                                            RichText::new(format!(
                                                "{}：{base}",
                                                if forced {
                                                    "已确认删去母 Tag"
                                                } else {
                                                    "已自动消重母 Tag"
                                                }
                                            ))
                                            .size(12.0)
                                            .color(MUTED),
                                        );
                                        if forced && ui.button("恢复待确认").clicked() {
                                            let mut d = drop_now.clone();
                                            d.remove(base);
                                            next_override = Some((keep_now.clone(), d));
                                        }
                                        if ui.button(format!("此图保留 {base}")).clicked() {
                                            let mut k = keep_now.clone();
                                            let mut d = drop_now.clone();
                                            d.remove(base);
                                            k.insert(base.clone());
                                            next_override = Some((k, d));
                                        }
                                    });
                                }
                            });
                        if let Some((keep_bases, drop_bases)) = next_override {
                            let result = self
                                .catalog
                                .path
                                .as_deref()
                                .ok_or_else(|| "本地数据库未打开。".to_owned())
                                .and_then(|p| {
                                    bdm_infrastructure::catalog::SqliteCatalog::connect_existing(p, false)
                                        .map_err(|e| e.to_string())
                                })
                                .and_then(|mut repo| {
                                    repo.set_media_character_override(
                                        id as i64,
                                        keep_bases.clone(),
                                        drop_bases.clone(),
                                    )
                                    .map_err(|e| e.to_string())?;
                                    repo.repair_character_outputs(&[id as i64], true)
                                        .map_err(|e| e.to_string())?;
                                    Ok(())
                                });
                            match result {
                                Ok(()) => {
                                    if let Some(entry) = self.ingest.stored.get_mut(&id) {
                                        entry.character_override.keep_bases = keep_bases;
                                        entry.character_override.drop_bases = drop_bases;
                                    }
                                    if let Err(error) = self.refresh_single_media(id) {
                                        self.form_error = error;
                                    }
                                }
                                Err(err) => self.form_error = err,
                            }
                        }
                    }
                }
            });
        if !self.form_error.is_empty() {
            egui::ScrollArea::vertical()
                .id_salt("review-error")
                .max_height(56.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(&self.form_error).size(12.0).color(DANGER))
                            .wrap(),
                    );
                });
        }
        if needs_confirmation {
            ui.add_space(10.0);
        }
        if needs_confirmation
            && ui
                .button(if tab == 2 {
                    "确认自然语言内容"
                } else {
                    "确认优化标签"
                })
                .clicked()
        {
            let result = self
                .catalog
                .path
                .as_deref()
                .ok_or_else(|| "本地数据库未打开。".to_owned())
                .and_then(|p| {
                    bdm_infrastructure::catalog::SqliteCatalog::connect_existing(p, false)
                        .map_err(|e| e.to_string())
                })
                .and_then(|mut repo| {
                    repo.review_artifact(id as i64, kind)
                        .map_err(|e| e.to_string())
                });
            if let Err(error) = result {
                self.form_error = error;
            } else if let Err(error) = self.refresh_single_media(id) {
                self.form_error = error;
            }
        }
    }

    pub(crate) fn review_output(
        &self,
        id: usize,
        tab: usize,
    ) -> Option<bdm_infrastructure::workflows::TextArtifact> {
        if !matches!(tab, 1 | 2) {
            return None;
        }
        self.workflows
            .artifacts
            .get(&(id, if tab == 2 { "caption" } else { "tags" }.into()))
            .filter(|a| a.is_generated_output())
            .cloned()
    }

    pub(crate) fn review_text(&self, media: &Media, tab: usize) -> String {
        if tab == 0 {
            let source = self
                .ingest
                .stored
                .get(&media.id)
                .map(|m| m.post.tag_string.clone())
                .unwrap_or_else(|| {
                    if self.demo || self.is_capture() {
                        media.tags.join(" ")
                    } else {
                        String::new()
                    }
                });
            return self.ingest.stored.get(&media.id).map_or_else(
                || bdm_domain::tags::filter_character_tags(&source, false, &self.workflows.rules),
                |stored| {
                    bdm_domain::tags::filter_media_tags(
                        &source,
                        false,
                        stored,
                        &self.workflows.rules,
                    )
                },
            );
        }
        if let Some(artifact) = self.review_output(media.id, tab) {
            return if tab == 1 {
                self.ingest.stored.get(&media.id).map_or_else(
                    || {
                        bdm_domain::tags::filter_character_tags(
                            &artifact.content,
                            true,
                            &self.workflows.rules,
                        )
                    },
                    |stored| {
                        bdm_domain::tags::filter_media_tags(
                            &artifact.content,
                            true,
                            stored,
                            &self.workflows.rules,
                        )
                    },
                )
            } else {
                self.ingest.stored.get(&media.id).map_or_else(
                    || artifact.content.clone(),
                    |m| {
                        bdm_domain::tags::filter_media_caption(
                            &artifact.content,
                            m,
                            &self.workflows.rules,
                        )
                    },
                )
            };
        }
        if self.demo && !self.is_capture() {
            if tab == 1 && media.optimized {
                return media.tags.join(", ");
            }
            if tab == 2 && media.caption {
                return "A landscape with layered mountains and a warm sun.".into();
            }
        }
        String::new()
    }

    fn review_empty_message(&self, id: usize, tab: usize) -> (&'static str, &'static str) {
        if tab == 0 {
            return ("暂无原始标签", "没有可用的来源标签。");
        }
        let mode = if tab == 2 { "caption" } else { "tags" };
        let job = self
            .workflows
            .jobs
            .iter()
            .filter(|j| {
                j.kind == "optimize"
                    && (j.mode == mode || j.mode == "joint" || j.mode.is_empty())
                    && j.ids.contains(&(id as i64))
            })
            .max_by_key(|j| j.id);
        if let Some(job) = job {
            return match job.state.as_str() {
                "running" | "queued" => (
                    "优化任务进行中",
                    "当前图片尚无可用结果，可在任务区查看进度。",
                ),
                "paused" | "interrupted" => {
                    ("优化任务已暂停", "当前图片尚无可用结果，可在任务区继续。")
                }
                "failed" | "deferred" => ("优化未产生可用结果", "请在任务区查看错误并重试。"),
                _ => (
                    "暂无优化结果",
                    "该目标已有任务记录，但当前图片没有可用结果。",
                ),
            };
        }
        (
            if tab == 2 {
                "尚未优化自然语言"
            } else {
                "尚未优化标签"
            },
            "在图库点击“优化”，选择对应目标后启动。",
        )
    }
}

fn review_tags(ui: &mut egui::Ui, tags: &[String], category: Option<usize>) {
    tag_chips(ui, tags, category, false);
}
fn raw_review_tags(ui: &mut egui::Ui, tags: &[String], category: Option<usize>) {
    tag_chips(ui, tags, category, true);
}
fn tag_chips(ui: &mut egui::Ui, tags: &[String], category: Option<usize>, raw: bool) {
    let color = INK;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        ui.spacing_mut().interact_size.y = 26.0;
        let max_width = (ui.available_width() - 14.0).max(1.0);
        let feedback = egui::Id::new("review-tag-copied");
        let now = ui.input(|input| input.time);
        let mut last = ui.data(|data| data.get_temp::<(egui::Id, f64)>(feedback));
        ui.horizontal_wrapped(|ui| {
            for tag in tags {
                // Decoration is display-only; copy/export keep the original artifact.
                let label = if raw {
                    tag.clone()
                } else {
                    tag.strip_prefix("@artist ")
                        .unwrap_or(tag)
                        .replace('_', " ")
                };
                let galley =
                    ui.painter()
                        .layout(label, egui::FontId::proportional(13.0), color, max_width);
                let (rect, response) =
                    ui.allocate_exact_size(galley.size() + vec2(14.0, 8.0), Sense::click());
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), tag)
                });
                let chip = response.id.with(tag);
                if response.clicked() {
                    ui.output_mut(|out| out.copied_text = tag.clone());
                    last = Some((chip, now));
                    ui.data_mut(|data| data.insert_temp(feedback, (chip, now)));
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(900));
                }
                let copied = last.is_some_and(|(id, time)| chip == id && now - time < 0.9);
                let hover = response.hovered() || response.has_focus();
                let (fill, stroke) = if copied {
                    (SOFT, ACCENT)
                } else if hover {
                    (SOFT, HOVER_LINE)
                } else {
                    (if category.is_some() { PANEL } else { NAV }, LINE)
                };
                ui.painter()
                    .rect(rect, 4.0, fill, egui::Stroke::new(1.0_f32, stroke));
                ui.painter()
                    .galley(rect.min + vec2(7.0, 4.0), galley, color);
                let hint = if copied { "已复制" } else { "点击复制" };
                response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(format!("{hint}  {tag}"));
            }
        });
    });
}

fn grouped_tags(
    content: &str,
    rules: &bdm_domain::tags::TagRules,
) -> Vec<(&'static str, Vec<String>)> {
    let mut groups: Vec<_> = ["画师", "角色", "作品", "普通标签", "其他标签"]
        .into_iter()
        .map(|name| (name, Vec::new()))
        .collect();
    for tag in content
        .split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
    {
        let name = tag.strip_prefix("@artist ").unwrap_or(tag);
        let category = rules
            .categories
            .get(name)
            .or_else(|| rules.categories.get(&name.replace(' ', "_")));
        let group = if tag.starts_with("@artist ") || category == Some(&1) {
            0
        } else if category == Some(&4) {
            1
        } else if category == Some(&3) {
            2
        } else if category == Some(&0) {
            3
        } else {
            4
        };
        groups[group].1.push(tag.to_owned());
    }
    groups
}

fn raw_tag_groups(
    content: &str,
    post: Option<&bdm_domain::ingest::SourcePost>,
    rules: &bdm_domain::tags::TagRules,
) -> Vec<(&'static str, Vec<String>)> {
    let mut groups: Vec<_> = [
        "通用标签",
        "画师标签",
        "角色标签",
        "作品标签",
        "元标签",
        "其他标签",
    ]
    .into_iter()
    .map(|name| (name, Vec::new()))
    .collect();
    let sets: Vec<std::collections::BTreeSet<&str>> = post
        .map(|p| {
            [
                &p.tag_string_general,
                &p.tag_string_artist,
                &p.tag_string_character,
                &p.tag_string_copyright,
                &p.tag_string_meta,
            ]
            .into_iter()
            .map(|s| s.split_whitespace().collect())
            .collect()
        })
        .unwrap_or_default();
    for tag in content.split_whitespace() {
        let group = if post.is_some() {
            // Source categories take priority; preserve uncategorized tokens verbatim.
            [1, 2, 3, 4, 0]
                .into_iter()
                .find(|i| sets[*i].contains(tag))
                .unwrap_or(5)
        } else {
            match rules.categories.get(tag) {
                Some(1) => 1,
                Some(4) => 2,
                Some(3) => 3,
                Some(5) => 4,
                _ => 0,
            }
        };
        groups[group].1.push(tag.to_owned());
    }
    groups
}

fn annotation_boxes(
    details: &bdm_infrastructure::ai::AnnotationDetails,
) -> Vec<([i64; 4], &str, egui::Color32)> {
    let mut boxes = Vec::new();
    for region in details.text_regions.iter().filter(|r| r.is_valid()) {
        let watermark = region.kind == "watermark";
        boxes.push((
            region.bbox_1000_xyxy,
            if watermark { "水印" } else { "文字" },
            if watermark { AMBER } else { ACCENT },
        ));
    }
    for region in details.visual_regions.iter().filter(|r| r.is_valid()) {
        let label = match region.kind.as_str() {
            "watermark" => "水印",
            "sticker" => "贴纸",
            "logo" => "标识",
            "signature" => "署名",
            "overlay" => "叠加素材",
            "subject" => "主体",
            "background" => "背景",
            "detail_inset" => "局部",
            "embedded_image" => "嵌图",
            "x_ray" | "cross_section" => "特殊结构",
            _ => continue,
        };
        boxes.push((
            region.bbox_1000_xyxy,
            label,
            if region.kind == "sticker" {
                egui::Color32::from_rgb(50, 190, 130)
            } else {
                AMBER
            },
        ));
    }
    if let Some(bundle) = &details.training {
        for subject in training::subjects(bundle) {
            boxes.push((
                subject.bbox_1000_xyxy,
                subject.instance_id.as_str(),
                HOVER_LINE,
            ));
        }
    }
    boxes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Preferences;
    use bdm_infrastructure::workflows::TextArtifact;

    #[test]
    fn visible_boxes_belong_to_current_pixels_and_distinguish_watermarks_from_stickers() {
        use bdm_infrastructure::ai::{AnnotationDetails, TextRegion, VisualRegion};
        let details = AnnotationDetails {
            image_sha256: Some("current-sha".into()),
            text_regions: vec![TextRegion {
                text: "SAMPLE".into(),
                kind: "watermark".into(),
                legibility: "readable".into(),
                bbox_1000_xyxy: [30, 700, 300, 950],
                ..Default::default()
            }],
            visual_regions: vec![VisualRegion {
                kind: "sticker".into(),
                bbox_1000_xyxy: [800, 800, 950, 950],
                description: "A heart-shaped sticker.".into(),
                relation: "Overlapping the lower-right background.".into(),
                confidence: None,
            }],
            ..Default::default()
        };
        let mut app = sample_with_source();
        app.ingest.stored.get_mut(&3).unwrap().sha256 = "current-sha".into();
        app.workflows.annotation_details.insert(3, details);
        let boxes = annotation_boxes(app.current_review_details(3).unwrap());
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0].1, "水印");
        assert_eq!(boxes[1].1, "贴纸");
        assert_ne!(boxes[0].2, boxes[1].2);
        app.ingest.stored.get_mut(&3).unwrap().sha256 = "new-crop-sha".into();
        assert!(app.current_review_details(3).is_none());
    }

    #[test]
    fn final_training_panel_and_overlay_bind_variants_and_hide_edited_pixels() {
        use bdm_infrastructure::ai::{AnnotationDetails, SubjectInstance, TrainingAnnotation};
        use bdm_infrastructure::export::full::Text;
        let mut app = sample_with_source();
        app.demo = false;
        app.media_review.tab = 7;
        app.media_review.show_annotation_boxes = true;
        app.workflows.artifacts.clear();
        app.ingest.stored.get_mut(&3).unwrap().sha256 = "final-sha".into();
        let subject = |id: &str, outfit: &str, bbox| SubjectInstance {
            instance_id: id.into(),
            character_tag: Some("alex".into()),
            variant_tag: Some(outfit.into()),
            bbox_1000_xyxy: bbox,
            tags: vec!["hat".into()],
            caption: format!("Visible {outfit}"),
        };
        app.workflows.annotation_details.insert(
            3,
            AnnotationDetails {
                image_sha256: Some("final-sha".into()),
                training: Some(TrainingAnnotation {
                    short_caption: Some("Two versions".into()),
                    long_caption: Some("Two versions of a character wearing hats.".into()),
                    instances: vec![
                        subject("left", "jacket", [0, 100, 490, 900]),
                        subject("right", "coat", [510, 100, 1000, 900]),
                        subject("invalid", "gloves", [10, 10, 1001, 80]),
                        subject("duplicate", "hat_a", [10, 10, 100, 80]),
                        subject("duplicate", "hat_b", [40, 10, 200, 80]),
                        subject("ambiguous_a", "hat_c", [50, 10, 250, 80]),
                        subject("ambiguous_b", "hat_d", [50, 10, 250, 80]),
                    ],
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        let media = app
            .library
            .media
            .iter()
            .find(|m| m.id == 3)
            .unwrap()
            .clone();
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let render = |app: &mut BdmApp| {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(370.0, 1150.0))),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        app.review_info(ui, &media, 1100.0);
                        app.paint_annotation_boxes(
                            ui.painter(),
                            Rect::from_min_size(egui::pos2(10.0, 10.0), vec2(300.0, 300.0)),
                            3,
                        );
                    });
                },
            );
            output
                .shapes
                .into_iter()
                .filter_map(|shape| {
                    if let egui::Shape::Text(t) = shape.shape {
                        Some(t.galley.text().to_owned())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        };
        let visible = render(&mut app);
        for tab in training::TABS {
            assert!(visible.iter().any(|label| label == tab), "{visible:?}");
        }
        // The label appears once in the legend and once in the painter.
        for id in ["left", "right"] {
            assert_eq!(
                visible.iter().filter(|s| s.as_str() == id).count(),
                2,
                "{visible:?}"
            );
        }
        for s in [
            "角色",
            "alex",
            "变体",
            "jacket",
            "coat",
            "hat",
            "[510, 100, 1000, 900]",
            "Visible coat",
        ] {
            assert!(visible.iter().any(|label| label == s), "{visible:?}");
        }
        assert!(!visible.iter().any(|s| matches!(
            s.as_str(),
            "invalid" | "duplicate" | "ambiguous_a" | "ambiguous_b"
        ) || s.contains("gloves")
            || s.contains("hat_")));
        for (tab, body) in [
            (3, "Two versions"),
            (4, "Two versions of a character wearing hats."),
        ] {
            app.media_review.tab = tab;
            assert!(render(&mut app).iter().any(|s| s == body));
        }
        app.media_review.tab = 7;
        assert!(app.workflows.artifacts.is_empty());
        app.image_editor.visible = true;
        app.image_editor.show_preview = true;
        app.image_editor.texture = Some(ctx.load_texture(
            "changed-pixels",
            egui::ColorImage::example(),
            Default::default(),
        ));
        assert!(!render(&mut app)
            .iter()
            .any(|s| s == "left" || s == "Two versions"));
        app.image_editor.visible = false;
        app.ingest.stored.get_mut(&3).unwrap().sha256 = "replaced-sha".into();
        assert!(!render(&mut app)
            .iter()
            .any(|s| s == "left" || s == "Two versions"));
        app.workflows.annotation_details.clear();
        for (tab, label) in training::TABS.iter().enumerate().skip(3) {
            app.media_review.tab = tab;
            let missing = render(&mut app);
            assert!(missing.iter().any(|s| s == *label));
            assert!(!missing.iter().any(|s| s == "复制 TXT"));
            assert!(missing
                .iter()
                .any(|s| s.contains('尚') || s.contains('暂') || s.contains("没有")));
        }
        let post = &mut app.ingest.stored.get_mut(&3).unwrap().post;
        post.tag_string_general.push_str(" lineart");
        post.tag_string.push_str(" lineart");
        app.workflows.annotation_details.insert(
            3,
            AnnotationDetails {
                image_sha256: Some("replaced-sha".into()),
                training: Some(TrainingAnnotation {
                    core_tags: vec!["solo".into()],
                    short_complement: Some("She turns.".into()),
                    long_complement: Some("She turns towards the window.".into()),
                    style_tags: vec!["lineart".into()],
                    style_caption: Some("The contours taper.".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        for (tab, mode, body) in [
            (5, Text::Core, "solo"),
            (5, Text::MixedShort, "solo. She turns."),
            (5, Text::MixedLong, "solo. She turns towards the window."),
            (6, Text::Style, "The contours taper."),
        ] {
            app.media_review.tab = tab;
            app.media_review.complement = mode;
            let visible = render(&mut app);
            assert!(visible.iter().any(|s| s.ends_with(body)), "{visible:?}");
            assert!(visible.iter().any(|s| s == "复制 TXT"), "{visible:?}");
        }
    }

    fn sample() -> BdmApp {
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.open_media(3);
        app.media_review.auto_advance = false;
        app.library
            .media
            .iter_mut()
            .find(|m| m.id == 3)
            .unwrap()
            .tags = (0..240).map(|i| format!("tag_{i:03}")).collect();
        for (kind, content) in [
            (
                "tags",
                (0..240)
                    .map(|i| format!("tag_{i:03}"))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            (
                "caption",
                "A scene with several characters and detailed costumes. ".repeat(120),
            ),
        ] {
            app.workflows.artifacts.insert(
                (3, kind.into()),
                TextArtifact {
                    media_id: 3,
                    kind: kind.into(),
                    content,
                    state: "complete".into(),
                    reviewed: false,
                    provenance: "synthetic-test:model:job-1:bdm-text-v1".into(),
                },
            );
        }
        app
    }

    fn frame(ctx: &egui::Context, app: &mut BdmApp, size: egui::Vec2, events: Vec<egui::Event>) {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ctx| app.show_dialog(ctx),
        );
    }

    fn key(ctx: &egui::Context, app: &mut BdmApp, key: egui::Key) {
        for pressed in [true, false] {
            frame(
                ctx,
                app,
                vec2(1050.0, 720.0),
                vec![egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
    }

    #[test]
    fn workspace_inspector_reclaims_canvas_without_reopening_or_resetting_repair() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let size = vec2(1050.0, 720.0);
        let mut app = sample();
        let press = |app: &mut BdmApp, id: egui::Id| {
            ctx.memory_mut(|m| m.request_focus(id));
            key(&ctx, app, egui::Key::Enter);
            frame(&ctx, app, size, vec![]);
        };
        for _ in 0..3 {
            frame(&ctx, &mut app, size, vec![]);
        }
        let full_width = app.media_review.canvas.unwrap().width();
        let inspector = app.media_review.description_focus.unwrap();
        press(&mut app, inspector);
        let narrowed = app.media_review.canvas.unwrap().width();
        assert!(narrowed < full_width - 250.0);
        assert!(has_painted_text(
            &actual_pixels_frame(&ctx, &mut app, vec![]),
            |text| text == "原始标签"
        ));

        let repair = app.image_editor.repair_focus.unwrap();
        press(&mut app, repair);
        assert!(app.image_editor.visible && !app.image_editor.cropping);
        assert!(has_painted_text(
            &actual_pixels_frame(&ctx, &mut app, vec![]),
            |text| text == "修复工作台"
        ));
        app.image_editor
            .regions
            .push(bdm_domain::editing::MaskRegion::Rectangle {
                start: [12.0, 24.0],
                end: [60.0, 36.0],
            });
        let regions = app.image_editor.regions.clone();
        let repair = app.image_editor.repair_focus.unwrap();
        press(&mut app, repair);
        assert!(app.image_editor.pending_exit.is_some() && app.image_editor.visible);
        key(&ctx, &mut app, egui::Key::Escape);
        assert_eq!(app.image_editor.regions, regions);
        app.image_editor.regions.clear();
        frame(&ctx, &mut app, size, vec![]);
        let repair = app.image_editor.repair_focus.unwrap();
        press(&mut app, repair);
        assert!(!app.image_editor.visible && app.media_review.sidebar);
        assert_eq!(app.media_review.canvas.unwrap().width(), narrowed);

        let inspector = app.media_review.description_focus.unwrap();
        press(&mut app, inspector);
        assert!(!app.media_review.sidebar && !app.image_editor.visible);
        assert_eq!(app.media_review.canvas.unwrap().width(), full_width);
        assert!(app.image_editor.regions.is_empty());
        let output = actual_pixels_frame(&ctx, &mut app, vec![]);
        assert!(!has_painted_text(&output, |text| text == "原始标签" || text == "修复工作台"));
        assert!(has_painted_text(&output, |text| text == "图片工作台"));
        assert!(matches!(app.dialog, Some(Dialog::Media(3))));
    }

    #[test]
    fn workspace_thirty_local_images_and_guarded_back_retain_gallery_position() {
        use bdm_domain::{
            catalog::{CollectionKind, SourceTag},
            sources::SourceProvider,
        };
        use bdm_infrastructure::{catalog::SqliteCatalog, ingest::LocalImportSpec};
        use bdm_ports::CollectionRepository;
        use std::{
            collections::BTreeSet,
            time::{Duration, Instant},
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.sqlite3");
        let mut repo = SqliteCatalog::open(&path).unwrap();
        let collection_id = repo
            .add(
                CollectionKind::Character,
                &SourceTag {
                    provider: SourceProvider::Danbooru,
                    id: 1,
                    name: "workspace_fixture".into(),
                    post_count: 30,
                    category: 4,
                },
            )
            .unwrap()
            .record
            .id;
        let files: Vec<_> = (0..30)
            .map(|idx| {
                let source = dir.path().join(format!("fixture-{idx}.png"));
                image::RgbImage::from_fn(320, 256, |x, y| {
                    image::Rgb([idx as u8, (x / 4) as u8, (y / 4) as u8])
                })
                .save(&source)
                .unwrap();
                let original = std::fs::read(&source).unwrap();
                let item = repo
                    .import_local_file(
                        &dir.path().join("library"),
                        &LocalImportSpec {
                            path: source,
                            collection_id,
                            minimum_short_side: 256,
                            flatten_transparency: false,
                            keep: false,
                            artist: String::new(),
                            character: "workspace_fixture".into(),
                            general_tags: "workspace_probe".into(),
                            rating: "g".into(),
                        },
                    )
                    .unwrap();
                assert!(item.imported);
                (item.media.id as usize, item.media.path, original)
            })
            .collect();
        let mut app = BdmApp::from_preferences(Preferences::default(), false, None);
        app.catalog.path = Some(path);
        app.reload_media().unwrap();
        app.open_global_gallery(None);
        app.sort = 1;
        app.prefs.page_size = 15;
        app.prefs.gallery_paged = true;
        app.prefs.auto_load_review_original = true;
        app.query = "workspace_probe".into();
        app.page_number = 1;
        app.browse.restore_scroll = Some(175.0);
        let picked = BTreeSet::from([files[15].0, files[18].0]);
        app.selected_media.clear();
        app.selected_media.extend(picked.iter().copied());
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let shell_frame = |app: &mut BdmApp, input: Option<(egui::Key, bool)>| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(1050.0, if app.dialog.is_some() { 720.0 } else { 352.0 }),
                    )),
                    events: input
                        .map(|(key, pressed)| egui::Event::Key {
                            key,
                            pressed,
                            physical_key: Some(key),
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        })
                        .into_iter()
                        .collect(),
                    ..Default::default()
                },
                |ctx| app.shell(ctx),
            )
        };
        let press = |app: &mut BdmApp, key| {
            shell_frame(app, Some((key, true)));
            shell_frame(app, Some((key, false)))
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.surface.visible.is_empty() {
            shell_frame(&mut app, None);
            assert!(Instant::now() < deadline, "gallery index timed out");
            std::thread::sleep(Duration::from_millis(3));
        }
        shell_frame(&mut app, None);
        let offset = app.browse.scroll;
        assert!(offset > 100.0, "the real page must scroll, got {offset}");
        assert_eq!(app.page_number, 1);
        // The same callback that opens a gallery thumbnail. All review navigation
        // below uses the keyboard through the actual shell, with no mouse injection.
        let first = files[16].0;
        app.open_media(first);
        assert_eq!(
            app.review_order,
            files.iter().map(|(id, _, _)| *id).collect::<Vec<_>>()
        );
        for (id, _, _) in files.iter().cycle().skip(16).take(30) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let output = shell_frame(&mut app, None);
                assert!(matches!(app.dialog, Some(Dialog::Media(open)) if open == *id));
                if let Some((loaded, texture)) = &app.ingest.detail_texture {
                    assert_eq!(loaded, id, "local full image must belong to this session");
                    assert_eq!(texture.size(), [320, 256]);
                    assert!(painted_size(&ctx, output, texture.id()).is_some());
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "local review loader didn't complete for {id}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            press(&mut app, egui::Key::ArrowRight);
        }
        assert!(matches!(app.dialog, Some(Dialog::Media(open)) if open == first));
        press(&mut app, egui::Key::ArrowLeft);
        assert!(matches!(app.dialog, Some(Dialog::Media(open)) if open == files[15].0));

        let ratio = app.image_editor.ratio_focus.unwrap();
        ctx.memory_mut(|m| m.request_focus(ratio));
        press(&mut app, egui::Key::Enter);
        let preset = app.image_editor.crop.selection.unwrap();
        assert!(!app.image_editor.has_draft(files[15].0));
        let crop = preset.shrink(8.0);
        app.image_editor.crop.selection = Some(crop);
        let output = shell_frame(&mut app, None);
        assert!(has_painted_text(&output, |label| label == "返回图库"));
        assert!(has_painted_text(&output, |label| label == "裁剪工作台"));
        tab_to(&ctx, &mut app, false, "返回图库", |r| r.back_focus);
        press(&mut app, egui::Key::Enter);
        assert!(app.image_editor.pending_exit.is_some());
        press(&mut app, egui::Key::Escape);
        assert!(app.image_editor.pending_exit.is_none());
        assert_eq!(app.image_editor.crop.selection, Some(crop));

        app.image_editor.crop.selection = Some(preset);
        // Explicitly exit this one crop workflow, then verify that shortcuts
        // resume and the labeled Back command returns to the originating page.
        tab_to(&ctx, &mut app, false, "更多", |r| r.more_focus);
        press(&mut app, egui::Key::Enter);
        tab_to(&ctx, &mut app, false, "退出裁剪", |r| r.exit_crop_focus);
        press(&mut app, egui::Key::Enter);
        assert!(!app.image_editor.cropping && app.image_editor.crop.selection.is_none());
        press(&mut app, egui::Key::ArrowRight);
        assert!(matches!(app.dialog, Some(Dialog::Media(open)) if open == first));
        tab_to(&ctx, &mut app, true, "返回图库", |r| r.back_focus);
        press(&mut app, egui::Key::Enter);
        let gallery = shell_frame(&mut app, None);
        assert!(app.dialog.is_none() && app.gallery);
        assert!(has_painted_text(&gallery, |label| label == "已选 2"));
        assert_eq!(app.installed_gallery_ids().unwrap().len(), 30);
        assert_eq!(app.page_number, 1);
        assert_eq!(app.query, "workspace_probe");
        assert_eq!(app.selected_media, picked);
        assert!(
            (app.browse.scroll - offset).abs() < 1.0,
            "{} vs {offset}",
            app.browse.scroll
        );
        for (_, stored, original) in files {
            assert_eq!(std::fs::read(stored).unwrap(), original);
        }
    }

    #[test]
    fn empty_optimization_tabs_follow_target_job_history_and_ignore_stale_flags() {
        let mut app = sample();
        app.demo = false;
        app.workflows.artifacts.clear();
        let mut media = app
            .library
            .media
            .iter()
            .find(|m| m.id == 3)
            .unwrap()
            .clone();
        media.optimized = true;
        media.caption = true;
        assert_eq!(app.review_text(&media, 0), ""); // No source provenance available.
        assert_eq!(app.review_text(&media, 1), "");
        assert_eq!(app.review_text(&media, 2), "");
        assert_eq!(app.review_empty_message(3, 1).0, "尚未优化标签");
        app.workflows
            .jobs
            .push(bdm_infrastructure::workflows::WorkflowJob {
                id: 2,
                kind: "optimize".into(),
                ids: vec![3],
                mode: "tags".into(),
                state: "running".into(),
                ..Default::default()
            });
        assert_eq!(app.review_empty_message(3, 1).0, "优化任务进行中");
        assert_eq!(app.review_empty_message(3, 2).0, "尚未优化自然语言");
        for (state, title) in [
            ("paused", "优化任务已暂停"),
            ("failed", "优化未产生可用结果"),
            ("completed", "暂无优化结果"),
        ] {
            app.workflows.jobs[0].state = state.into();
            assert_eq!(app.review_empty_message(3, 1).0, title);
        }
        for (content, state, provenance) in [
            ("local tags", "complete", "local-normalization-v1"),
            (" ", "complete", "synthetic-test"),
            ("partial text", "failed", "synthetic-test"),
            ("unknown text", "complete", ""),
        ] {
            app.workflows.artifacts.insert(
                (3, "tags".into()),
                TextArtifact {
                    media_id: 3,
                    kind: "tags".into(),
                    content: content.into(),
                    state: state.into(),
                    reviewed: false,
                    provenance: provenance.into(),
                },
            );
            assert_eq!(app.review_text(&media, 1), "");
        }
    }

    #[test]
    fn task_questions_open_only_unresolved_images_and_skip_preserves_the_reason() {
        use bdm_infrastructure::agent::monitor::Item;
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = sample();
        for item in &mut app.library.media {
            item.keep = false;
        }
        app.dialog = None;
        app.open_agent_questions(&[
            Item {
                id: 3,
                review_reason: Some("核对签名".into()),
                ..Default::default()
            },
            Item {
                id: 8,
                stage: "failed".into(),
                ..Default::default()
            },
            Item {
                id: 11,
                review_reason: Some("核对构图".into()),
                ..Default::default()
            },
        ]);
        assert_eq!(app.review_order, vec![3, 11]);
        let shows = |app: &mut BdmApp, reason: &str| {
            has_painted_text(&actual_pixels_frame(&ctx, app, vec![]), |text| {
                text.contains(reason)
            })
        };
        for _ in 0..3 {
            frame(&ctx, &mut app, vec2(1050.0, 720.0), vec![]);
        }
        assert!(shows(&mut app, "核对签名"));
        key(&ctx, &mut app, egui::Key::D);
        assert!(shows(&mut app, "核对构图"));
        key(&ctx, &mut app, egui::Key::W);
        assert!(!shows(&mut app, "核对构图"));
        key(&ctx, &mut app, egui::Key::A);
        assert!(shows(&mut app, "核对签名"));
        assert!(!app.review_media(3).unwrap().keep);
    }

    #[test]
    fn skip_does_not_consume_an_undo_and_the_last_verdict_is_reversible() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = sample();
        for item in &mut app.library.media {
            item.keep = false;
        }
        app.review_order = vec![3, 8, 11];
        app.media_review.auto_advance = true;
        let original = app.library.media.clone();
        frame(&ctx, &mut app, vec2(1050.0, 720.0), Vec::new());
        for k in [
            egui::Key::E,
            egui::Key::Delete,
            egui::Key::Num1,
            egui::Key::Num2,
            egui::Key::Num3,
        ] {
            key(&ctx, &mut app, k);
        }
        assert_eq!(app.library.media, original);
        assert!(app.pending_deletion.is_empty());
        assert!(matches!(app.dialog, Some(Dialog::Media(3))));
        key(&ctx, &mut app, egui::Key::S);
        assert!(matches!(app.dialog, Some(Dialog::Media(8))));
        key(&ctx, &mut app, egui::Key::D);
        assert!(matches!(app.dialog, Some(Dialog::Media(11))));
        key(&ctx, &mut app, egui::Key::W);
        assert!(app.review_media(11).unwrap().keep);
        assert_eq!(app.pending_deletion, std::collections::BTreeSet::from([3]));
        key(&ctx, &mut app, egui::Key::Z);
        assert!(matches!(app.dialog, Some(Dialog::Media(11))));
        assert!(!app.review_media(11).unwrap().keep);
        key(&ctx, &mut app, egui::Key::Z);
        assert!(matches!(app.dialog, Some(Dialog::Media(3))));
        assert_eq!(app.library.media, original);
        assert!(app.pending_deletion.is_empty());
        key(&ctx, &mut app, egui::Key::W);
        assert!(app.review_media(3).unwrap().keep);
        assert!(matches!(app.dialog, Some(Dialog::Media(8))));
    }

    #[test]
    fn a_double_click_and_a_held_key_never_judge_the_next_frame() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let size = vec2(1050.0, 720.0);
        for mouse in [true, false] {
            let mut app = sample();
            app.review_order = vec![3, 8, 11];
            app.media_review.auto_advance = true;
            for _ in 0..3 {
                frame(&ctx, &mut app, size, vec![]);
            }
            let pos = app.media_review.reject_button.unwrap().center();
            for _ in 0..2 {
                if mouse {
                    for pressed in [true, false] {
                        frame(
                            &ctx,
                            &mut app,
                            size,
                            vec![
                                egui::Event::PointerMoved(pos),
                                egui::Event::PointerButton {
                                    pos,
                                    button: egui::PointerButton::Primary,
                                    pressed,
                                    modifiers: Default::default(),
                                },
                            ],
                        );
                    }
                } else {
                    frame(
                        &ctx,
                        &mut app,
                        size,
                        vec![egui::Event::Key {
                            key: egui::Key::S,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: Default::default(),
                        }],
                    );
                }
                frame(&ctx, &mut app, size, vec![]);
            }
            assert_eq!(app.pending_deletion, std::collections::BTreeSet::from([3]));
            assert!(matches!(app.dialog, Some(Dialog::Media(8))));
        }
    }

    #[test]
    fn quick_review_preserves_scope_and_ignores_modified_repeated_and_editor_keys() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = sample();
        app.review_order = vec![3, 99, 8, 11];
        app.media_review.auto_advance = false;
        frame(&ctx, &mut app, vec2(1050.0, 720.0), Vec::new());
        key(&ctx, &mut app, egui::Key::D);
        assert!(matches!(app.dialog, Some(Dialog::Media(8))));
        key(&ctx, &mut app, egui::Key::A);
        assert!(matches!(app.dialog, Some(Dialog::Media(3))));
        // egui derives repeat from keys_down, not the event's supplied flag.
        // Hold Ctrl+S, release Ctrl while S repeats, then release S.
        for (pressed, modifiers) in [
            (true, egui::Modifiers::CTRL),
            (true, egui::Modifiers::NONE),
            (false, egui::Modifiers::NONE),
        ] {
            frame(
                &ctx,
                &mut app,
                vec2(1050.0, 720.0),
                vec![egui::Event::Key {
                    key: egui::Key::S,
                    physical_key: Some(egui::Key::S),
                    pressed,
                    repeat: false,
                    modifiers,
                }],
            );
            assert!(app.pending_deletion.is_empty());
        }
        app.image_editor.visible = true;
        let kept = app.review_media(3).unwrap().keep;
        let selected = app.selected_media.clone();
        for shortcut in [
            egui::Key::S,
            egui::Key::Num1,
            egui::Key::Delete,
            egui::Key::Num3,
            egui::Key::Space,
            egui::Key::ArrowLeft,
            egui::Key::ArrowRight,
        ] {
            key(&ctx, &mut app, shortcut);
            assert!(app.pending_deletion.is_empty());
            assert!(matches!(app.dialog, Some(Dialog::Media(3))));
            assert_eq!(app.review_media(3).unwrap().keep, kept);
            assert_eq!(app.selected_media, selected);
        }
        app.image_editor.visible = false;
        frame(&ctx, &mut app, vec2(1050.0, 720.0), vec![]);
        key(&ctx, &mut app, egui::Key::S);
        assert!(app.pending_deletion.contains(&3));
        key(&ctx, &mut app, egui::Key::E);
        assert!(!app.review_media(3).unwrap().keep && app.pending_deletion.contains(&3));
        key(&ctx, &mut app, egui::Key::W);
        assert!(app.review_media(3).unwrap().keep);
    }

    #[test]
    fn pass_and_reject_buttons_keep_rejections_in_the_confirmation_queue() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = sample();
        app.media_review.auto_advance = false;
        let before = app.library.media.clone();
        let size = vec2(1050.0, 720.0);
        for _ in 0..3 {
            frame(&ctx, &mut app, size, vec![]);
        }
        let rejected = app.media_review.reject_button.unwrap().center();
        for pressed in [true, false] {
            frame(
                &ctx,
                &mut app,
                size,
                vec![
                    egui::Event::PointerMoved(rejected),
                    egui::Event::PointerButton {
                        pos: rejected,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ],
            );
        }
        // An item marked for deletion no longer contributes to the kept count.
        let mut pending = before.clone();
        pending.iter_mut().find(|m| m.id == 3).unwrap().keep = false;
        assert_eq!(app.library.media, pending);
        assert!(app.pending_deletion.contains(&3));
        assert!(matches!(app.dialog, Some(Dialog::Media(3))));
        let passed = app.media_review.keep_button.unwrap().center();
        for pressed in [true, false] {
            frame(
                &ctx,
                &mut app,
                size,
                vec![
                    egui::Event::PointerMoved(passed),
                    egui::Event::PointerButton {
                        pos: passed,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ],
            );
        }
        assert!(!app.pending_deletion.contains(&3));
        assert!(app.library.media.iter().find(|m| m.id == 3).unwrap().keep);
        assert_eq!(app.library.media, before);
        assert!(matches!(app.dialog, Some(Dialog::Media(3))));
    }

    #[test]
    fn failed_review_save_does_not_advance_or_clear_deletion_mark() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let (_dir, mut app, media) = crate::image_editor::tests::imported_app();
        let id = media.id as usize;
        app.image_editor.visible = false;
        app.review_order = vec![id, 8];
        app.media_review.auto_advance = true;
        app.reject_media(id);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.media_review.session.ready != Some(id) {
            frame(&ctx, &mut app, vec2(1050.0, 720.0), Vec::new());
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        app.catalog.path = None;
        key(&ctx, &mut app, egui::Key::W);
        assert!(matches!(app.dialog, Some(Dialog::Media(open)) if open == id));
        assert!(app.pending_deletion.contains(&id));
        assert!(!app.form_error.is_empty());
    }

    fn actual_pixels_frame(
        ctx: &egui::Context,
        app: &mut BdmApp,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1050.0, 720.0))),
                events,
                ..Default::default()
            },
            |ctx| app.show_dialog(ctx),
        )
    }

    fn activate_actual_pixels(ctx: &egui::Context, app: &mut BdmApp) {
        actual_pixels_frame(ctx, app, vec![]);
        ctx.memory_mut(|m| m.request_focus(app.media_review.actual_pixels_focus.unwrap()));
        for pressed in [true, false] {
            actual_pixels_frame(
                ctx,
                app,
                vec![egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: Some(egui::Key::Enter),
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
    }

    fn painted_size(
        ctx: &egui::Context,
        output: egui::FullOutput,
        texture: egui::TextureId,
    ) -> Option<egui::Vec2> {
        ctx.tessellate(output.shapes, output.pixels_per_point)
            .iter()
            .find_map(|shape| match &shape.primitive {
                egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == texture => {
                    Some(mesh.calc_bounds().size() * output.pixels_per_point)
                }
                _ => None,
            })
    }

    fn has_painted_text(output: &egui::FullOutput, label: impl Fn(&str) -> bool) -> bool {
        fn matches(shape: &egui::Shape, label: &impl Fn(&str) -> bool) -> bool {
            match shape {
                egui::Shape::Text(text) => label(text.galley.text()),
                egui::Shape::Vec(shapes) => shapes.iter().any(|shape| matches(shape, label)),
                _ => false,
            }
        }
        output
            .shapes
            .iter()
            .any(|shape| matches(&shape.shape, &label))
    }

    #[test]
    fn actual_pixels_loads_the_current_local_image_instead_of_enlarging_the_thumbnail() {
        let (_dir, mut app, media) = crate::image_editor::tests::imported_app();
        let id = media.id as usize;
        let original = std::fs::read(&media.path).unwrap();
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        ctx.set_pixels_per_point(1.5);
        app.image_editor.cropping = true;
        let selection = Rect::from_min_size(egui::pos2(96.0, 128.0), vec2(320.0, 224.0));
        app.image_editor.crop.selection = Some(selection);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        app.ingest
            .thumbnails
            .request(&ctx, id, media.thumbnail.clone());
        let thumbnail = loop {
            app.ingest.thumbnails.poll(&ctx, &mut app.ingest.textures);
            if app.ingest.textures.contains_key(&id) {
                let frame = actual_pixels_frame(&ctx, &mut app, vec![]);
                let texture = &app.ingest.textures[&id];
                assert_eq!(frame.pixels_per_point, 1.5);
                // A sizing pass is not painted. The important constraint is
                // that this cached fallback never serves as the 1:1 texture.
                assert_ne!(app.media_review.session.ready, Some(id));
                assert!(
                    texture.size()[0] < 800,
                    "fixture actually starts at thumbnail resolution"
                );
                break texture.id();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "thumbnail did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(
            app.ingest.detail_requested,
            Some(id),
            "crop loads local detail"
        );
        activate_actual_pixels(&ctx, &mut app);
        assert_eq!(
            app.ingest.detail_requested,
            Some(id),
            "100% must request actual pixels through the local review loader"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let full = loop {
            let frame = actual_pixels_frame(&ctx, &mut app, vec![]);
            if let Some((requested, texture)) = &app.ingest.detail_texture {
                assert_eq!(*requested, id);
                assert!(!has_painted_text(&frame, |text| text.ends_with("% · 缩略图")));
                let drawn = painted_size(&ctx, frame, texture.id())
                    .expect("canvas must paint the full image");
                assert!(
                    (drawn - vec2(800.0, 800.0)).length() < 0.5,
                    "{drawn:?} physical pixels"
                );
                assert_eq!(texture.size(), [800, 800]);
                break texture.id();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "full image did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        // On a tall pane, inspector width and DPI each affect the fit factor.
        // Neither can change the geometry of a selected 1:1 view.
        let taller = vec2(1050.0, 1020.0);
        frame(&ctx, &mut app, taller, vec![]);
        let full_canvas = app.media_review.canvas.unwrap();
        ctx.memory_mut(|m| m.request_focus(app.media_review.description_focus.unwrap()));
        key(&ctx, &mut app, egui::Key::Enter);
        assert!(app.media_review.sidebar);
        for ppp in [1.5, 1.25] {
            ctx.set_pixels_per_point(ppp);
            frame(&ctx, &mut app, taller, vec![]);
            let painted = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, taller)),
                    ..Default::default()
                },
                |ctx| app.show_dialog(ctx),
            );
            let stage = app.media_review.canvas.unwrap();
            assert!(stage.width() < full_canvas.width());
            assert!(
                app.media_review.view.fit(stage, vec2(800.0, 800.0))
                    < app.media_review.view.fit(full_canvas, vec2(800.0, 800.0)),
                "the fixture must cause a real fit-factor change"
            );
            assert_eq!(painted.pixels_per_point, ppp);
            assert!(has_painted_text(&painted, |text| text == "100%"));
            let drawn =
                painted_size(&ctx, painted, full).expect("inspector keeps the image visible");
            assert!(
                (drawn - vec2(800.0, 800.0)).length() < 0.5,
                "opening the inspector or changing scale changed actual size to {drawn:?}"
            );
        }
        ctx.memory_mut(|m| m.request_focus(app.media_review.fit_focus.unwrap()));
        key(&ctx, &mut app, egui::Key::Enter);
        let fitted = actual_pixels_frame(&ctx, &mut app, vec![]);
        assert!(!app.media_review.view.actual_pixels);
        let dims = vec2(800.0, 800.0);
        let stage = app.media_review.canvas.unwrap();
        let expected = dims * app.media_review.view.fit(stage, dims) * fitted.pixels_per_point;
        let drawn = painted_size(&ctx, fitted, full).expect("fit keeps the image visible");
        assert!(
            (drawn - expected).length() < 0.5,
            "{drawn:?} vs {expected:?}"
        );
        assert_ne!(full, thumbnail);
        assert_eq!(app.image_editor.crop.selection, Some(selection));
        assert!(app.image_editor.preview.is_none());
        assert!(app.media_review.redownload.is_none());
        assert_eq!(std::fs::read(&media.path).unwrap(), original);
        assert_eq!(app.ingest.stored[&id].sha256, media.sha256);
    }

    #[test]
    fn actual_pixels_during_a_derived_preview_does_not_switch_to_the_current_file() {
        let (_dir, mut app, media) = crate::image_editor::tests::imported_app();
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        ctx.set_pixels_per_point(1.5);
        let derived = image::open(&media.path)
            .unwrap()
            .crop_imm(32, 64, 320, 256)
            .to_rgba8();
        let directory = tempfile::tempdir().unwrap();
        let preview_image = directory.path().join("crop.png");
        derived.save(&preview_image).unwrap();
        app.image_editor.cropping = true;
        app.image_editor.show_preview = true;
        let texture = ctx.load_texture(
            "derived-preview-test",
            egui::ColorImage::from_rgba_unmultiplied([320, 256], derived.as_raw()),
            egui::TextureOptions::LINEAR,
        );
        app.image_editor.texture = Some(texture.clone());
        app.image_editor.preview = Some(bdm_infrastructure::editing::RepairPreview {
            image: preview_image.clone(),
            mask: directory.path().join("mask.png"),
            directory,
            parent_sha256: media.sha256,
            model: "crop fixture".into(),
            regions: vec![],
            crop: Some(bdm_domain::editing::CropRect {
                x: 32,
                y: 64,
                width: 320,
                height: 256,
            }),
            training: None,
        });
        activate_actual_pixels(&ctx, &mut app);
        let frame = actual_pixels_frame(&ctx, &mut app, vec![]);
        assert!(has_painted_text(&frame, |text| text == "100% · 预览"));
        let drawn =
            painted_size(&ctx, frame, texture.id()).expect("derived preview remains on canvas");
        assert!(
            (drawn - vec2(320.0, 256.0)).length() < 0.5,
            "{drawn:?} physical pixels"
        );
        assert!(app.ingest.detail_requested.is_none());
        assert!(app.media_review.redownload.is_none());
        assert!(preview_image.is_file());
    }

    #[test]
    fn zoom_keeps_pointer_pixel_fixed_and_pan_cannot_lose_image() {
        let stage = Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 400.0));
        let dimensions = vec2(1200.0, 800.0);
        let pointer = egui::pos2(220.0, 170.0);
        let mut view = CanvasView::default();
        let before = (pointer - view.image_rect(stage, dimensions).min)
            / view.image_rect(stage, dimensions).size();
        view.zoom_at(stage, pointer, 4.0);
        let after = (pointer - view.image_rect(stage, dimensions).min)
            / view.image_rect(stage, dimensions).size();
        assert!((before - after).length() < 0.0001);
        view.pan = vec2(10000.0, -10000.0);
        view.constrain(stage, dimensions);
        assert!(view.image_rect(stage, dimensions).contains_rect(stage));
        view.zoom = 0.5;
        view.constrain(stage, dimensions);
        assert_eq!(view.pan, egui::Vec2::ZERO);
    }

    #[test]
    fn canvas_scroll_drag_and_image_switch_change_only_viewport() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = sample();
        let size = vec2(1050.0, 720.0);
        for _ in 0..3 {
            frame(&ctx, &mut app, size, Vec::new());
        }
        let source = app.library.media.clone();
        let pointer = app.media_review.canvas.unwrap().center();
        frame(
            &ctx,
            &mut app,
            size,
            vec![
                egui::Event::PointerMoved(pointer),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, 200.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(app.media_review.view.zoom > 1.0);
        frame(
            &ctx,
            &mut app,
            size,
            vec![egui::Event::PointerButton {
                pos: pointer,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        frame(
            &ctx,
            &mut app,
            size,
            vec![egui::Event::PointerMoved(pointer + vec2(30.0, 20.0))],
        );
        assert!(app.media_review.view.pan.length() > 0.0);
        frame(
            &ctx,
            &mut app,
            size,
            vec![egui::Event::PointerButton {
                pos: pointer + vec2(30.0, 20.0),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        key(&ctx, &mut app, egui::Key::ArrowRight);
        assert!(matches!(app.dialog, Some(Dialog::Media(2))));
        assert_eq!(app.media_review.view.zoom, 1.0);
        assert_eq!(app.media_review.view.pan, egui::Vec2::ZERO);
        assert_eq!(app.library.media, source);
    }

    #[test]
    fn three_rows_keep_all_ratios_visible_and_crop_selection_does_not_move_the_canvas() {
        for size in [vec2(981.0, 613.0), vec2(1050.0, 720.0), vec2(1440.0, 960.0)] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            let mut app = sample();
            let media = app.library.media.iter_mut().find(|m| m.id == 3).unwrap();
            media.width = 8507;
            media.height = 3902;
            let before = app.library.media.clone();
            for _ in 0..3 {
                frame(&ctx, &mut app, size, vec![]);
            }
            let canvas = app.media_review.canvas.unwrap();
            assert!(canvas.width() > size.x * 0.95);
            assert!(app.image_editor.crop.selection.is_none());
            let expected = [
                "21:9",
                "2:1",
                "16:9",
                "16:10",
                "3:2",
                "7:5",
                "4:3",
                "5:4",
                "1:1",
                "4:5",
                "3:4",
                "5:7",
                "2:3",
                "10:16",
                "9:16",
                "1:2",
                "9:21",
                "自由裁剪",
                "原图比例",
            ];
            assert_eq!(app.image_editor.crop_ratio_choices.len(), expected.len());
            let mut previous_right = 0.0;
            for ((index, rect), label) in app.image_editor.crop_ratio_choices.iter().zip(expected) {
                assert_eq!(crate::image_editor::ratio_name(*index), label);
                assert!(
                    app.media_review.window.unwrap().contains_rect(*rect),
                    "ratio {label} outside {size:?}: {rect:?}"
                );
                assert!(rect.left() >= previous_right - 0.01);
                assert!(rect.top() > canvas.bottom());
                previous_right = rect.right();
            }
            let option = app
                .image_editor
                .crop_ratio_choices
                .iter()
                .find(|(index, _)| *index == 6)
                .unwrap()
                .1
                .center();
            for pressed in [true, false] {
                frame(
                    &ctx,
                    &mut app,
                    size,
                    vec![
                        egui::Event::PointerMoved(option),
                        egui::Event::PointerButton {
                            pos: option,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        },
                    ],
                );
            }
            for _ in 0..3 {
                frame(&ctx, &mut app, size, vec![]);
            }
            assert!(app.image_editor.cropping && app.image_editor.visible);
            assert_eq!(app.image_editor.crop.ratio, 6);
            assert!(app.image_editor.crop.selection.is_some());
            assert_eq!(app.media_review.canvas.unwrap(), canvas);
            let save = app.image_editor.crop_save_button.unwrap();
            assert!(
                save.top() > app.image_editor.crop_ratio_choices[0].1.bottom(),
                "row overlap at {size:?}: save={save:?}, ratio={:?}",
                app.image_editor.crop_ratio_choices[0].1
            );
            assert!(app.media_review.keep_button.unwrap().top() > save.bottom());
            for button in [
                save,
                app.image_editor.editor_button.unwrap(),
                app.image_editor.redownload_button.unwrap(),
                app.media_review.keep_button.unwrap(),
                app.media_review.reject_button.unwrap(),
            ] {
                assert!(app.media_review.window.unwrap().contains_rect(button));
                assert!(!canvas.intersects(button));
            }
            let original = vec2(8507.0, 3902.0);
            let displayed = app.media_review.view.image_rect(canvas, original);
            let old_image_width =
                size.x - 24.0 - ((size.x - 24.0) * 0.34).clamp(320.0, 400.0) - 12.0;
            assert!(displayed.width() > old_image_width * 1.35);
            assert_eq!(app.library.media, before);
            key(&ctx, &mut app, egui::Key::Num2);
            assert!(matches!(app.dialog, Some(Dialog::Media(3))));
            assert_eq!(app.library.media, before);
        }
    }

    #[test]
    fn long_text_tabs_keep_review_window_and_action_inside_small_and_large_viewports() {
        for size in [vec2(981.0, 613.0), vec2(1050.0, 720.0), vec2(1440.0, 960.0)] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            let mut app = sample();
            let source = app.library.media.clone();
            app.media_review.sidebar = true;
            for tab in 0..3 {
                assert!(!app
                    .review_text(
                        &app.library
                            .media
                            .iter()
                            .find(|m| m.id == 3)
                            .unwrap()
                            .clone(),
                        tab
                    )
                    .is_empty());
                app.media_review.tab = tab;
                for _ in 0..3 {
                    frame(&ctx, &mut app, size, Vec::new());
                }
                let window = app.media_review.window.unwrap();
                let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
                assert!(
                    screen.contains_rect(window),
                    "tab={tab} window={window:?} screen={screen:?}"
                );
                assert!(window.contains_rect(app.media_review.footer.unwrap()));
                assert!(window.contains_rect(app.media_review.canvas.unwrap()));
                assert!(window.contains_rect(app.media_review.load_original_button.unwrap()));
                assert!(app.media_review.canvas.unwrap().width() > size.x * 0.60);
                assert!(app
                    .media_review
                    .footer
                    .unwrap()
                    .contains_rect(app.media_review.keep_button.unwrap()));
                assert_eq!(app.library.media, source);
                assert!(matches!(app.dialog, Some(Dialog::Media(3))));
            }
        }
    }

    #[test]
    fn tool_switch_cannot_drop_crop_or_carry_a_mask_into_a_crop() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = sample();
        let size = vec2(1050.0, 720.0);
        for _ in 0..3 {
            frame(&ctx, &mut app, size, vec![]);
        }
        let activate = |app: &mut BdmApp, crop_ratio: bool| {
            frame(&ctx, app, size, vec![]);
            // Opening or hiding a sidebar can change auto-generated IDs.
            let id = if crop_ratio {
                app.image_editor.ratio_focus.unwrap()
            } else {
                app.image_editor.repair_focus.unwrap()
            };
            ctx.memory_mut(|m| m.request_focus(id));
            key(&ctx, app, egui::Key::Enter);
        };
        activate(&mut app, true);
        assert!(app.image_editor.cropping && app.image_editor.crop.selection.is_some());

        // Simulate a hand-adjusted selection, then activate the real toolbar using the keyboard.
        let crop = Rect::from_min_size(egui::pos2(32.0, 64.0), vec2(320.0, 180.0));
        app.image_editor.crop.selection = Some(crop);
        activate(&mut app, false);
        assert!(app.image_editor.cropping);
        assert_eq!(app.image_editor.crop.selection, Some(crop));

        assert!(app.image_editor.pending_exit.is_some());
        key(&ctx, &mut app, egui::Key::Escape);
        assert_eq!(app.image_editor.crop.selection, Some(crop));
        // Toggling the same ratio is guarded, just like a tool change.
        activate(&mut app, true);
        assert!(app.image_editor.pending_exit.is_some());
        discard_draft(&ctx, &mut app);
        assert!(!app.image_editor.cropping && app.image_editor.crop.selection.is_none());
        activate(&mut app, false);
        assert!(app.image_editor.visible && !app.image_editor.cropping);

        for open_polygon in [true, false] {
            if open_polygon {
                app.image_editor.draft = vec![[15.0, 20.0], [20.0, 40.0]];
            } else {
                app.image_editor.draft.clear();
                app.image_editor
                    .regions
                    .push(bdm_domain::editing::MaskRegion::Rectangle {
                        start: [12.0, 10.0],
                        end: [76.0, 84.0],
                    });
            }
            activate(&mut app, true);
            assert!(app.image_editor.pending_exit.is_some());
            assert!(!app.image_editor.cropping && app.image_editor.crop.selection.is_none());
            assert_eq!(app.image_editor.draft.is_empty(), !open_polygon);
            assert_eq!(app.image_editor.regions.len(), usize::from(!open_polygon));
            if open_polygon {
                key(&ctx, &mut app, egui::Key::Escape);
            }
        }
        discard_draft(&ctx, &mut app);
        assert!(app.image_editor.cropping && app.image_editor.crop.selection.is_some());
        assert!(app.image_editor.regions.is_empty());
        assert!(matches!(app.dialog, Some(Dialog::Media(3))));
    }

    fn discard_draft(ctx: &egui::Context, app: &mut BdmApp) {
        let size = vec2(1050.0, 720.0);
        for _ in 0..3 {
            frame(ctx, app, size, vec![]);
        }
        let pos = app.image_editor.discard_button.unwrap().center();
        for pressed in [true, false] {
            frame(
                ctx,
                app,
                size,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert!(app.image_editor.pending_exit.is_none());
    }

    fn tab_to(
        ctx: &egui::Context,
        app: &mut BdmApp,
        reverse: bool,
        label: &str,
        target: impl Fn(&ReviewState) -> Option<egui::Id>,
    ) {
        let modifiers = if reverse {
            egui::Modifiers::SHIFT
        } else {
            egui::Modifiers::NONE
        };
        for _ in 0..48 {
            for pressed in [true, false] {
                frame(
                    ctx,
                    app,
                    vec2(1050.0, 720.0),
                    vec![egui::Event::Key {
                        key: egui::Key::Tab,
                        physical_key: Some(egui::Key::Tab),
                        pressed,
                        repeat: false,
                        modifiers,
                    }],
                );
            }
            if target(&app.media_review).is_some_and(|id| ctx.memory(|m| m.has_focus(id))) {
                return;
            }
        }
        panic!(
            "{label} not reachable with {}",
            if reverse { "Shift+Tab" } else { "Tab" }
        );
    }

    #[test]
    fn keyboard_review_keeps_controls_reachable_with_mask_in_progress() {
        for polygon in [false, true] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            let mut app = sample();
            let original = app.library.media.clone();
            app.image_editor.reset(3);
            app.image_editor.visible = true;
            app.media_review.sidebar = true;
            if polygon {
                app.image_editor.tool = crate::image_editor::Tool::Polygon;
                app.image_editor.draft = vec![[12.0, 24.0], [60.0, 36.0]];
            } else {
                app.image_editor.tool = crate::image_editor::Tool::Rectangle;
                app.image_editor
                    .regions
                    .push(bdm_domain::editing::MaskRegion::Rectangle {
                        start: [12.0, 24.0],
                        end: [60.0, 36.0],
                    });
            }
            let draft = app.image_editor.draft.clone();
            let regions = app.image_editor.regions.clone();
            for _ in 0..3 {
                frame(&ctx, &mut app, vec2(1050.0, 720.0), vec![]);
            }
            tab_to(&ctx, &mut app, false, "更多 for a repair mask", |r| {
                r.more_focus
            });
            tab_to(&ctx, &mut app, true, "描述 for a repair mask", |r| {
                r.description_focus
            });
            key(&ctx, &mut app, egui::Key::Enter);
            assert!(app.image_editor.pending_exit.is_some());
            key(&ctx, &mut app, egui::Key::Escape);
            assert!(app.media_review.sidebar && app.image_editor.visible);
            assert!(!app.image_editor.cropping && app.image_editor.crop.selection.is_none());
            assert_eq!(app.image_editor.draft, draft);
            assert_eq!(app.image_editor.regions, regions);
            assert_eq!(app.library.media, original);
        }
    }

    #[test]
    fn keyboard_review_reaches_explicit_exit_without_losing_adjusted_crop() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = sample();
        let original = app.library.media.clone();
        app.image_editor.reset(3);
        app.image_editor.visible = true;
        app.image_editor.cropping = true;
        app.image_editor.crop.ratio = 6;
        let selection = Rect::from_min_size(egui::pos2(32.0, 64.0), vec2(320.0, 180.0));
        app.image_editor.crop.selection = Some(selection);
        for _ in 0..3 {
            frame(&ctx, &mut app, vec2(1050.0, 720.0), vec![]);
        }
        tab_to(&ctx, &mut app, false, "更多 with a crop draft", |r| {
            r.more_focus
        });
        tab_to(&ctx, &mut app, true, "描述 with a crop draft", |r| {
            r.description_focus
        });
        tab_to(&ctx, &mut app, false, "更多 with a crop draft", |r| {
            r.more_focus
        });
        key(&ctx, &mut app, egui::Key::Enter);
        assert!(
            app.media_review.exit_crop_focus.is_some(),
            "Enter opens the real crop menu"
        );
        assert!(app.image_editor.cropping);
        assert_eq!(app.image_editor.crop.selection, Some(selection));
        tab_to(&ctx, &mut app, false, "退出裁剪", |r| r.exit_crop_focus);
        key(&ctx, &mut app, egui::Key::Enter);
        assert!(app.image_editor.pending_exit.is_some());
        assert_eq!(app.image_editor.crop.selection, Some(selection));
        discard_draft(&ctx, &mut app);
        assert!(!app.image_editor.visible && app.image_editor.crop.selection.is_none());
        assert!(
            !app.image_editor.cropping,
            "explicit exit must restore review shortcuts"
        );

        assert_eq!(app.library.media, original);
        assert!(matches!(app.dialog, Some(Dialog::Media(3))));
    }

    #[test]
    fn inpainting_entry_and_manual_selection_keep_review_context_at_supported_sizes() {
        for size in [vec2(981.0, 613.0), vec2(1050.0, 720.0), vec2(1440.0, 960.0)] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            let mut app = sample();
            for _ in 0..3 {
                frame(&ctx, &mut app, size, Vec::new());
            }
            let entry = app.image_editor.editor_button.unwrap().center();
            for pressed in [true, false] {
                frame(
                    &ctx,
                    &mut app,
                    size,
                    vec![
                        egui::Event::PointerMoved(entry),
                        egui::Event::PointerButton {
                            pos: entry,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
            assert!(app.image_editor.visible);
            assert!(matches!(app.dialog, Some(Dialog::Media(3))));
            assert!(app
                .media_review
                .window
                .unwrap()
                .contains_rect(app.image_editor.open_button.unwrap()));
            app.image_editor.tool = crate::image_editor::Tool::Rectangle;
            let canvas = app.media_review.canvas.unwrap();
            let start = canvas.center() - vec2(35.0, 25.0);
            let end = canvas.center() + vec2(35.0, 25.0);
            frame(
                &ctx,
                &mut app,
                size,
                vec![
                    egui::Event::PointerMoved(start),
                    egui::Event::PointerButton {
                        pos: start,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            frame(&ctx, &mut app, size, vec![egui::Event::PointerMoved(end)]);
            frame(
                &ctx,
                &mut app,
                size,
                vec![egui::Event::PointerButton {
                    pos: end,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            assert_eq!(app.image_editor.regions.len(), 1);
            assert_eq!(app.media_review.view.pan, egui::Vec2::ZERO);
            key(&ctx, &mut app, egui::Key::ArrowRight);
            frame(&ctx, &mut app, size, Vec::new());
            assert!(matches!(app.dialog, Some(Dialog::Media(3))));
            assert_eq!(app.image_editor.regions.len(), 1);
            // Even an explicit next-image click cannot silently discard a hand-drawn region.
            let next = app.media_review.next_button.unwrap().center();
            for pressed in [true, false] {
                frame(
                    &ctx,
                    &mut app,
                    size,
                    vec![
                        egui::Event::PointerMoved(next),
                        egui::Event::PointerButton {
                            pos: next,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
            frame(&ctx, &mut app, size, Vec::new());
            assert!(matches!(app.dialog, Some(Dialog::Media(3))));
            assert_eq!(app.image_editor.regions.len(), 1);
            // Escape from the discard prompt means keep editing, not return to the gallery.
            key(&ctx, &mut app, egui::Key::Escape);
            assert!(matches!(app.dialog, Some(Dialog::Media(3))));
            assert_eq!(app.image_editor.regions.len(), 1);
            frame(&ctx, &mut app, size, Vec::new());
            let next = app.media_review.next_button.unwrap().center();
            let click = |app: &mut BdmApp, pos| {
                for pressed in [true, false] {
                    frame(
                        &ctx,
                        app,
                        size,
                        vec![
                            egui::Event::PointerMoved(pos),
                            egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ],
                    );
                }
            };
            click(&mut app, next);
            for _ in 0..3 {
                frame(&ctx, &mut app, size, Vec::new());
            }
            let discard = app.image_editor.discard_button.unwrap().center();
            click(&mut app, discard);
            assert!(matches!(app.dialog, Some(Dialog::Media(2))));
            assert!(app.image_editor.regions.is_empty());
            assert!(app.open_original(2).is_err()); // Synthetic capture must never launch the OS viewer.
        }
    }

    #[test]
    fn keep_action_is_clickable_below_long_text_and_cancels_only_current_deletion_mark() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = sample();
        app.reject_media(3);
        app.reject_media(8);
        let size = vec2(1050.0, 720.0);
        for _ in 0..3 {
            frame(&ctx, &mut app, size, Vec::new());
        }
        let pos = app.media_review.keep_button.unwrap().center();
        frame(
            &ctx,
            &mut app,
            size,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        frame(
            &ctx,
            &mut app,
            size,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(app.library.media.iter().find(|m| m.id == 3).unwrap().keep);
        assert!(!app.pending_deletion.contains(&3));
        assert!(app.pending_deletion.contains(&8));
    }

    #[test]
    fn tag_chips_share_a_baseline_and_wrap_long_names_inside_the_panel() {
        for width in [220.0, 380.0] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            let tags = vec![
                "solo".into(),
                "blue_hair".into(),
                "long_hair".into(),
                "x".repeat(300),
            ];
            let mut bounds = Rect::NOTHING;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 600.0))),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        bounds = ui.available_rect_before_wrap();
                        review_tags(ui, &tags, None);
                    });
                },
            );
            let chips: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect)
                        if rect.fill == NAV
                            && rect.stroke == egui::Stroke::new(1.0_f32, LINE)
                            && rect.rounding == egui::Rounding::same(4.0) =>
                    {
                        Some(rect.rect)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(chips.len(), tags.len());
            assert!(
                (chips[0].top() - chips[1].top()).abs() < 0.5,
                "chips drift between rows: {chips:?}"
            );
            assert!(
                chips.iter().all(|rect| bounds.contains_rect(*rect)),
                "chips overflow {bounds:?}: {chips:?}"
            );
            assert!(chips[3].top() > chips[0].bottom());
        }
    }

    fn sample_with_source() -> BdmApp {
        let post = bdm_domain::ingest::SourcePost {
            created_at: None,
            provider: bdm_domain::sources::SourceProvider::Danbooru,
            id: 3,
            md5: String::new(),
            file_url: None,
            file_ext: "png".into(),
            file_size: 1,
            image_width: 800,
            image_height: 800,
            tag_string: "solo  blue_hair artist character work highres unknown".into(),
            tag_string_general: "solo blue_hair".into(),
            tag_string_artist: "artist".into(),
            tag_string_character: "character".into(),
            tag_string_copyright: "work".into(),
            tag_string_meta: "highres".into(),
            rating: "g".into(),
            is_deleted: false,
        };
        let mut app = sample();
        app.ingest.stored.insert(
            3,
            bdm_domain::ingest::StoredMedia {
                training_master: None,
                artist_scope: Default::default(),
                character_override: Default::default(),
                id: 3,
                post,
                path: Default::default(),
                thumbnail: Default::default(),
                sha256: String::new(),
                source_sha256: String::new(),
                collections: Default::default(),
                keep: false,
                minimum_short_side: 800,
                flatten_transparency: true,
                edit: None,
            },
        );
        app
    }

    #[test]
    fn inspector_click_copies_just_one_tag_with_original_spelling_and_keeps_copy_all() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = sample_with_source();
        let post = &mut app.ingest.stored.get_mut(&3).unwrap().post;
        post.tag_string = "solo blue_hair artist_name subject_(series) work highres".into();
        post.tag_string_artist = "artist_name".into();
        post.tag_string_character = "subject_(series)".into();
        let raw = post.tag_string.clone();
        let optimized = "soft_edges, blue hair, solo";
        app.workflows
            .artifacts
            .get_mut(&(3, "tags".into()))
            .unwrap()
            .content = optimized.into();
        let media = app
            .library
            .media
            .iter()
            .find(|m| m.id == 3)
            .unwrap()
            .clone();
        let draw = |app: &mut BdmApp, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(350., 930.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.review_info(ui, &media, 900.));
                },
            )
        };
        for (tab, label, expected) in [
            (0, "artist_name", "artist_name"),
            (0, "subject_(series)", "subject_(series)"),
            (0, "blue_hair", "blue_hair"),
            (0, "work", "work"),
            (0, "复制", raw.as_str()),
            (1, "soft edges", "soft_edges"),
            (1, "blue hair", "blue hair"),
            (1, "复制", optimized),
        ] {
            app.media_review.tab = tab;
            let _ = draw(&mut app, vec![]);
            let output = draw(&mut app, vec![]);
            let pos = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        let center = t.pos + t.galley.size() * 0.5;
                        // The chip's padding is also part of the hit target.
                        Some(if label == "work" {
                            egui::pos2(t.pos.x - 3., center.y)
                        } else {
                            center
                        })
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing tag {label}"));
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            let down = draw(&mut app, vec![egui::Event::PointerMoved(pos), button(true)]);
            assert!(down.platform_output.copied_text.is_empty());
            let up = draw(&mut app, vec![button(false)]);
            assert_eq!(up.platform_output.copied_text, expected, "{label}");
        }
        assert_eq!(app.ingest.stored[&3].post.tag_string, raw);
        assert_eq!(
            app.workflows.artifacts[&(3, "tags".into())].content,
            optimized
        );
    }

    #[test]
    fn original_tag_groups_use_source_categories_without_losing_tokens_or_copy_text() {
        let mut app = sample_with_source();
        let post = app.ingest.stored[&3].post.clone();
        let media = app.library.media.iter().find(|m| m.id == 3).unwrap();
        assert_eq!(app.review_text(media, 0), post.tag_string);
        let groups = raw_tag_groups(&post.tag_string, Some(&post), &app.workflows.rules);
        assert_eq!(groups[0].1, vec!["solo", "blue_hair"]);
        for (index, tag) in [
            (1, "artist"),
            (2, "character"),
            (3, "work"),
            (4, "highres"),
            (5, "unknown"),
        ] {
            assert_eq!(groups[index].1, vec![tag]);
        }
        assert_eq!(groups.iter().map(|(_, v)| v.len()).sum::<usize>(), 7);

        app.workflows
            .rules
            .characters
            .push(bdm_domain::tags::CharacterRelation {
                base: "character".into(),
                variant: "character_specific".into(),
                verified: true,
                exclusive_group: String::new(),
                evidence: "human-confirmed".into(),
            });
        let source = app.ingest.stored.get_mut(&3).unwrap();
        source.post.tag_string.push_str(" character_specific");
        source
            .post
            .tag_string_character
            .push_str(" character_specific");
        let original = source.post.tag_string.clone();
        app.workflows.artifacts.insert(
            (3, "tags".into()),
            TextArtifact {
                media_id: 3,
                kind: "tags".into(),
                content: "character, character_specific, solo".into(),
                state: "complete".into(),
                reviewed: true,
                provenance: "ai:test".into(),
            },
        );
        let media = app.library.media.iter().find(|m| m.id == 3).unwrap();
        let displayed = app.review_text(media, 0);
        assert!(!displayed.split_whitespace().any(|tag| tag == "character"));
        assert_eq!(
            raw_tag_groups(
                &displayed,
                Some(&app.ingest.stored[&3].post),
                &app.workflows.rules
            )[2]
            .1,
            vec!["character_specific"]
        );
        assert_eq!(app.review_text(media, 1), "character_specific, solo");
        assert_eq!(app.ingest.stored[&3].post.tag_string, original);
        assert_eq!(
            app.workflows.artifacts[&(3, "tags".into())].content,
            "character, character_specific, solo"
        );
    }
    #[test]
    fn crop_drag_moves_and_resizes_selection_without_panning_review_canvas() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = sample();
        let size = vec2(1050.0, 720.0);
        frame(&ctx, &mut app, size, Vec::new());
        app.image_editor.visible = true;
        app.image_editor.cropping = true;
        frame(&ctx, &mut app, size, Vec::new());
        let center = app.media_review.canvas.unwrap().center();
        let mut drag = |start: egui::Pos2, end: egui::Pos2| {
            frame(
                &ctx,
                &mut app,
                size,
                vec![
                    egui::Event::PointerMoved(start),
                    egui::Event::PointerButton {
                        pos: start,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    },
                ],
            );
            frame(&ctx, &mut app, size, vec![egui::Event::PointerMoved(end)]);
            frame(
                &ctx,
                &mut app,
                size,
                vec![egui::Event::PointerButton {
                    pos: end,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                }],
            );
            app.image_editor.crop.selection.unwrap()
        };
        let selection = drag(center - vec2(60.0, 50.0), center + vec2(60.0, 50.0));
        let moved = drag(center, center + vec2(15.0, 10.0));
        assert!((selection.size() - moved.size()).length() < 0.001);
        assert!(moved.min.x > selection.min.x);
        let resized = drag(center + vec2(75.0, 60.0), center + vec2(100.0, 80.0));
        assert!(resized.width() > moved.width());
        assert_eq!(app.media_review.view.pan, egui::Vec2::ZERO);
        app.open_media(2);
        frame(&ctx, &mut app, size, Vec::new());
        assert_eq!(app.image_editor.crop.selection, Some(resized));
        assert!(matches!(app.dialog, Some(Dialog::Media(3))));
        assert!(app.image_editor.pending_exit.is_some());
    }
    #[test]
    fn grouped_display_preserves_all_terms_and_recognizes_spaced_ordinary_labels() {
        let mut rules = bdm_domain::tags::TagRules::default();
        rules.categories.extend([
            ("artist".into(), 1),
            ("character".into(), 4),
            ("series".into(), 3),
            ("blue_hair".into(), 0),
        ]);
        let groups = grouped_tags(
            "@artist artist, character, series, blue hair, special_term",
            &rules,
        );
        assert_eq!(
            groups
                .iter()
                .map(|(_, tags)| tags.len())
                .collect::<Vec<_>>(),
            vec![1, 1, 1, 1, 1]
        );
        assert_eq!(groups[3].1, vec!["blue hair"]);
        assert_eq!(groups[4].1, vec!["special_term"]);
    }
}
