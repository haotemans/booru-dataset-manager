use crate::{app::BdmApp, model::*, theme::*, widgets::*};
use eframe::egui::{self, vec2, RichText, Sense, Stroke};
use std::collections::BTreeSet;

pub(crate) mod browse;
pub(crate) mod datasets;
pub(crate) mod paged;
pub(crate) mod selection;
mod thumbnail_zoom;

// A repaint needs geometry, an ID and a review mark, not owned tag strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GalleryCard {
    pub(crate) id: usize,
    width: usize,
    height: usize,
    keep: bool,
}
impl From<&Media> for GalleryCard {
    fn from(media: &Media) -> Self {
        Self {
            id: media.id,
            width: media.width,
            height: media.height,
            keep: media.keep,
        }
    }
}

fn collection_search_key(value: &str) -> String {
    value
        .split(|ch: char| ch == '_' || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl Library {
    pub(crate) fn gallery_scope(&self, page: Page, ids: &BTreeSet<usize>) -> BTreeSet<usize> {
        let mut scope = ids.clone();
        if page == Page::Artist {
            let tags: BTreeSet<_> = self
                .artists
                .iter()
                .filter(|c| ids.contains(&c.id) && c.provider.key() != "pixiv")
                .map(|c| c.tag.as_str())
                .collect();
            for c in &self.artists {
                if c.provider.key() != "pixiv" && tags.contains(c.tag.as_str()) {
                    scope.insert(c.id);
                }
            }
        }
        scope
    }

    fn gallery_cards(&self, page: Page, query: &str) -> Vec<Collection> {
        let mut cards: Vec<_> = self
            .collections(page)
            .iter()
            .rev()
            .filter(|c| query.is_empty() || collection_search_key(&c.tag).contains(query))
            .cloned()
            .collect();
        if page == Page::Artist {
            // Prefer an explicitly added source over a locally discovered tag.
            let mut seen = BTreeSet::new();
            cards.sort_by_key(|c| c.api_count.is_none());
            cards.retain(|c| {
                self.is_query(c.id) || c.provider.key() == "pixiv" || seen.insert(c.tag.clone())
            });
            cards.sort_by_key(|c| std::cmp::Reverse(c.id));
        }
        cards
    }
}

impl BdmApp {
    pub(crate) fn artist_scope(&self, id: usize) -> BTreeSet<usize> {
        self.library
            .gallery_scope(self.prefs.page, &BTreeSet::from([id]))
    }

    pub fn scope_media(&self) -> Vec<&Media> {
        if let Some(id) = self.context {
            self.associated_media(self.prefs.page, &self.artist_scope(id))
        } else {
            self.library.media.iter().collect()
        }
    }

    pub fn collections_page(&mut self, ui: &mut egui::Ui) {
        if self.prefs.page == Page::Character {
            self.character_relationships(ui);
        }
        if let Some(error) = self.catalog.error {
            ui.colored_label(DANGER, error.to_string());
            if ui.button("重新打开本地收藏").clicked() {
                if let Some(path) = self.catalog.path.clone() {
                    self.open_catalog(&path);
                }
            }
            ui.add_space(12.0);
        }
        if self.collection_delete_mode
            && self.dialog.is_none()
            && ui.input(|i| i.key_pressed(egui::Key::Escape))
        {
            self.cancel_collection_selection();
        }
        ui.horizontal_wrapped(|ui| {
            let hint = match self.prefs.page {
                Page::Artist => "搜索画师 / 合集",
                Page::Character => "搜索角色",
                _ => "搜索标签合集",
            };
            if search(ui, &mut self.query, hint, 240.0).changed() {
                self.page_number = 0;
            }
            self.character_parent_lookup(ui);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.action_buttons(ui);
            });
        });
        ui.add_space(12.0);
        self.training_sets(ui);
        let query = collection_search_key(&self.query);
        let collections = self.library.gallery_cards(self.prefs.page, &query);
        let total = collections.len();
        let pages = total.div_ceil(self.prefs.page_size).max(1);
        self.page_number = self.page_number.min(pages - 1);
        ui.horizontal(|ui| {
            ui.colored_label(MUTED, format!("{total} 个收藏"));
            if !self.selected.is_empty() {
                ui.colored_label(ACCENT, format!("已选 {}", self.selected.len()));
                if !self.collection_delete_mode
                    && icon_button(ui, "close", "取消选择", false).clicked()
                {
                    self.selected.clear();
                }
            }
        });
        ui.add_space(12.0);
        if total == 0 {
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                empty(
                    ui,
                    if self.query.is_empty() {
                        "还没有收藏"
                    } else {
                        "没有匹配的 Tag"
                    },
                    "",
                    self.prefs.page.icon(),
                );
                ui.vertical_centered(|ui| {
                    if icon_button(
                        ui,
                        if self.query.is_empty() {
                            "plus"
                        } else {
                            "reset"
                        },
                        if self.query.is_empty() {
                            "添加"
                        } else {
                            "清空搜索"
                        },
                        true,
                    )
                    .clicked()
                    {
                        if self.query.is_empty() {
                            self.begin_add_collection();
                        } else {
                            self.query.clear();
                        }
                    }
                    ui.add_space(28.0);
                });
            });
        } else {
            let gap = 16.0;
            let cols = ((ui.available_width() + gap) / 205.0).floor().max(1.0) as usize;
            let width = (ui.available_width() - gap * (cols - 1) as f32) / cols as f32;
            let visible: Vec<_> = collections
                .into_iter()
                .skip(self.page_number * self.prefs.page_size)
                .take(self.prefs.page_size)
                .collect();
            if let Err(error) =
                self.collection_window(&visible.iter().map(|c| c.id).collect::<Vec<_>>())
            {
                ui.colored_label(DANGER, error);
                return;
            }
            for row in visible.chunks(cols) {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for c in row {
                        self.collection_card(ui, c, width);
                    }
                });
                ui.add_space(4.0);
            }
        }
        ui.add_space(18.0);
        self.pagination(ui, total, "collections");
    }

    fn collection_card(&mut self, ui: &mut egui::Ui, c: &Collection, width: f32) {
        let is_query = self.library.is_query(c.id);
        ui.allocate_ui_with_layout(
            vec2(width, 0.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.push_id(c.id, |ui| {
                    egui::Frame::none()
                        .fill(PANEL)
                        .rounding(10.0)
                        .stroke(Stroke::new(
                            if self.selected.contains(&c.id) {
                                2.0_f32
                            } else {
                                1.0_f32
                            },
                            if self.selected.contains(&c.id) {
                                ACCENT
                            } else {
                                egui::Color32::TRANSPARENT
                            },
                        ))
                        .inner_margin(0.0)
                        .show(ui, |ui| {
                            ui.set_width(width);
                            let (rect, response) = ui.allocate_exact_size(
                                vec2(width, width * 1.08),
                                Sense::click(),
                            );
                            let scope = self.artist_scope(c.id);
                            let (image_count, latest) = if self.demo || self.is_capture()
                                || (self.ingest.pages.is_none() && scope.len() > 1)
                            {
                                let images = self.associated_media(self.prefs.page, &scope);
                                (images.len(), images.iter().map(|m| m.id).max())
                            } else {
                                self.ingest.collection_summaries.get(&c.id).copied().unwrap_or_default()
                            };
                            if let Some(id) = latest {
                                self.paint_media(ui, rect, id);
                            } else {
                                ui.painter().rect_filled(rect, 7.0, BG);
                                icon(
                                    ui,
                                    egui::Rect::from_center_size(rect.center(), vec2(30.0, 30.0)),
                                    "image",
                                    MUTED,
                                );
                            }
                            if response.hovered() || response.has_focus() {
                                ui.painter().rect_stroke(
                                    rect,
                                    7.0,
                                    Stroke::new(
                                        1.5_f32,
                                        if response.has_focus() {
                                            ACCENT
                                        } else {
                                            HOVER_LINE
                                        },
                                    ),
                                );
                            }
                            if response.clicked() {
                                if self.collection_delete_mode {
                                    if !self.selected.remove(&c.id) {
                                        self.selected.insert(c.id);
                                    }
                                } else {
                                    self.enter_collection_gallery(c.id);
                                }
                            }
                            response.on_hover_text(&c.tag);
                            let check_rect = egui::Rect::from_min_size(
                                rect.left_top() + vec2(7.0, 7.0),
                                vec2(28.0, 28.0),
                            );
                            let mut checked = self.selected.contains(&c.id);
                            let mut check_ui =
                                ui.new_child(egui::UiBuilder::new().max_rect(check_rect));
                            if check_ui.checkbox(&mut checked, "").changed() {
                                if checked {
                                    self.selected.insert(c.id);
                                } else {
                                    self.selected.remove(&c.id);
                                }
                            }
                            ui.add_space(8.0);
                            let title_text = c.tag.replace('_', " ");
                            let title = egui::Label::new(title_text);
                            ui.add(if is_query { title.wrap() } else { title.truncate() }).on_hover_text(&c.tag);
                            ui.horizontal(|ui| {
                                ui.colored_label(MUTED, image_count.to_string());
                                let (icon_rect, response) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                                icon(ui, icon_rect, "image", MUTED);
                                response.on_hover_text("本地图片");
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(c.api_count.map_or_else(|| if is_query { "标签合集".into() } else { "本地发现".into() }, |count| format!("API {count}")))
                                                .color(MUTED),
                                        )
                                        .on_hover_text(
                                            if is_query {
                                                "保存的标签组合；本地数量包含全部标签都匹配的图片。远程总数未查询。"
                                            } else if c.api_count.is_none() {
                                                "来自已下载图片的画师标签；远程总数尚未查询。可直接进入图库或下载。"
                                            } else if self.demo {
                                                "示例 API 总数，未发起远程请求"
                                            } else {
                                                "单个来源的 API 帖子总数，含尺寸不符或源文件不可用的帖子。下载菜单可选择不限尺寸。"
                                            },
                                        );
                                    },
                                );
                            });
                        });
                });
            },
        );
    }

    fn action_buttons(&mut self, ui: &mut egui::Ui) {
        self.download_controls(ui);
        if !self.gallery {
            if self.collection_delete_mode {
                if icon_button(ui, "close", "取消删除选择", false).clicked() {
                    self.cancel_collection_selection();
                }
                if ui
                    .add_enabled(
                        !self.selected.is_empty(),
                        egui::Button::new(
                            RichText::new(format!("删除 {}", self.selected.len()))
                                .color(egui::Color32::WHITE),
                        )
                        .fill(DANGER)
                        .min_size(vec2(76.0, 40.0)),
                    )
                    .on_hover_text("删除所选记录及关联图片")
                    .clicked()
                {
                    let ids = self.library.gallery_scope(self.prefs.page, &self.selected);
                    self.open_collection_deletion(self.prefs.page, &ids);
                }
                return;
            }
            if icon_button(ui, "trash", "选择要删除的记录", false).clicked() {
                self.selected.clear();
                self.collection_delete_mode = true;
            }
        }
        for (kind, label) in [("export", "导出"), ("wand", "优化"), ("layers", "去重")] {
            if icon_button(ui, kind, label, false).clicked() {
                self.open_action(label);
            }
        }
    }

    fn cancel_collection_selection(&mut self) {
        self.collection_delete_mode = false;
        self.selected.clear();
    }

    pub fn pagination(&mut self, ui: &mut egui::Ui, total: usize, id: &str) {
        let pages = total.div_ceil(self.prefs.page_size).max(1);
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt(id)
                .width(60.0)
                .selected_text(self.prefs.page_size.to_string())
                .show_ui(ui, |ui| {
                    for size in [20, 50, 100] {
                        if ui
                            .selectable_value(&mut self.prefs.page_size, size, size.to_string())
                            .changed()
                        {
                            self.page_number = 0;
                        }
                    }
                });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled_ui(self.page_number + 1 < pages, |ui| {
                        icon_button(ui, "forward", "下一页", false)
                    })
                    .inner
                    .clicked()
                {
                    self.page_number += 1;
                }
                let mut page = self.page_number + 1;
                ui.add(
                    egui::DragValue::new(&mut page)
                        .range(1..=pages)
                        .suffix(format!(" / {pages}")),
                );
                self.page_number = page - 1;
                if ui
                    .add_enabled_ui(self.page_number > 0, |ui| {
                        icon_button(ui, "back", "上一页", false)
                    })
                    .inner
                    .clicked()
                {
                    self.page_number -= 1;
                }
            });
        });
    }

    pub fn filtered_media(&self) -> Vec<&Media> {
        self.filtered_media_with_scope().1
    }

    // Keep the expensive variable-length tag strings in the library. Reuse
    // one vector of references for filtering, ordering and the total count.
    fn filtered_media_with_scope(&self) -> (usize, Vec<&Media>) {
        let tokens: Vec<_> = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let mut media = self.scope_media();
        let scope_count = media.len();
        media.retain(|m| {
            tokens
                .iter()
                .all(|q| m.tags.iter().any(|tag| tag.contains(q)))
                && match self.review_filter {
                    1 => m.keep,
                    2 => !m.keep,
                    3 => !m.optimized,
                    4 => !m.caption,
                    5 => m.optimized,
                    6 => m.caption,
                    7 => m.optimized && m.caption,
                    _ => true,
                }
                && (self.source_filter == 0
                    || if self.demo {
                        (m.id % 2 + 1) == self.source_filter
                    } else {
                        let provider = if self.source_filter == 1 {
                            bdm_domain::sources::SourceProvider::Danbooru
                        } else {
                            bdm_domain::sources::SourceProvider::Gelbooru
                        };
                        self.ingest
                            .source_providers
                            .get(&m.id)
                            .is_some_and(|sources| sources.contains(&provider))
                    })
                && (!self.minimum_only || (m.width >= 1600 && m.height >= 1600))
        });
        media.sort_by(|a, b| match self.sort {
            1 => a.id.cmp(&b.id),
            2 => (b.width * b.height)
                .cmp(&(a.width * a.height))
                .then(b.id.cmp(&a.id)),
            3 => b.rating.cmp(&a.rating).then(b.id.cmp(&a.id)),
            _ => b.id.cmp(&a.id),
        });
        (scope_count, media)
    }

    // The page owns only the displayed cards so that callbacks may mutate the
    // library. Selection still refers to the entire filtered scope, not the page.
    fn gallery_window(&self) -> (usize, usize, usize, Vec<GalleryCard>) {
        // The catalog projection keeps media in ascending row-ID order. A
        // normal unfiltered page needs only its visible slice, not a million
        // references allocated, filtered and sorted on each repaint.
        if self.context.is_none()
            && self.query.trim().is_empty()
            && self.review_filter == 0
            && self.source_filter == 0
            && !self.minimum_only
            && self.sort <= 1
        {
            let total = self.library.media.len();
            let size = self.prefs.page_size.max(1);
            let page = self.page_number.min(total.div_ceil(size).saturating_sub(1));
            let offset = page * size;
            let page_len = size.min(total - offset);
            let visible = if self.sort == 1 {
                self.library.media[offset..offset + page_len]
                    .iter()
                    .map(GalleryCard::from)
                    .collect()
            } else {
                let end = total - offset;
                self.library.media[end - page_len..end]
                    .iter()
                    .rev()
                    .map(GalleryCard::from)
                    .collect()
            };
            return (total, total, page, visible);
        }
        let (scope_count, media) = self.filtered_media_with_scope();
        let total = media.len();
        let pages = total.div_ceil(self.prefs.page_size).max(1);
        let page = self.page_number.min(pages - 1);
        let visible = media
            .into_iter()
            .skip(page * self.prefs.page_size)
            .take(self.prefs.page_size)
            .map(GalleryCard::from)
            .collect();
        (scope_count, total, page, visible)
    }

    pub fn gallery_page(&mut self, ui: &mut egui::Ui) {
        let mut zoom = thumbnail_zoom::ThumbnailZoom::load(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            if icon_button(ui, "back", "返回列表", false).clicked()
                && self.can_leave_member_caption()
            {
                self.park_browse();
                self.gallery = false;
                self.context = None;
                self.query.clear();
                self.selected_media.clear();
                self.page_number = 0;
            }
            let tag = self
                .context
                .and_then(|id| self.library.collection(self.prefs.page, id))
                .map(|c| c.tag.clone())
                .unwrap_or_else(|| "全部图片".into());
            ui.colored_label(MUTED, tag);
            self.style_button(ui);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.action_buttons(ui);
            });
        });
        self.style_panel(ui);
        ui.add_space(10.0);
        egui::Frame::none().show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if search(ui, &mut self.query, "Tag", 260.0).changed() {
                    if let Some(p) = &mut self.ingest.pages {
                        p.debounce();
                    }
                    self.page_number = 0;
                }
                egui::ComboBox::from_id_salt("review_filter")
                    .width(110.0)
                    .selected_text(browse::STATES[self.review_filter])
                    .show_ui(ui, |ui| {
                        for (i, text) in browse::STATES.iter().enumerate() {
                            if ui
                                .selectable_value(&mut self.review_filter, i, *text)
                                .changed()
                            {
                                self.page_number = 0;
                            }
                        }
                    });
                egui::ComboBox::from_id_salt("source_filter")
                    .width(90.0)
                    .selected_text(browse::SOURCES[self.source_filter])
                    .show_ui(ui, |ui| {
                        for (i, s) in browse::SOURCES.iter().enumerate() {
                            if ui
                                .selectable_value(&mut self.source_filter, i, *s)
                                .changed()
                            {
                                self.page_number = 0;
                            }
                        }
                    });
                if ui
                    .checkbox(&mut self.minimum_only, "≥ 1600 × 1600")
                    .changed()
                {
                    self.page_number = 0;
                }
                self.filter_menu(ui);
                if icon_button(ui, "reset", "重置筛选", false).clicked() {
                    self.query.clear();
                    self.review_filter = 0;
                    self.source_filter = 0;
                    self.minimum_only = false;
                    self.page_number = 0;
                }
            });
        });
        ui.add_space(12.0);
        self.training_sets(ui);
        let (scope_count, total, page, visible) = if self.ingest.pages.is_some() {
            match self.database_window(ui.ctx()) {
                Ok(Some(w)) => w,
                Ok(None) => {
                    ui.colored_label(MUTED, "正在筛选…");
                    return;
                }
                Err(e) => {
                    ui.colored_label(DANGER, e);
                    return;
                }
            }
        } else {
            self.gallery_window()
        };
        self.page_number = page;
        self.bind_range_page(&visible);
        self.browse.ready = true;
        let mut select_visible = self.dialog.is_none()
            && !ui.ctx().wants_keyboard_input()
            && ui
                .input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(egui::Key::A));
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("{total} / {scope_count}")).color(MUTED));
            self.queue_button(ui);
            if icon_button(ui, "check", "选择筛选结果", false).clicked() {
                self.select_gallery_results();
            }
            {
                if ui.button("选本页").clicked() {
                    self.selected_media.extend(visible.iter().map(|m| m.id));
                }
                select_visible |= ui
                    .button("选可见项")
                    .on_hover_text("仅加入此刻可见的缩略图 · Ctrl + Shift + A")
                    .clicked();
            }
            if !self.selected_media.is_empty() {
                ui.colored_label(ACCENT, format!("已选 {}", self.selected_media.len()));
                if icon_button(ui, "close", "清空选择", false).clicked() {
                    self.browse.clear_range();
                    self.selected_media.clear();
                }
                self.gallery_caption_handoff_button(ui);
                if icon_button(ui, "trash", "移入回收站或永久删除所选图片", false).clicked()
                {
                    if self.ingest.pages.is_some() {
                        self.pending_deletion
                            .extend(self.selected_media.iter().copied());
                    } else {
                        for id in self.selected_media.iter().copied().collect::<Vec<_>>() {
                            self.reject_media(id);
                        }
                    }
                    self.review_gallery_selection();
                }
            }
            self.deletion_queue_button(ui, None);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(
                    ui,
                    "masonry",
                    "瀑布流",
                    self.prefs.layout == GalleryLayout::Masonry,
                )
                .clicked()
                {
                    self.prefs.layout = GalleryLayout::Masonry;
                }
                if icon_button(ui, "grid", "网格", self.prefs.layout == GalleryLayout::Grid)
                    .clicked()
                {
                    self.prefs.layout = GalleryLayout::Grid;
                }
                zoom.controls(ui);
                egui::ComboBox::from_id_salt("media_sort")
                    .width(100.0)
                    .selected_text(browse::SORTS[self.sort])
                    .show_ui(ui, |ui| {
                        for (i, s) in browse::SORTS.iter().enumerate() {
                            ui.selectable_value(&mut self.sort, i, *s);
                        }
                    });
            });
        });
        ui.add_space(10.0);
        if total == 0 {
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                empty(ui, "没有符合条件的图片", "", "image");
            });
            return;
        }
        let first_row = ui.cursor().top();
        let columns = zoom.columns(ui.available_width());
        let width = (ui.available_width() - 14.0 * (columns - 1) as f32) / columns as f32;
        if self.prefs.layout == GalleryLayout::Grid {
            for row in visible.chunks(columns) {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    for m in row {
                        if self.media_card(ui, m, width, width * 0.95) && select_visible {
                            self.selected_media.insert(m.id);
                        }
                    }
                });
                ui.add_space(4.0);
            }
        } else {
            let mut heights = vec![0.0_f32; columns];
            let mut lanes = vec![Vec::new(); columns];
            for m in &visible {
                let lane = heights
                    .iter()
                    .enumerate()
                    .min_by(|a, b| a.1.total_cmp(b.1))
                    .map(|x| x.0)
                    .unwrap_or(0);
                let h = (width * m.height as f32 / m.width as f32).clamp(125.0, 340.0);
                heights[lane] += h + 42.0;
                lanes[lane].push((m, h));
            }
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                for lane in lanes {
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        for (m, h) in lane {
                            if self.media_card(ui, m, width, h) && select_visible {
                                self.selected_media.insert(m.id);
                            }
                            ui.add_space(4.0);
                        }
                    });
                }
            });
        }
        let photos =
            egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), first_row..=ui.cursor().top());
        if self.dialog.is_none() && ui.rect_contains_pointer(photos) {
            zoom.apply_viewport_gesture(ui.ctx());
        }
        ui.add_space(14.0);
        self.pagination(ui, total, "media_pagination");
        ui.horizontal(|ui| self.jump_id(ui));
    }

    fn media_card(&mut self, ui: &mut egui::Ui, m: &GalleryCard, width: f32, height: f32) -> bool {
        let mut on_screen = false;
        ui.allocate_ui_with_layout(
            vec2(width, 0.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.push_id(("media", m.id), |ui| {
                    egui::Frame::none()
                        .fill(PANEL)
                        .rounding(9.0)
                        .stroke(Stroke::new(
                            if self.selected_media.contains(&m.id) {
                                2.0_f32
                            } else {
                                1.0_f32
                            },
                            if self.selected_media.contains(&m.id) {
                                ACCENT
                            } else {
                                egui::Color32::TRANSPARENT
                            },
                        ))
                        .inner_margin(0.0)
                        .show(ui, |ui| {
                            ui.set_width(width);
                            let (rect, response) =
                                ui.allocate_exact_size(vec2(width, height), Sense::click());
                            on_screen = ui.is_rect_visible(rect);
                            self.paint_media(ui, rect, m.id);
                            if response.hovered() || response.has_focus() {
                                ui.painter().rect_stroke(
                                    rect,
                                    7.0,
                                    Stroke::new(
                                        1.5_f32,
                                        if response.has_focus() {
                                            ACCENT
                                        } else {
                                            HOVER_LINE
                                        },
                                    ),
                                );
                            }
                            if response
                                .on_hover_ui(|ui| {
                                    ui.label(format!(
                                        "{} · {}",
                                        self.media_name(m.id),
                                        if !self.demo {
                                            self.ingest
                                                .stored
                                                .get(&m.id)
                                                .map_or("来源未知", |media| {
                                                    media.post.provider.label()
                                                })
                                        } else if m.id.is_multiple_of(2) {
                                            "Danbooru"
                                        } else {
                                            "Gelbooru"
                                        }
                                    ));
                                })
                                .clicked()
                            {
                                if ui.input(|i| {
                                    i.modifiers.command || i.modifiers.ctrl || i.modifiers.shift
                                }) {
                                    self.card_selection(
                                        m.id,
                                        ui.input(|i| i.modifiers.shift),
                                        !self.selected_media.contains(&m.id),
                                    );
                                } else {
                                    self.open_media(m.id);
                                }
                            }
                            let mut selected = self.selected_media.contains(&m.id);
                            let mut check_ui = ui.new_child(egui::UiBuilder::new().max_rect(
                                egui::Rect::from_min_size(
                                    rect.left_top() + vec2(6.0, 6.0),
                                    vec2(28.0, 28.0),
                                ),
                            ));
                            if check_ui
                                .checkbox(&mut selected, "")
                                .on_hover_text("选择 · 按住 Shift 可扩选本页范围")
                                .changed()
                            {
                                self.card_selection(
                                    m.id,
                                    ui.input(|i| i.modifiers.shift),
                                    selected,
                                );
                            }
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{} × {}", m.width, m.height))
                                        .color(MUTED),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let (r, response) = ui
                                            .allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                                        icon(
                                            ui,
                                            r,
                                            if self.pending_deletion.contains(&m.id) {
                                                "trash"
                                            } else if m.keep {
                                                "check"
                                            } else {
                                                "clock"
                                            },
                                            if self.pending_deletion.contains(&m.id) {
                                                DANGER
                                            } else if m.keep {
                                                ACCENT
                                            } else {
                                                AMBER
                                            },
                                        );
                                        response.on_hover_text(
                                            if self.pending_deletion.contains(&m.id) {
                                                "待回收 · 尚未确认"
                                            } else if m.keep {
                                                "已保留"
                                            } else {
                                                "待审核"
                                            },
                                        );
                                    },
                                );
                            });
                        });
                });
            },
        );
        on_screen
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Dialog;

    #[test]
    fn modifier_click_toggles_only_target_and_plain_click_opens_review() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.navigate(Page::Artist);
        app.gallery = true;
        let media = app.library.media[3].clone();
        app.selected_media.insert(1);
        let point = egui::pos2(70.0, 70.0);
        let click = |app: &mut BdmApp, modifiers: egui::Modifiers| {
            for pressed in [None, Some(true), Some(false)] {
                let mut events = vec![egui::Event::PointerMoved(point)];
                if let Some(pressed) = pressed {
                    events.push(egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers,
                    });
                }
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(420.0, 400.0),
                        )),
                        events,
                        modifiers,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            app.media_card(ui, &GalleryCard::from(&media), 180.0, 130.0);
                        });
                    },
                );
            }
        };
        click(&mut app, egui::Modifiers::CTRL);
        assert!(app.dialog.is_none());
        assert!(app.selected_media.contains(&media.id));
        click(&mut app, egui::Modifiers::COMMAND);
        assert!(app.dialog.is_none());
        assert!(!app.selected_media.contains(&media.id));
        assert!(app.selected_media.contains(&1));
        click(&mut app, egui::Modifiers::NONE);
        assert!(matches!(app.dialog, Some(Dialog::Media(id)) if id == media.id));
        assert_eq!(app.selected_media.len(), 1);
    }

    #[test]
    fn artist_cards_join_booru_sources_but_keep_queries_and_pixiv_separate() {
        use bdm_domain::sources::SourceProvider;
        let mut library = Library::default();
        let mut artist = Collection {
            id: 1,
            tag: "nvl".into(),
            provider: SourceProvider::Gelbooru,
            api_count: Some(509),
        };
        library.artists.push(artist.clone());
        artist.id = 2;
        artist.provider = SourceProvider::Danbooru;
        artist.api_count = None;
        library.artists.push(artist.clone());
        artist.id = 3;
        library.queries.push(artist.clone());
        artist.id = 4;
        artist.provider = SourceProvider::Pixiv;
        library.artists.push(artist);
        let cards = library.gallery_cards(Page::Artist, "nvl");
        assert_eq!(cards.len(), 3);
        assert_eq!(cards[2].id, 1);
        let ids = BTreeSet::from([1]);
        let scope = library.gallery_scope(Page::Artist, &ids);
        assert_eq!(scope, BTreeSet::from([1, 2]));
        assert_eq!(library.gallery_scope(Page::Character, &ids), ids);
    }

    #[test]
    fn collection_search_accepts_display_names_and_raw_tags() {
        for (tag, visible) in [
            ("sample_artist_a", "sample artist a"),
            ("sample_character_a", "sample character a"),
            ("示例_ABC", "示例 abc"),
        ] {
            let key = collection_search_key(tag);
            assert_eq!(key, collection_search_key(visible));
            assert_eq!(key, collection_search_key(&visible.to_uppercase()));
        }
        assert_eq!(collection_search_key("  sample__artist  "), "sample artist");
        assert_eq!(
            collection_search_key("blue_archive character"),
            "blue archive character"
        );
    }

    #[test]
    fn collection_cards_use_body_text_for_names_and_counts() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let body = egui::TextStyle::Body.resolve(&ctx.style());
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        for page in [Page::Artist, Page::Character] {
            app.navigate(page);
            let mut record = app.library.collections(page)[0].clone();
            record.tag = "示例_ABC".into();
            record.api_count = Some(123);
            let output = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    app.collection_card(ui, &record, 230.0);
                });
            });
            let mut found = 0;
            for shape in output.shapes {
                if let egui::Shape::Text(text) = shape.shape {
                    if matches!(text.galley.text(), "示例 ABC" | "API 123" | "4") {
                        found += 1;
                        for section in &text.galley.job.sections {
                            assert_eq!(section.format.font_id, body);
                        }
                    }
                }
            }
            assert_eq!(found, 3);
        }
    }

    fn click_collection_ui(ctx: &egui::Context, app: &mut BdmApp, position: egui::Pos2) {
        let record = app.library.collections(app.prefs.page)[0].clone();
        for pressed in [None, Some(true), Some(false)] {
            let mut events = vec![egui::Event::PointerMoved(position)];
            if let Some(pressed) = pressed {
                events.push(egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(420.0, 500.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.horizontal(|ui| app.action_buttons(ui));
                        app.collection_card(ui, &record, 230.0);
                    });
                },
            );
        }
    }

    #[test]
    fn artist_collection_card_keeps_one_review_scope_across_artists_and_unattributed_images() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.navigate(Page::Artist);
        app.library.artists.clear();
        app.library.queries.push(Collection {
            provider: bdm_domain::sources::SourceProvider::Danbooru,
            id: 500,
            tag: "official_art zenless_zone_zero".into(),
            api_count: None,
        });
        for media in app.library.media.iter_mut().take(2) {
            media
                .tags
                .extend(["official_art".into(), "zenless_zone_zero".into()]);
        }
        app.library.media[1].artist = None;
        click_collection_ui(&ctx, &mut app, egui::pos2(205.0, 85.0));
        assert!(app.gallery);
        assert_eq!(app.context, Some(500));
        assert_eq!(
            app.scope_media()
                .iter()
                .map(|m| m.id)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([0, 1])
        );
        app.open_media(0);
        assert!(matches!(app.dialog, Some(Dialog::Media(0))));
        assert_eq!(
            app.review_order.iter().copied().collect::<BTreeSet<_>>(),
            BTreeSet::from([0, 1])
        );
        app.open_action("优化");
        assert_eq!(
            app.action_snapshot.iter().copied().collect::<BTreeSet<_>>(),
            BTreeSet::from([0, 1])
        );
        assert!(app.library.artists.is_empty());
    }

    #[test]
    fn toolbar_delete_selects_cards_before_opening_frozen_confirmation() {
        for page in [Page::Artist, Page::Character] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
            app.navigate(page);
            // The former card-trash area is once again a normal cover click.
            click_collection_ui(&ctx, &mut app, egui::pos2(205.0, 85.0));
            assert!(app.gallery);
            assert_eq!(app.context, Some(0));
            assert!(app.dialog.is_none());
            app.navigate(page);

            click_collection_ui(&ctx, &mut app, egui::pos2(28.0, 28.0));
            assert!(app.collection_delete_mode);
            assert!(app.dialog.is_none());
            // An empty selection cannot open confirmation.
            click_collection_ui(&ctx, &mut app, egui::pos2(90.0, 28.0));
            assert!(app.dialog.is_none());
            let cover = egui::pos2(205.0, 85.0);
            click_collection_ui(&ctx, &mut app, cover);
            assert_eq!(app.selected, BTreeSet::from([0]));
            assert!(!app.gallery);
            assert!(app.dialog.is_none());
            click_collection_ui(&ctx, &mut app, cover);
            assert!(app.selected.is_empty());
            // The checkbox also selects once, without opening the gallery.
            click_collection_ui(&ctx, &mut app, egui::pos2(29.0, 73.0));
            assert_eq!(app.selected, BTreeSet::from([0]));
            assert!(!app.gallery);
            click_collection_ui(&ctx, &mut app, egui::pos2(90.0, 28.0));
            assert!(
                matches!(&app.dialog, Some(Dialog::DeleteCollections(scope)) if scope.page == page && scope.ids == BTreeSet::from([0]) && scope.media_ids.len() == 4)
            );
            assert_eq!(app.library.collections(page).len(), 6);
            assert_eq!(app.library.media.len(), 24);
            let Some(Dialog::DeleteCollections(scope)) = app.dialog.take() else {
                panic!("missing confirmation");
            };
            app.confirm_sample_collection_deletion(&scope).unwrap();
            assert!(!app.collection_delete_mode);
            assert!(app.selected.is_empty());
            assert_eq!(app.library.media.len(), 20);
        }
    }

    #[test]
    fn cancelling_or_navigating_exits_delete_selection_without_removing_records() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.navigate(Page::Artist);
        let original = app.library.artists.clone();
        let media = app.library.media.clone();
        click_collection_ui(&ctx, &mut app, egui::pos2(28.0, 28.0));
        click_collection_ui(&ctx, &mut app, egui::pos2(205.0, 85.0));
        click_collection_ui(&ctx, &mut app, egui::pos2(28.0, 28.0));
        assert!(!app.collection_delete_mode);
        assert!(app.selected.is_empty());
        click_collection_ui(&ctx, &mut app, egui::pos2(205.0, 85.0));
        assert!(app.gallery);
        app.navigate(Page::Artist);
        app.collection_delete_mode = true;
        app.selected.insert(0);
        let _ = ctx.run(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.collections_page(ui));
            },
        );
        assert!(!app.collection_delete_mode);
        assert!(app.selected.is_empty());
        app.collection_delete_mode = true;
        app.selected.insert(0);
        app.navigate(Page::Character);
        assert!(!app.collection_delete_mode);
        assert!(app.selected.is_empty());
        assert_eq!(app.library.artists, original);
        assert_eq!(app.library.media, media);
    }
    #[test]
    fn selecting_thumbnail_does_not_open_detail() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut prefs = Preferences::default();
        prefs.normalize();
        let mut app = BdmApp::from_preferences(prefs, true, None);
        let media = app.library.media[0].clone();
        for pressed in [None, Some(true), Some(false)] {
            let position = egui::pos2(29.0, 29.0);
            let mut events = vec![egui::Event::PointerMoved(position)];
            if let Some(pressed) = pressed {
                events.push(egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(420.0, 500.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        app.media_card(ui, &GalleryCard::from(&media), 230.0, 200.0)
                    });
                },
            );
        }
        assert!(app.selected_media.contains(&media.id));
        assert!(app.dialog.is_none());
    }
    #[test]
    fn unfiltered_id_window_matches_reference_without_materializing_the_scope() {
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.prefs.page_size = 5;
        for ascending in [false, true] {
            app.sort = usize::from(ascending);
            for requested in [0, 1, 4, usize::MAX] {
                app.page_number = requested;
                let (count, total, page, visible) = app.gallery_window();
                let reference = app.filtered_media();
                assert_eq!((count, total, page), (24, 24, requested.min(4)));
                assert!(visible.iter().copied().eq(reference
                    .into_iter()
                    .skip(page * 5)
                    .take(5)
                    .map(GalleryCard::from)));
            }
        }
        app.library.media.clear();
        let (count, total, page, visible) = app.gallery_window();
        assert_eq!((count, total, page), (0, 0, 0));
        assert!(visible.is_empty());
    }

    #[test]
    #[ignore = "paired default-list window rendering cost with 1M synthetic summaries"]
    fn million_summary_gallery_window() {
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        let template = app.library.media.pop().unwrap();
        app.library.media = (1..=1_000_000)
            .map(|id| Media {
                id,
                tags: Vec::new(),
                ..template.clone()
            })
            .collect();
        app.prefs.page_size = 60;
        app.page_number = 12_345;
        let mut old = Vec::new();
        let mut new = Vec::new();
        for _ in 0..7 {
            let start = std::time::Instant::now();
            let visible: Vec<_> = app
                .filtered_media()
                .into_iter()
                .skip(app.page_number * app.prefs.page_size)
                .take(app.prefs.page_size)
                .cloned()
                .collect();
            old.push(start.elapsed().as_micros());
            let start = std::time::Instant::now();
            let (_, _, _, fast) = app.gallery_window();
            new.push(start.elapsed().as_micros());
            assert!(fast.into_iter().eq(visible.iter().map(GalleryCard::from)));
        }
        old.sort_unstable();
        new.sort_unstable();
        println!(
            "1M synthetic summaries / 60 cards: full_sort_median_us={} sliced_median_us={}",
            old[3], new[3]
        );
    }

    #[test]
    fn gallery_borrows_filtered_tags_and_owns_only_the_visible_page() {
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.gallery = true;
        app.prefs.page_size = 20;
        let original = app.library.media[0].clone();
        app.library.media = (1..=1_001)
            .map(|id| Media {
                id,
                keep: id % 2 == 0,
                tags: vec![format!("item_{id}")],
                ..original.clone()
            })
            .collect();
        app.review_filter = 1;
        app.page_number = usize::MAX;
        let results = app.filtered_media();
        assert_eq!(results.len(), 500);
        assert!(std::ptr::eq(results[0], &app.library.media[999]));
        let (scope, total, page, visible) = app.gallery_window();
        assert_eq!((scope, total, page, visible.len()), (1_001, 500, 24, 20));
        assert_eq!(visible[0].id, 40);
        assert_eq!(visible[19].id, 2);
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        for layout in [GalleryLayout::Grid, GalleryLayout::Masonry] {
            app.prefs.layout = layout;
            let frame = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(1050.0, 720.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.gallery_page(ui));
                },
            );
            assert!(frame.shapes.iter().any(
                |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "500 / 1001")
            ));
            assert_eq!(app.page_number, 24);
        }
        app.open_media(40);
        assert_eq!(app.review_order.len(), 500);
        assert_eq!(app.review_order.first(), Some(&1_000));
        assert_eq!(app.review_order.last(), Some(&2));
    }

    #[test]
    fn coverage_filters_match_dashboard_numerators() {
        let mut prefs = Preferences::default();
        prefs.normalize();
        let mut app = BdmApp::from_preferences(prefs, true, None);
        for (filter, count) in [0, 5, 6, 7].into_iter().zip(app.library.coverage()) {
            app.review_filter = filter;
            assert_eq!(app.filtered_media().len(), count);
        }
    }
    #[test]
    fn live_filters_compose_and_do_not_change_action_scope() {
        let mut prefs = Preferences::default();
        prefs.normalize();
        prefs.page = Page::Artist;
        let mut app = BdmApp::from_preferences(prefs, true, None);
        app.gallery = true;
        app.context = Some(0);
        app.query = "mountain sunset".into();
        app.review_filter = 1;
        assert_eq!(app.filtered_media().len(), 2);
        app.open_action("导出");
        assert_eq!(app.action_snapshot.len(), 4);
    }
    #[test]
    fn latest_import_and_rating_sorts_are_deterministic() {
        let mut prefs = Preferences::default();
        prefs.normalize();
        let mut app = BdmApp::from_preferences(prefs, true, None);
        assert_eq!(app.filtered_media()[0].id, 23);
        app.sort = 3;
        let media = app.filtered_media();
        assert_eq!(media[0].rating, 5);
        assert!(media.windows(2).all(|p| p[0].rating >= p[1].rating));
    }
}

/// Isolate CPU work for the display projection from SQLite, decode and GPU work.
#[cfg(test)]
mod card_cost {
    use super::*;
    #[test]
    #[ignore = "synthetic metadata; six sizes and paired 50-card preparations"]
    fn rich_tag_card_matrix() {
        use std::{hint::black_box, time::Instant};
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        let mut template = app.library.media.pop().unwrap();
        template.tags.clear();
        for n in [1_000, 10_000, 50_000, 100_000, 500_000, 1_000_000] {
            app.library.media = (0..n)
                .map(|id| Media {
                    id,
                    ..template.clone()
                })
                .collect();
            app.prefs.page_size = 50;
            app.page_number = n / 100;
            let end = n - app.page_number * 50;
            for m in &mut app.library.media[end - 50..end] {
                m.tags = (0..100)
                    .map(|i| format!("synthetic_{}_{}", m.id, i))
                    .collect();
            }
            let (mut full, mut small) = (Vec::new(), Vec::new());
            for _ in 0..21 {
                let start = Instant::now();
                let old: Vec<_> = black_box(&app.library.media[end - 50..end])
                    .iter()
                    .rev()
                    .cloned()
                    .collect();
                full.push(start.elapsed());
                let start = Instant::now();
                let (_, _, _, new) = black_box(&app).gallery_window();
                small.push(start.elapsed());
                assert!(new.into_iter().eq(old.iter().map(GalleryCard::from)));
            }
            full.sort_unstable();
            small.sort_unstable();
            println!("metadata_rows={n} page_cards=50 tags_per_card=100 old_p50_ns={} old_p95_ns={} new_p50_ns={} new_p95_ns={}",full[10].as_nanos(),full[19].as_nanos(),small[10].as_nanos(),small[19].as_nanos());
        }
    }
}
