//! Explicit local bookmarks contain only search predicates, never media IDs,
//! paths or executable tasks. Parked views live only in the current catalog.
use super::{selection::MediaSelection, GalleryCard};
use crate::{app::BdmApp, model::Page};
use eframe::egui;
use serde::{Deserialize, Serialize};

pub(super) const STATES: [&str; 9] = [
    "状态",
    "已保留",
    "待审核",
    "缺少优化标签",
    "缺少描述",
    "已有优化标签",
    "已有描述",
    "三份文本齐全",
    "待删除",
];
pub(super) const SOURCES: [&str; 3] = ["来源", "Danbooru", "Gelbooru"];
// Both implementations order by media row ID, not a filename.
pub(super) const SORTS: [&str; 4] = ["最新导入", "最早导入", "图片尺寸", "美学评分"];
const MAX_BOOKMARKS: usize = 8;
const MAX_PARKED: usize = 4;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Filter {
    query: String,
    review: usize,
    source: usize,
    minimum: bool,
    sort: usize,
    #[serde(default)]
    extra: super::surface::Extra,
}
impl Filter {
    pub(super) fn current(app: &BdmApp) -> Self {
        Self {
            query: app.query.clone(),
            review: app.review_filter,
            source: app.source_filter,
            minimum: app.minimum_only,
            sort: app.sort,
            extra: app.surface.extra,
        }
    }
    fn apply(self, app: &mut BdmApp) {
        app.query = self.query;
        app.review_filter = self.review;
        app.source_filter = self.source;
        app.minimum_only = self.minimum;
        app.sort = self.sort;
        app.surface.extra = self.extra;
    }
    pub(crate) fn valid(&self) -> bool {
        self.extra.valid()
            && self.review < STATES.len()
            && self.source < SOURCES.len()
            && self.sort < SORTS.len()
            && self.query.len() <= 512
    }
    fn label(&self) -> String {
        let mut parts = Vec::new();
        if !self.query.trim().is_empty() {
            parts.push(self.query.trim());
        }
        if self.review != 0 {
            parts.push(STATES[self.review]);
        }
        if self.source != 0 {
            parts.push(SOURCES[self.source]);
        }
        if self.minimum {
            parts.push("≥1600×1600");
        }
        if self.sort != 0 || parts.is_empty() {
            parts.push(SORTS[self.sort]);
        }
        let mut result = parts.join(" · ");
        if self.extra.count() > 0 {
            result.push_str(&format!(" · {} 条件", self.extra.count()));
        }
        result
    }
}

pub(crate) fn normalize_bookmarks(filters: &mut Vec<Filter>) {
    filters.retain(Filter::valid);
    filters.truncate(MAX_BOOKMARKS);
}

/// Resolves an existing queue cursor without changing ordinary browsing filters.
/// The catalog and visibility mode are part of the key, never restored as settings.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ReviewRoute {
    key: u64,
    pub(crate) scope: u64,
    page: Page,
    collection: Option<usize>,
    filter: Filter,
}

type Scope = (Page, Option<usize>);
struct Parked {
    scope: Scope,
    filter: Filter,
    page: usize,
    selection: MediaSelection,
    scroll: f32,
}

#[derive(Default)]
pub(crate) struct Browse {
    parked: Vec<Parked>,
    // Explicit dashboard/tag searches are temporary; never replace a parked ordinary view.
    transient: bool,
    // Each anchor belongs to one exact rendered page in this catalog.
    range: Option<RangePage>,
    pub(crate) scroll: f32,
    pub(crate) restore_scroll: Option<f32>,
}

struct RangePage {
    scope: Scope,
    page: usize,
    filter: Filter,
    ids: Vec<usize>,
    anchor: Option<usize>,
}

impl Browse {
    pub(crate) fn start_transient(&mut self) {
        self.transient = true;
        self.clear_range();
        self.scroll = 0.0;
        self.restore_scroll = Some(0.0);
    }

    pub(crate) fn changed(&mut self, ids: impl Iterator<Item = usize>) {
        let mut ids = ids.peekable();
        if ids.peek().is_none() {
            return;
        }
        self.range = None;
        // Do not resurrect a changed or removed image in a parked bulk selection.
        for id in ids {
            for view in &mut self.parked {
                view.selection.remove(&id);
            }
        }
    }
    pub(crate) fn snapshot_reloaded(&mut self) {
        self.range = None;
        for view in &mut self.parked {
            view.selection.clear();
        }
    }
    pub(crate) fn clear_selections(&mut self) {
        self.range = None;
        for view in &mut self.parked {
            view.selection.clear();
        }
    }

    pub(crate) fn clear_range(&mut self) {
        self.range = None;
    }
}

impl BdmApp {
    /// A plain dashboard/rail shortcut resumes the last global view. A status
    /// counter is an explicit request for a different filter and starts at the top.
    pub(crate) fn open_global_gallery(&mut self, preset: Option<usize>) {
        self.navigate(Page::Artist);
        if self.dataset_panel.is_some() {
            return;
        } // unsaved member-caption guard refused navigation
        self.gallery = true;
        if let Some(state) = preset {
            self.review_filter = state;
            self.browse.start_transient();
        } else {
            self.resume_browse();
        }
    }

    fn route_identity(&self, page: Page, collection: Option<usize>) -> Option<u64> {
        let path = self.catalog.path.as_ref()?;
        let tag = match collection {
            Some(id) => {
                let c = self.library.collection(page, id)?;
                Some((c.provider.key(), &c.tag))
            }
            None => None,
        };
        Some(egui::Id::new((path, self.sfw, page.title(), tag)).value())
    }

    pub(crate) fn remember_review_route(&mut self, scope: u64) {
        if self.surface.style_members.is_some()
            || self.surface.tag_result.is_some()
            || !self.gallery
        {
            return;
        }
        let page = self.prefs.page;
        let collection = self.context;
        let Some(key) = self.route_identity(page, collection) else {
            return;
        };
        let filter = Filter::current(self);
        if !filter.valid() {
            return;
        }
        let routes = &mut self.prefs.review_routes;
        routes.retain(|r| r.scope != scope);
        routes.insert(
            0,
            ReviewRoute {
                key,
                scope,
                page,
                collection,
                filter,
            },
        );
        routes.truncate(128);
    }

    pub(crate) fn continue_dashboard_review(&mut self) {
        let route=self.prefs.review_routes.iter().find(|r|{
            !self.demo&&!self.is_capture() && matches!(r.page,Page::Artist|Page::Character|Page::Downloads)
                && r.filter.valid()
                && self.route_identity(r.page,r.collection)==Some(r.key)
                && self.prefs.review_positions.iter().any(|(key,id)|*key==r.scope && self.can_display(*id)
                && self.ingest.dashboard.index.data.get(*id).is_some_and(|p|p.review==bdm_infrastructure::catalog::projection::inventory::PENDING))
        }).cloned();
        if let Some(r) = route {
            self.navigate(r.page);
            self.gallery = true;
            self.context = r.collection;
            self.browse.start_transient();
            r.filter.apply(self);
        } else {
            self.open_global_gallery(Some(2));
        }
        self.surface.back_home = true;
        self.media_review.session.start_on_gallery = true;
    }

    fn collection_filter_key(&self) -> Option<u64> {
        if self.demo || self.is_capture() {
            return None;
        }
        let id = self.context?;
        let c = self.library.collection(self.prefs.page, id)?;
        let key = match self.prefs.page {
            // Preserve existing artist keys, including shared Booru identities.
            Page::Artist if !self.library.is_query(id) => {
                egui::Id::new((&self.catalog.path, c.provider.key() == "pixiv", &c.tag))
            }
            // Character homonyms from different providers can have distinct roots.
            Page::Character => {
                egui::Id::new((&self.catalog.path, "character", c.provider.key(), &c.tag))
            }
            _ => return None,
        };
        Some(key.value())
    }
    pub(crate) fn remember_collection_filter(&mut self) {
        if self.gallery && !self.browse.transient {
            if let Some(key) = self.collection_filter_key() {
                let filter = Filter::current(self);
                if filter.valid() {
                    self.prefs.collection_filters.insert(key, filter);
                }
            }
        }
    }

    pub(crate) fn park_browse(&mut self) {
        self.remember_collection_filter();
        let filter = Filter::current(self);
        self.surface.leave_gallery();
        self.browse.clear_range();
        let transient = std::mem::take(&mut self.browse.transient);
        if !self.gallery || transient {
            self.browse.restore_scroll = None;
            return;
        }
        let scope = (self.prefs.page, self.context);
        self.browse.parked.retain(|v| v.scope != scope);
        if self.browse.parked.len() >= MAX_PARKED {
            self.browse.parked.remove(0);
        }
        let view = Parked {
            scope,
            filter,
            page: self.page_number,
            selection: std::mem::take(&mut self.selected_media),
            scroll: self.browse.restore_scroll.unwrap_or(self.browse.scroll),
        };
        self.browse.parked.push(view);
        self.browse.restore_scroll = None;
    }
    pub(crate) fn resume_browse(&mut self) {
        self.browse.transient = false;
        self.surface.leave_gallery();
        self.sort = 0;
        self.surface.extra = Default::default();
        let scope = (self.prefs.page, self.context);
        self.browse.scroll = 0.0;
        self.browse.restore_scroll = Some(0.0);
        if let Some(i) = self.browse.parked.iter().position(|v| v.scope == scope) {
            let view = self.browse.parked.remove(i);
            view.filter.apply(self);
            self.page_number = view.page;
            self.selected_media = view.selection;
            self.browse.restore_scroll = Some(view.scroll);
        } else if let Some(saved) = self
            .collection_filter_key()
            .and_then(|key| self.prefs.collection_filters.get(&key).cloned())
        {
            saved.apply(self);
        }
    }
    pub(super) fn bind_range_page(&mut self, visible: &[GalleryCard]) {
        let scope = (self.prefs.page, self.context);
        if self.browse.range.as_ref().is_some_and(|p| {
            p.scope == scope
                && p.page == self.page_number
                && p.filter.query == self.query
                && p.filter.review == self.review_filter
                && p.filter.source == self.source_filter
                && p.filter.minimum == self.minimum_only
                && p.filter.sort == self.sort
                && p.ids.iter().copied().eq(visible.iter().map(|m| m.id))
        }) {
            return;
        }
        self.browse.range = Some(RangePage {
            scope,
            page: self.page_number,
            filter: Filter::current(self),
            ids: visible.iter().map(|m| m.id).collect(),
            anchor: None,
        });
    }
    pub(super) fn card_selection(&mut self, id: usize, shift: bool, select: bool) {
        if let Some(page) = &mut self.browse.range {
            let Some(end) = page.ids.iter().position(|&i| i == id) else {
                return;
            };
            if shift {
                if let Some(start) = page.anchor {
                    self.selected_media
                        .extend(page.ids[start.min(end)..=start.max(end)].iter().copied());
                    return;
                }
            }
            page.anchor = Some(end);
        }
        if select || shift {
            self.selected_media.insert(id);
        } else {
            self.selected_media.remove(&id);
        }
    }

    fn save_filter(&mut self) -> bool {
        let f = Filter::current(self);
        let saved = &mut self.prefs.gallery_bookmarks;
        if !f.valid() || saved.len() >= MAX_BOOKMARKS || saved.contains(&f) {
            return false;
        }
        saved.push(f);
        true
    }
    pub(super) fn filter_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("常用筛选", |ui| {
            let f = Filter::current(self);
            if ui
                .add_enabled(
                    f.valid()
                        && self.prefs.gallery_bookmarks.len() < MAX_BOOKMARKS
                        && !self.prefs.gallery_bookmarks.contains(&f),
                    egui::Button::new("保存当前筛选"),
                )
                .on_hover_text("仅保存在本机，最多 8 个；不保存选中的图片")
                .clicked()
            {
                self.save_filter();
                ui.close_menu();
            }
            let mut apply = None;
            let mut remove = None;
            for (i, entry) in self.prefs.gallery_bookmarks.iter().enumerate() {
                ui.horizontal(|ui| {
                    let label = entry.label();
                    if ui
                        .add_sized([180., 24.], egui::Button::new(&label).truncate())
                        .on_hover_text(label)
                        .clicked()
                    {
                        apply = Some(i);
                    }
                    if ui.small_button("移除").clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = apply {
                self.prefs.gallery_bookmarks[i].clone().apply(self);
                self.page_number = 0;
                self.browse.clear_range();
                self.browse.restore_scroll = Some(0.0);
                ui.close_menu();
            } else if let Some(i) = remove {
                self.prefs.gallery_bookmarks.remove(i);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn saved_predicates_roundtrip_without_materializing_a_selection() {
        let mut app = BdmApp::from_preferences(Default::default(), true, None);
        app.review_filter = 1;
        app.sort = 1;
        app.selected_media.insert(99999);
        let expected = app
            .filtered_media()
            .into_iter()
            .map(|m| m.id)
            .collect::<Vec<_>>();
        assert!(!expected.is_empty() && expected.len() < app.library.media.len());
        assert!(app.save_filter());
        assert!(!app.save_filter());
        let json = serde_json::to_string(&app.prefs).unwrap();
        assert!(!json.contains("99999"));
        let mut restored =
            BdmApp::from_preferences(serde_json::from_str(&json).unwrap(), true, None);
        restored.prefs.gallery_bookmarks[0]
            .clone()
            .apply(&mut restored);
        assert!(restored
            .filtered_media()
            .into_iter()
            .map(|m| m.id)
            .eq(expected));
        assert!(restored.selected_media.is_empty());
        let mut malformed = vec![
            Filter {
                source: usize::MAX,
                ..Default::default()
            },
            Filter {
                query: "蓝".repeat(513),
                ..Default::default()
            },
        ];
        normalize_bookmarks(&mut malformed);
        assert!(malformed.is_empty());
    }

    #[test]
    fn shift_adds_only_frozen_page_order_invalidated_by_query_order_or_delta() {
        let mut app = BdmApp::from_preferences(Default::default(), true, None);
        let template = GalleryCard::from(&app.library.media[0]);
        let make = |order: &[usize]| {
            order
                .iter()
                .map(|&id| GalleryCard { id, ..template })
                .collect::<Vec<_>>()
        };
        let cards = make(&[11, 1, 24, 8, 4]);
        app.bind_range_page(&cards);
        app.card_selection(1, false, true);
        app.card_selection(4, true, true);
        assert_eq!(app.selected_media, BTreeSet::from([1, 24, 8, 4]));
        app.selected_media.clear();
        app.bind_range_page(&make(&[1, 8, 24, 4]));
        app.card_selection(4, true, true);
        assert_eq!(app.selected_media, BTreeSet::from([4]));
        app.query = "different".into();
        app.bind_range_page(&make(&[1, 8, 24, 4]));
        app.card_selection(1, true, true);
        assert_eq!(app.selected_media, BTreeSet::from([1, 4]));
        app.browse.changed(std::iter::once(8));
        app.bind_range_page(&make(&[1, 8, 24, 4]));
        app.card_selection(4, true, true);
        assert_eq!(app.selected_media, BTreeSet::from([1, 4]));
    }

    #[test]
    fn dashboard_all_and_status_destinations_have_different_reopen_semantics() {
        let mut app = BdmApp::from_preferences(Default::default(), true, None);
        app.open_global_gallery(None);
        app.query = "mountain".into();
        app.selected_media.insert(8);
        app.navigate(Page::Dashboard);
        app.open_global_gallery(None);
        assert_eq!(app.query, "mountain");
        assert!(app.selected_media.contains(&8));
        app.navigate(Page::Dashboard);
        app.open_global_gallery(Some(2));
        assert!(app.selected_media.is_empty());
        assert!(app.query.is_empty());
        assert_eq!(app.review_filter, 2);
    }

    #[test]
    fn first_visit_is_clean_and_persisted_collection_filters_survive_reset_and_restart() {
        fn with_artists(prefs: crate::model::Preferences) -> BdmApp {
            let mut app = BdmApp::from_preferences(prefs, false, None);
            app.library = crate::model::Library::demo();
            app.catalog.path = Some("temp-filter-catalog.sqlite3".into());
            app.navigate(Page::Artist);
            app
        }
        let mut app = with_artists(Default::default());
        app.enter_collection_gallery(0);
        app.review_filter = 2;
        app.query = "scenery".into();
        app.source_filter = 1;
        app.minimum_only = true;
        app.surface.extra.caption = 3;
        app.enter_collection_gallery(1);
        assert_eq!(Filter::current(&app), Filter::default());
        app.review_filter = 1;
        app.surface.extra.aesthetic = 2;
        app.enter_collection_gallery(0);
        assert_eq!(app.review_filter, 2);
        assert_eq!(app.surface.extra.caption, 3);
        assert_eq!(app.query, "scenery");
        app.clear_gallery_filters();
        app.navigate(Page::Dashboard);
        app.open_global_gallery(Some(2));
        app.navigate(Page::Artist);
        let saved = serde_json::to_string(&app.prefs).unwrap();
        let mut next = with_artists(serde_json::from_str(&saved).unwrap());
        next.enter_collection_gallery(0);
        assert_eq!(Filter::current(&next), Filter::default());
        next.enter_collection_gallery(1);
        assert_eq!(next.review_filter, 1);
        assert_eq!(next.surface.extra.aesthetic, 2);
        next.navigate(Page::Artist);
        next.catalog.path = Some("another-catalog.sqlite3".into());
        next.browse = Default::default();
        next.enter_collection_gallery(1);
        assert_eq!(Filter::current(&next), Filter::default());
    }

    #[test]
    fn character_filters_survive_restart_and_do_not_leak_to_namesakes() {
        use bdm_domain::sources::SourceProvider;
        fn library(prefs: crate::model::Preferences) -> BdmApp {
            let mut app = BdmApp::from_preferences(prefs, false, None);
            app.library = crate::model::Library::demo();
            app.library.characters[0].tag = app.library.artists[0].tag.clone();
            app.library.characters[1].tag = app.library.artists[0].tag.clone();
            app.library.characters[1].provider = SourceProvider::Gelbooru;
            app.catalog.path = Some("filter-test.sqlite3".into());
            app
        }
        let mut app = library(Default::default());
        app.navigate(Page::Artist);
        app.enter_collection_gallery(0);
        app.review_filter = 1;
        app.navigate(Page::Character);
        app.enter_collection_gallery(0);
        assert_eq!(Filter::current(&app), Filter::default());
        app.review_filter = 2;
        app.surface.extra.caption = 3;
        app.enter_collection_gallery(1);
        assert_eq!(Filter::current(&app), Filter::default());
        app.review_filter = 8;
        app.navigate(Page::Dashboard);
        let saved = serde_json::to_string(&app.prefs).unwrap();
        assert!(saved.contains("artist_filters"));
        let mut next = library(serde_json::from_str(&saved).unwrap());
        next.navigate(Page::Character);
        next.enter_collection_gallery(0);
        assert_eq!(next.review_filter, 2);
        assert_eq!(next.surface.extra.caption, 3);
        next.enter_collection_gallery(1);
        assert_eq!(next.review_filter, 8);
        next.navigate(Page::Artist);
        next.enter_collection_gallery(0);
        assert_eq!(next.review_filter, 1);
    }

    #[test]
    fn dashboard_continue_follows_the_last_review_not_the_last_gallery() {
        use bdm_infrastructure::catalog::projection::inventory::{Photo, PENDING};
        let mut app = BdmApp::from_preferences(Default::default(), false, None);
        app.library = crate::model::Library::demo();
        app.catalog.path = Some("route-test.sqlite3".into());
        app.navigate(Page::Artist);
        app.enter_collection_gallery(0);
        app.query = "mountain".into();
        app.surface.extra.caption = 3;
        app.sort = 1;
        app.prefs.review_positions.push((123, 12));
        app.remember_review_route(123);
        app.navigate(Page::Dashboard);
        app.open_global_gallery(Some(1));
        app.navigate(Page::Dashboard);
        let saved = serde_json::to_string(&app.prefs).unwrap();
        let mut app = BdmApp::from_preferences(serde_json::from_str(&saved).unwrap(), false, None);
        app.library = crate::model::Library::demo();
        app.catalog.path = Some("route-test.sqlite3".into());
        app.ingest.dashboard.index.data.photos.push(Photo {
            id: 12,
            review: PENDING,
            ..Default::default()
        });
        app.continue_dashboard_review();
        assert_eq!(app.context, Some(0));
        assert_eq!(app.query, "mountain");
        assert_eq!((app.surface.extra.caption, app.sort), (3, 1));
        assert!(app.surface.back_home && app.media_review.session.start_on_gallery);
        app.navigate(Page::Dashboard);
        app.sfw = true;
        app.continue_dashboard_review();
        assert_eq!(app.context, None);
        assert_eq!(app.review_filter, 2);
        assert!(app.sfw);
    }

    #[test]
    fn parked_views_are_scoped_bounded_and_do_not_restore_changed_ids() {
        let mut app = BdmApp::from_preferences(Default::default(), true, None);
        app.navigate(Page::Artist);
        app.enter_collection_gallery(0);
        app.query = "specific".into();
        app.page_number = 2;
        app.browse.restore_scroll = None;
        app.browse.scroll = 367.0;
        app.selected_media.extend([1, 7]);
        app.navigate(Page::Settings);
        app.browse.changed(std::iter::once(1));
        app.navigate(Page::Character);
        app.enter_collection_gallery(0);
        assert!(app.selected_media.is_empty());
        assert!(app.query.is_empty());
        app.navigate(Page::Artist);
        app.enter_collection_gallery(0);
        assert_eq!(app.query, "specific");
        assert_eq!(app.browse.restore_scroll, Some(367.));
        assert_eq!(app.page_number, 2);
        assert_eq!(app.selected_media, BTreeSet::from([7]));
        app.navigate(Page::Settings);
        app.reset_catalog_projection();
        app.navigate(Page::Artist);
        app.enter_collection_gallery(0);
        assert!(app.selected_media.is_empty());
        assert!(app.query.is_empty());
        for scope in 0..12 {
            app.enter_collection_gallery(scope);
            app.park_browse();
        }
        assert_eq!(app.browse.parked.len(), MAX_PARKED);
    }
}

#[cfg(test)]
mod independent_scope_probe {
    use super::*;
    #[test]
    fn normal_dashboard_scope_survives_one_preset_excursion() {
        let mut app = BdmApp::from_preferences(Default::default(), true, None);
        app.open_global_gallery(None); // dashboard "图片"/"查看全部图片"
        app.query = "mountain".into();
        app.source_filter = 1;
        app.page_number = 2;
        app.selected_media.insert(7);
        app.browse.restore_scroll = Some(253.0);
        app.navigate(Page::Dashboard);
        app.open_global_gallery(Some(2)); // dashboard "待审核"
        assert_eq!(app.review_filter, 2);
        assert!(app.query.is_empty());
        assert!(app.selected_media.is_empty());
        assert_eq!(app.browse.restore_scroll, Some(0.0));
        app.navigate(Page::Dashboard);
        app.open_global_gallery(None); // ordinary entry again
        eprintln!(
            "result preset={} query={:?} source={} page={} selection_present={} scroll={:?}",
            app.review_filter,
            app.query,
            app.source_filter,
            app.page_number,
            app.selected_media.contains(&7),
            app.browse.restore_scroll
        );
        assert_eq!(
            (
                app.review_filter,
                app.query.as_str(),
                app.source_filter,
                app.page_number,
                app.selected_media.contains(&7),
                app.browse.restore_scroll
            ),
            (0, "mountain", 1, 2, true, Some(253.0))
        );
    }
}
