use super::*;
use crate::gallery::browse::{SORTS, SOURCES};

fn compact(ui: &mut Ui) {
    ui.spacing_mut().button_padding = vec2(9., 5.);
    ui.spacing_mut().item_spacing.x = 6.;
    ui.spacing_mut().interact_size.y = 30.;
}

impl BdmApp {
    pub(crate) fn clear_gallery_filters(&mut self) {
        self.surface.style_members = None;
        self.query.clear();
        self.review_filter = 0;
        self.source_filter = 0;
        self.minimum_only = false;
        self.surface.extra = Default::default();
        self.page_number = 0;
        self.browse.restore_scroll = Some(0.);
        self.selected_media.clear();
        self.surface.reset_scope();
    }
    fn leave_picture_list(&mut self) {
        if !self.can_leave_member_caption() {
            return;
        }
        if self.surface.tag_result.is_some() {
            let (query, _) = self.surface.list_position.take().unwrap_or_default();
            self.navigate(Page::Tags);
            self.query = query;
        } else if self.surface.back_home {
            self.navigate(Page::Dashboard);
        } else {
            self.park_browse();
            self.gallery = false;
            self.context = None;
            self.selected_media.clear();
            self.dataset_panel = None;
            (self.query, self.page_number) = self.surface.list_position.take().unwrap_or_default();
        }
    }
    pub(super) fn gallery_header(
        &mut self,
        ui: &mut Ui,
        counts: Counts,
        total: usize,
        ready: bool,
    ) -> bool {
        let tag = self
            .context
            .and_then(|id| self.library.collection(self.prefs.page, id))
            .map(|c| c.tag.clone())
            .or_else(|| self.surface.tag_result.as_ref().map(|(tag, _)| tag.clone()))
            .unwrap_or_else(|| "图库".into());
        let has_artist = self.prefs.page == Page::Artist
            && self.context.is_some_and(|id| !self.library.is_query(id));
        let has_character = self.prefs.page == Page::Character && self.context.is_some();
        let mut exit = false;
        let inventory = self.surface.results.as_ref().map_or(0, |r| r.inventory);
        let selected = self.selected_media.len();
        let width = ui.available_width();
        let narrow = width < 660.;
        let show_count = width > 740.;
        let active = if selected > 0 { selected } else { total };
        let action = |ui: &mut Ui, app: &mut Self, label: &str, name: &str| {
            if ui
                .add_enabled(ready && active > 0, egui::Button::new(label))
                .on_hover_text(format!("{label} · {active} 张"))
                .clicked()
            {
                app.open_action(name);
                ui.close_menu()
            }
        };
        ui.horizontal(|ui| {
            compact(ui);
            if tool_icon(ui, "back", "返回", false).clicked() {
                exit = true;
            }
            let reserve = if narrow { 240. } else { 395. };
            let left = (ui.available_width() - reserve).max(74.);
            let title = if !ready {
                tag.clone()
            } else if show_count && self.sfw && counts.total < inventory {
                format!("{tag}  ·  {} / {inventory} 张", counts.total)
            } else {
                format!("{tag}  ·  {inventory} 张")
            };
            ui.allocate_ui_with_layout(
                vec2(left, 34.),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(title).size(18.).strong().color(INK))
                            .truncate(),
                    )
                },
            )
            .inner
            .on_hover_text(format!(
                "{tag}  ·  可见 {} 张，本地共 {inventory} 张",
                counts.total
            ));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.menu_button("更多 ▼", |ui| {
                    ui.set_min_width(142.);
                    if self.surface.previous.is_some() && ui.button("撤销批量判定 · Z").clicked()
                    {
                        self.undo_selected(ui.ctx());
                        ui.close_menu();
                    }
                    if narrow {
                        action(ui, self, "AI 标注", "优化");
                        action(ui, self, "去重", "去重");
                    }
                    if has_artist || has_character {
                        let label = format!("{}详情 · 核心标签", self.prefs.page.title());
                        if ui
                            .selectable_label(self.surface.stock_detail, label)
                            .clicked()
                        {
                            self.surface.stock_detail = !self.surface.stock_detail;
                            ui.close_menu();
                        }
                    }
                    if has_artist {
                        self.style_button(ui);
                    }
                    self.training_sets(ui);
                    action(ui, self, "导出图片", "导出");
                    if ui.button("质量中心").clicked() && self.can_leave_member_caption() {
                        self.open_quality(ui.ctx());
                        ui.close_menu();
                    }
                    if ui.button("任务管理").clicked() {
                        self.navigate(Page::Dashboard);
                        self.surface.show_tasks = true;
                        ui.close_menu();
                    }
                    if !self.pending_deletion.is_empty() && ui.button("回看待删除").clicked() {
                        self.review_filter = 8;
                        ui.close_menu();
                    }
                    if ready
                        && self.review_filter == 8
                        && total > 0
                        && ui.button(format!("核对待删除清单 · {total} 张")).clicked()
                    {
                        self.review_visible_rejections();
                        ui.close_menu();
                    }
                    if ui.button("旧回收站").clicked() {
                        self.open_recycle(ui.ctx());
                        ui.close_menu();
                    }
                    self.jump_id(ui);
                });
                if !narrow {
                    action(ui, self, "去重", "去重");
                    action(ui, self, "AI 标注", "优化");
                }
                self.gallery_download(ui);
                if ready {
                    self.queue_button(ui)
                } else {
                    ui.add_enabled(false, egui::Button::new("开始审核"));
                }
            });
        });
        if exit {
            self.leave_picture_list();
            return false;
        }
        ui.add_space(5.);
        self.gallery && self.quality.is_none()
    }

    fn gallery_download(&mut self, ui: &mut Ui) {
        let label = self.download_label();
        ui.menu_button(format!("{label} ▼"), |ui| {
            if self.context.is_none() {
                if ui.button("去画师页选择下载对象").clicked() {
                    self.navigate(Page::Artist);
                    ui.close_menu();
                }
                if ui.button("新建标签下载").clicked() {
                    self.navigate(Page::Downloads);
                    self.begin_add_collection();
                    ui.close_menu();
                }
                return;
            }
            if self.demo || self.is_capture() {
                ui.weak("示例图库不联网");
                return;
            }
            if let Some(place) = self.queue_position() {
                ui.weak(format!("排队中 · 第 {place} 位"));
            }
            let minimum = self.prefs.minimum_short_side;
            for (min, label) in [
                (minimum, format!("下载 · 短边 ≥ {minimum} px")),
                (1, "不限尺寸 · 保留原图".into()),
            ] {
                if ui.button(label).clicked() {
                    self.start_download(ui.ctx(), false, min);
                    ui.close_menu();
                }
            }
            if ui.button("查看下载队列").clicked() {
                self.navigate(Page::Dashboard);
                self.surface.show_tasks = true;
                ui.close_menu();
            }
        });
    }

    pub(super) fn gallery_toolbar(
        &mut self,
        ui: &mut Ui,
        counts: Counts,
        total: usize,
        zoom: &mut ThumbnailZoom,
    ) {
        let n = self.selected_media.len();
        let paged = self.prefs.gallery_paged;
        let width = ui.available_width();
        let filters = self.surface.extra.count()
            + usize::from(self.source_filter != 0)
            + usize::from(self.minimum_only);
        let searching = self.surface.search_open || !self.query.is_empty();
        ui.horizontal(|ui| {
            compact(ui);
            ui.set_min_height(34.);
            if self.surface.previous.is_some()
                && !ui.ctx().wants_keyboard_input()
                && self.dialog.is_none()
                && ui.input(|i| i.key_pressed(egui::Key::Z))
            {
                self.undo_selected(ui.ctx());
            }
            if n > 0 {
                self.batch_toolbar(ui, n, total);
                return;
            }
            let compact_search = searching && width < 930.;
            if !compact_search {
                for (status, label, index) in [
                    (0, "全部", 0),
                    (2, "待审核", 2),
                    (1, "已保留", 1),
                    (8, "待删除", 3),
                ] {
                    let text = if status == 0 {
                        if filters > 0 || !self.query.is_empty() {
                            format!("全部 {total}")
                        } else {
                            label.to_string()
                        }
                    } else if width < 655. {
                        label.to_string()
                    } else {
                        format!("{label} {}", counts.review[index])
                    };
                    let selected = self.review_filter == status;
                    let response = ui.add(
                        egui::Button::new(RichText::new(text).color(if selected {
                            ACCENT
                        } else {
                            MUTED
                        }))
                        .fill(if selected {
                            Color32::from_rgb(232, 242, 254)
                        } else {
                            PANEL
                        })
                        .stroke(Stroke::NONE)
                        .rounding(7.),
                    );
                    if response.clicked() {
                        self.review_filter = status;
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.menu_button("布局 ▼", |ui| {
                    ui.set_min_width(166.);
                    ui.weak("浏览方式");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.prefs.gallery_paged, false, "虚拟滚动");
                        ui.selectable_value(&mut self.prefs.gallery_paged, true, "分页");
                    });
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.selectable_value(
                            &mut self.prefs.layout,
                            GalleryLayout::Masonry,
                            "瀑布流",
                        );
                        ui.selectable_value(&mut self.prefs.layout, GalleryLayout::Grid, "网格");
                    });
                    ui.horizontal(|ui| {
                        ui.label("缩略图大小");
                        zoom.controls(ui);
                    });
                    ui.separator();
                    ui.weak("排序");
                    for (i, label) in SORTS.iter().enumerate() {
                        ui.selectable_value(&mut self.sort, i, *label);
                    }
                });
                ui.menu_button(
                    if filters > 0 {
                        format!("筛选 · {filters} ▼")
                    } else {
                        "筛选 ▼".to_owned()
                    },
                    |ui| self.extra_filters(ui),
                );
                ui.menu_button("选择 ▼", |ui| self.select_menu(ui, total));
                if searching {
                    if tool_icon(ui, "close", "清除搜索", false).clicked() {
                        self.query.clear();
                        self.surface.search_open = false;
                    }
                    let w = ui.available_width().clamp(72., 240.);
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.query)
                            .hint_text("在当前范围搜索标签")
                            .desired_width(w),
                    );
                    if self.surface.search_open && !self.surface.search_focused {
                        response.request_focus();
                        self.surface.search_focused = true;
                    }
                } else {
                    self.surface.search_focused = false;
                    if tool_icon(ui, "search", "搜索当前图库", false).clicked() {
                        self.surface.search_open = true;
                    }
                    if filters > 0
                        && ui.available_width() > 98.
                        && ui
                            .link(format!("匹配 {total} 张"))
                            .on_hover_text("清除附加筛选")
                            .clicked()
                    {
                        self.surface.extra = Extra::default();
                        self.source_filter = 0;
                        self.minimum_only = false;
                    }
                }
            });
        });
        if paged != self.prefs.gallery_paged {
            self.surface.desired = self.surface.visible.first().copied();
            self.surface.layout = Default::default();
        }
        ui.add_space(7.);
    }

    fn extra_filters(&mut self, ui: &mut Ui) {
        ui.set_min_width(260.);
        ui.horizontal(|ui| {
            ui.strong("筛选条件");
            if ui.link("重置").clicked() {
                self.clear_gallery_filters();
            }
            self.filter_menu(ui);
        });
        ui.separator();
        egui::ScrollArea::vertical()
            .id_salt("filter-choices")
            .max_height((ui.ctx().screen_rect().height() - 240.).max(190.))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (i, s) in SOURCES.iter().enumerate() {
                        ui.selectable_value(
                            &mut self.source_filter,
                            i,
                            if i == 0 { "所有来源" } else { *s },
                        );
                    }
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.minimum_only, "≥ 1600 × 1600");
                    ui.label("短边 ≥");
                    ui.add(
                        egui::DragValue::new(&mut self.surface.extra.minimum)
                            .range(0..=16384)
                            .speed(16.)
                            .suffix(" px"),
                    );
                });
                let extra = &mut self.surface.extra;
                choice_row(
                    ui,
                    "构图",
                    &mut extra.shape,
                    &["全部", "横图", "竖图", "方图"],
                );
                ui.separator();
                choice_row(
                    ui,
                    "优化标签",
                    &mut extra.tags,
                    &["全部", "完成", "待复核", "未标注"],
                );
                choice_row(
                    ui,
                    "自然语言",
                    &mut extra.caption,
                    &["全部", "完成", "待复核", "未标注"],
                );
                choice_row(
                    ui,
                    "美学评分",
                    &mut extra.aesthetic,
                    &["全部", "已评分", "未评分"],
                );
                ui.horizontal(|ui| {
                    let mut enabled = extra.score_max.is_some();
                    if ui.checkbox(&mut enabled, "评分范围").changed() {
                        extra.score_min = 0;
                        extra.score_max = enabled.then_some(10);
                        if enabled {
                            extra.aesthetic = 1;
                        }
                    }
                    if let Some(max) = &mut extra.score_max {
                        ui.add(egui::DragValue::new(&mut extra.score_min).range(0..=*max));
                        ui.label("到");
                        ui.add(egui::DragValue::new(max).range(extra.score_min..=10));
                    }
                });
                ui.checkbox(&mut extra.today, "今日已审");
                choice_row(
                    ui,
                    "Full 导出",
                    &mut extra.history,
                    &["全部", "已用", "未用"],
                );
                ui.horizontal(|ui| {
                    ui.label("来源年份");
                    ui.selectable_value(&mut extra.year, 0, "全部");
                    ui.selectable_value(&mut extra.year, 1, "日期未知");
                    let mut year = if extra.year > 1 { extra.year } else { 2026 };
                    if ui
                        .add(egui::DragValue::new(&mut year).range(1800..=2200))
                        .changed()
                        || ui.selectable_label(extra.year > 1, "指定").clicked()
                    {
                        extra.year = year;
                    }
                });
            });
    }

    fn select_menu(&mut self, ui: &mut Ui, total: usize) {
        let n = self.surface.visible.len();
        if ui.button(format!("选当前可见 · {n}")).clicked() {
            self.selected_media
                .extend(self.surface.visible.iter().copied());
            ui.close_menu();
        }
        if self.prefs.gallery_paged
            && ui
                .button(format!("选本页 · {}", self.surface.page.len()))
                .clicked()
        {
            self.selected_media
                .extend(self.surface.page.iter().copied());
            ui.close_menu();
        }
        if ui.button(format!("全选筛选结果 · {total}")).clicked() {
            self.select_gallery_results();
            ui.close_menu();
        }
    }
    fn batch_toolbar(&mut self, ui: &mut Ui, n: usize, total: usize) {
        ui.colored_label(ACCENT, format!("已选 {n}"));
        ui.menu_button("范围 ▼", |ui| self.select_menu(ui, total));
        if ui.button("保留").clicked() {
            self.mark_selected(ui.ctx(), KEPT);
        }
        if ui.button("恢复待审核").clicked() {
            self.mark_selected(ui.ctx(), PENDING);
        }
        if ui
            .button(RichText::new("标记待删除").color(DANGER))
            .clicked()
        {
            self.mark_selected(ui.ctx(), REJECTED);
        }
        ui.menu_button("更多 ▼", |ui| {
            if ui.button("加入训练集").clicked() {
                self.open_training_panel();
                ui.close_menu();
            }
            if ui.button(format!("导出 {n} 张")).clicked() {
                self.open_action("导出");
                ui.close_menu();
            }
            self.gallery_caption_handoff_button(ui);
            if self
                .selected_media
                .iter()
                .all(|id| self.pending_deletion.contains(id))
                && ui.button("核对待删除清单").clicked()
            {
                self.review_gallery_selection();
                ui.close_menu();
            }
        });
        if tool_icon(ui, "close", "取消选择 · Esc", false).clicked() {
            self.selected_media.clear();
            self.surface.anchor = None;
        }
    }
}
fn choice_row(ui: &mut Ui, label: &str, value: &mut u8, options: &[&str]) {
    ui.horizontal(|ui| {
        ui.label(label);
        for (i, label) in options.iter().enumerate() {
            ui.selectable_value(value, i as u8, *label);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_results_stay_exact_after_filter_reset_and_back_restores_search() {
        let ctx = egui::Context::default();
        let mut app = BdmApp::from_preferences(Default::default(), true, None);
        app.navigate(Page::Tags);
        app.open_global_gallery(Some(1));
        app.surface.list_position = Some(("sk".into(), 0));
        let hits = BTreeSet::from([1, 3, 7]);
        app.surface.tag_result = Some(("sky".into(), hits.clone()));
        app.poll_inventory(&ctx);
        for _ in 0..2 {
            assert!(app.prepare_wall(&ctx).unwrap());
            let ids = app.installed_gallery_ids().unwrap();
            assert_eq!(ids.iter().copied().collect::<BTreeSet<_>>(), hits);
            app.clear_gallery_filters();
        }
        app.leave_picture_list();
        assert_eq!(app.prefs.page, Page::Tags);
        assert_eq!(app.query, "sk");
        assert!(app.surface.tag_result.is_none());
    }

    #[test]
    fn leaving_a_gallery_restores_the_correct_stock_list() {
        for page in [Page::Artist, Page::Character] {
            let mut app = BdmApp::from_preferences(Default::default(), true, None);
            app.navigate(page);
            app.surface.stock_view = StockView::All;
            app.surface.stock_sort = 2;
            app.surface.threshold = 20;
            app.query = "sample".into();
            app.page_number = 3;
            app.enter_collection_gallery(0);
            assert!(app.query.is_empty());
            app.surface.stock_detail = true;
            app.query = "mountain".into();
            app.leave_picture_list();
            assert_eq!(app.prefs.page, page);
            assert_eq!(app.query, "sample");
            assert_eq!(app.page_number, 3);
            assert_eq!(app.surface.stock_view, StockView::All);
            assert_eq!(app.surface.stock_sort, 2);
            assert_eq!(app.surface.threshold, 20);
            assert!(!app.surface.stock_detail);
            assert!(!app.gallery);
        }
    }
}
