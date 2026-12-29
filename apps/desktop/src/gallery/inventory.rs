//! A read-only summary shared by the three landing pages. No file stats,
//! image decoding, SQLite scans or collection joins in the repaint loop.
use crate::{
    app::BdmApp,
    model::{Library, Page},
};
use bdm_infrastructure::catalog::{
    projection::inventory::{Inventory, Photo, Usage, KEPT, PENDING, REJECTED},
    SqliteCatalog,
};
use eframe::egui;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Counts {
    pub total: usize,
    pub review: [usize; 4],
    pub today: usize,
    pub tags: [usize; 3],
    pub captions: [usize; 3],
    pub scored: usize,
    pub cover: Option<usize>,
    pub safe_cover: Option<usize>,
    pub safe: usize,
}

impl Counts {
    pub fn add(&mut self, p: &Photo) {
        self.total += 1;
        self.review[p.review as usize] += 1;
        self.today += usize::from(p.today && p.review != PENDING);
        if p.review == KEPT {
            self.tags[p.tags as usize] += 1;
            self.captions[p.caption as usize] += 1;
            self.scored += usize::from(p.score.is_some());
        }
        self.cover = self.cover.max(Some(p.id));
        if p.general {
            self.safe += 1;
            self.safe_cover = self.safe_cover.max(Some(p.id));
        }
    }
    pub fn kept(self) -> usize {
        self.review[KEPT as usize]
    }
}

type Reply<T> = Receiver<Result<T, String>>;

#[derive(Default)]
pub(crate) struct Index {
    pub data: Inventory,
    pub totals: Counts,
    pub public: Counts,
    pub stocks: BTreeMap<(u8, usize), Counts>,
    pub usage: Option<Usage>,
    pub error: Option<String>,
    pub ready: bool,
    pub revision: u64,
    pub stale: BTreeSet<usize>,
    path: Option<PathBuf>,
    pending: Option<Reply<Inventory>>,
    sizes: Option<Reply<Usage>>,
    dirty: bool,
    next_check: Option<Instant>,
    measured: Option<Instant>,
}

impl Index {
    pub fn stock(&self, page: Page, id: usize) -> Counts {
        self.stocks
            .get(&(page as u8, id))
            .copied()
            .unwrap_or_default()
    }

    pub fn invalidate(&mut self) {
        self.dirty = true;
        self.error = None;
    }

    pub fn update_review(&mut self, id: usize, keep: bool, rejected: bool) {
        if let Some(p) = self.data.get_mut(id) {
            p.review = if rejected {
                REJECTED
            } else if keep {
                KEPT
            } else {
                PENDING
            };
            p.today = true;
            self.revision = self.revision.wrapping_add(1);
        }
        self.invalidate();
    }

    fn install(&mut self, raw: Inventory, lib: &Library, demo: bool) {
        self.data = raw;
        self.totals = Counts::default();
        self.public = Counts::default();
        for p in &self.data.photos {
            self.totals.add(p);
            if p.general {
                self.public.add(p);
            }
        }
        self.stocks.clear();
        let mut artists = BTreeMap::<&str, Vec<usize>>::new();
        for artist in &lib.artists {
            if artist.provider.key() != "pixiv" {
                artists.entry(&artist.tag).or_default().push(artist.id);
            }
        }
        for page in [Page::Artist, Page::Character, Page::Downloads] {
            for c in lib.collections(page).iter() {
                let mut summary = Counts::default();
                let ids =
                    if page == Page::Artist && c.provider.key() != "pixiv" && !lib.is_query(c.id) {
                        artists
                            .get(c.tag.as_str())
                            .map(Vec::as_slice)
                            .unwrap_or(std::slice::from_ref(&c.id))
                    } else {
                        std::slice::from_ref(&c.id)
                    };
                if demo {
                    let scope = ids.iter().copied().collect();
                    for m in lib.associated(page, &scope) {
                        if let Some(p) = self.data.get(m.id) {
                            summary.add(p)
                        }
                    }
                } else {
                    let mut seen = BTreeSet::new();
                    for id in ids.iter().filter_map(|k| self.data.links.get(k)).flatten() {
                        if ids.len() > 1 && !seen.insert(*id) {
                            continue;
                        }
                        if let Some(p) = self.data.get(*id) {
                            summary.add(p)
                        }
                    }
                }
                self.stocks.insert((page as u8, c.id), summary);
            }
        }
        self.revision = self.revision.wrapping_add(1);
        self.ready = true;
        self.stale.clear();
        self.next_check = Some(Instant::now() + Duration::from_secs(300));
    }

    fn sample(&mut self, lib: &Library, deleted: &BTreeSet<usize>) {
        if self.ready && !self.dirty && self.data.photos.len() == lib.media.len() {
            return;
        }
        let mut data = Inventory::default();
        for m in &lib.media {
            data.photos.push(Photo {
                id: m.id,
                width: m.width as u32,
                height: m.height as u32,
                review: if deleted.contains(&m.id) {
                    REJECTED
                } else if m.keep {
                    KEPT
                } else {
                    PENDING
                },
                tags: u8::from(m.optimized),
                caption: u8::from(m.caption),
                score: Some(f32::from(m.rating) * 2.0),
                sources: (m.id % 2 + 1) as u8,
                general: true,
                ..Default::default()
            });
        }
        data.photos.sort_by_key(|p| p.id);
        self.dirty = false;
        self.install(data, lib, true);
    }

    fn poll(&mut self, ctx: &egui::Context, path: PathBuf, lib: &Library, home: bool) {
        if self.path.as_ref() != Some(&path) {
            *self = Self {
                path: Some(path.clone()),
                ..Self::default()
            };
        }
        if let Some(rx) = &self.sizes {
            match rx.try_recv() {
                Ok(Ok(usage)) => {
                    self.usage = Some(usage);
                    self.sizes = None;
                }
                Err(TryRecvError::Empty) => {}
                _ => {
                    self.sizes = None;
                    self.measured = None;
                }
            }
        }
        if let Some(rx) = &self.pending {
            let result = match rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err("库存统计线程结束".into()),
                Ok(result) => result,
            };
            self.pending = None;
            if !self.dirty {
                match result {
                    Ok(data) => self.install(data, lib, false),
                    Err(error) => self.error = Some(error),
                }
            }
        }
        if home
            && self.sizes.is_none()
            && self
                .measured
                .is_none_or(|t| t.elapsed() > Duration::from_secs(300))
        {
            self.refresh_usage(ctx);
        }
        if self.ready && !self.dirty && self.next_check.is_some_and(|t| t > Instant::now())
            || self.error.is_some()
        {
            return;
        }
        self.dirty = false;
        let repaint = ctx.clone();
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        std::thread::spawn(move || {
            let result = SqliteCatalog::connect_existing_metadata(&path, true)
                .map_err(|e| e.to_string())
                .and_then(|repo| repo.desktop_inventory().map_err(|e| e.to_string()));
            let _ = tx.send(result);
            repaint.request_repaint();
        });
    }

    pub fn refresh_usage(&mut self, ctx: &egui::Context) {
        let Some(path) = self.path.clone() else {
            return;
        };
        if self.sizes.is_some() {
            return;
        }
        let repaint = ctx.clone();
        let (tx, rx) = mpsc::channel();
        self.measured = Some(Instant::now());
        self.sizes = Some(rx);
        std::thread::spawn(move || {
            let result = SqliteCatalog::connect_existing_metadata(&path, true)
                .map_err(|e| e.to_string())
                .and_then(|repo| repo.desktop_usage(&path).map_err(|e| e.to_string()));
            let _ = tx.send(result);
            repaint.request_repaint();
        });
    }
}

impl BdmApp {
    pub(crate) fn poll_inventory(&mut self, ctx: &egui::Context) {
        if self.demo || self.is_capture() || self.catalog.path.is_none() {
            self.ingest
                .dashboard
                .index
                .sample(&self.library, &self.pending_deletion);
        } else if let Some(path) = self.catalog.path.clone() {
            self.ingest.dashboard.index.poll(
                ctx,
                path,
                &self.library,
                self.prefs.page == Page::Dashboard,
            );
        }
    }
    pub(crate) fn can_display(&self, id: usize) -> bool {
        if !self.sfw || self.demo || self.is_capture() {
            return true;
        }
        let index = &self.ingest.dashboard.index;
        if index.stale.contains(&id) {
            return false;
        }
        let Some(p) = index.data.get(id).filter(|p| p.general) else {
            return false;
        };
        self.ingest.stored.get(&id).is_none_or(|m| {
            m.sha256
                .get(..16)
                .and_then(|s| u64::from_str_radix(s, 16).ok())
                == Some(p.stamp)
                && m.post.id > 0
                && matches!(m.post.rating.to_lowercase().as_str(), "g" | "general")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stock_tabs_use_local_stock_even_when_the_cover_is_hidden() {
        use crate::gallery::surface::StockView;
        let mut app = BdmApp::from_preferences(Default::default(), false, None);
        app.library = Library::demo();
        app.library.artists.truncate(2);
        app.library.characters.truncate(2);
        app.sfw = true;
        let mut raw = Inventory::default();
        raw.photos.push(Photo {
            id: 1,
            review: PENDING,
            general: false,
            ..Default::default()
        });
        raw.links.insert(0, vec![1]);
        app.ingest.dashboard.index.install(raw, &app.library, false);
        let ids = |app: &BdmApp| app.stock_cards("").iter().map(|c| c.id).collect::<Vec<_>>();
        for (page, query) in [
            (Page::Artist, "sample artist b"),
            (Page::Character, "sample character b"),
        ] {
            app.navigate(page);
            assert_eq!(ids(&app), vec![0]);
            assert!(app.stock_cards(query).is_empty());
            app.surface.stock_view = StockView::Missing;
            assert_eq!(ids(&app), vec![1]);
            assert_eq!(app.stock_cards(query).len(), 1);
            app.enter_collection_gallery(1);
            assert_eq!(app.surface.stock_view, StockView::Missing);
            app.open_stock(page, 0);
            assert_eq!(ids(&app), vec![1, 0]);
            app.navigate(page);
            assert_eq!(ids(&app), vec![0]);
        }
    }

    #[test]
    fn safe_mode_fails_closed_during_load_and_changes_and_never_hides_totals() {
        let mut app = BdmApp::from_preferences(Default::default(), false, None);
        app.sfw = true;
        assert!(!app.can_display(1));
        let mut raw = Inventory::default();
        for id in 1..=4 {
            raw.photos.push(Photo {
                id,
                review: KEPT,
                general: id == 1,
                ..Default::default()
            });
        }
        raw.links.insert(0, vec![1, 2, 3, 4]);
        app.library = Library::demo();
        app.ingest.dashboard.index.install(raw, &app.library, false);
        assert!(app.can_display(1));
        assert!(!app.can_display(2));
        assert!(!app.can_display(5));
        let stock = app.ingest.dashboard.index.stock(Page::Artist, 0);
        assert_eq!((stock.kept(), stock.safe_cover), (4, Some(1)));
        app.ingest.dashboard.index.stale.insert(1);
        assert!(!app.can_display(1));
        app.sfw = false;
        assert!(app.can_display(2));
        app.sfw = true;
        assert!(!app.can_display(2));
    }

    #[test]
    fn review_offers_only_finished_artists_before_stock_refresh() {
        let mut app = BdmApp::from_preferences(Default::default(), false, None);
        app.library = Library::demo();
        app.library.queries.clear();
        let mut raw = Inventory::default();
        for id in 1..=5 {
            raw.photos.push(Photo {
                id,
                review: if id == 5 { KEPT } else { PENDING },
                ..Default::default()
            });
        }
        raw.links.insert(1, vec![1, 2]);
        raw.links.insert(2, vec![3, 4]);
        raw.links.insert(3, vec![5]);
        app.ingest.dashboard.index.install(raw, &app.library, false);
        let changed = BTreeSet::from([1, 2, 3]);
        app.ingest.dashboard.index.update_review(1, true, false);
        app.ingest.dashboard.index.update_review(3, true, false);
        assert!(app.completed_artists(&changed).is_empty());
        app.ingest.dashboard.index.update_review(2, false, true);
        assert_eq!(app.completed_artists(&changed), BTreeSet::from([1]));
        app.ingest.dashboard.index.update_review(1, false, true);
        assert!(app.completed_artists(&changed).is_empty());
    }

    #[test]
    fn thresholds_count_kept_distinct_members_for_both_pages() {
        let mut lib = Library::demo();
        lib.artists[1].tag = lib.artists[0].tag.clone();
        let mut raw = Inventory::default();
        for id in 1..=80 {
            raw.photos.push(Photo {
                id,
                review: if id <= 45 {
                    KEPT
                } else if id == 80 {
                    REJECTED
                } else {
                    PENDING
                },
                tags: u8::from(id <= 30),
                ..Default::default()
            });
        }
        raw.links.insert(0, (1..=80).collect());
        raw.links.insert(1, (15..=60).collect());
        let mut index = Index::default();
        for kept in [45, 50, 49] {
            for p in &mut raw.photos[..50] {
                p.review = if p.id <= kept { KEPT } else { PENDING };
            }
            index.install(raw.clone(), &lib, false);
            for page in [Page::Artist, Page::Character] {
                let stock = index.stock(page, 0);
                assert_eq!((stock.total, stock.kept(), stock.tags[1]), (80, kept, 30));
                assert_eq!(stock.kept() >= 50, kept == 50);
                assert!(stock.kept() >= 20);
                let mut app = BdmApp::from_preferences(Default::default(), false, None);
                app.library = Library::demo();
                app.library.artists[1].tag = app.library.artists[0].tag.clone();
                app.ingest
                    .dashboard
                    .index
                    .install(raw.clone(), &app.library, false);
                for n in [20, 50] {
                    app.query = "leftover".into();
                    app.page_number = 88;
                    app.open_stock(page, n);
                    assert!(app.query.is_empty());
                    assert_eq!(app.page_number, 0);
                    let expected = app
                        .library
                        .gallery_cards(page, "")
                        .iter()
                        .filter(|c| index.stock(page, c.id).kept() >= n)
                        .count();
                    assert_eq!(app.stock_cards("").len(), expected);
                }
            }
        }
    }
}
