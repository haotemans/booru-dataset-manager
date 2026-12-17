//! Compact ID directories provide direct rank seeks without deep OFFSET.
//! Full media/artifact data is bounded to the working window and the single
//! open review. Never use cache contents as authority for a bulk operation.
use crate::{
    app::{BdmApp, Dialog},
    model::Media,
};
use bdm_infrastructure::catalog::{
    projection::{DesktopMedia, GalleryQuery},
    SqliteCatalog,
};
use eframe::egui;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};

pub(crate) const LIMIT: usize = 256;
type Rank = (i64, usize);
type Window = (usize, usize, usize, Vec<Media>);
struct Pending {
    query: GalleryQuery,
    cancel: Arc<AtomicBool>,
    reply: Receiver<Result<Vec<Rank>, String>>,
    changed: BTreeSet<usize>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(crate) struct Pages {
    pub(crate) active: Arc<Vec<usize>>,
    results: Option<(GalleryQuery, Vec<Rank>)>,
    pending: Option<Pending>,
    debounce: Option<Instant>,
    jump: String,
}

fn patch(
    repo: &SqliteCatalog,
    query: &GalleryQuery,
    results: &mut Vec<Rank>,
    ids: &BTreeSet<usize>,
) -> Result<(), String> {
    let mut replacements = Vec::new();
    let keys: Vec<_> = ids.iter().copied().collect();
    for chunk in keys.chunks(LIMIT) {
        replacements.extend(
            repo.gallery_search_rows(query, Some(&chunk.iter().copied().collect()))
                .map_err(|e| e.to_string())?,
        );
    }
    if query.area || query.rating {
        results.retain(|(_, id)| !ids.contains(id));
    } else {
        for &id in ids {
            if let Ok(index) = results.binary_search(&(0, id)) {
                results.remove(index);
            }
        }
    }
    for key in replacements {
        if let Err(index) = results.binary_search(&key) {
            results.insert(index, key);
        }
    }
    Ok(())
}

impl Pages {
    pub(crate) fn from_ids(active: Vec<usize>) -> Self {
        Self {
            active: Arc::new(active),
            ..Default::default()
        }
    }
    pub(crate) fn has(&self, id: usize) -> bool {
        self.active.binary_search(&id).is_ok()
    }
    pub(crate) fn patch_directory(
        &mut self,
        repo: &SqliteCatalog,
        rows: &BTreeMap<usize, Option<DesktopMedia>>,
    ) -> Result<bool, String> {
        if rows.is_empty() {
            return Ok(false);
        }
        let changed = rows.keys().copied().collect::<BTreeSet<_>>();
        if let Some((query, results)) = &mut self.results {
            patch(repo, query, results, &changed)?;
        }
        if let Some(pending) = &mut self.pending {
            pending.changed.extend(changed);
            if pending.changed.len() > 4096 {
                self.pending = None;
            }
        }
        let mut membership_changed = false;
        for (&id, row) in rows {
            match (self.active.binary_search(&id), row.is_some()) {
                (Ok(i), false) => {
                    Arc::make_mut(&mut self.active).remove(i);
                    membership_changed = true;
                }
                (Err(i), true) => {
                    Arc::make_mut(&mut self.active).insert(i, id);
                    membership_changed = true;
                }
                _ => {}
            }
        }
        Ok(membership_changed)
    }

    fn len(&self) -> usize {
        self.results
            .as_ref()
            .map_or(self.active.len(), |(_, r)| r.len())
    }

    fn window_ids(&self, start: usize, size: usize, ascending: bool) -> Vec<usize> {
        let n = self.len();
        (start..(start + size).min(n))
            .map(|pos| {
                let i = if ascending { pos } else { n - 1 - pos };
                match &self.results {
                    Some((_, r)) => r[i].1,
                    None => self.active[i],
                }
            })
            .collect()
    }

    fn ordered(&self, ascending: bool) -> Vec<usize> {
        self.window_ids(0, self.len(), ascending)
    }

    pub(super) fn debounce(&mut self) {
        self.debounce = Some(Instant::now());
    }
}

impl BdmApp {
    pub(crate) fn pager_repo(&mut self) -> Result<SqliteCatalog, String> {
        self.check_catalog_identity()?;
        SqliteCatalog::connect_existing(self.catalog.path.as_deref().ok_or("请先打开图库")?, true)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn cache_rows(&mut self, ids: &[usize]) -> Result<(), String> {
        if self.ingest.pages.is_none() || ids.is_empty() {
            return Ok(());
        }
        let missing: BTreeSet<_> = ids
            .iter()
            .copied()
            .filter(|id| !self.ingest.stored.contains_key(id))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let repo = self.pager_repo()?;
        let rows = repo.desktop_rows(&missing).map_err(|e| e.to_string())?;
        self.check_catalog_identity()?;
        if rows.values().any(Option::is_none) {
            return Err("图库已变化，正在重新同步。".into());
        }
        if self.ingest.stored.len() + missing.len() > LIMIT {
            let mut keep: BTreeSet<_> = ids.iter().copied().collect();
            if let Some(Dialog::Media(id)) = self.dialog {
                keep.insert(id);
            }
            let evict: Vec<_> = self
                .ingest
                .stored
                .keys()
                .copied()
                .filter(|id| !keep.contains(id))
                .collect();
            for id in evict {
                self.ingest.stored.remove(&id);
                self.ingest.source_providers.remove(&id);
                self.invalidate_review_texture(id);
                self.workflows.annotation_details.remove(&id);
            }
            self.workflows
                .artifacts
                .retain(|(id, _), _| keep.contains(id));
            self.library.media.retain(|m| keep.contains(&m.id));
            self.tags.invalidate();
        }
        self.cache_projection(rows);
        Ok(())
    }

    pub(crate) fn cache_projection(&mut self, rows: BTreeMap<usize, Option<DesktopMedia>>) {
        // Cache fills are not delta events and must not enqueue filesystem checks.
        for (id, row) in rows {
            let Some(row) = row else { continue };
            let mut media = self.media_row(&row.stored);
            for a in row.artifacts {
                match a.kind.as_str() {
                    "tags" => media.optimized = a.is_generated_output(),
                    "caption" => media.caption = a.is_generated_output(),
                    _ => {}
                }
                self.workflows.artifacts.insert((id, a.kind.clone()), a);
            }
            if let Some(details) = row.details {
                self.workflows.annotation_details.insert(id, details);
            }
            if !row.providers.is_empty() {
                self.ingest.source_providers.insert(id, row.providers);
            }
            self.ingest.stored.insert(id, row.stored);
            match self.library.media.binary_search_by_key(&id, |m| m.id) {
                Ok(i) => self.library.media[i] = media,
                Err(i) => self.library.media.insert(i, media),
            }
        }
    }

    pub(crate) fn collection_window(&mut self, ids: &[usize]) -> Result<(), String> {
        if self.ingest.pages.is_none() {
            return Ok(());
        }
        let mut repo = None;
        let mut covers = Vec::new();
        for &id in ids {
            if !self.ingest.collection_summaries.contains_key(&id) {
                if repo.is_none() {
                    repo = Some(self.pager_repo()?);
                }
                let pair = repo
                    .as_ref()
                    .unwrap()
                    .gallery_summary(id)
                    .map_err(|e| e.to_string())?;
                self.ingest.collection_summaries.insert(id, pair);
            }
            if let Some(cover) = self.ingest.collection_summaries[&id].1 {
                covers.push(cover);
            }
        }
        self.cache_rows(&covers)
    }

    fn gallery_query(&self) -> GalleryQuery {
        GalleryQuery {
            collection: self.context,
            source: match self.source_filter {
                1 => Some("danbooru"),
                2 => Some("gelbooru"),
                _ => None,
            },
            tokens: self
                .query
                .split_whitespace()
                .map(str::to_lowercase)
                .collect(),
            review: self.review_filter,
            minimum: self.minimum_only,
            area: self.sort == 2,
            rating: self.sort == 3,
        }
    }

    /// Filter scans run on a read-only connection, never the UI thread.
    /// Replay IDs arriving during a scan before installing its rank list.
    fn prepare_results(&mut self, ctx: &egui::Context) -> Result<bool, String> {
        let query = self.gallery_query();
        let Some(pages) = &mut self.ingest.pages else {
            return Ok(true);
        };
        if pages.pending.as_ref().is_some_and(|p| p.query != query) {
            pages.pending = None;
        }
        if pages.results.as_ref().is_some_and(|(q, _)| *q != query) {
            pages.results = None;
        }
        if query == GalleryQuery::default() || pages.results.is_some() {
            return Ok(true);
        }
        if let Some(since) = pages.debounce {
            if let Some(left) = Duration::from_millis(220).checked_sub(since.elapsed()) {
                ctx.request_repaint_after(left);
                return Ok(false);
            }
            pages.debounce = None;
        }
        if let Some(p) = pages.pending.as_ref() {
            let result = match p.reply.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => return Ok(false),
                Err(TryRecvError::Disconnected) => Err("筛选线程意外结束。".to_owned()),
            };
            let p = pages.pending.take().unwrap();
            let mut result = result?;
            let repo = self.pager_repo()?;
            patch(&repo, &query, &mut result, &p.changed)?;
            self.ingest.pages.as_mut().unwrap().results = Some((query, result));
            return Ok(true);
        }
        let path = self.catalog.path.clone().ok_or("请先打开图库")?;
        let (send, reply) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let ctx = ctx.clone();
        let worker_query = query.clone();
        let stop = cancel.clone();
        std::thread::Builder::new()
            .name("bdm-gallery-index".into())
            .spawn(move || {
                let result = SqliteCatalog::connect_existing(&path, true)
                    .map_err(|e| e.to_string())
                    .and_then(|repo| {
                        repo.gallery_search(&worker_query, stop)
                            .map_err(|e| e.to_string())
                    });
                let _ = send.send(result);
                ctx.request_repaint();
            })
            .map_err(|e| e.to_string())?;
        pages.pending = Some(Pending {
            query,
            cancel,
            reply,
            changed: Default::default(),
        });
        Ok(false)
    }

    /// Never let an incidental extra cached page expand a quality review.
    pub(crate) fn displayed_ids(&self) -> Option<Vec<usize>> {
        let p = self.ingest.pages.as_ref()?;
        let size = self.prefs.page_size.clamp(1, 100);
        if !self.gallery {
            return Some(p.active.iter().rev().take(size).copied().collect());
        }
        let installed = p
            .results
            .as_ref()
            .map(|entry| entry.0.clone())
            .unwrap_or_default();
        if installed != self.gallery_query() || p.pending.is_some() {
            return None;
        }
        let page = self
            .page_number
            .min(p.len().div_ceil(size).saturating_sub(1));
        Some(p.window_ids(page * size, size, self.sort == 1))
    }

    /// The toolbar adds the exact installed result to the current selection.
    /// Never resolve a pending filter against the unfiltered directory.
    pub(super) fn select_gallery_results(&mut self) {
        let Some(pages) = &self.ingest.pages else {
            self.selected_media.extend(self.ordered_gallery_ids());
            return;
        };
        if !self.gallery || pages.pending.is_some() {
            return;
        }
        let query = self.gallery_query();
        let ids = match &pages.results {
            None if query == GalleryQuery::default() => Arc::clone(&pages.active),
            Some((installed, ranks)) if installed == &query => {
                let mut ids: Vec<_> = ranks.iter().map(|&(_, id)| id).collect();
                if query.area || query.rating {
                    ids.sort_unstable();
                }
                ids.dedup();
                Arc::new(ids)
            }
            _ => return,
        };
        self.selected_media.include_directory(ids);
    }

    pub(crate) fn ordered_gallery_ids(&self) -> Vec<usize> {
        if let Some(pages) = &self.ingest.pages {
            if self.gallery {
                pages.ordered(self.sort == 1)
            } else {
                pages.active.iter().rev().copied().collect()
            }
        } else if self.gallery {
            self.filtered_media().iter().map(|m| m.id).collect()
        } else {
            self.library.media.iter().rev().map(|m| m.id).collect()
        }
    }

    pub(crate) fn scoped_gallery_ids(&self, ids: &BTreeSet<usize>) -> Result<Vec<usize>, String> {
        let path = self.catalog.path.as_deref().ok_or("请先打开图库")?;
        SqliteCatalog::connect_existing(path, true)
            .map_err(|e| e.to_string())?
            .gallery_members(ids)
            .map_err(|e| e.to_string())
    }

    pub(super) fn jump_id(&mut self, ui: &mut egui::Ui) {
        let Some(p) = &mut self.ingest.pages else {
            return;
        };
        let edit = ui.add(
            egui::TextEdit::singleline(&mut p.jump)
                .hint_text("图片 ID")
                .desired_width(78.0),
        );
        if ui.button("定位").clicked()
            || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
        {
            let pos = p
                .jump
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|id| match &p.results {
                    Some((_, r)) => r.iter().position(|&(_, i)| i == id),
                    None => p.active.binary_search(&id).ok(),
                });
            if let Some(i) = pos {
                self.page_number =
                    if self.sort == 1 { i } else { p.len() - 1 - i } / self.prefs.page_size.max(1);
                ui.ctx().request_repaint();
            } else {
                self.notify(ui.ctx(), "当前结果中没有该 ID。");
            }
        }
    }

    pub(crate) fn database_window(
        &mut self,
        ctx: &egui::Context,
    ) -> Result<Option<Window>, String> {
        if !self.prepare_results(ctx)? {
            return Ok(None);
        }
        if let Some(id) = self.context {
            self.collection_window(&[id])?;
        }
        let pages = self.ingest.pages.as_ref().unwrap();
        let scope = self.context.map_or(pages.active.len(), |id| {
            self.ingest.collection_summaries[&id].0
        });
        let total = pages.len();
        let size = self.prefs.page_size.clamp(1, 100);
        let page = self.page_number.min(total.div_ceil(size).saturating_sub(1));
        let ids = pages.window_ids(page * size, size, self.sort == 1);
        self.cache_rows(&ids)?;
        let cards = ids
            .into_iter()
            .filter_map(|id| self.review_media(id).cloned())
            .collect();
        Ok(Some((scope, total, page, cards)))
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    fn projection(ids: Vec<usize>) -> BdmApp {
        let mut app = BdmApp::from_preferences(Default::default(), false, None);
        app.gallery = true;
        app.ingest.pages = Some(Pages::from_ids(ids));
        app
    }

    #[test]
    fn full_scope_is_frozen_until_the_next_explicit_select() {
        let mut app = projection(vec![1, 3, 5, 7]);
        app.selected_media.insert(3);
        app.select_gallery_results();
        assert_eq!(app.selected_media, BTreeSet::from([1, 3, 5, 7]));
        assert!(app.selected_media.remove(&5));
        // Insertions must not join either the live selection or a previously
        // inspected set. Incremental removals go through apply_rows.
        let active = Arc::make_mut(&mut app.ingest.pages.as_mut().unwrap().active);
        active.push(9);
        active.remove(1);
        app.apply_rows(BTreeMap::from([(3, None)]), BTreeMap::new());
        assert_eq!(app.selected_media, BTreeSet::from([1, 7]));
        assert!(!app.selected_media.contains(&9));
        app.pending_deletion
            .extend(app.selected_media.iter().copied());
        app.select_gallery_results();
        assert_eq!(app.pending_deletion, BTreeSet::from([1, 7]));
        assert!(app.selected_media.contains(&9));
        assert!(app.selected_media.contains(&5));
    }

    #[test]
    fn rank_order_is_not_identity_and_pending_filters_never_select_the_entire_library() {
        let mut app = projection(vec![1, 3, 5, 7, 9]);
        app.selected_media.insert(1);
        app.sort = 2;
        app.query = "blue".into();
        app.select_gallery_results();
        assert_eq!(app.selected_media, BTreeSet::from([1]));
        let query = app.gallery_query();
        app.ingest.pages.as_mut().unwrap().results = Some((query, vec![(10, 7), (20, 5), (20, 9)]));
        app.select_gallery_results();
        assert_eq!(app.selected_media, BTreeSet::from([1, 5, 7, 9]));
        app.selected_media.remove(&5);
        app.query = "orange".into();
        app.select_gallery_results();
        assert_eq!(app.selected_media, BTreeSet::from([1, 7, 9]));
        let query = app.gallery_query();
        app.ingest.pages.as_mut().unwrap().results = Some((query, vec![(10, 3), (20, 9)]));
        app.select_gallery_results();
        assert_eq!(app.selected_media, BTreeSet::from([1, 3, 7, 9]));
    }

    #[test]
    #[ignore = "explicit multi-size selection benchmark, controller only"]
    fn million_selection_comparison() {
        for n in [1_000, 10_000, 50_000, 100_000, 500_000, 1_000_000] {
            let mut app = projection((1..=n).collect());
            for round in 0..=20 {
                app.selected_media.clear();
                let mut previous = BTreeSet::new();
                let start = Instant::now();
                previous.extend(app.ordered_gallery_ids());
                let old = start.elapsed();
                let start = Instant::now();
                app.select_gallery_results();
                let new = start.elapsed();
                // Do not include downstream export or deletion materialization
                // in the controller latency sample; compare every ID afterwards.
                assert_eq!(app.selected_media, previous);
                assert!(app.ingest.stored.is_empty());
                assert_eq!(
                    Arc::strong_count(&app.ingest.pages.as_ref().unwrap().active),
                    2
                );
                println!(
                    "selected={n} round={round} old_ns={} new_ns={}",
                    old.as_nanos(),
                    new.as_nanos()
                );
            }
        }
    }
}
