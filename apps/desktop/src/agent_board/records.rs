use super::{label, reason_key, BdmApp, Item};
use crate::theme::{StatusTone, ACCENT, AMBER, DANGER, MUTED};
use eframe::egui::{self, vec2, RichText};
use std::collections::BTreeMap;

pub(super) fn billing(ui: &mut egui::Ui, batch: &super::Batch, cached: usize) {
    let bill = &batch.billing;
    ui.horizontal_wrapped(|ui| {
        if batch.budget > 0 {
            ui.colored_label(
                MUTED,
                format!(
                    "已预留 {} / {} 次 · 缓存命中 {cached} 张",
                    batch.uploads, batch.budget
                ),
            );
        }
        if let Some(id) = batch.unconfirmed {
            let text = if batch.state == "screen" {
                "等待回执"
            } else {
                "待核对，勿重复发送"
            };
            ui.colored_label(AMBER, format!("Google · #{id} {text}"));
        }
        if bill.reported > 0 {
            let usd = bill.microusd as f64 / 1_000_000.0;
            ui.label(format!("已回报费用 US${usd:.6} · {} 笔", bill.reported));
        }
        if bill.in_flight > 0 {
            ui.colored_label(ACCENT, format!("等待结果 {} 笔", bill.in_flight));
        }
        if bill.attempts > bill.reported || batch.uploads > 0 {
            ui.colored_label(MUTED, "总费用待核实");
        }
    });
}

#[derive(Default)]
pub(super) struct Records {
    pub(super) history: Option<usize>,
    pub(super) preview: bool,
    following: Option<usize>,
    pub(super) fees: bool,
    pub(super) editor: Option<super::limits::Editor>,
    pub(super) cancel: bool,
    pub(super) search: String,
    pub(super) pending_only: bool,
    expanded: Option<usize>,
    locked: Option<usize>,
    recent: BTreeMap<usize, u64>,
    update: u64,
}

fn progressed(item: &Item, other: Option<&Item>) -> bool {
    other.is_none_or(|old| {
        item.stage != old.stage
            || item.active != old.active
            || item.checkpoint != old.checkpoint
            || item.generation != old.generation
    })
}

impl Records {
    pub(super) fn observe(&mut self, previous: &[Item], next: &[Item]) {
        self.update += 1;
        let before: BTreeMap<_, _> = previous.iter().map(|i| (i.id, i)).collect();
        let old = std::mem::take(&mut self.recent);
        for item in next {
            let rank = if progressed(item, before.get(&item.id).copied()) {
                self.update
            } else {
                old.get(&item.id).copied().unwrap_or_default()
            };
            self.recent.insert(item.id, rank);
        }
        if self.locked.is_some_and(|id| !self.recent.contains_key(&id)) {
            self.locked = None;
        }
    }

    pub(super) fn reset(&mut self) {
        *self = Self {
            preview: self.preview,
            ..Self::default()
        };
    }

    fn follow(&mut self, app: &BdmApp, items: &[Item]) -> Option<usize> {
        if !self.preview {
            self.following = None;
            return None;
        }
        let visible = |item: &Item| !item.changed && app.can_display(item.id);
        if let Some(id) = self.locked {
            if items.iter().any(|i| i.id == id && visible(i)) {
                return Some(id);
            }
            self.locked = None;
        }
        let current = self.following;
        self.following = items
            .iter()
            .filter(|i| {
                (i.active || i.writing) && !i.review() && i.stage != "completed" && visible(i)
            })
            .min_by_key(|item| {
                let rank = self.recent.get(&item.id).copied().unwrap_or_default();
                (current != Some(item.id), std::cmp::Reverse(rank))
            })
            .map(|item| item.id);
        self.following
    }

    pub(super) fn controls(&mut self, ui: &mut egui::Ui) -> bool {
        let mut reset_page = false;
        ui.checkbox(&mut self.preview, "实时预览");
        reset_page |= ui
            .add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("图片 ID")
                    .desired_width(84.0),
            )
            .changed();
        if !self.search.is_empty() && ui.small_button("清空").clicked() {
            self.search.clear();
            reset_page = true;
        }
        reset_page
    }

    pub(super) fn show(
        &mut self,
        app: &mut BdmApp,
        ui: &mut egui::Ui,
        rows: &[&Item],
        items: &[Item],
    ) -> Option<usize> {
        let mut open = None;
        let preview = self.follow(app, items);
        ui.horizontal_top(|ui| {
            if self.preview {
                let id = preview;
                let width = (ui.available_width() * 0.4).clamp(130.0, 520.0);
                ui.allocate_ui_with_layout(
                    vec2(width, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(width);
                        if let Some(id) = id {
                            ui.horizontal(|ui| {
                                ui.label(format!("#{id}"));
                                if self.locked.is_some() {
                                    if ui.button("恢复跟随").clicked() {
                                        self.locked = None;
                                    }
                                } else if ui.button("锁定").clicked() {
                                    self.locked = Some(id);
                                }
                            });
                            if !app.demo && !app.is_capture() {
                                if let Err(error) = app.cache_rows(&[id]) {
                                    ui.colored_label(DANGER, error);
                                    return;
                                }
                            }
                            let height = (width * 1.22).min(510.0);
                            let (rect, _) =
                                ui.allocate_exact_size(vec2(width, height), egui::Sense::hover());
                            if app.can_display(id) {
                                app.paint_media(ui, rect, id);
                            }
                        } else {
                            ui.colored_label(MUTED, "当前范围没有可预览的图片");
                        }
                    },
                );
            }
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                if rows.is_empty() {
                    return;
                }
                super::panel().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 5.0;
                    ui.spacing_mut().interact_size.y = 26.0;
                    ui.spacing_mut().button_padding.y = 3.0;
                    for (i, item) in rows.iter().enumerate() {
                        if i > 0 {
                            ui.add(egui::Separator::default().spacing(4.0));
                        }
                        let id = item.id;
                        let selected = self.expanded == Some(id);
                        let checkpoint = item.checkpoint.as_ref();
                        let human = checkpoint.filter(|m| m.actor == "human");
                        let agent = checkpoint.filter(|m| m.actor != "human");
                        let status = label(reason_key(item));
                        let tone = if item.review() {
                            StatusTone::Attention
                        } else if item.active {
                            StatusTone::Active
                        } else if item.stage == "completed" {
                            StatusTone::Success
                        } else {
                            StatusTone::Quiet
                        };
                        ui.push_id(id, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                let arrow = if selected { "−" } else { "›" };
                                if ui
                                    .selectable_label(selected, arrow)
                                    .on_hover_text("查看处理摘要")
                                    .clicked()
                                {
                                    self.expanded = (!selected).then_some(id);
                                }
                                let width = if ui.available_rect_before_wrap().width() > 400.0 {
                                    86.0
                                } else {
                                    60.0
                                };
                                if ui
                                    .add_sized(
                                        [width, 26.0],
                                        egui::SelectableLabel::new(
                                            preview == Some(id),
                                            format!("#{id}"),
                                        ),
                                    )
                                    .clicked()
                                {
                                    if self.preview && !item.changed && app.can_display(id) {
                                        self.locked = Some(id);
                                    } else {
                                        self.expanded = (!selected).then_some(id);
                                    }
                                }
                                super::detail::chip(ui, status, tone);
                                if let Some(score) = item.score {
                                    ui.colored_label(MUTED, "美学");
                                    ui.label(format!("{score:.1}"))
                                        .on_hover_text("美学评分 / 10");
                                }
                                if item.writing {
                                    ui.colored_label(ACCENT, "正在保存");
                                }
                                if let Some(mark) = human {
                                    let stage = label(&mark.stage);
                                    ui.colored_label(MUTED, format!("已登记：人工 · {stage}"));
                                }
                                if let Some(reason) = &item.review_reason {
                                    ui.add(
                                        egui::Label::new(RichText::new(reason).color(AMBER))
                                            .truncate(),
                                    )
                                    .on_hover_text(reason);
                                }
                            });
                            if selected {
                                ui.indent("detail", |ui| {
                                    if let Some(mark) = agent {
                                        let stage = label(&mark.stage);
                                        let actor = if mark.actor == "standby" {
                                            "备用模型"
                                        } else {
                                            "Agent"
                                        };
                                        ui.label(format!("最近已保存 · {actor} · {stage}"));
                                    }
                                    if item.cached {
                                        ui.colored_label(MUTED, "已复用原结果");
                                    }
                                    if let Some(reason) = &item.review_reason {
                                        ui.label(reason);
                                    }
                                    if item.changed || !app.can_display(id) {
                                        ui.weak("当前图片已变更或不可见");
                                        return;
                                    }
                                    ui.horizontal_wrapped(|ui| {
                                        if item.work_id.is_some()
                                            && !app.demo
                                            && !app.is_capture()
                                            && ui.button("标注历史").clicked()
                                        {
                                            self.history = Some(id);
                                        }
                                        if ui.button("锁定预览").clicked() {
                                            self.preview = true;
                                            self.locked = Some(id);
                                        }
                                        if !item.active
                                            && !item.writing
                                            && (item.review() || item.stage == "completed")
                                            && !app.demo
                                            && !app.is_capture()
                                            && ui.button("图片工作台").clicked()
                                        {
                                            open = Some(id);
                                        }
                                    });
                                });
                            }
                        });
                    }
                });
            });
        });
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_is_opt_in_and_stable_across_identical_observations() {
        let app = BdmApp::from_preferences(Default::default(), true, None);
        let mut state = Records::default();
        let mut images = [
            Item::default(),
            Item {
                id: 1,
                ..Default::default()
            },
        ];
        assert_eq!(state.follow(&app, &images), None);
        state.preview = true;
        state.observe(&[], &images);
        assert_eq!(state.follow(&app, &images), None);
        images[0].active = true;
        assert_eq!(state.follow(&app, &images), Some(0));
        let old = [
            Item {
                active: true,
                ..Default::default()
            },
            Item {
                id: 1,
                ..Default::default()
            },
        ];
        images[1].active = true;
        state.observe(&old, &images);
        state.observe(&images, &images);
        assert_eq!(state.follow(&app, &images), Some(0));
        images[0].active = false;
        assert_eq!(state.follow(&app, &images), Some(1));
        state.locked = Some(0);
        assert_eq!(state.follow(&app, &images), Some(0));
        images[0].changed = true;
        assert_eq!(state.follow(&app, &images), Some(1));
        assert!(state.locked.is_none());
        state.reset();
        assert_eq!(state.follow(&app, &images), Some(1));
    }
}
