use super::*;

fn percent(count: usize, total: usize) -> String {
    if total == 0 {
        return "—".into();
    }
    let value = 100. * count as f64 / total as f64;
    if count > 0 && value < 0.1 {
        "<0.1%".into()
    } else {
        format!("{value:.1}%")
    }
}

fn cell(ui: &mut egui::Ui, width: f32, label: RichText, clickable: bool) -> egui::Response {
    ui.allocate_ui_with_layout(
        vec2(width, 32.),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(width);
            let text = egui::Label::new(label).truncate().selectable(false);
            if clickable {
                ui.add(text.sense(egui::Sense::click()))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
            } else {
                ui.add(text)
            }
        },
    )
    .inner
}

impl BdmApp {
    pub(super) fn tag_warnings(&mut self, ui: &mut egui::Ui, index: &TagIndex) {
        if index.warnings.is_empty() {
            return;
        }
        let total = index.warnings.len();
        egui::CollapsingHeader::new(format!("待解析与角色冲突 · {total}")).show(ui, |ui| {
            let size = self.prefs.page_size;
            tag_pagination(ui, total, size, &mut self.tags.warning_page, "tag_warnings");
            let range = page_range(total, size, &mut self.tags.warning_page);
            for (id, warning) in &index.warnings[range] {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(AMBER, warning);
                    if self.can_display(*id) && ui.link(self.media_name(*id)).clicked() {
                        match self.cache_rows(&[*id]) {
                            Ok(()) => self.open_review_order(*id, vec![*id]),
                            Err(error) => self.workflows.error = Some(error),
                        }
                    }
                });
            }
        });
    }

    fn show_tag_detail(&mut self, ui: &mut egui::Ui, samples: &Samples) {
        let Some(detail) = &self.tags.stats.detail else {
            return;
        };
        let hits = samples.matches(&detail.tag).len();
        let mut close = false;
        egui::Frame::none().fill(SOFT).rounding(8.0).inner_margin(12.).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.strong(&detail.tag);
                ui.label(format!("共现 · {hits} 张"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = icon_button(ui, "close", "收起详情", false).clicked();
                });
            });
            if detail.partners.is_empty() {
                ui.weak("没有同图出现的其他标签");
            } else {
                ui.horizontal_wrapped(|ui| {
                    for (word, count) in &detail.partners {
                        let other = samples.matches(word).len() - count;
                        let rest = samples.ids.len() - hits;
                        let label = format!("{word}   {count}/{hits} · {}", percent(*count, hits));
                        ui.label(RichText::new(label).size(13.0)).on_hover_text(format!(
                            "在不含 {} 的图片中出现 {other}/{rest} 张 · {}",
                            detail.tag, percent(other, rest)
                        ));
                        ui.add_space(10.);
                    }
                });
            }
            let c = &detail.comparison;
            if c.paired > 0 {
                ui.label(RichText::new(format!(
                    "原始 → 优化  ·  同批 {} 张      不变 {}      新增 {}      移除 {}      别名改名 {}",
                    c.paired, c.unchanged, c.added, c.removed, c.renamed,
                )).size(13.).color(MUTED)).on_hover_text("仅比较两套标签都有效的图片，按同一别名组统计");
            } else {
                ui.weak("当前范围还没有同时具备两套有效标签的图片");
            }
        });
        if close {
            self.tags.stats.detail = None;
        }
        ui.add_space(8.);
    }

    fn open_tag_images(&mut self, tag: &str, ids: &[usize]) {
        if ids.is_empty() || !self.can_leave_member_caption() {
            return;
        }
        let query = self.query.clone();
        self.open_global_gallery(Some(1));
        self.surface.tag_result = Some((tag.into(), ids.iter().copied().collect()));
        self.surface.list_position = Some((query, 0));
    }

    pub(super) fn tag_table(
        &mut self,
        ui: &mut egui::Ui,
        index: &TagIndex,
        samples: &Samples,
        summary: &TagSummary,
    ) {
        #[cfg(test)]
        {
            self.tags.rendered_rows = 0;
        }
        let total = self.tags.filtered.len();
        if total == 0 {
            if !self.tags.rules_view && samples.ids.is_empty() {
                ui.weak(if self.tags.stats.optimized {
                    "已保留图片中还没有有效的优化标签，可切换到「原始 Tag」查看来源分布。"
                } else {
                    "当前范围没有带原始标签的已保留图片。"
                });
            } else {
                ui.weak("没有符合条件的标签");
            }
            return;
        }
        if !self.tags.rules_view {
            self.show_tag_detail(ui, samples);
        }
        let old = (self.tags.page, self.prefs.page_size);
        ui.horizontal_wrapped(|ui| {
            if total <= self.prefs.page_size {
                ui.weak(format!("{total} 个标签"));
            }
            if total > 20 {
                egui::ComboBox::from_id_salt("tag_page_size")
                    .selected_text(format!("{} / 页", self.prefs.page_size))
                    .show_ui(ui, |ui| {
                        for size in [20, 50, 100] {
                            if ui
                                .selectable_value(
                                    &mut self.prefs.page_size,
                                    size,
                                    format!("{size} / 页"),
                                )
                                .changed()
                            {
                                self.tags.page = 0;
                            }
                        }
                    });
            }
            if total > self.prefs.page_size {
                tag_pagination(
                    ui,
                    total,
                    self.prefs.page_size,
                    &mut self.tags.page,
                    "tags_top",
                );
            }
        });
        let range = page_range(total, self.prefs.page_size, &mut self.tags.page);
        let reset = std::mem::take(&mut self.tags.reset_scroll);
        let mut area = egui::ScrollArea::vertical()
            .id_salt("tag-postings")
            .max_height((ui.clip_rect().bottom() - ui.cursor().top() - 62.).clamp(240., 548.))
            .auto_shrink([false, true]);
        if reset || old != (self.tags.page, self.prefs.page_size) {
            area = area.vertical_scroll_offset(0.);
        }
        let w = (ui.available_width() - 60.).max(300.);
        let widths = [w * 0.42, w * 0.16, w * 0.15, w * 0.13];
        ui.horizontal(|ui| {
            for (name, width) in ["标签", "分类", "出现张数", "占比"].into_iter().zip(widths)
            {
                cell(ui, width, RichText::new(name).size(13.).color(MUTED), false);
            }
            ui.weak(if self.tags.rules_view {
                "规则"
            } else {
                "图片"
            });
        });
        ui.separator();
        let mut selected = None;
        let mut open = None;
        let mut protect = None;
        area.show_rows(ui, 34., range.len(), |ui, visible| {
            #[cfg(test)]
            {
                self.tags.rendered_rows = visible.len();
            }
            for pos in visible {
                let row = &summary.rows[self.tags.filtered[range.start + pos]];
                let response = ui.horizontal(|ui| {
                    ui.set_min_height(34.);
                    let dictionary = self.tags.rules_view;
                    let label =
                        RichText::new(&row.tag).color(if dictionary { INK } else { ACCENT });
                    if cell(ui, widths[0], label, !dictionary)
                        .on_hover_text(if dictionary {
                            row.tag.clone()
                        } else {
                            format!("{} · 查看共现和增删", row.tag)
                        })
                        .clicked()
                    {
                        selected = Some(&row.tag);
                    }
                    cell(
                        ui,
                        widths[1],
                        RichText::new(row.kind).size(13.).color(MUTED),
                        false,
                    );
                    cell(ui, widths[2], RichText::new(row.count.to_string()), false);
                    cell(
                        ui,
                        widths[3],
                        RichText::new(percent(row.count, samples.ids.len())).color(MUTED),
                        false,
                    );
                    if dictionary {
                        if row.kind == "通用" && !self.demo && !self.is_capture() {
                            let mut checked = self.workflows.rules.protected.contains(&row.tag);
                            if ui
                                .add_enabled(
                                    !self.workflow_active() && !self.ingest_active(),
                                    egui::Checkbox::new(&mut checked, "保护"),
                                )
                                .on_hover_text("保留精确术语，不发送给 AI 改写")
                                .changed()
                            {
                                protect = Some((&row.tag, checked));
                            }
                        }
                    } else if ui
                        .link("查看")
                        .on_hover_text("查看包含此标签的已保留图片")
                        .clicked()
                    {
                        open = Some(&row.tag);
                    }
                });
                let rect = response.response.rect;
                let stroke = egui::Stroke::new(1_f32, LINE);
                ui.painter().hline(rect.x_range(), rect.bottom(), stroke);
            }
        });
        if let Some(tag) = selected {
            self.tags.stats.detail = if self
                .tags
                .stats
                .detail
                .as_ref()
                .is_some_and(|d| &d.tag == tag)
            {
                None
            } else {
                Some(Detail {
                    tag: tag.clone(),
                    partners: samples.partners(tag, 8),
                    comparison: index.compare(tag, &self.workflows.rules),
                })
            };
            ui.ctx().request_repaint();
        }
        if let Some(tag) = open {
            self.open_tag_images(tag, samples.matches(tag));
        }
        if let Some((tag, checked)) = protect {
            if checked {
                self.workflows.rules.protected.insert(tag.clone());
            } else {
                self.workflows.rules.protected.remove(tag);
            }
            self.save_relationships(ui.ctx());
        }
    }
}
