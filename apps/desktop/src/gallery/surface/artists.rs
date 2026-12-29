use super::*;
use bdm_infrastructure::catalog::SqliteCatalog;
use std::{
    collections::BTreeMap,
    sync::mpsc::{self, Receiver, TryRecvError},
};

type Tags = (usize, Vec<(String, usize)>);
#[derive(Default)]
pub(super) struct Insights {
    key: Option<(usize, u64, bool)>,
    tags: Option<Tags>,
    receiver: Option<Receiver<Option<Tags>>>,
    years: BTreeMap<u16, usize>,
}

impl BdmApp {
    pub(crate) fn open_stock(&mut self, page: Page, minimum: usize) {
        self.navigate(page);
        if page == Page::Artist && minimum == 0 {
            self.surface.artist_view = ArtistView::All;
        }
        self.surface.threshold = minimum;
        self.surface.stock_home = true;
        self.page_number = 0;
    }

    pub(crate) fn stock_cards(&self, query: &str) -> Vec<Collection> {
        let page = self.prefs.page;
        let mut cards = self.library.gallery_cards(page, query);
        let index = &self.ingest.dashboard.index;
        let stats = |c: &Collection| index.stock(page, c.id);
        cards.retain(|c| {
            let s = stats(c);
            if page == Page::Artist && self.library.is_query(c.id) {
                return self.surface.stock_filter == 4;
            }
            // Count real inventory, even when SFW hides the cover.
            if page == Page::Artist && !self.surface.artist_view.includes(s.total) {
                return false;
            }
            if self.surface.threshold > s.kept() {
                return false;
            }
            match self.surface.stock_filter {
                1 => s.kept() < 20,
                2 => s.review[PENDING as usize] > 0,
                3 => s.total == 0,
                8 => s.total > 0,
                9 => {
                    if self.sfw {
                        s.safe > 0
                    } else {
                        s.total > 0
                    }
                }
                4 => false,
                5 | 6 => self
                    .ingest
                    .dashboard
                    .full_gap(c, self.surface.stock_filter == 6),
                7 => s.kept() > 0 && s.captions[1] < s.kept(),
                _ => true,
            }
        });
        match self.surface.stock_sort {
            1 => cards.sort_by_key(|c| std::cmp::Reverse(stats(c).kept())),
            2 => cards.sort_by_key(|c| std::cmp::Reverse(stats(c).review[2])),
            3 => cards.sort_by_key(|c| std::cmp::Reverse(stats(c).total)),
            4 => cards.sort_by_cached_key(|c| c.tag.to_lowercase()),
            _ => {}
        }
        cards
    }

    fn artist_tabs(&mut self, ui: &mut Ui) {
        use ArtistView::{All, Local, Missing};

        for (view, label) in [(Local, "有图"), (Missing, "未下载"), (All, "全部")] {
            let active = view == self.surface.artist_view;
            let ink = if active { Color32::WHITE } else { MUTED };
            if ui
                .selectable_label(active, RichText::new(label).color(ink))
                .clicked()
            {
                self.surface.artist_view = view;
                self.surface.threshold = 0;
                self.surface.stock_filter = 0;
                self.page_number = 0;
                self.selected.clear();
            }
        }
        if self.surface.artist_view == Missing {
            return;
        }
        ui.separator();
        let options = [
            (0, 0, "不限"),
            (50, 0, "已保留 ≥50"),
            (20, 0, "已保留 ≥20"),
            (0, 1, "不足 20"),
            (0, 2, "有待审"),
            (0, 9, "有可见封面"),
            (0, 7, "缺自然语言"),
            (0, 5, "Full 新画师缺口"),
            (0, 6, "Full 老画师缺口"),
            (0, 4, "标签合集"),
        ];
        let current = (self.surface.threshold, self.surface.stock_filter);
        let label = options
            .iter()
            .skip(1)
            .find(|(n, filter, _)| (*n, *filter) == current)
            .map_or("筛选", |entry| entry.2);
        ui.menu_button(format!("{label} ▼"), |ui| {
            for (n, filter, name) in options {
                if ui.selectable_label(current == (n, filter), name).clicked() {
                    self.surface.threshold = n;
                    self.surface.stock_filter = filter;
                    ui.close_menu();
                }
            }
        });
    }

    pub(in crate::gallery) fn stock_toolbar(&mut self, ui: &mut Ui) -> Vec<Collection> {
        let page = self.prefs.page;
        let width = ui.available_width();
        let artist = page == Page::Artist;
        let title = page.title();
        let old = (
            self.surface.threshold,
            self.surface.stock_filter,
            self.surface.stock_sort,
        );
        ui.horizontal(|ui| {
            if self.surface.stock_home && tool_icon(ui, "back", "返回总览", false).clicked() {
                self.navigate(Page::Dashboard);
                return;
            }
            ui.heading(title);
            ui.add_space(8.);
            if search(
                ui,
                &mut self.query,
                &format!("搜索{title}"),
                (width * 0.29).clamp(120., 300.),
            )
            .changed()
            {
                self.page_number = 0;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if primary(ui, &format!("＋ 添加{title}")).clicked() {
                    self.begin_add_collection();
                }
                if self.selected.is_empty() && !self.collection_delete_mode {
                    ui.menu_button("管理 ▼", |ui| {
                        if ui.button("批量选择").clicked() {
                            self.collection_delete_mode = true;
                            ui.close_menu();
                        }
                        self.training_sets(ui);
                        if artist && ui.button("标签合集").clicked() {
                            self.navigate(Page::Downloads);
                            ui.close_menu();
                        }
                    });
                } else {
                    self.action_buttons(ui);
                }
            });
        });
        ui.add_space(8.);
        let mut cards = Vec::new();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 7.;
            if artist {
                self.artist_tabs(ui);
            } else {
                for (name, n, filter) in [
                    ("全部", 0, 0),
                    ("已保留 ≥50", 50, 0),
                    ("已保留 ≥20", 20, 0),
                    ("不足 20", 0, 1),
                    ("有待审", 0, 2),
                ] {
                    let current =
                        self.surface.threshold == n && self.surface.stock_filter == filter;
                    if ui
                        .selectable_label(
                            current,
                            RichText::new(name).color(if current { Color32::WHITE } else { MUTED }),
                        )
                        .clicked()
                    {
                        self.surface.threshold = n;
                        self.surface.stock_filter = filter;
                    }
                }
                ui.menu_button("筛选 ▼", |ui| {
                    for (i, label) in [
                        (8, "有本地图片"),
                        (9, "有可见封面"),
                        (3, "尚未入库"),
                        (7, "缺自然语言"),
                    ] {
                        if ui
                            .selectable_label(self.surface.stock_filter == i, label)
                            .clicked()
                        {
                            self.surface.stock_filter = i;
                            self.surface.threshold = 0;
                            ui.close_menu();
                        }
                    }
                });
            }
            let options = ["最新添加", "保留最多", "待审最多", "本地最多", "按名称"];
            ui.menu_button(format!("{} ▼", options[self.surface.stock_sort]), |ui| {
                for (i, label) in options.iter().enumerate() {
                    if ui
                        .selectable_value(&mut self.surface.stock_sort, i, *label)
                        .clicked()
                    {
                        ui.close_menu();
                    }
                }
            });
            self.character_parent_lookup(ui);
            cards = self.stock_cards(&crate::gallery::collection_search_key(&self.query));
            if artist && self.ingest.dashboard.index.ready {
                ui.weak(format!("{} 位", cards.len()));
            }
        });
        if old
            != (
                self.surface.threshold,
                self.surface.stock_filter,
                self.surface.stock_sort,
            )
        {
            self.page_number = 0;
            self.selected.clear();
        }
        if matches!(self.surface.stock_filter, 5 | 6) {
            ui.weak(if self.surface.stock_filter == 5 {
                "Full 新画师 · 可用文本不足 50 张"
            } else {
                "Full 老画师 · 可用文本不足 20 张"
            });
        }
        if !self.ingest.dashboard.index.ready {
            if let Some(e) = self.ingest.dashboard.index.error.clone() {
                ui.colored_label(DANGER, e);
                if ui.link("重试").clicked() {
                    self.ingest.dashboard.invalidate();
                }
            } else {
                ui.weak("正在统计库存…");
            }
        }
        ui.add_space(6.);
        cards
    }

    pub(super) fn artist_insights(&mut self, ui: &mut Ui) {
        let Some(id) = self.context else { return };
        let page = self.prefs.page;
        let Some(artist) = self.library.collection(page, id).map(|c| c.tag.clone()) else {
            return;
        };
        let index = &self.ingest.dashboard.index;
        let key = (id, index.revision, self.sfw);
        let summary = index.stock(page, id);
        if self.surface.insights.key != Some(key) {
            let mut insights = Insights {
                key: Some(key),
                ..Default::default()
            };
            let ids = self.artist_scope(id);
            let members: BTreeSet<usize> = if self.demo || self.is_capture() {
                self.library
                    .associated(page, &ids)
                    .iter()
                    .map(|m| m.id)
                    .collect()
            } else {
                ids.iter()
                    .filter_map(|k| index.data.links.get(k))
                    .flatten()
                    .copied()
                    .collect()
            };
            let mut posts = vec![];
            for m in members {
                if let Some(p) = index
                    .data
                    .get(m)
                    .filter(|p| p.review == KEPT && self.can_display(m))
                {
                    *insights.years.entry(p.year.unwrap_or(1)).or_default() += 1;
                    if p.tags == 1 {
                        posts.push(m);
                    }
                }
            }
            if let Some(path) = self
                .catalog
                .path
                .clone()
                .filter(|_| !self.demo && !self.is_capture())
            {
                let (tx, rx) = mpsc::channel();
                insights.receiver = Some(rx);
                let repaint = ui.ctx().clone();
                std::thread::spawn(move || {
                    let result = SqliteCatalog::connect_existing_metadata(&path, true)
                        .ok()
                        .and_then(|db| db.common_training_tags(&posts, &artist).ok());
                    let _ = tx.send(result);
                    repaint.request_repaint();
                });
            }
            self.surface.insights = insights;
        }
        let insights = &mut self.surface.insights;
        if let Some(rx) = &insights.receiver {
            match rx.try_recv() {
                Ok(tags) => {
                    insights.tags = tags;
                    insights.receiver = None
                }
                Err(TryRecvError::Disconnected) => insights.receiver = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        card().inner_margin(10.).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.strong("图片库存");
                ui.label(format!(
                    "本地 {}  ·  已保留 {}  ·  待审 {}  ·  标签 {}  ·  描述 {}",
                    summary.total,
                    summary.kept(),
                    summary.review[2],
                    summary.tags[1],
                    summary.captions[1]
                ));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.link("收起").clicked() {
                        self.surface.artist_detail = false;
                    }
                });
            });
            ui.horizontal_wrapped(|ui| {
                ui.weak("来源年份");
                for (&year, n) in insights.years.iter().rev().take(9) {
                    let label = if year == 1 {
                        "未记录".to_owned()
                    } else {
                        year.to_string()
                    };
                    if ui
                        .selectable_label(self.surface.extra.year == year, format!("{label} · {n}"))
                        .on_hover_text("来源的上传时间，不等同于创作时间")
                        .clicked()
                    {
                        self.surface.extra.year = if self.surface.extra.year == year {
                            0
                        } else {
                            year
                        };
                        self.review_filter = 1;
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.weak("核心标签");
                if let Some((n, tags)) = insights.tags.as_ref().filter(|(n, _)| *n > 0) {
                    for (tag, count) in tags.iter().take(7) {
                        if ui
                            .small_button(format!("{}  {}%", tag, 100 * count / n))
                            .on_hover_text(format!("{count} / {n} 张已完成训练标签 · 点击复制"))
                            .clicked()
                        {
                            ui.output_mut(|output| output.copied_text = tag.clone());
                        }
                    }
                } else if insights.receiver.is_some() {
                    ui.spinner();
                } else {
                    ui.weak("暂无可统计的优化标签");
                }
            });
        });
        ui.add_space(5.);
    }
}
