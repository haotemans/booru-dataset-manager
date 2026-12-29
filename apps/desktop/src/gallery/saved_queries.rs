use super::*;

impl BdmApp {
    pub(super) fn saved_queries(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if search(ui, &mut self.query, "搜索标签合集", 240.).changed() {
                self.page_number = 0;
            }
            if self.selected.is_empty() && !self.collection_delete_mode {
                ui.colored_label(MUTED, format!("{} 个合集", self.library.queries.len()));
            } else {
                ui.colored_label(ACCENT, format!("已选 {}", self.selected.len()));
                if !self.collection_delete_mode
                    && icon_button(ui, "close", "取消选择", false).clicked()
                {
                    self.selected.clear();
                }
                self.action_buttons(ui);
            }
        });
        self.training_panel(ui);
        let query = collection_search_key(&self.query);
        let rows = self.library.gallery_cards(Page::Downloads, &query);
        let total = rows.len();
        ui.add_space(10.);
        if total == 0 {
            if query.is_empty() {
                ui.weak("点「添加合集」保存标签组合，之后可查看统计、审核或下载匹配的图片。");
            } else {
                ui.horizontal(|ui| {
                    ui.weak("没有匹配的合集");
                    if ui.link("清空搜索").clicked() {
                        self.query.clear();
                        self.page_number = 0;
                    }
                });
            }
            return;
        }
        let size = self.prefs.page_size.max(1);
        self.page_number = self.page_number.min(total.div_ceil(size) - 1);
        card().show(ui, |ui| {
            let width = ui.available_width();
            for (n, row) in rows
                .iter()
                .skip(self.page_number * size)
                .take(size)
                .enumerate()
            {
                if n > 0 {
                    ui.separator();
                }
                self.collection_card(ui, row, width);
                if self.gallery || self.prefs.page != Page::Downloads {
                    return;
                }
            }
        });
        if total > size && !self.gallery && self.prefs.page == Page::Downloads {
            self.pagination(ui, total, "saved-queries");
        }
    }

    pub(super) fn saved_query_row(&mut self, ui: &mut egui::Ui, c: &Collection, width: f32) {
        ui.push_id(c.id, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(46.);
                ui.set_width(width);
                let mut selected = self.selected.contains(&c.id);
                let toggle = ui
                    .checkbox(&mut selected, "")
                    .on_hover_text("选择合集")
                    .changed();
                // The raw spelling keeps multi-word tags distinct from the
                // spaces separating two different terms of a saved query.
                let size = vec2((width - 392.).max(192.), 44.);
                let title = ui
                    .allocate_ui_with_layout(
                        size,
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.set_min_size(size);
                            ui.add(
                                egui::Label::new(RichText::new(&c.tag).color(ACCENT))
                                    .selectable(false)
                                    .truncate(),
                            );
                        },
                    )
                    .response
                    .interact(Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(&c.tag);
                if toggle || (self.collection_delete_mode && title.clicked()) {
                    if !self.selected.remove(&c.id) {
                        self.selected.insert(c.id);
                    }
                } else if title.clicked() {
                    self.enter_collection_gallery(c.id);
                    return;
                }
                let index = &self.ingest.dashboard.index;
                let stock = index.stock(Page::Downloads, c.id);
                let count = match (index.ready, stock.total) {
                    (false, _) => "正在统计…".into(),
                    (true, 0) => "本地 0 张".into(),
                    (true, n) => format!("本地 {n} 张 · 已保留 {}", stock.kept()),
                };
                ui.colored_label(MUTED, count);
                if self.collection_delete_mode {
                    return;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let minimum = self.prefs.minimum_short_side;
                    let enabled = !self.demo && !self.is_capture() && !self.image_editor.active();
                    let label = self.download_label_for(Some(c.id));
                    if ui
                        .add_enabled(enabled, egui::Button::new(label))
                        .on_disabled_hover_text("预览或编辑期间不启动下载")
                        .on_hover_text(format!("仅下载这个合集 · 短边 ≥ {minimum} px"))
                        .clicked()
                    {
                        let saved = std::mem::replace(&mut self.selected, BTreeSet::from([c.id]));
                        self.start_download(ui.ctx(), false, minimum);
                        self.selected = saved;
                    }
                    if ui.link("查看图片").clicked() {
                        self.enter_collection_gallery(c.id);
                    }
                    if ui
                        .link("统计")
                        .on_hover_text("按这个合集查看标签分布")
                        .clicked()
                    {
                        self.show_query_statistics(c.id);
                    }
                });
            });
        });
    }
}
