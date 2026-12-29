use crate::{
    app::{BdmApp, Dialog},
    model::{Collection, Media},
};
use bdm_domain::{catalog::CollectionKind, ingest::StoredMedia};
use bdm_infrastructure::{
    agent::CatalogObserver,
    catalog::{
        projection::{DesktopCursor, DesktopDelta, DesktopMedia},
        SqliteCatalog,
    },
};
use eframe::egui;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

mod checks;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(crate) struct AgentSync {
    last_poll: Option<Instant>,
    revision: Option<i64>,
    queued: BTreeSet<usize>,
    observer: Option<CatalogObserver>,
    file: Option<(u64, u64, std::time::SystemTime)>,
    cursor: Option<(PathBuf, DesktopCursor)>,
    backlog: bool,
    deferred: BTreeSet<usize>,
    checks: checks::Checks,
    #[cfg(test)]
    snapshots: usize,
    #[cfg(test)]
    patched: usize,
}

impl AgentSync {
    pub(crate) fn record_review(&mut self, id: usize, rejected: bool) {
        if rejected {
            self.queued.insert(id);
        } else {
            self.queued.remove(&id);
        }
    }

    pub(crate) fn is_agent_rejection(&self, id: usize) -> bool {
        self.queued.contains(&id)
    }

    /// Identity that actually populated the on-screen selection; never infer
    /// it from a fresh stat after the catalog might have been exchanged.
    pub(crate) fn projection_file(&self, path: &Path) -> Option<(u64, u64, std::time::SystemTime)> {
        self.bound_to(path).then_some(self.file).flatten()
    }

    fn bound_to(&self, path: &Path) -> bool {
        self.cursor.as_ref().is_some_and(|(p, _)| p == path)
    }
}

fn patch_jobs<T>(rows: &mut Vec<T>, patch: BTreeMap<i64, Option<T>>, id: impl Fn(&T) -> i64) {
    if !patch.is_empty() {
        rows.retain(|row| !patch.contains_key(&id(row)));
        rows.extend(patch.into_values().flatten());
        rows.sort_unstable_by_key(|row| std::cmp::Reverse(id(row)));
    }
}

impl BdmApp {
    pub(crate) fn media_row(&self, item: &StoredMedia) -> Media {
        // Collections and media are sorted by their authoritative row ID.
        let first = |rows: &[Collection]| {
            item.collections.iter().find_map(|&key| {
                let id = key as usize;
                rows.binary_search_by_key(&id, |c| c.id).ok().map(|_| id)
            })
        };
        Media {
            id: item.id as usize,
            artist: first(&self.library.artists),
            character: first(&self.library.characters),
            tags: item
                .post
                .tag_string
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
            keep: item.keep,
            optimized: false,
            caption: false,
            width: item.dimensions().0 as usize,
            height: item.dimensions().1 as usize,
            rating: 1,
        }
    }

    pub(crate) fn reset_catalog_projection(&mut self) {
        self.surface = Default::default();
        self.ingest.dashboard = Default::default();
        self.browse = Default::default();
        self.close_original_preview();
        if self.agent_sync.cursor.is_some() || !self.library.media.is_empty() {
            self.cancel_ingestion();
            self.pause_processing();
            self.agent_sync = AgentSync::default();
            // A failed switch must never expose the previous library's IDs
            // under the new path, even if the two files reuse a row number.
            self.catalog.repository = None;
            self.library = Default::default();
            self.ingest = Default::default();
            self.workflows = Default::default();
            self.tags.invalidate();
            self.image_editor = Default::default();
            self.media_review = Default::default();
            self.similarity_review = Default::default();
            self.pending_deletion.clear();
            self.selected.clear();
            self.selected_media.clear();
            self.review_order.clear();
            self.action_snapshot.clear();
            self.action_screened.clear();
            self.context = None;
            self.gallery = false;
            self.dialog = None;
            self.dataset_panel = None;
            self.board = None;
            self.quality = None;
        }
    }

    /// Replacing a live SQLite database is unsupported. Never automatically
    /// migrate or replay a different file under the old UI's selected IDs.
    pub(crate) fn check_catalog_identity(&mut self) -> Result<(), String> {
        if let (Some(path), Some(file)) = (self.catalog.path.as_deref(), self.agent_sync.file) {
            if self.agent_sync.bound_to(path) && CatalogObserver::file_identity(path) != Some(file)
            {
                self.reset_catalog_projection();
                self.catalog.error = Some(bdm_ports::CatalogError::Storage);
                return Err("图库文件已替换或不可用。请停止写入并重新打开图库。".into());
            }
        }
        Ok(())
    }

    pub(crate) fn publish_snapshot(
        &mut self,
        path: PathBuf,
        identity: Option<(u64, u64, std::time::SystemTime)>,
        cursor: DesktopCursor,
        rejected: BTreeSet<usize>,
    ) {
        self.ingest.dashboard.invalidate();
        self.browse.snapshot_reloaded();
        for id in &self.agent_sync.queued {
            self.pending_deletion.remove(id);
        }
        self.agent_sync.queued = rejected
            .into_iter()
            .filter(|id| {
                self.ingest
                    .pages
                    .as_ref()
                    .map_or_else(|| self.ingest.stored.contains_key(id), |p| p.has(*id))
            })
            .collect();
        self.pending_deletion.extend(&self.agent_sync.queued);
        self.agent_sync.file = identity;
        self.agent_sync.cursor = Some((path, cursor));
        self.agent_sync.observer = None;
        self.agent_sync.revision = None;
        self.agent_sync.backlog = false;
        #[cfg(test)]
        {
            self.agent_sync.snapshots += 1;
        }
        // Startup checks only the hydrated window. Full disk scans are opt-in.
        self.agent_sync.checks.start(&self.ingest.stored);
        self.ingest.missing_originals = self.agent_sync.checks.count();
    }

    pub(crate) fn check_originals(&mut self) {
        if let Err(error) = self.check_catalog_identity() {
            self.form_error = error;
            return;
        }
        if let (Some(pages), Some(path)) = (&self.ingest.pages, &self.catalog.path) {
            self.agent_sync.checks.start_catalog(
                path.clone(),
                pages.active.last().copied().unwrap_or_default(),
            );
        } else {
            self.agent_sync.checks.start(&self.ingest.stored);
        }
        self.ingest.missing_originals = self.agent_sync.checks.count();
    }

    pub(crate) fn original_check_status(&self) -> (bool, bool) {
        (
            self.agent_sync.checks.pending(),
            self.agent_sync.checks.interrupted,
        )
    }

    fn sync_blocked(&self) -> bool {
        self.demo
            || self.is_capture()
            || self.catalog.error.is_some()
            || self.media_review.redownload.is_some()
    }

    fn editing_media(&self) -> Option<usize> {
        let Some(Dialog::Media(id)) = self.dialog.as_ref() else {
            return None;
        };
        (self.image_editor.visible
            || self.image_editor.cropping
            || self.image_editor.has_draft(*id)
            || self.media_review.session.newer == Some(*id)
            || self.media_review.region_editor_open())
        .then_some(*id)
    }

    fn has_released_rows(&self) -> bool {
        let editing = self.editing_media();
        self.agent_sync
            .deferred
            .iter()
            .any(|id| Some(*id) != editing)
    }

    pub(crate) fn poll_agent_changes(&mut self, ctx: &egui::Context) {
        if self.demo || self.is_capture() {
            return;
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        self.agent_sync.checks.poll(ctx, &self.ingest.stored);
        self.ingest.missing_originals = self.agent_sync.checks.count();
        let released = self.has_released_rows();
        if !released
            && !self.agent_sync.backlog
            && self
                .agent_sync
                .last_poll
                .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.agent_sync.last_poll = Some(Instant::now());
        if let Err(error) = self.check_catalog_identity() {
            self.form_error = error;
            return;
        }
        if self.sync_blocked() {
            return;
        }
        let Some(path) = self.catalog.path.as_deref() else {
            return;
        };
        if self.agent_sync.observer.is_none() || !self.agent_sync.bound_to(path) {
            let Ok(observer) = CatalogObserver::open(path) else {
                return;
            };
            self.agent_sync.observer = Some(observer);
            self.agent_sync.revision = None;
        }
        let Ok(revision) = self.agent_sync.observer.as_ref().unwrap().revision() else {
            self.agent_sync.observer = None;
            return;
        };
        if !released && !self.agent_sync.backlog && self.agent_sync.revision == Some(revision) {
            return;
        }
        match self.sync_catalog(ctx) {
            Ok(()) => {
                // Only compare data_version observations on the same connection.
                if self.agent_sync.observer.is_some() {
                    self.agent_sync.revision = Some(revision);
                }
            }
            Err(error) => {
                self.agent_sync.backlog = false;
                self.form_error = error;
            }
        }
    }

    /// Also called from local ingestion and workflow progress. At most one
    /// bounded page per call. The cursor advances only after the UI commits.
    pub(crate) fn sync_catalog(&mut self, ctx: &egui::Context) -> Result<(), String> {
        if self.sync_blocked() {
            return Ok(());
        }
        let path = self.catalog.path.as_deref().ok_or("本地数据库未打开。")?;
        if !self.agent_sync.bound_to(path) {
            self.reset_catalog_projection();
            return self.reload_media();
        }
        let cursor = self.agent_sync.cursor.as_ref().unwrap().1;
        let repo = SqliteCatalog::connect_existing(path, true).map_err(|e| e.to_string())?;
        let Some(mut delta) = repo.desktop_delta(cursor).map_err(|e| e.to_string())? else {
            // A full reload would orphan a hand-drawn draft.
            if let Some(id) = self.editing_media() {
                self.agent_sync.deferred.insert(id);
                return Ok(());
            }
            self.agent_sync.deferred.clear();
            return self.reload_media();
        };
        self.check_catalog_identity()?;
        if let Some(Dialog::Media(id)) = &self.dialog {
            if self.media_review.session.ready == Some(*id)
                && delta
                    .media
                    .get(id)
                    .and_then(Option::as_ref)
                    .is_some_and(|row| {
                        self.ingest
                            .stored
                            .get(id)
                            .is_some_and(|old| old.sha256 != row.stored.sha256)
                    })
            {
                // Keep the displayed pixels stable until the user opts into
                // the new version. Decisions are disabled for this frame.
                self.media_review.session.newer = Some(*id);
            }
        }
        let editing = self.editing_media();
        if let Some(id) = editing {
            if let Some(row) = delta.media.remove(&id) {
                if self.image_editor.visible
                    && !self.image_editor.active()
                    && self.ingest.stored.get(&id).is_some_and(|old| {
                        row.as_ref().is_none_or(|r| r.stored.sha256 != old.sha256)
                    })
                {
                    self.image_editor.mark_stale();
                }
                self.agent_sync.deferred.insert(id);
            }
        }
        // Refetch on release. A cached patch might predate a successful local save.
        let released: Vec<_> = self
            .agent_sync
            .deferred
            .iter()
            .copied()
            .filter(|id| Some(*id) != editing)
            .collect();
        for &id in &released {
            delta
                .media
                .insert(id, repo.desktop_media(id).map_err(|e| e.to_string())?);
        }
        let next = delta.next;
        let more = delta.more;
        self.apply_delta(&repo, delta)?;
        for id in released {
            self.agent_sync.deferred.remove(&id);
        }
        self.agent_sync.cursor.as_mut().unwrap().1 = next;
        self.agent_sync.backlog = more;
        if !more {
            self.flush_paged_stats(false);
        }
        if more || cursor.event != next.event {
            ctx.request_repaint();
        }
        Ok(())
    }

    pub(crate) fn sync_catalog_all(&mut self, ctx: &egui::Context) -> Result<(), String> {
        for _ in 0..64 {
            self.sync_catalog(ctx)?;
            if !self.agent_sync.backlog || self.sync_blocked() {
                break;
            }
        }
        Ok(())
    }

    pub(crate) fn flush_paged_stats(&mut self, force: bool) {
        if self.demo || self.is_capture() || self.agent_sync.backlog {
            return;
        }
        if let (Some(path), Some((_, cursor)), Some(pages)) = (
            self.catalog.path.as_deref(),
            self.agent_sync.cursor.as_ref(),
            self.ingest.pages.as_mut(),
        ) {
            pages.maybe_flush_stats(path, cursor.event, force);
        }
    }

    pub(crate) fn refresh_single_media(&mut self, id: usize) -> Result<(), String> {
        let path = self.catalog.path.as_deref().ok_or("本地数据库未打开。")?;
        let repo = SqliteCatalog::connect_existing(path, true).map_err(|e| e.to_string())?;
        let row = repo.desktop_media(id).map_err(|e| e.to_string())?;
        self.check_catalog_identity()?;
        let rows = BTreeMap::from([(id, row)]);
        let covers = self.refresh_covers(&repo, &rows)?;
        self.ingest.dashboard.invalidate();
        self.apply_rows(rows, covers);
        self.agent_sync.deferred.remove(&id);
        if self.media_review.session.newer == Some(id) {
            self.media_review.session.newer = None;
        }
        Ok(())
    }

    fn apply_delta(&mut self, repo: &SqliteCatalog, delta: DesktopDelta) -> Result<(), String> {
        if delta.links_changed
            || !delta.media.is_empty()
            || !delta.collections.is_empty()
            || delta.jobs.values().flatten().any(|j| j.kind == "export")
        {
            self.ingest.dashboard.invalidate();
        }
        // Validate every fallible projection before mutating local state.
        let mut records = Vec::new();
        for (id, record) in delta.collections {
            let collection = record
                .map(|r| crate::catalog::collection(&r).map(|c| (r.kind, c)))
                .transpose()
                .map_err(|e| e.to_string())?;
            records.push((id, collection));
        }
        if self.ingest.pages.is_none()
            && self.library.media.len()
                + delta
                    .media
                    .iter()
                    .filter(|(id, row)| row.is_some() && !self.ingest.stored.contains_key(id))
                    .count()
                > crate::gallery::paged::LIMIT
        {
            // Switch an initially tiny catalog to bounded mode while ingest is running.
            let pages = crate::gallery::paged::Pages::from_media(&self.library.media);
            self.ingest.pages = Some(pages);
        }
        let covers = if let Some(pages) = &mut self.ingest.pages {
            if pages.patch_directory(repo, &delta.media)?
                || delta.links_changed
                || !records.is_empty()
            {
                self.ingest.collection_summaries.clear();
            }
            BTreeMap::new()
        } else {
            self.refresh_covers(repo, &delta.media)?
        };
        for (id, collection) in records {
            for rows in [
                &mut self.library.artists,
                &mut self.library.characters,
                &mut self.library.queries,
            ] {
                if let Ok(i) = rows.binary_search_by_key(&id, |c| c.id) {
                    rows.remove(i);
                }
            }
            if let Some((kind, item)) = collection {
                let rows = match kind {
                    CollectionKind::Artist => &mut self.library.artists,
                    CollectionKind::Character => &mut self.library.characters,
                    CollectionKind::Query => &mut self.library.queries,
                };
                rows.insert(rows.partition_point(|c| c.id < id), item);
            } else {
                self.selected.remove(&id);
                if self.context == Some(id) {
                    self.gallery = false;
                    self.context = None;
                    self.selected_media.clear();
                }
            }
            self.tags.invalidate();
        }
        if let Some(rules) = delta.rules {
            self.workflows.rules = rules;
            self.tags.invalidate();
        }
        if let Some(candidates) = delta.candidates {
            self.workflows.candidates = candidates;
            self.workflows.deferred_pairs = false;
        }
        patch_jobs(&mut self.ingest.jobs, delta.downloads, |j| j.id);
        patch_jobs(&mut self.workflows.jobs, delta.jobs, |j| j.id);
        self.apply_rows(delta.media, covers);
        Ok(())
    }

    fn refresh_covers(
        &self,
        repo: &SqliteCatalog,
        rows: &BTreeMap<usize, Option<DesktopMedia>>,
    ) -> Result<BTreeMap<usize, Option<usize>>, String> {
        let mut affected = BTreeSet::new();
        for (&id, row) in rows {
            if let Some(old) = self.ingest.stored.get(&id) {
                for &key in &old.collections {
                    let key_id = key as usize;
                    if row
                        .as_ref()
                        .is_none_or(|m| !m.stored.collections.contains(&key))
                        && self
                            .ingest
                            .collection_summaries
                            .get(&key_id)
                            .is_some_and(|s| s.1 == Some(id))
                    {
                        affected.insert(key_id);
                    }
                }
            }
        }
        repo.desktop_covers(&affected).map_err(|e| e.to_string())
    }

    pub(crate) fn apply_rows(
        &mut self,
        rows: BTreeMap<usize, Option<DesktopMedia>>,
        covers: BTreeMap<usize, Option<usize>>,
    ) {
        self.ingest
            .dashboard
            .index
            .stale
            .extend(rows.keys().copied());
        self.ingest.dashboard.invalidate();
        self.browse.changed(rows.keys().copied());
        let mut removed = BTreeSet::new();
        for (id, row) in rows {
            #[cfg(test)]
            {
                self.agent_sync.patched += 1;
            }
            if let Some(pages) = &mut self.ingest.pages {
                pages.sync_row(id, row.as_ref());
            }
            // Off-window changes update ranks and review state without growing the detail cache.
            if self.ingest.pages.is_some() && !self.ingest.stored.contains_key(&id) {
                self.agent_sync.checks.forget(id);
                self.pending_deletion.remove(&id);
                self.agent_sync.queued.remove(&id);
                if row.as_ref().is_some_and(|r| r.rejected) {
                    self.pending_deletion.insert(id);
                    self.agent_sync.queued.insert(id);
                }
                if row.is_none() {
                    self.selected_media.remove(&id);
                    self.action_screened.remove(&id);
                    removed.insert(id);
                }
                continue;
            }
            let previous = self.ingest.stored.remove(&id);
            let current = row.as_ref().map(|m| &m.stored);
            if previous.as_ref() != current {
                self.tags.invalidate();
            }
            if self.ingest.pages.is_none() && previous.as_ref() != current {
                let empty = BTreeSet::new();
                let old = previous.as_ref().map_or(&empty, |m| &m.collections);
                let new = current.map_or(&empty, |m| &m.collections);
                for &key in old.difference(new) {
                    let id = key as usize;
                    if let Some(entry) = self.ingest.collection_summaries.get_mut(&id) {
                        entry.0 = entry.0.saturating_sub(1);
                        if entry.0 == 0 {
                            self.ingest.collection_summaries.remove(&id);
                        }
                    }
                }
                for &key in new.difference(old) {
                    let entry = self
                        .ingest
                        .collection_summaries
                        .entry(key as usize)
                        .or_default();
                    entry.0 += 1;
                    entry.1 = entry.1.max(Some(id));
                }
            }
            if previous.as_ref().map(|m| &m.path) != current.map(|m| &m.path) {
                self.agent_sync.checks.changed(id, current.is_some());
            }
            if previous.as_ref().is_some_and(|old| {
                current.is_none_or(|new| {
                    new.path != old.path
                        || new.sha256 != old.sha256
                        || new.thumbnail != old.thumbnail
                        || new.edit != old.edit
                })
            }) {
                // A manual rejection must not silently follow a new crop.
                self.pending_deletion.remove(&id);
                self.invalidate_review_texture(id);
            }
            self.ingest.source_providers.remove(&id);
            self.workflows.artifacts.remove(&(id, "tags".into()));
            self.workflows.artifacts.remove(&(id, "caption".into()));
            self.workflows.annotation_details.remove(&id);
            if self.agent_sync.queued.remove(&id) {
                self.pending_deletion.remove(&id);
            }
            let index = self.library.media.binary_search_by_key(&id, |m| m.id);
            let Some(row) = row else {
                if let Ok(index) = index {
                    self.library.media.remove(index);
                }
                self.pending_deletion.remove(&id);
                self.selected_media.remove(&id);
                self.action_screened.remove(&id);
                removed.insert(id);
                if self.ingest.detail_requested == Some(id) {
                    self.clear_review_original();
                }
                if matches!(self.dialog,Some(Dialog::Media(current)) if current==id) {
                    self.dialog = None;
                }
                continue;
            };
            let mut media = self.media_row(&row.stored);
            for a in row.artifacts {
                if a.kind == "tags" {
                    media.optimized = a.is_generated_output();
                }
                if a.kind == "caption" {
                    media.caption = a.is_generated_output();
                }
                self.workflows.artifacts.insert((id, a.kind.clone()), a);
            }
            if row.rejected {
                self.pending_deletion.insert(id);
                self.agent_sync.queued.insert(id);
            }
            if let Some(details) = row.details {
                self.workflows.annotation_details.insert(id, details);
            }
            if !row.providers.is_empty() {
                self.ingest.source_providers.insert(id, row.providers);
            }
            self.ingest.stored.insert(id, row.stored);
            match index {
                Ok(i) => self.library.media[i] = media,
                Err(i) => self.library.media.insert(i, media),
            }
        }
        for (key, cover) in covers {
            if let Some(entry) = self.ingest.collection_summaries.get_mut(&key) {
                entry.1 = cover;
            }
        }
        if !removed.is_empty() {
            self.action_snapshot.retain(|id| !removed.contains(id));
            self.review_order.retain(|id| !removed.contains(id));
            self.workflows.candidates.retain(|p| {
                !removed.contains(&(p.first as usize)) && !removed.contains(&(p.second as usize))
            });
        }
        self.ingest.missing_originals = self.agent_sync.checks.count();
    }
}
