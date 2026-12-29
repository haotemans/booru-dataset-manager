//! Final-image training details. The existing TXT approval is separate.
pub(super) mod editor;
mod panel;
use super::{egui, RichText, ACCENT, INK, MUTED};
use bdm_infrastructure::ai::{SubjectInstance, TrainingAnnotation};
pub(super) use panel::TABS;

pub(super) fn subjects(training: &TrainingAnnotation) -> impl Iterator<Item = &SubjectInstance> {
    // Imported records need not have passed the current writer. Malformed
    // coordinates and unusable IDs must not reach the painter or the legend.
    // If identifiers or coordinates collide, neither row can be safely
    // attributed. Bound the scan even for malformed imported records.
    let subjects = training.instances.as_slice();
    subjects.iter().take(64).filter(move |subject| {
        !subject.instance_id.is_empty()
            && subject.instance_id.len() <= 64
            && subject
                .instance_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && subject.valid_bbox()
            && subjects.len() <= 64
            && !subjects.iter().any(|other| {
                !std::ptr::eq(*subject, other)
                    && (other.instance_id == subject.instance_id
                        || other.bbox_1000_xyxy == subject.bbox_1000_xyxy)
            })
    })
}

fn copyable(ui: &mut egui::Ui, title: &str, text: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(12.0).color(MUTED));
        if ui.small_button("复制").clicked() {
            ui.output_mut(|o| o.copied_text = text.to_owned());
        }
    });
    ui.add(
        egui::Label::new(RichText::new(text).size(13.0).color(INK))
            .wrap()
            .selectable(true),
    );
}

fn section(ui: &mut egui::Ui, data: &TrainingAnnotation) {
    ui.add_space(8.0);
    crate::review_ui::section().show(ui, |ui| {
        ui.set_width(ui.available_width());
        let count = subjects(data).count();
        if count != data.instances.len() {
            ui.colored_label(super::DANGER, "部分人物区域无效或超出数量限制，已隐藏。");
        }
        if count > 0 {
            for subject in subjects(data) {
                ui.add(
                    egui::Label::new(RichText::new(&subject.instance_id).color(ACCENT).size(13.0))
                        .wrap(),
                );
                let [x1, y1, x2, y2] = subject.bbox_1000_xyxy;
                ui.label(
                    RichText::new(format!("[{x1}, {y1}, {x2}, {y2}]"))
                        .size(12.0)
                        .color(MUTED),
                );
                for (label, tag) in [
                    ("角色", &subject.character_tag),
                    ("变体", &subject.variant_tag),
                ] {
                    if let Some(tag) = tag {
                        ui.horizontal_top(|ui| {
                            ui.add_sized([36., 26.], egui::Label::new(label));
                            ui.vertical(|ui| {
                                super::raw_review_tags(ui, std::slice::from_ref(tag), Some(1));
                            });
                        });
                    }
                }
                if !subject.tags.is_empty() {
                    super::review_tags(ui, &subject.tags, None);
                }
                copyable(ui, "区域描述", &subject.caption);
                ui.add_space(4.0);
            }
        }
    });
}
