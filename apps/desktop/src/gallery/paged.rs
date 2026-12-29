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
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};

pub(crate) const LIMIT: usize = 256;
const KEEP_BIT: u8 = 1;
const OPT_BIT: u8 = 2;
const CAP_BIT: u8 = 4;
const BOTH_BITS: u8 = OPT_BIT | CAP_BIT;
type Rank = (i64, usize);
#[cfg(test)]
type Window = (usize, usize, usize, Vec<super::GalleryCard>);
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
    flags: Vec<u8>,
    pending_total: usize,
    optimized_total: usize,
    caption_total: usize,
    both_total: usize,
    stats_dirty: bool,
    last_stats_save: Option<Instant>,
    results: Option<(GalleryQuery, Vec<Rank>)>,
    pending: Option<Pending>,
    debounce: Option<Instant>,
    jump: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StatsCacheFile {
    version: u32,
    event_cursor: i64,
    ids_sha256: String,
    total: usize,
    pending: usize,
    raw_tags: usize,
    optimized_tags: usize,
    caption: usize,
    complete_all_three: usize,
    flags_rle: String,
}

pub(crate) fn stats_cache_path(catalog_path: &Path) -> PathBuf {
    let mut name = catalog_path
        .file_stem()
        .map(|s| s.to_os_string())
        .unwrap_or_else(|| "catalog".into());
    name.push(".stats.json");
    catalog_path.with_file_name(name)
}

fn media_flag(keep: bool, optimized: bool, caption: bool) -> u8 {
    u8::from(keep) | (u8::from(optimized) * OPT_BIT) | (u8::from(caption) * CAP_BIT)
}

fn desktop_row_flag(row: &DesktopMedia) -> u8 {
    let mut opt = false;
    let mut cap = false;
    for a in &row.artifacts {
        match a.kind.as_str() {
            "tags" => opt = a.is_generated_output(),
            "caption" => cap = a.is_generated_output(),
            _ => {}
        }
    }
    media_flag(row.stored.keep, opt, cap)
}

fn encode_rle(flags: &[u8]) -> String {
    let mut out = String::new();
    let mut iter = flags.iter().copied();
    let Some(mut cur) = iter.next() else {
        return out;
    };
    let mut run = 1_usize;
    for f in iter {
        if f == cur {
            run += 1;
        } else {
            if !out.is_empty() {
                out.push(',');
            }
            out.push_str(&format!("{cur}*{run}"));
            cur = f;
            run = 1;
        }
    }
    if !out.is_empty() {
        out.push(',');
    }
    out.push_str(&format!("{cur}*{run}"));
    out
}

fn decode_rle(rle: &str, expected: usize) -> Option<Vec<u8>> {
    if expected == 0 {
        return rle.is_empty().then(Vec::new);
    }
    if rle.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(expected);
    for part in rle.split(',') {
        let (val_str, count_str) = part.split_once('*')?;
        let val: u8 = val_str.parse().ok()?;
        let count: usize = count_str.parse().ok()?;
        if val > 7 || count == 0 || out.len().checked_add(count)? > expected {
            return None;
        }
        out.resize(out.len() + count, val);
    }
    (out.len() == expected).then_some(out)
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

fn write_stats_file(target: &Path, payload: &StatsCacheFile) -> Option<()> {
    let parent = target.parent()?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).ok()?;
    serde_json::to_writer_pretty(&mut temp, payload).ok()?;
    temp.write_all(b"\n").ok()?;
    temp.persist(target).ok()?;
    Some(())
}

impl Pages {
    fn from_flags(active: Vec<usize>, flags: Vec<u8>, stats_dirty: bool) -> Self {
        let mut pending_total = 0;
        let mut optimized_total = 0;
        let mut caption_total = 0;
        let mut both_total = 0;
        for &f in &flags {
            if f & KEEP_BIT == 0 {
                pending_total += 1;
            }
            if f & OPT_BIT != 0 {
                optimized_total += 1;
            }
            if f & CAP_BIT != 0 {
                caption_total += 1;
            }
            if f & BOTH_BITS == BOTH_BITS {
                both_total += 1;
            }
        }
        Self {
            active: Arc::new(active),
            flags,
            pending_total,
            optimized_total,
            caption_total,
            both_total,
            stats_dirty,
            ..Default::default()
        }
    }

    pub(crate) fn from_media(media: &[Media]) -> Self {
        let mut active = Vec::with_capacity(media.len());
        let mut flags = Vec::with_capacity(media.len());
        for m in media {
            active.push(m.id);
            flags.push(media_flag(m.keep, m.optimized, m.caption));
        }
        Self::from_flags(active, flags, true)
    }

    fn try_cached_flags(
        catalog_path: &Path,
        repo: &SqliteCatalog,
        cursor_event: i64,
        active: &[usize],
    ) -> Result<Option<(Vec<u8>, bool)>, String> {
        let cache_path = stats_cache_path(catalog_path);
        let Ok(raw) = std::fs::read_to_string(cache_path) else {
            return Ok(None);
        };
        let Ok(cached) = serde_json::from_str::<StatsCacheFile>(&raw) else {
            return Ok(None);
        };
        if cached.version != 1 || cached.ids_sha256 != SqliteCatalog::gallery_ids_digest(active) {
            return Ok(None);
        }
        let Some(mut flags) = decode_rle(&cached.flags_rle, active.len()) else {
            return Ok(None);
        };
        if cached.event_cursor == cursor_event {
            return Ok(Some((flags, false)));
        }
        if cached.event_cursor > cursor_event {
            return Ok(None);
        }
        let Some(updates) = repo
            .gallery_changed_flags_since(cached.event_cursor, active)
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        for (idx, flag) in updates {
            flags[idx] = flag;
        }
        Ok(Some((flags, true)))
    }

    pub(crate) fn load_or_build(
        catalog_path: &Path,
        repo: &SqliteCatalog,
        cursor_event: i64,
        active: Vec<usize>,
    ) -> Result<Self, String> {
        if let Some((flags, dirty)) =
            Self::try_cached_flags(catalog_path, repo, cursor_event, &active)?
        {
            let mut pages = Self::from_flags(active, flags, dirty);
            if dirty {
                pages.flush_stats(catalog_path, cursor_event);
            } else {
                pages.last_stats_save = Some(Instant::now());
            }
            return Ok(pages);
        }
        let flags = repo
            .gallery_coverage_flags(&active)
            .map_err(|e| e.to_string())?;
        let mut pages = Self::from_flags(active, flags, true);
        pages.flush_stats(catalog_path, cursor_event);
        Ok(pages)
    }

    #[cfg(test)]
    pub(crate) fn coverage(&self) -> [usize; 4] {
        [
            self.active.len(),
            self.optimized_total,
            self.caption_total,
            self.both_total,
        ]
    }

    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        self.pending_total
    }

    pub(crate) fn unreviewed(&self, id: usize) -> bool {
        self.active
            .binary_search(&id)
            .is_ok_and(|i| self.flags[i] & KEEP_BIT == 0)
    }

    fn add_flag(&mut self, f: u8) {
        if f & KEEP_BIT == 0 {
            self.pending_total += 1;
        }
        if f & OPT_BIT != 0 {
            self.optimized_total += 1;
        }
        if f & CAP_BIT != 0 {
            self.caption_total += 1;
        }
        if f & BOTH_BITS == BOTH_BITS {
            self.both_total += 1;
        }
    }

    fn sub_flag(&mut self, f: u8) {
        if f & KEEP_BIT == 0 {
            self.pending_total = self.pending_total.saturating_sub(1);
        }
        if f & OPT_BIT != 0 {
            self.optimized_total = self.optimized_total.saturating_sub(1);
        }
        if f & CAP_BIT != 0 {
            self.caption_total = self.caption_total.saturating_sub(1);
        }
        if f & BOTH_BITS == BOTH_BITS {
            self.both_total = self.both_total.saturating_sub(1);
        }
    }

    fn replace_flag(&mut self, idx: usize, next: u8) {
        let prev = self.flags[idx];
        if prev != next {
            self.sub_flag(prev);
            self.add_flag(next);
            self.flags[idx] = next;
            self.stats_dirty = true;
        }
    }

    pub(crate) fn set_keep(&mut self, id: usize, keep: bool) {
        if let Ok(idx) = self.active.binary_search(&id) {
            let next = if keep {
                self.flags[idx] | KEEP_BIT
            } else {
                self.flags[idx] & !KEEP_BIT
            };
            self.replace_flag(idx, next);
        }
    }

    pub(crate) fn sync_row(&mut self, id: usize, row: Option<&DesktopMedia>) -> bool {
        match (self.active.binary_search(&id), row) {
            (Ok(idx), Some(media)) => {
                self.replace_flag(idx, desktop_row_flag(media));
                false
            }
            (Ok(idx), None) => {
                Arc::make_mut(&mut self.active).remove(idx);
                let old = self.flags.remove(idx);
                self.sub_flag(old);
                self.stats_dirty = true;
                true
            }
            (Err(idx), Some(media)) => {
                let flag = desktop_row_flag(media);
                Arc::make_mut(&mut self.active).insert(idx, id);
                self.flags.insert(idx, flag);
                self.add_flag(flag);
                self.stats_dirty = true;
                true
            }
            (Err(_), None) => false,
        }
    }

    pub(crate) fn flush_stats(&mut self, catalog_path: &Path, cursor_event: i64) {
        let target = stats_cache_path(catalog_path);
        let payload = StatsCacheFile {
            version: 1,
            event_cursor: cursor_event,
            ids_sha256: SqliteCatalog::gallery_ids_digest(&self.active),
            total: self.active.len(),
            pending: self.pending_total,
            raw_tags: self.active.len(),
            optimized_tags: self.optimized_total,
            caption: self.caption_total,
            complete_all_three: self.both_total,
            flags_rle: encode_rle(&self.flags),
        };
        if write_stats_file(&target, &payload).is_some() {
            self.stats_dirty = false;
            self.last_stats_save = Some(Instant::now());
        }
    }

    pub(crate) fn maybe_flush_stats(
        &mut self,
        catalog_path: &Path,
        cursor_event: i64,
        force: bool,
    ) {
        if self.stats_dirty
            && (force
                || self
                    .last_stats_save
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(1)))
        {
            self.flush_stats(catalog_path, cursor_event);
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
        self.stats_dirty = true;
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
            membership_changed |= self.sync_row(id, row.as_ref());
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

    pub(super) fn ordered(&self, ascending: bool) -> Vec<usize> {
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
                let db = repo.as_ref().unwrap();
                let scope = self.artist_scope(id);
                let pair = if scope.len() == 1 {
                    db.gallery_summary(id).map_err(|e| e.to_string())?
                } else {
                    let ids = db.gallery_members(&scope).map_err(|e| e.to_string())?;
                    (ids.len(), ids.last().copied())
                };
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
            collections: self
                .context
                .map(|id| self.artist_scope(id))
                .unwrap_or_default(),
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
            review: if self.review_filter <= 7 {
                self.review_filter
            } else {
                0
            },
            minimum: self.minimum_only,
            area: self.sort == 2,
            rating: self.sort == 3,
        }
    }

    /// Filter scans run on a read-only connection, never the UI thread.
    /// Replay IDs arriving during a scan before installing its rank list.
    pub(super) fn prepare_results(&mut self, ctx: &egui::Context) -> Result<bool, String> {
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
        if self.installed_gallery_ids().is_some() {
            return Some(if self.prefs.gallery_paged {
                self.surface.page.clone()
            } else {
                self.surface.visible.clone()
            });
        }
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
        if let Some(results) = self.installed_gallery_ids() {
            let mut sorted = results.to_vec();
            sorted.sort_unstable();
            self.selected_media.include_directory(Arc::new(sorted));
            return;
        }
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
        if let Some(ids) = self.installed_gallery_ids() {
            return ids.to_vec();
        }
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
            let id = p.jump.trim().parse::<usize>().ok();
            if let Some(id) = id.filter(|v| self.surface.ids().is_some_and(|ids| ids.contains(v))) {
                self.surface.desired = Some(id);
                ui.close_menu();
                ui.ctx().request_repaint();
            } else {
                self.notify(ui.ctx(), "当前结果中没有该 ID。");
            }
        }
    }

    #[cfg(test)]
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
            .filter_map(|id| self.review_media(id).map(super::GalleryCard::from))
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
        let flags = vec![0; ids.len()];
        app.ingest.pages = Some(Pages::from_flags(ids, flags, false));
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
