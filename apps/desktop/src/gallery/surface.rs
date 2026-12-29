//! Compact gallery controls and an indexed two-dimensional viewport.
use super::{browse::Filter, inventory::Counts, thumbnail_zoom::ThumbnailZoom, GalleryCard};
use crate::{app::BdmApp, model::*, theme::*, widgets::*};
use bdm_infrastructure::catalog::projection::inventory::{Photo, KEPT, PENDING, REJECTED};
use eframe::egui::{self, vec2, Align, Color32, Layout, Pos2, Rect, RichText, Sense, Stroke, Ui};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, sync::Arc};
mod controls;
mod stock;
mod wall;

#[derive(Default, Debug, Clone, Copy, Hash, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Extra {
    pub tags: u8,
    pub caption: u8,
    pub aesthetic: u8,
    pub shape: u8,
    pub today: bool,
    pub minimum: u32,
    pub year: u16,
    pub history: u8,
    pub score_min: u8,
    pub score_max: Option<u8>,
}

impl Extra {
    pub fn valid(self) -> bool {
        self.tags <= 3
            && self.caption <= 3
            && self.aesthetic <= 2
            && self.shape <= 3
            && self.history <= 2
            && self.score_min <= 10
            && self.score_max.is_none_or(|v| v <= 10)
    }
    pub fn count(self) -> usize {
        [
            self.tags > 0,
            self.caption > 0,
            self.aesthetic > 0,
            self.shape > 0,
            self.today,
            self.minimum > 0,
            self.year > 0,
            self.history > 0,
            self.score_min != 0 || self.score_max.is_some(),
        ]
        .into_iter()
        .filter(|x| *x)
        .count()
    }
    fn matches(self, p: &Photo, used: &BTreeSet<usize>) -> bool {
        fn status(filter: u8, actual: u8) -> bool {
            filter == 0 || filter == actual && actual != 0 || (filter == 3 && actual == 0)
        }
        status(self.tags, p.tags)
            && status(self.caption, p.caption)
            && (self.aesthetic == 0 || p.score.is_some() == (self.aesthetic == 1))
            && (self.score_min == 0 && self.score_max.is_none()
                || p.score.is_some_and(|v| {
                    v >= self.score_min as f32 && v <= self.score_max.unwrap_or(10) as f32
                }))
            && match self.shape {
                1 => p.width > p.height,
                2 => p.width < p.height,
                3 => p.width == p.height,
                _ => true,
            }
            && (!self.today || p.today && p.review != PENDING)
            && p.width.min(p.height) >= self.minimum
            && (self.year == 0 || p.year.unwrap_or(1) == self.year)
            && (self.history == 0 || used.contains(&p.id) == (self.history == 1))
    }
}

#[derive(PartialEq, Eq)]
struct Key {
    scope: (Page, Option<usize>),
    filter: Filter,
    version: u64,
    sfw: bool,
}

struct Results {
    key: Key,
    ids: Arc<Vec<usize>>,
    counts: Counts,
    inventory: usize,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StockView {
    #[default]
    Local,
    Missing,
    All,
}

impl StockView {
    fn includes(self, total: usize) -> bool {
        match self {
            Self::Local => total > 0,
            Self::Missing => total == 0,
            Self::All => true,
        }
    }
}

#[derive(Default)]
pub(crate) struct Surface {
    pub extra: Extra,
    pub list_position: Option<(String, usize)>,
    pub threshold: usize,
    pub stock_view: StockView,
    pub stock_sort: usize,
    pub stock_filter: usize,
    pub show_tasks: bool,
    pub agent_index: crate::agent_board::TaskIndex,
    pub show_waiting: bool,
    pub show_rounds: bool,
    pub back_home: bool,
    pub stock_home: bool,
    pub history_search: String,
    pub history_id: String,
    pub round: Option<i64>,
    pub group: Option<usize>,
    pub search_open: bool,
    pub search_focused: bool,
    pub previous: Option<Batch>,
    pub tasks_tab: usize,
    pub task_query: String,
    pub skip_detail: Option<(i64, String)>,
    pub task_members: Option<(String, u64, BTreeSet<usize>)>,
    pub task_type: usize,
    pub visible: Vec<usize>,
    pub page: Vec<usize>,
    pub desired: Option<usize>,
    results: Option<Results>,
    layout: wall::Wall,
    drag: Option<(Pos2, bool)>,
    anchor: Option<usize>,

    pub stock_detail: bool,
    pub style_members: Option<BTreeSet<usize>>,
    // The exact posting list from the selected statistics source and scope.
    pub tag_result: Option<(String, BTreeSet<usize>)>,
    pub finished_review: BTreeSet<usize>,
    insights: stock::Insights,
}
pub(crate) struct Batch {
    pub before: Vec<(usize, u64, bool, bool)>,
    pub receipts: Vec<bdm_infrastructure::agent::DesktopDecision>,
}
impl Surface {
    pub fn navigate(&mut self) {
        *self = Default::default();
    }
    pub fn leave_gallery(&mut self) {
        self.extra = Default::default();
        self.results = None;
        self.layout = Default::default();
        self.visible.clear();
        self.page.clear();
        self.search_open = false;
        self.anchor = None;
        self.drag = None;
        self.desired = None;
        self.previous = None;
        self.stock_detail = false;
        self.style_members = None;
        self.tag_result = None;
        self.finished_review.clear();
        self.insights = Default::default();
    }
    pub fn ids(&self) -> Option<&[usize]> {
        self.results.as_ref().map(|r| r.ids.as_slice())
    }
    pub fn reset_scope(&mut self) {
        self.results = None;
        self.layout = Default::default();
        self.drag = None;
        self.anchor = None;
        self.visible.clear();
        self.page.clear();
        self.desired = None;
    }
}

fn matches_review(filter: usize, p: &Photo) -> bool {
    match filter {
        1 => p.review == KEPT,
        2 => p.review == PENDING,
        3 => p.tags == 0,
        4 => p.caption == 0,
        5 => p.tags > 0,
        6 => p.caption > 0,
        7 => p.tags > 0 && p.caption > 0,
        8 => p.review == REJECTED,
        _ => true,
    }
}

impl BdmApp {
    fn gallery_key(&self) -> Key {
        Key {
            scope: (self.prefs.page, self.context),
            filter: Filter::current(self),
            version: self.ingest.dashboard.index.revision,
            sfw: self.sfw,
        }
    }

    pub(crate) fn installed_gallery_ids(&self) -> Option<&[usize]> {
        self.surface
            .results
            .as_ref()
            .filter(|r| self.gallery && r.key == self.gallery_key())
            .map(|r| r.ids.as_slice())
    }

    fn prepare_wall(&mut self, ctx: &egui::Context) -> Result<bool, String> {
        if !self.ingest.dashboard.index.ready {
            return Ok(false);
        }
        let key = self.gallery_key();
        if self.surface.results.as_ref().is_some_and(|r| r.key == key) {
            return Ok(true);
        }
        let tokens: Vec<_> = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let matches = if !tokens.is_empty() && self.ingest.pages.is_some() {
            if !self.prepare_results(ctx)? {
                return Ok(false);
            }
            Some(
                self.ingest
                    .pages
                    .as_ref()
                    .unwrap()
                    .ordered(true)
                    .into_iter()
                    .collect::<BTreeSet<_>>(),
            )
        } else {
            None
        };
        let index = &self.ingest.dashboard.index;
        let collection = self.context.map(|id| self.artist_scope(id));
        let members = collection.as_ref().map(|scope| {
            if self.demo || self.is_capture() || self.catalog.path.is_none() {
                self.library
                    .associated(self.prefs.page, scope)
                    .into_iter()
                    .map(|m| m.id)
                    .collect::<BTreeSet<_>>()
            } else {
                scope
                    .iter()
                    .filter_map(|id| index.data.links.get(id))
                    .flatten()
                    .copied()
                    .collect()
            }
        });
        let mut counts = Counts::default();
        let mut inventory = 0;
        let mut filtered = Vec::new();
        let mut accept = |p: &Photo| {
            inventory += 1;
            if !self.can_display(p.id) {
                return;
            }
            counts.add(p);
            if self
                .surface
                .style_members
                .as_ref()
                .is_some_and(|ids| !ids.contains(&p.id))
                || !matches_review(self.review_filter, p)
                || !self.surface.extra.matches(p, &index.data.used)
                || self.source_filter != 0 && p.sources & (1 << (self.source_filter - 1)) == 0
                || self.minimum_only && p.width.min(p.height) < 1600
            {
                return;
            }
            if let Some(matches) = &matches {
                if !matches.contains(&p.id) {
                    return;
                }
            } else if !tokens.is_empty()
                && !self.review_media(p.id).is_some_and(|m| {
                    tokens
                        .iter()
                        .all(|q| m.tags.iter().any(|tag| tag.to_lowercase().contains(q)))
                })
            {
                return;
            }
            filtered.push(p.id);
        };
        if let Some(members) = members
            .as_ref()
            .or_else(|| self.surface.tag_result.as_ref().map(|(_, ids)| ids))
        {
            for &id in members {
                if let Some(p) = index.data.get(id) {
                    accept(p)
                }
            }
        } else {
            for p in &index.data.photos {
                accept(p)
            }
        }
        match self.sort {
            1 => {}
            2 => filtered.sort_by_cached_key(|id| {
                std::cmp::Reverse((
                    index
                        .data
                        .get(*id)
                        .map(|p| u64::from(p.width) * u64::from(p.height)),
                    *id,
                ))
            }),
            3 => filtered.sort_by_cached_key(|id| {
                std::cmp::Reverse((
                    index
                        .data
                        .get(*id)
                        .and_then(|p| p.score)
                        .map(|v| (v * 1000.) as u32),
                    *id,
                ))
            }),
            _ => filtered.reverse(),
        }
        let previous = self.surface.results.take();
        if let Some(old) = &previous {
            if old.key.scope == key.scope
                && old.key.filter == key.filter
                && self.surface.desired.is_none()
            {
                self.surface.desired = self.surface.visible.first().copied();
            }
        }
        if !self.selected_media.is_empty() {
            let mut sorted = filtered.clone();
            sorted.sort_unstable();
            self.selected_media
                .retain(|id| sorted.binary_search(id).is_ok());
        }
        self.surface.results = Some(Results {
            key,
            ids: Arc::new(filtered),
            counts,
            inventory,
        });
        self.surface.layout = Default::default();
        self.surface.drag = None;
        Ok(true)
    }

    pub(crate) fn gallery_page(&mut self, ui: &mut Ui) {
        self.poll_inventory(ui.ctx());
        let ready = match self.prepare_wall(ui.ctx()) {
            Ok(value) => value,
            Err(e) => {
                ui.colored_label(DANGER, e);
                false
            }
        };
        let before = Filter::current(self);
        let mut zoom = ThumbnailZoom::load(ui.ctx());
        let counts = self
            .surface
            .results
            .as_ref()
            .map(|r| r.counts)
            .unwrap_or_default();
        let total = self.surface.ids().map_or(0, <[usize]>::len);
        if !self.gallery_header(ui, counts, total, ready) {
            return;
        }
        self.confirm_review_strip(ui);
        self.style_panel(ui);
        self.training_panel(ui);
        if self.surface.stock_detail {
            self.stock_insights(ui);
            self.timeline_panel(ui);
        } else if self.surface.style_members.is_some() && ui.link("已筛选画风组 ×").clicked()
        {
            self.surface.style_members = None;
            self.surface.reset_scope();
        }
        self.gallery_toolbar(ui, counts, total, &mut zoom);
        if before != Filter::current(self) {
            if let Some(p) = &mut self.ingest.pages {
                p.debounce();
            }
            self.surface.reset_scope();
            self.selected_media.clear();
            self.page_number = 0;
            self.browse.restore_scroll = Some(0.0);
            self.remember_collection_filter();
            ui.ctx().request_repaint();
            return;
        }
        if !ready {
            if let Some(error) = self.ingest.dashboard.index.error.clone() {
                ui.colored_label(DANGER, error);
                if ui.button("重新载入").clicked() {
                    self.ingest.dashboard.invalidate()
                }
            } else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("正在整理图库…");
                });
            }
            return;
        }
        let Some(results) = &self.surface.results else {
            return;
        };
        if total == 0 {
            let inventory = results.inventory;
            ui.add_space(30.);
            ui.vertical_centered(|ui| {
                if inventory == 0 {
                    ui.heading("暂无本地图片");
                } else if self.sfw && counts.total == 0 {
                    ui.heading(format!("当前可见 0 张，本地共 {inventory} 张"));
                } else {
                    ui.heading(format!("匹配 0 张，共 {inventory} 张"));
                }
                ui.add_space(10.);
                if counts.total > 0 && ui.button("清除筛选").clicked() {
                    self.clear_gallery_filters();
                    self.remember_collection_filter();
                }
                if self.context.is_some()
                    && !self.query.is_empty()
                    && ui.button("在全部图片中搜索").clicked()
                {
                    let q = self.query.clone();
                    self.open_global_gallery(Some(0));
                    self.query = q;
                }
                if !self.query.trim().is_empty() {
                    let needle = super::collection_search_key(&self.query);
                    for page in [Page::Artist, Page::Character] {
                        if let Some(c) =
                            self.library.gallery_cards(page, &needle).into_iter().next()
                        {
                            if ui
                                .link(format!("查看{} · {}", page.title(), c.tag))
                                .clicked()
                            {
                                self.navigate(page);
                                self.enter_collection_gallery(c.id);
                                break;
                            }
                        }
                    }
                }
            });
            return;
        }
        let ids = Arc::clone(&results.ids);
        self.gallery_wall(ui, &ids, &mut zoom);
    }
}
