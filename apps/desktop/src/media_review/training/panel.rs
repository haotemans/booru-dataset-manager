//! Direct inspector entries. Ordinary captions and training variants never
//! stand in for one another, even when the library predates the new fields.
use super::{editor, section, subjects};
use crate::{app::BdmApp, review_ui, theme::*, widgets::badge};
use bdm_infrastructure::{
    ai::{AnnotationDetails, TrainingAnnotation},
    export::{full::Text, training_text},
};
use eframe::egui::{self, RichText};

pub(crate) const TABS: [&str; 9] = [
    "原始标签",
    "优化标签",
    "自然语言",
    "短描述",
    "长描述",
    "互补描述",
    "画风",
    "BBox",
    "美学",
];

fn prose(ui: &mut egui::Ui, text: &str) {
    ui.add(
        egui::Label::new(RichText::new(text).size(13.0).color(INK))
            .wrap()
            .selectable(true),
    );
}

fn copy(ui: &mut egui::Ui, text: &str) {
    if ui
        .small_button("复制 TXT")
        .on_hover_text("包含画师和角色前缀")
        .clicked()
    {
        ui.output_mut(|o| o.copied_text = text.to_owned());
    }
}

fn aesthetic(ui: &mut egui::Ui, details: Option<&AnnotationDetails>, score: Option<f32>) {
    let Some(rating) = details
        .and_then(|d| d.aesthetics.as_ref())
        .map(|a| &a.rating)
        .filter(|r| r.valid())
    else {
        if let Some(value) = score {
            ui.label(format!("美学评分  {value:.1} / 10"));
        } else {
            ui.weak("当前图片还没有美学评分。");
        }
        return;
    };
    review_ui::section().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{:.1}", rating.aesthetic_score))
                    .size(24.0)
                    .color(ACCENT),
            );
            ui.weak("/ 10");
        });
        ui.horizontal_wrapped(|ui| {
            for (name, value) in [
                ("构图", rating.composition_score),
                ("细节", rating.detail_score),
                ("完成度", rating.completion_score),
            ] {
                ui.label(format!("{name} {value:.1}"));
            }
        });
        ui.add_space(6.0);
        prose(ui, &rating.reason);
    });
}

fn regions(
    ui: &mut egui::Ui,
    details: &AnnotationDetails,
    show_boxes: &mut bool,
    can_edit: bool,
) -> bool {
    let data = details.training.as_ref();
    let count = data.map_or(0, |d| subjects(d).count());
    let texts = details.text_regions.iter().filter(|r| r.is_valid());
    let visuals = details.visual_regions.iter().filter(|r| r.is_valid());
    let mut edit = false;
    if count + texts.clone().count() + visuals.clone().count() > 0 {
        ui.checkbox(show_boxes, "在图上显示标注框")
            .on_hover_text("以当前图片左上角为原点，坐标范围 0–1000。");
    }
    if let Some(data) = data {
        if can_edit {
            edit = ui.button("编辑人物区域与服装").clicked();
            if !details.locked_instances.is_empty() {
                ui.weak(format!(
                    "人工锁定 · {}",
                    details.locked_instances.join("、")
                ));
            }
        }
        if !data.instances.is_empty() {
            section(ui, data);
        }
    }
    if !details.special_elements.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.weak("特殊结构");
            for name in &details.special_elements {
                badge(ui, &name.replace('_', " "), ACCENT);
            }
        });
    }
    for (name, bounds, caption) in texts
        .map(|r| ("文字", r.bbox_1000_xyxy, r.text.as_str()))
        .chain(visuals.map(|r| ("局部", r.bbox_1000_xyxy, r.description.as_str())))
    {
        ui.add_space(6.0);
        ui.weak(format!("{name} · {bounds:?}"));
        prose(ui, caption);
    }
    edit
}

impl BdmApp {
    fn archived_style(&self, id: usize) -> Option<TrainingAnnotation> {
        let sha = &self.ingest.stored.get(&id)?.sha256;
        let tags = self.workflows.artifacts.get(&(id, "tags".into()))?;
        let caption = self.workflows.artifacts.get(&(id, "caption".into()))?;
        if caption.state != "complete" {
            return None;
        }
        self.workflows.style_notes.as_ref()?.verified(
            id as i64,
            sha,
            &tags.content,
            &caption.content,
        )
    }

    pub(in crate::media_review) fn review_training_panel(
        &mut self,
        ui: &mut egui::Ui,
        id: usize,
        height: f32,
    ) {
        let tab = self.media_review.tab;
        let mode = match tab {
            3 => Text::Short,
            4 => Text::Long,
            5 => {
                ui.horizontal(|ui| {
                    for (kind, label) in [
                        (Text::Core, "核心标签"),
                        (Text::MixedShort, "短互补"),
                        (Text::MixedLong, "长互补"),
                    ] {
                        ui.selectable_value(&mut self.media_review.complement, kind, label);
                    }
                });
                ui.add_space(6.0);
                self.media_review.complement
            }
            6 => Text::Style,
            7 => Text::Bbox,
            _ => Text::Caption,
        };
        if mode == Text::Style
            && self.workflows.style_notes.is_none()
            && !self.demo
            && !self.is_capture()
        {
            self.workflows.style_notes = Some(
                self.pager_repo()
                    .map(|r| r.style_notes().clone())
                    .unwrap_or_default(),
            );
        }
        let details = self.current_review_details(id);
        let live = details.and_then(|d| d.training.as_ref());
        let preview = self.image_editor.visible
            && self.image_editor.show_preview
            && (self.image_editor.preview.is_some() || self.image_editor.texture.is_some());
        let archived = if mode == Text::Style
            && !preview
            && live.is_none_or(|d| d.style_tags.is_empty() && d.style_caption.is_none())
        {
            self.archived_style(id).map(|mut note| {
                note.cropped_out = live.and_then(|d| d.cropped_out.clone());
                note
            })
        } else {
            None
        };
        let data = archived.as_ref().or(live);
        let stored = self.ingest.stored.get(&id);
        let stale = self
            .workflows
            .annotation_details
            .get(&id)
            .is_some_and(|d| d.image_sha256.is_some() && details.is_none());
        let pending = details.is_some_and(|d| !d.review_reasons.is_empty());
        let text = stored.zip(data).and_then(|(m, d)| {
            if pending
                || stale
                || live.is_some_and(|t| t.validate(m, &self.workflows.rules).is_err())
            {
                return None;
            }
            training_text(mode, m, &self.workflows.rules, d)
        });
        let mut show_boxes = self.media_review.show_annotation_boxes;
        let mut edit = false;
        let mut ordinary = false;
        let remaining = (ui.max_rect().top() + height - ui.cursor().top()).max(1.0);
        egui::ScrollArea::vertical()
            .id_salt(("review-training", id, tab, mode as usize))
            .max_height(remaining)
            .min_scrolled_height(remaining)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if preview || stale {
                    ui.weak("画面版本已变化，已隐藏原画面的标注。");
                    return;
                }
                if tab == 8 {
                    let index = &self.ingest.dashboard.index;
                    let score = index.data.get(id).and_then(|p| {
                        let sha = stored?.sha256.get(..16)?;
                        let stamp = u64::from_str_radix(sha, 16).ok()?;
                        if stamp != p.stamp || index.stale.contains(&id) {
                            return None;
                        }
                        p.score
                    });
                    aesthetic(ui, details, score);
                    return;
                }
                if !self.form_error.is_empty() {
                    ui.colored_label(DANGER, &self.form_error);
                }
                if pending {
                    for reason in &details.unwrap().review_reasons {
                        ui.colored_label(AMBER, reason);
                    }
                }
                if let Some(txt) = &text {
                    ui.horizontal(|ui| {
                        ui.weak(if archived.is_some() {
                            "已核对画风记录"
                        } else {
                            mode.label()
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            copy(ui, txt)
                        });
                    });
                    ui.add_space(6.0);
                    if mode == Text::Bbox {
                        egui::CollapsingHeader::new("查看完整 TXT").show(ui, |ui| prose(ui, txt));
                    } else if mode == Text::Style {
                        if let Some(data) = data {
                            if !data.style_tags.is_empty() {
                                super::super::review_tags(ui, &data.style_tags, None);
                                ui.add_space(10.0);
                            }
                            if let Some(sentence) = &data.style_caption {
                                prose(ui, sentence);
                            }
                        }
                    } else if mode == Text::Core {
                        let tags = txt
                            .split(',')
                            .map(str::trim)
                            .filter(|tag| !tag.is_empty())
                            .map(String::from)
                            .collect::<Vec<_>>();
                        super::super::review_tags(ui, &tags, None);
                    } else {
                        review_ui::section().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            prose(ui, txt);
                        });
                    }
                } else if mode == Text::Bbox {
                    ui.weak("暂无可导出的人物 BBox。需要全局描述和有效人物框。");
                } else {
                    let raw = data.and_then(|d| match mode {
                        Text::Short => d.short_caption.as_deref(),
                        Text::Long => d.long_caption.as_deref(),
                        Text::MixedShort => d.short_complement.as_deref(),
                        Text::MixedLong => d.long_complement.as_deref(),
                        Text::Style => d.style_caption.as_deref(),
                        _ => None,
                    });
                    if let Some(raw) = raw {
                        ui.colored_label(AMBER, "标注需复核，暂不可导出。");
                        prose(ui, raw);
                    } else {
                        ui.add_space(8.0);
                        ui.label(format!("尚无独立的「{}」标注", mode.label()));
                        ui.weak("联合标注可生成此项。导出时会跳过缺少对应标注的图片。");
                        if self.review_output(id, 2).is_some() {
                            ordinary = ui.link("查看已有自然语言").clicked();
                        }
                    }
                }
                if mode == Text::Bbox {
                    if let Some(d) = details {
                        edit = regions(
                            ui,
                            d,
                            &mut show_boxes,
                            !self.demo && !self.is_capture() && !self.image_editor.visible,
                        );
                    }
                }
            });
        if ordinary {
            self.media_review.tab = 2;
        }
        self.media_review.show_annotation_boxes = show_boxes;
        if edit {
            match editor::Editor::open(self, id) {
                Ok(editor) => {
                    self.media_review.region_editor = Some(editor);
                    self.load_review_original(ui.ctx(), id);
                    self.form_error.clear();
                }
                Err(e) => self.form_error = e,
            }
        }
    }
}
