use crate::{
    app::BdmApp,
    model::{Media, Page},
    theme::*,
    widgets::*,
};
use bdm_domain::ingest::{IngestJob, StoredMedia};
use eframe::egui::{self, vec2, RichText};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
};

mod queue;
use bdm_infrastructure::catalog::desktop_queue::{DesktopQueue, Intent};
use std::collections::VecDeque;

struct Download {
    collection: i64,
    original: Option<IngestJob>,
    cancel: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    receiver: Receiver<IngestJob>,
}

// Only the artist wall crops the texture coordinates. The file, cached
// thumbnail and the gallery's full-frame view all keep their original aspect.
fn cover_uv(source: egui::Vec2, target: egui::Vec2) -> egui::Rect {
    let ratio = target.x * source.y / (target.y * source.x);
    let visible = egui::vec2(ratio.min(1.), (1. / ratio).min(1.));
    egui::Rect::from_center_size(egui::pos2(0.5, 0.5), visible)
}

#[test]
fn artist_cover_centers_either_orientation_without_stretching() {
    let square = egui::vec2(200., 200.);
    for (size, expected) in [
        (egui::vec2(400., 200.), egui::vec2(0.5, 1.)),
        (egui::vec2(200., 400.), egui::vec2(1., 0.5)),
        (square, egui::vec2(1., 1.)),
    ] {
        let uv = cover_uv(size, square);
        assert_eq!(uv.center(), egui::pos2(0.5, 0.5));
        assert_eq!(uv.size(), expected);
    }
}

fn download_action(managed: bool, local_active: bool, state: &str) -> Option<&'static str> {
    match (managed, state) {
        (true, "running" | "queued") => Some("暂停"),
        (true, "paused") => Some("继续"),
        (true, "failed" | "deferred") => Some("重试"),
        (false, _) if local_active => None,
        (false, "cancelled" | "failed" | "deferred") => Some("重试"),
        (false, "interrupted" | "paused") => Some("继续"),
        (false, "queued") => Some("启动"),
        _ => None,
    }
}

#[derive(Default)]
pub struct IngestSettings {
    pub(crate) dashboard: crate::pages::dashboard::Dashboard,
    pub(crate) pages: Option<crate::gallery::paged::Pages>,
    #[cfg(test)]
    pub(crate) reveal_original_setting: bool,
    #[cfg(test)]
    pub(crate) original_setting_button: Option<egui::Rect>,
    pub source_providers: BTreeMap<usize, BTreeSet<bdm_domain::sources::SourceProvider>>,
    pub jobs: Vec<IngestJob>,
    pub stored: BTreeMap<usize, StoredMedia>,
    pub textures: BTreeMap<usize, egui::TextureHandle>,
    pub thumbnails: crate::thumbnails::Thumbnails,
    pub collection_summaries: BTreeMap<usize, (usize, Option<usize>)>,
    pub error: Option<String>,
    pub missing_originals: usize,
    pub detail_requested: Option<usize>,
    pub detail_texture: Option<(usize, egui::TextureHandle)>,
    pub detail_error: Option<(usize, String)>,
    detail_pending: Option<(usize, Receiver<Result<egui::ColorImage, String>>)>,
    downloads: BTreeMap<i64, Download>,
    waiting: VecDeque<IngestJob>,
    refresh_pending: bool,
    last_refresh: Option<std::time::Instant>,
}

impl BdmApp {
    pub(crate) fn clear_review_original(&mut self) {
        self.ingest.detail_requested = None;
        self.ingest.detail_texture = None;
        self.ingest.detail_error = None;
        self.ingest.detail_pending = None;
    }

    pub(crate) fn load_review_original(&mut self, ctx: &egui::Context, id: usize) {
        if self.media_review.session.newer == Some(id) {
            return;
        }
        if self.demo || self.is_capture() || !self.ingest.stored.contains_key(&id) {
            return;
        }
        // A native PNG edit in another process can replace the cached JPEG path.
        // Retry against current catalog metadata instead of repeatedly decoding
        // a filename that no longer exists. Leave an active local edit alone.
        let stale_or_failed = self
            .ingest
            .stored
            .get(&id)
            .is_some_and(|m| !m.path.is_file())
            || self
                .ingest
                .detail_error
                .as_ref()
                .is_some_and(|(failed, _)| *failed == id);
        if stale_or_failed
            && self.catalog.path.is_some()
            && !self.ingest_active()
            && !self.workflow_active()
            && !self.image_editor.active()
            && !self.image_editor.visible
        {
            if let Err(error) = self.refresh_single_media(id) {
                self.clear_review_original();
                self.ingest.detail_requested = Some(id);
                self.ingest.detail_error = Some((id, format!("无法刷新图片路径：{error}")));
                return;
            }
        }
        self.clear_review_original();
        self.ingest.detail_requested = Some(id);
        self.review_texture(ctx, id);
    }

    pub(crate) fn invalidate_review_texture(&mut self, id: usize) {
        self.media_review.previews.invalidate(id);
        if self.media_review.session.ready == Some(id) {
            self.media_review.session.ready = None;
        }
        self.ingest.textures.remove(&id);
        self.ingest.thumbnails.invalidate(id);
        if self.ingest.detail_requested == Some(id) {
            self.ingest.detail_texture = None;
            self.ingest.detail_error = None;
            self.ingest.detail_pending = None;
        }
    }
    #[cfg(test)]
    pub(crate) fn pending_for_test(&mut self, receiver: Receiver<IngestJob>) {
        self.ingest.downloads.insert(
            0,
            Download {
                collection: 0,
                original: None,
                cancel: Default::default(),
                pause: Default::default(),
                receiver,
            },
        );
    }
    pub fn reload_media(&mut self) -> Result<(), String> {
        if self.demo || self.is_capture() {
            return Ok(());
        }
        self.check_catalog_identity()?;
        let path = self.catalog.path.clone().ok_or("本地数据库未打开。")?;
        let identity = bdm_infrastructure::agent::CatalogObserver::file_identity(&path);
        let repo = bdm_infrastructure::catalog::SqliteCatalog::connect_existing(&path, true)
            .map_err(|e| e.to_string())?;
        // Capture the replay floor *before* taking the initial projection.
        // Never reuse a cursor without the corresponding in-memory state.
        let cursor = repo.desktop_cursor().map_err(|e| e.to_string())?;
        let rejected = bdm_infrastructure::agent::snapshot(&path)
            .map_err(|e| e.to_string())?
            .rejected;
        use crate::gallery::paged::{Pages, LIMIT};
        let ids = repo.gallery_directory().map_err(|e| e.to_string())?;
        let paged = ids.len() > LIMIT;
        let mut keys: BTreeSet<_> = ids
            .iter()
            .rev()
            .copied()
            .take(if paged {
                self.prefs.page_size.clamp(1, 100)
            } else {
                LIMIT
            })
            .collect();
        if let Some(crate::app::Dialog::Media(id)) = self.dialog {
            if ids.binary_search(&id).is_ok() {
                keys.insert(id);
            }
        }
        let rows = repo.desktop_rows(&keys).map_err(|e| e.to_string())?;
        let records = bdm_ports::CollectionRepository::list(&repo).map_err(|e| e.to_string())?;
        let activity = repo.gallery_activity().map_err(|e| e.to_string())?;
        let defer_pairs = activity.has_candidates && self.dialog.is_none();
        let candidates = if activity.has_candidates && !defer_pairs {
            repo.list_candidates().map_err(|e| e.to_string())?
        } else {
            Vec::new()
        };
        let rules = repo.tag_rules().map_err(|e| e.to_string())?;
        self.refresh_collection_records(records)
            .map_err(|e| e.to_string())?;
        self.ingest.jobs = activity.downloads;
        self.workflows.jobs = activity.workflows;
        self.workflows.older_records = activity.older_records;
        self.workflows.deferred_pairs = defer_pairs;
        self.workflows.rules = rules;
        self.workflows.candidates = candidates;
        self.workflows.artifacts.clear();
        self.workflows.annotation_details.clear();
        self.workflows.style_notes = None;
        self.ingest.source_providers.clear();
        self.ingest.collection_summaries.clear();
        self.tags.invalidate();
        let previous = std::mem::take(&mut self.ingest.stored);
        self.library.media.clear();
        let exists = |id: &usize| ids.binary_search(id).is_ok();
        self.selected_media.retain(exists);
        self.pending_deletion
            .retain(|id| exists(id) && previous.contains_key(id));
        self.review_order.retain(exists);
        self.action_snapshot.retain(exists);
        if matches!(self.dialog,Some(crate::app::Dialog::Media(id)) if !exists(&id)) {
            self.dialog = None;
        }
        self.ingest.pages = if paged {
            Some(Pages::load_or_build(&path, &repo, cursor.event, ids)?)
        } else {
            None
        };
        self.cache_projection(rows);
        for (id, old) in previous {
            if self.ingest.stored.get(&id).is_none_or(|new| {
                new.thumbnail != old.thumbnail
                    || new.sha256 != old.sha256
                    || new.path != old.path
                    || new.edit != old.edit
            }) {
                self.pending_deletion.remove(&id);
                self.invalidate_review_texture(id);
            }
        }
        if !paged {
            self.rebuild_collection_summaries();
        }
        if identity != bdm_infrastructure::agent::CatalogObserver::file_identity(&path) {
            self.reset_catalog_projection();
            self.catalog.error = Some(bdm_ports::CatalogError::Storage);
            return Err("加载时图库文件已替换，请重新打开。".into());
        }
        self.publish_snapshot(path, identity, cursor, rejected);
        Ok(())
    }

    pub fn associated_media(&self, page: Page, ids: &BTreeSet<usize>) -> Vec<&Media> {
        if self.demo || self.is_capture() {
            return self.library.associated(page, ids);
        }
        self.library
            .media
            .iter()
            .filter(|m| {
                self.ingest.stored.get(&m.id).is_some_and(|item| {
                    item.collections
                        .iter()
                        .any(|id| ids.contains(&(*id as usize)))
                })
            })
            .collect()
    }

    pub(crate) fn rebuild_collection_summaries(&mut self) {
        self.ingest.collection_summaries.clear();
        for item in self.ingest.stored.values() {
            for collection in &item.collections {
                let entry = self
                    .ingest
                    .collection_summaries
                    .entry(*collection as usize)
                    .or_default();
                entry.0 += 1;
                entry.1 = Some(
                    entry
                        .1
                        .map_or(item.id as usize, |old| old.max(item.id as usize)),
                );
            }
        }
    }

    pub fn media_name(&self, id: usize) -> String {
        self.ingest
            .stored
            .get(&id)
            .map(|m| {
                format!(
                    "{}_{}.{}",
                    m.post.provider.key(),
                    m.post.id,
                    m.current_extension()
                )
            })
            .unwrap_or_else(|| format!("sample_{:03}.png", id + 1))
    }

    pub fn paint_media(&mut self, ui: &egui::Ui, rect: egui::Rect, id: usize) {
        self.paint_thumbnail(ui, rect, id, false);
    }

    pub(crate) fn paint_thumbnail(
        &mut self,
        ui: &egui::Ui,
        rect: egui::Rect,
        id: usize,
        cover: bool,
    ) {
        if !self.can_display(id) {
            ui.painter().rect_filled(rect, 7.0, BG);
            return;
        }
        if !ui.is_rect_visible(rect) {
            return;
        }
        if self.demo || self.is_capture() {
            sample_art(ui, rect, id);
            return;
        }
        if !self.ingest.textures.contains_key(&id) {
            if let Some(item) = self.ingest.stored.get(&id) {
                self.ingest
                    .thumbnails
                    .request(ui.ctx(), id, item.thumbnail.clone());
            }
        }
        ui.painter().rect_filled(rect, 7.0, BG);
        if let Some(texture) = self.ingest.textures.get(&id) {
            self.ingest.thumbnails.touch(id);
            if cover {
                let uv = cover_uv(texture.size_vec2(), rect.size());
                egui::Image::new((texture.id(), rect.size()))
                    .uv(uv)
                    .rounding(7.0)
                    .paint_at(ui, rect);
                return;
            }
            let fit = egui::Rect::from_center_size(
                rect.center(),
                texture.size_vec2()
                    * (rect.width() / texture.size_vec2().x)
                        .min(rect.height() / texture.size_vec2().y),
            );
            ui.painter().image(
                texture.id(),
                fit,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            icon(
                ui,
                egui::Rect::from_center_size(rect.center(), vec2(30.0, 30.0)),
                "image",
                MUTED,
            );
        }
    }

    pub(crate) fn review_texture(
        &mut self,
        ctx: &egui::Context,
        id: usize,
    ) -> Option<egui::TextureHandle> {
        if self.demo || self.is_capture() || self.ingest.detail_requested != Some(id) {
            return None;
        }
        if self.media_review.session.newer == Some(id) {
            return self
                .ingest
                .detail_texture
                .as_ref()
                .filter(|(current, _)| *current == id)
                .map(|(_, texture)| texture.clone());
        }
        if let Some((pending_id, receiver)) = &self.ingest.detail_pending {
            match receiver.try_recv() {
                Ok(Ok(decoded)) => {
                    self.ingest.detail_texture = Some((
                        *pending_id,
                        crate::textures::load(
                            ctx,
                            format!("original-{pending_id}"),
                            decoded,
                            egui::TextureOptions::LINEAR,
                        ),
                    ));
                    self.ingest.detail_pending = None;
                }
                Ok(Err(error)) => {
                    self.ingest.detail_error = Some((*pending_id, error));
                    self.ingest.detail_pending = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.ingest.detail_error = Some((*pending_id, "原图查看任务已中断。".into()));
                    self.ingest.detail_pending = None;
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
            }
        }
        if self.ingest.detail_pending.is_none()
            && self
                .ingest
                .detail_texture
                .as_ref()
                .is_none_or(|(current, _)| *current != id)
            && self
                .ingest
                .detail_error
                .as_ref()
                .is_none_or(|(failed, _)| *failed != id)
        {
            if let Some(media) = self.ingest.stored.get(&id) {
                let path = media.path.clone();
                let repaint = ctx.clone();
                let limit = crate::textures::side_limit(ctx);
                let (sender, receiver) = mpsc::channel();
                std::thread::spawn(move || {
                    let result = (|| {
                        let mut reader = image::ImageReader::open(path)
                            .map_err(|_| "无法读取原图。".to_owned())?;
                        let mut limits = image::Limits::default();
                        limits.max_alloc = Some(256 * 1024 * 1024);
                        reader.limits(limits);
                        let decoded = reader
                            .decode()
                            .map_err(|_| "无法解码原图，请检查文件。".to_owned())?;
                        // The canvas maps the texture onto the stored dimensions,
                        // so an oversized original is shrunk before it is uploaded.
                        let decoded = crate::textures::fit_side(decoded, limit).to_rgba8();
                        Ok(egui::ColorImage::from_rgba_unmultiplied(
                            [decoded.width() as usize, decoded.height() as usize],
                            decoded.as_raw(),
                        ))
                    })();
                    let _ = sender.send(result);
                    repaint.request_repaint();
                });
                self.ingest.detail_texture = None;
                self.ingest.detail_pending = Some((id, receiver));
            }
        }
        self.ingest
            .detail_texture
            .as_ref()
            .filter(|(current, _)| *current == id)
            .map(|(_, texture)| texture.clone())
    }

    pub(crate) fn cancel_ingestion(&mut self) {
        self.ingest.waiting.clear();
        for worker in self.ingest.downloads.values() {
            worker.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn ingest_active(&self) -> bool {
        !self.ingest.downloads.is_empty() || !self.ingest.waiting.is_empty()
    }

    pub fn start_ingest(&mut self, ctx: &egui::Context, resume: Option<i64>) -> Result<(), String> {
        self.start_ingest_policy(ctx, resume, false, self.prefs.minimum_short_side)
    }

    fn start_ingest_policy(
        &mut self,
        ctx: &egui::Context,
        resume: Option<i64>,
        master_only: bool,
        minimum: u32,
    ) -> Result<(), String> {
        if master_only && resume.is_some() {
            return Err("继续任务不能改变已确认的源文件保留策略。".into());
        }

        if self.demo || self.is_capture() {
            return Err("示例模式不下载图片。".into());
        }
        self.check_catalog_identity()?;
        if self.image_editor.active() {
            return Err("正在生成修复预览，请等待或取消后再下载。".into());
        }
        self.queue_journal()?;
        let mut repo = self.workflow_repo()?;
        let jobs = if let Some(id) = resume {
            vec![repo
                .list_jobs()
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|j| {
                    j.id == id
                        && !j.dismissed
                        && download_action(false, false, &j.state).is_some()
                        && !bdm_infrastructure::agent::jobs::managed_download(&repo, j.id)
                })
                .ok_or("任务已变化。")?]
        } else {
            let ids = if let Some(id) = self.context {
                BTreeSet::from([id])
            } else {
                self.selected.clone()
            };
            if ids.is_empty() {
                return Err("请先选择画师、角色或标签合集，或进入其图库。".into());
            }
            if master_only
                && (ids.len() != 1
                    || !matches!(
                        self.prefs.download_source,
                        bdm_domain::sources::DownloadSource::Danbooru
                            | bdm_domain::sources::DownloadSource::Safebooru
                            | bdm_domain::sources::DownloadSource::Gelbooru
                    )
                    || !self.library.collections(self.prefs.page).iter().any(|c| {
                        ids.contains(&c.id)
                            && c.provider != bdm_domain::sources::SourceProvider::Pixiv
                    }))
            {
                return Err("仅母版下载需选择单个收藏，并在下载来源中明确选择 Danbooru、Safebooru 或 Gelbooru。".into());
            }
            let root = if self.prefs.root.is_empty() {
                crate::paths::library_directory()
            } else {
                PathBuf::from(&self.prefs.root)
            };
            self.library
                .collections(self.prefs.page)
                .iter()
                .filter(|c| ids.contains(&c.id))
                .filter(|c| {
                    !self.has_download(c.id as i64, minimum, master_only, &root, c.provider)
                })
                .map(|c| {
                    let mut job = repo
                        .new_job_with_transparency(
                            c.id as i64,
                            c.tag.clone(),
                            root.clone(),
                            minimum,
                            self.prefs.flatten_transparency,
                        )
                        .map_err(|e| e.to_string())?;
                    job.source_mode = if c.provider == bdm_domain::sources::SourceProvider::Pixiv {
                        bdm_domain::sources::DownloadSource::Pixiv
                    } else {
                        self.prefs.download_source
                    };
                    job.training_master_only = master_only;
                    if master_only {
                        job.flatten_transparency = false;
                    }
                    job.provider = job.source_mode.initial_provider(c.provider);
                    bdm_ports::IngestRepository::save_job(&mut repo, &job)
                        .map_err(|e| e.to_string())?;
                    Ok::<_, String>(job)
                })
                .collect::<Result<Vec<_>, _>>()?
        };
        if jobs.is_empty() {
            return Err("相同下载任务已提交，进度可在全部任务中查看。".into());
        }
        for mut job in jobs {
            if self.download_owned(job.id) {
                return Err("此任务已在队列中。".into());
            }
            self.queue_journal()?.put(true, job.id, Intent::Run)?;
            job.state = "queued".into();
            job.error = None;
            bdm_ports::IngestRepository::save_job(&mut repo, &job).map_err(|e| e.to_string())?;
            self.record_download(job.clone());
            self.ingest.waiting.push_back(job);
        }
        self.workflows.auto_analysis_enabled = true;
        self.ingest.error = None;
        self.pump_downloads(ctx);
        self.log("INFO", "图片下载任务已提交。");
        Ok(())
    }

    fn spawn_download(&self, ctx: &egui::Context, mut job: IngestJob) -> Result<Download, String> {
        if self.workflow_blocks_ingest() {
            return Err("正在写入去重结果，请稍后重试。".into());
        }
        let mut repo = self.workflow_repo()?;
        let collection = job.collection_id;
        let original = Some(job.clone());
        let credentials = self.saved_danbooru_credentials();
        let gelbooru_credentials = self.saved_gelbooru_credentials();
        let source_mode = job.source_mode;
        let pause = Arc::new(AtomicBool::new(false));
        let paused = pause.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("image-ingestion".into())
            .spawn(move || {
                let danbooru: Box<dyn bdm_ports::MediaProvider> =
                    match credentials.and_then(|credentials| {
                        bdm_infrastructure::danbooru::DanbooruProvider::for_source(
                            credentials,
                            source_mode,
                        )
                    }) {
                        Ok(provider) => Box::new(provider),
                        Err(error) => {
                            Box::new(bdm_infrastructure::providers::UnavailableProvider(error))
                        }
                    };
                let gelbooru: Box<dyn bdm_ports::MediaProvider> = match gelbooru_credentials
                    .and_then(bdm_infrastructure::gelbooru::GelbooruProvider::new)
                {
                    Ok(provider) => Box::new(provider.with_cancel(signal.clone())),
                    Err(error) => {
                        Box::new(bdm_infrastructure::providers::UnavailableProvider(error))
                    }
                };
                {
                    let progress = |j: &bdm_domain::ingest::IngestJob| {
                        let _ = sender.send(j.clone());
                        repaint.request_repaint();
                    };
                    let result = if job.provider == bdm_domain::sources::SourceProvider::Pixiv {
                        bdm_infrastructure::pixiv::PixivProvider::for_job(
                            &repo,
                            &job,
                            signal.clone(),
                        )
                        .and_then(|provider| {
                            bdm_application::ingest::run(
                                &provider, &mut repo, &mut job, &signal, progress,
                            )
                        })
                    } else {
                        bdm_application::ingest::run_with_fallback(
                            danbooru.as_ref(),
                            gelbooru.as_ref(),
                            &mut repo,
                            &mut job,
                            &signal,
                            progress,
                        )
                    };
                    if let Err(error) = result {
                        job.state = if error == bdm_ports::IngestError::Cancelled {
                            if paused.load(Ordering::Acquire) {
                                "paused"
                            } else {
                                "cancelled"
                            }
                        } else {
                            "failed"
                        }
                        .into();
                        job.error = Some(format!(
                            "{}：{}",
                            job.source_label(),
                            job.error
                                .as_deref()
                                .map(str::to_owned)
                                .unwrap_or_else(|| error.to_string())
                        ));
                        let _ = bdm_ports::IngestRepository::save_job(&mut repo, &job);
                        if job.state == "paused" {
                            job.error = None;
                            let _ = bdm_ports::IngestRepository::save_job(&mut repo, &job);
                        }
                        let _ = sender.send(job);
                    }
                }
                repaint.request_repaint();
            })
            .map_err(|_| "无法启动下载线程。")?;
        Ok(Download {
            collection,
            original,
            cancel,
            pause,
            receiver,
        })
    }

    pub fn poll_ingest(&mut self, ctx: &egui::Context) {
        self.poll_ingest_at(ctx, std::time::Instant::now());
    }

    pub(crate) fn poll_ingest_at(&mut self, ctx: &egui::Context, now: std::time::Instant) {
        self.pump_downloads(ctx);
        if self.ingest.downloads.is_empty() {
            return;
        }
        let mut updates = Vec::new();
        let mut finished = Vec::new();
        for (&id, worker) in &self.ingest.downloads {
            loop {
                match worker.receiver.try_recv() {
                    Ok(j) => updates.push(j),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished.push(id);
                        break;
                    }
                }
            }
        }
        let changed = !updates.is_empty();
        let done = !finished.is_empty();
        for job in updates {
            self.record_download(job);
        }
        for id in finished {
            self.ingest.downloads.remove(&id);
            if let Some(schedule) = &self.schedule {
                if let Err(e) = schedule.finish(true, id) {
                    self.ingest.error = Some(e);
                }
            }
        }
        self.pump_downloads(ctx);
        self.ingest.refresh_pending |= changed;
        let refresh = done
            || (self.ingest.refresh_pending
                && self.ingest.last_refresh.is_none_or(|last| {
                    now.saturating_duration_since(last) >= std::time::Duration::from_millis(350)
                }));
        if refresh {
            self.ingest.refresh_pending = false;
            self.ingest.last_refresh = Some(now);
            if let Err(error) = self.sync_catalog(ctx) {
                self.ingest.error = Some(error);
            }
        }
        if refresh {
            self.start_background_analysis(ctx);
        }
        if self.ingest_active() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
    }

    pub fn download_controls(&mut self, ui: &mut egui::Ui) {
        if self.demo || self.is_capture() {
            return;
        }
        let enabled = !self.demo
            && !self.is_capture()
            && !self.image_editor.active()
            && (self.context.is_some() || !self.selected.is_empty());
        ui.horizontal(|ui| {
            let minimum = self.prefs.minimum_short_side;
            let hint = format!("下载图片（短边 ≥ {minimum} px），展开菜单可选不限尺寸");
            ui.spacing_mut().item_spacing.x = 0.0;
            if ui
                .add_enabled_ui(enabled, |ui| icon_button(ui, "download", &hint, false))
                .inner
                .on_disabled_hover_text("选择画师、角色或标签合集，或进入单个收藏的图库。")
                .clicked()
            {
                self.start_download(ui.ctx(), false, minimum);
            }
            let menu = ui.add_enabled_ui(enabled, |ui| {
                egui::menu::menu_custom_button(
                    ui,
                    egui::Button::new("")
                        .frame(false)
                        .min_size(vec2(24.0, 40.0)),
                    |ui| {
                        ui.set_max_width(230.0);
                        if ui
                            .button("不限尺寸下载（保留原图）")
                            .on_hover_text("重新扫描并复用已有图片。无可用源文件的帖子仍会跳过。")
                            .clicked()
                        {
                            ui.close_menu();
                            self.start_download(ui.ctx(), false, 1);
                        }
                        ui.separator();
                        ui.label(format!("按设置下载 · 短边 ≥ {minimum} px"));
                        if ui.button("保留原图并下载").clicked() {
                            ui.close_menu();
                            self.start_download(ui.ctx(), false, minimum);
                        }
                        if ui
                            .button("只存 JPEG 母版并下载")
                            .on_hover_text("不留原图，来源失效后无法找回细节。")
                            .clicked()
                        {
                            ui.close_menu();
                            self.start_download(ui.ctx(), true, minimum);
                        }
                    },
                )
            });
            let arrow = menu.inner.response;
            let rect = arrow.rect;
            if arrow.hovered() {
                ui.painter().rect_filled(rect, 8.0, NAV);
            }
            icon(
                ui,
                egui::Rect::from_center_size(rect.center(), vec2(14.0, 14.0)),
                "chevron",
                if enabled {
                    INK
                } else {
                    MUTED.gamma_multiply(0.45)
                },
            );
            arrow
                .on_hover_text("本次下载的尺寸和存放方式")
                .on_hover_cursor(egui::CursorIcon::PointingHand);
        });
    }

    /// `master_only` runs this one download without keeping the full originals.
    pub(crate) fn download_label(&self) -> &'static str {
        self.download_label_for(self.context)
    }

    pub(crate) fn download_label_for(&self, collection: Option<usize>) -> &'static str {
        if collection.is_some_and(|id| {
            self.ingest
                .downloads
                .values()
                .any(|w| w.collection == id as i64)
        }) {
            "下载中"
        } else if collection.is_some_and(|id| {
            self.ingest
                .waiting
                .iter()
                .any(|w| w.collection_id == id as i64)
        }) {
            "排队中"
        } else if self.ingest.downloads.len() >= self.prefs.task_slots[0] {
            "加入队列"
        } else {
            "下载"
        }
    }

    pub(crate) fn start_download(&mut self, ctx: &egui::Context, master_only: bool, minimum: u32) {
        match self.start_ingest_policy(ctx, None, master_only, minimum) {
            Ok(()) => self.notify(ctx, "下载任务已提交，可在总览查看进度。"),
            Err(error) => {
                self.notify(ctx, &error);
                self.ingest.error = Some(error);
            }
        }
    }

    pub(crate) fn cancel_batch_button(&mut self, ui: &mut egui::Ui) {
        if self.ingest_active() {
            let requested = self.ingest.waiting.is_empty()
                && self
                    .ingest
                    .downloads
                    .values()
                    .all(|worker| worker.cancel.load(Ordering::Relaxed));
            let label = if requested {
                "取消中"
            } else {
                "取消本批"
            };
            if ui
                .add_enabled(
                    !requested && !self.demo && !self.is_capture(),
                    egui::Button::new(label).small(),
                )
                .on_hover_text("停止本批桌面下载，保留已入库的图片；不影响 Agent 任务。")
                .clicked()
            {
                let ids = self
                    .ingest
                    .downloads
                    .keys()
                    .copied()
                    .chain(self.ingest.waiting.iter().map(|j| j.id))
                    .collect::<Vec<_>>();
                for id in ids {
                    if let Err(error) = self.stop_download(id, false) {
                        self.ingest.error = Some(error);
                    }
                }
            }
        }
    }

    pub fn ingestion_status(&mut self, ui: &mut egui::Ui) {
        let (checking, interrupted) = self.original_check_status();
        if !self.ingest.stored.is_empty() {
            ui.horizontal_wrapped(|ui| {
                if self.ingest.missing_originals > 0 {
                    ui.colored_label(
                        DANGER,
                        format!(
                            "{} 张原图文件暂时找不到，元数据仍已保留。",
                            self.ingest.missing_originals
                        ),
                    );
                }
                if interrupted {
                    ui.colored_label(DANGER, "文件检查未完成，请重新检查。");
                }
                if checking {
                    ui.small("正在后台检查原图…");
                } else if ui
                    .small_button("检查原图文件")
                    .on_hover_text("仅检查路径，不重新加载图库或删除文件。")
                    .clicked()
                {
                    self.check_originals();
                }
            });
        }
        if let Some(error) = &self.ingest.error {
            ui.add(egui::Label::new(RichText::new(error).size(12.0).color(DANGER)).wrap());
        }
        let jobs: Vec<_> = self
            .ingest
            .jobs
            .iter()
            .filter(|job| {
                !job.dismissed
                    && job.state != "completed"
                    && !(self.surface.show_tasks && self.surface.agent_index.has_download(job.id))
                    && self.task_matches(
                        "download",
                        &format!("{} {} {}", job.id, job.tag, job.source_label()),
                        &job.state,
                    )
            })
            .cloned()
            .collect();
        if jobs.is_empty()
            && (!self.ingest_active() || !self.task_matches("download", "", "running"))
        {
            return;
        }
        egui::Frame::none().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("图片下载").size(12.0).color(MUTED));
                self.cancel_batch_button(ui);
            });
            ui.add_space(10.0);
            for (index, job) in jobs.into_iter().rev().enumerate() {
                if index > 0 {
                    ui.separator();
                    ui.add_space(6.0);
                }
                let active = self.ingest_active();
                let catalog = self.catalog.path.as_deref().and_then(|path| {
                    bdm_infrastructure::catalog::SqliteCatalog::connect_existing(path, true).ok()
                });
                let managed = catalog.as_ref().is_some_and(|repo| {
                    bdm_infrastructure::agent::jobs::managed_download(repo, job.id)
                });
                let owned = self.download_owned(job.id);
                let action = if owned {
                    Some("暂停")
                } else {
                    download_action(managed, false, &job.state)
                };
                let mut clear = false;
                let clicked = task_row(
                    ui,
                    TaskRow {
                        kind: "image",
                        title: &job.tag,
                        subtitle: &format!(
                            "{} · 短边 ≥ {} px",
                            job.source_label(),
                            job.minimum_short_side
                        ),
                        state: &job.state,
                        action,
                        enabled: !self.demo && !self.is_capture(),
                        error: job.error.as_deref().or(job.fallback_reason.as_deref()),
                    },
                    |ui| {
                        for (label, value, color) in [
                            ("检查", job.progress.examined, MUTED),
                            ("入库", job.progress.imported, ACCENT),
                            ("复用", job.progress.duplicates, MUTED),
                            (
                                "跳过",
                                job.progress
                                    .skipped
                                    .saturating_sub(job.progress.previously_deleted),
                                MUTED,
                            ),
                            ("已删除跳过", job.progress.previously_deleted, MUTED),
                            (
                                "失败",
                                job.progress.failed,
                                if job.progress.failed > 0 {
                                    DANGER
                                } else {
                                    MUTED
                                },
                            ),
                        ] {
                            if label == "已删除跳过" && value == 0 {
                                continue;
                            }
                            if label == "跳过" && value > 0 {
                                ui.small(format!("跳过 {value}")).on_hover_ui(|ui| {
                                    let counts = catalog
                                        .as_ref()
                                        .and_then(|db| db.download_skip_counts(job.id).ok());
                                    if let Some((small, unavailable)) = counts {
                                        let other = value.saturating_sub(small + unavailable);
                                        ui.label(format!("尺寸不足 {small}"));
                                        ui.label(format!("源文件不可用 {unavailable}"));
                                        ui.label(format!("其他 {other}"));
                                        if small > 0 {
                                            ui.label("可选「不限尺寸下载」补下小图。");
                                        }
                                    } else {
                                        ui.label("暂时无法读取跳过原因");
                                    }
                                });
                            } else {
                                task_metric(ui, label, value, color);
                            }
                        }
                        if !active && !self.demo && !self.is_capture() {
                            clear = ui
                                .small_button("清除")
                                .on_hover_text("移出任务列表，保留已下载图片")
                                .clicked();
                        }
                    },
                );
                if clear {
                    self.dismiss_dashboard_task(true, job.id);
                }
                if clicked {
                    if managed {
                        let result = (|| {
                            let path = self.catalog.path.as_deref().ok_or("本地数据库未打开")?;
                            let mut repo =
                                bdm_infrastructure::catalog::SqliteCatalog::connect_existing(
                                    path, false,
                                )
                                .map_err(|e| e.to_string())?;
                            bdm_infrastructure::agent::jobs::control_download(
                                &mut repo,
                                job.id,
                                if matches!(job.state.as_str(), "running" | "queued") {
                                    "pause"
                                } else {
                                    "resume"
                                },
                            )
                            .map_err(|e| e.to_string())?;
                            self.ingest.jobs = repo.list_jobs().map_err(|e| e.to_string())?;
                            Ok::<_, String>(())
                        })();
                        if let Err(error) = result {
                            self.ingest.error = Some(error);
                        }
                    } else if owned {
                        if let Err(e) = self.stop_download(job.id, true) {
                            self.ingest.error = Some(e);
                        }
                    } else if let Err(error) = self.start_ingest(ui.ctx(), Some(job.id)) {
                        self.ingest.error = Some(error);
                    }
                }
            }
        });
        ui.add_space(12.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdm_domain::ingest::SourcePost;

    #[test]
    fn wheel_zoom_loads_detail_once_and_manual_preview_keeps_the_zoom() {
        let (_home, mut app, media) = crate::image_editor::tests::imported_app();
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let id = media.id as usize;
        app.image_editor.visible = false;
        assert!(!app.prefs.auto_load_review_original);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.media_review.session.ready != Some(id) {
            review_frame(&ctx, &mut app, vec![]);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(app.ingest.detail_requested.is_none());
        let pointer = app.media_review.canvas.unwrap().center();
        review_frame(
            &ctx,
            &mut app,
            vec![
                egui::Event::PointerMoved(pointer),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, 180.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let zoom = app.media_review.view.zoom;
        assert!(zoom > 1.0);
        assert_eq!(app.ingest.detail_requested, Some(id));
        while app.ingest.detail_texture.is_none() {
            review_frame(&ctx, &mut app, vec![egui::Event::PointerGone]);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.media_review.view.zoom, zoom);
        click_original_control(&ctx, &mut app);
        review_frame(&ctx, &mut app, vec![]);
        assert!(app.ingest.detail_requested.is_none());
        assert_eq!(app.media_review.view.zoom, zoom);
        assert_eq!(app.media_review.session.ready, Some(id));
    }

    #[test]
    fn review_loads_a_preview_without_holding_full_detail_until_requested() {
        let mut app = BdmApp::from_preferences(crate::model::Preferences::default(), false, None);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("original.png");
        let thumbnail = directory.path().join("thumbnail.png");
        image::RgbImage::from_pixel(80, 60, image::Rgb([30, 60, 90]))
            .save(&path)
            .unwrap();
        image::RgbImage::from_pixel(16, 12, image::Rgb([30, 60, 90]))
            .save(&thumbnail)
            .unwrap();
        app.ingest.stored.insert(
            1,
            StoredMedia {
                training_master: None,
                artist_scope: Default::default(),
                character_override: Default::default(),
                id: 1,
                path: path.clone(),
                thumbnail,
                sha256: String::new(),
                source_sha256: String::new(),
                collections: BTreeSet::new(),
                keep: false,
                minimum_short_side: 1,
                flatten_transparency: true,
                edit: None,
                post: SourcePost {
                    created_at: None,
                    provider: bdm_domain::sources::SourceProvider::Danbooru,
                    id: 100,
                    md5: String::new(),
                    file_url: None,
                    file_ext: "png".into(),
                    file_size: 1,
                    image_width: 80,
                    image_height: 60,
                    tag_string: String::new(),
                    tag_string_artist: String::new(),
                    tag_string_character: String::new(),
                    tag_string_general: String::new(),
                    tag_string_copyright: String::new(),
                    tag_string_meta: String::new(),
                    rating: "g".into(),
                    is_deleted: false,
                },
            },
        );
        let media = Media {
            id: 1,
            artist: None,
            character: None,
            tags: Vec::new(),
            keep: false,
            optimized: false,
            caption: false,
            width: 80,
            height: 60,
            rating: 1,
        };
        app.library.media = vec![media.clone(), Media { id: 2, ..media }];
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        app.open_media(1);
        for _ in 0..3 {
            review_frame(&ctx, &mut app, Vec::new());
        }
        let preview_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.media_review.session.ready != Some(1) {
            app.ingest.thumbnails.poll(&ctx, &mut app.ingest.textures);
            review_frame(&ctx, &mut app, Vec::new());
            assert!(std::time::Instant::now() < preview_deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(app.review_texture(&ctx, 1).is_none());
        assert!(app.ingest.detail_requested.is_none());
        assert!(app.ingest.detail_pending.is_none());
        assert!(app.ingest.detail_error.is_none());
        // A ready preview may beat the thumbnail on fast machines.
        if let Some(texture) = app.ingest.textures.get(&1) {
            assert_eq!(texture.size(), [16, 12]);
        }
        click_original_control(&ctx, &mut app);
        assert_eq!(app.ingest.detail_requested, Some(1));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let texture = loop {
            if let Some(texture) = app.review_texture(&ctx, 1) {
                break texture;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(texture.size(), [80, 60]);
        assert!(app.review_texture(&ctx, 2).is_none());
        // Returning to thumbnails releases the original; polling cannot start it again.
        click_original_control(&ctx, &mut app);
        assert!(app.ingest.detail_texture.is_none());
        assert!(app.review_texture(&ctx, 1).is_none());
        assert!(app.ingest.detail_pending.is_none());

        // A late decode reply is discarded when navigation changes the current image.
        let (sender, receiver) = mpsc::channel();
        app.ingest.detail_requested = Some(1);
        app.ingest.detail_pending = Some((1, receiver));
        app.dialog = Some(crate::app::Dialog::Media(2));
        review_frame(&ctx, &mut app, Vec::new());
        assert!(sender.send(Ok(egui::ColorImage::example())).is_err());
        assert!(app.ingest.detail_requested.is_none());
        assert!(app.ingest.detail_texture.is_none());
        app.open_media(1);
        review_frame(&ctx, &mut app, Vec::new());
        assert!(app.ingest.detail_pending.is_none());

        std::fs::write(&path, b"invalid image").unwrap();
        assert!(app.review_texture(&ctx, 1).is_none());
        assert!(
            app.ingest.detail_error.is_none(),
            "browsing must not create a full-detail decode request"
        );
        click_original_control(&ctx, &mut app);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.ingest.detail_error.is_none() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
            app.review_texture(&ctx, 1);
        }
        assert!(app.review_texture(&ctx, 1).is_none());
        assert!(
            app.ingest.detail_pending.is_none(),
            "failed images must wait for explicit retry"
        );
        image::RgbImage::from_pixel(80, 60, image::Rgb([30, 60, 90]))
            .save(&path)
            .unwrap();
        app.load_review_original(&ctx, 1);
        while app.review_texture(&ctx, 1).is_none() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        review_frame(
            &ctx,
            &mut app,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );
        assert!(app.dialog.is_none());
        assert!(app.ingest.detail_requested.is_none());
        assert!(app.ingest.detail_texture.is_none());
        app.open_media(1);
        review_frame(&ctx, &mut app, Vec::new());
        assert!(app.review_texture(&ctx, 1).is_none());
        assert!(app.ingest.detail_pending.is_none());

        // The saved default applies once per image; a manual thumbnail override survives idle frames.
        toggle_original_setting(&ctx, &mut app);
        assert!(app.prefs.auto_load_review_original);
        app.open_media(1);
        review_frame(&ctx, &mut app, Vec::new());
        assert_eq!(app.ingest.detail_requested, Some(1));
        click_original_control(&ctx, &mut app);
        for _ in 0..3 {
            review_frame(&ctx, &mut app, Vec::new());
        }
        assert!(app.ingest.detail_requested.is_none());
        assert!(app.ingest.detail_pending.is_none());
        let mut second = app.ingest.stored[&1].clone();
        second.id = 2;
        app.ingest.stored.insert(2, second);
        app.dialog = Some(crate::app::Dialog::Media(2));
        review_frame(&ctx, &mut app, Vec::new());
        assert_eq!(app.ingest.detail_requested, Some(2));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.review_texture(&ctx, 2).is_none() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        toggle_original_setting(&ctx, &mut app);
        assert!(!app.prefs.auto_load_review_original);
        app.open_media(1);
        review_frame(&ctx, &mut app, Vec::new());
        assert!(app.ingest.detail_requested.is_none());
        assert!(app.ingest.detail_pending.is_none());
    }

    fn toggle_original_setting(ctx: &egui::Context, app: &mut BdmApp) {
        let frame = |app: &mut BdmApp, events| {
            app.ingest.original_setting_button = None;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(1050.0, 720.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        egui::ScrollArea::vertical().show(ui, |ui| app.settings_page(ui));
                    });
                },
            );
        };
        // Center the actual checkbox after layout. Wait for scrolling and hit testing
        // to settle before sending a real click, independent of fonts and card height.
        frame(app, Vec::new());
        app.ingest.reveal_original_setting = true;
        frame(app, Vec::new());
        let mut last = None;
        let pos = (0..90)
            .find_map(|_| {
                frame(app, Vec::new());
                let current = app.ingest.original_setting_button;
                let stable = current == last;
                last = current;
                current.filter(|_| stable).map(|rect| rect.center())
            })
            .expect("original image preference should be visible and enabled after scrolling");
        for pressed in [true, false] {
            frame(
                app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ],
            );
        }
    }

    fn review_frame(ctx: &egui::Context, app: &mut BdmApp, events: Vec<egui::Event>) {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(1050.0, 720.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| app.show_dialog(ctx),
        );
    }

    fn click_original_control(ctx: &egui::Context, app: &mut BdmApp) {
        let pos = app.media_review.load_original_button.unwrap().center();
        for pressed in [true, false] {
            review_frame(
                ctx,
                app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ],
            );
        }
    }

    #[test]
    fn only_managed_downloads_offer_pause_and_unknown_states_have_no_action() {
        for active in [false, true] {
            assert_eq!(download_action(true, active, "running"), Some("暂停"));
            assert_eq!(download_action(true, active, "queued"), Some("暂停"));
            assert_eq!(download_action(true, active, "paused"), Some("继续"));
            assert_eq!(download_action(true, active, "pausing"), None);
            assert_eq!(download_action(true, active, "cancelled"), None);
            for managed in [false, true] {
                assert_eq!(download_action(managed, active, "unknown"), None);
                assert_eq!(download_action(managed, active, "completed"), None);
            }
        }
        assert_eq!(download_action(false, true, "running"), None);
        assert_eq!(download_action(false, true, "cancelled"), None);
        assert_eq!(download_action(false, false, "running"), None);
        assert_eq!(download_action(false, false, "queued"), Some("启动"));
        assert_eq!(download_action(false, false, "interrupted"), Some("继续"));
        for state in ["cancelled", "deferred", "failed"] {
            assert_eq!(download_action(false, false, state), Some("重试"));
        }
    }

    #[test]
    fn desktop_cancel_stops_the_batch_and_offers_retry_only_after_worker_exit() {
        use bdm_domain::catalog::{CollectionKind, SourceTag};
        use bdm_infrastructure::{catalog::SqliteCatalog, providers::UnavailableProvider};
        use bdm_ports::{CatalogError, CollectionRepository, IngestError};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("catalog.sqlite3");
        let mut repo = SqliteCatalog::open(&path).unwrap();
        let record = repo
            .add(
                CollectionKind::Artist,
                &SourceTag {
                    provider: bdm_domain::sources::SourceProvider::Danbooru,
                    id: 1,
                    name: "test_artist".into(),
                    category: 1,
                    post_count: 1,
                },
            )
            .unwrap()
            .record;
        let mut job = repo
            .new_job(record.id, record.name, directory.path().join("images"), 800)
            .unwrap();
        let mut app = BdmApp::from_preferences(crate::model::Preferences::default(), false, None);
        app.catalog.path = Some(path);
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        app.pending_for_test(receiver);
        app.ingest.downloads.get_mut(&0).unwrap().cancel = cancel.clone();

        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let frame = |app: &mut BdmApp, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(1050.0, 720.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.dashboard(ui));
                },
            )
            .shapes
            .into_iter()
            .filter_map(|shape| match shape.shape {
                egui::Shape::Text(t) => {
                    Some((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.0))
                }
                _ => None,
            })
            .collect::<BTreeMap<_, _>>()
        };
        // A slow first source lookup need not send a progress row before cancellation.
        frame(&mut app, vec![]);
        let shown = frame(&mut app, vec![]);
        assert!(!shown.contains_key("暂无进行中的任务"));
        let pos = shown["取消本批"];
        for pressed in [true, false] {
            frame(
                &mut app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ],
            );
        }
        assert!(cancel.load(Ordering::Relaxed));
        let provider = UnavailableProvider(CatalogError::Network);
        assert_eq!(
            bdm_application::ingest::run_with_fallback(
                &provider,
                &provider,
                &mut repo,
                &mut job,
                &cancel,
                |progress| sender.send(progress.clone()).unwrap()
            ),
            Err(IngestError::Cancelled)
        );
        app.poll_ingest(&ctx);
        let waiting = frame(&mut app, vec![]);
        assert!(waiting.contains_key("取消中"));
        assert!(!waiting.contains_key("重试"));
        drop(sender);
        app.poll_ingest(&ctx);
        let finished = frame(&mut app, vec![]);
        assert_eq!(repo.list_jobs().unwrap()[0].state, "cancelled");
        assert!(finished.contains_key("已取消") && finished.contains_key("重试"));
        for absent in ["取消本批", "取消中", "暂停", "继续"] {
            assert!(!finished.contains_key(absent), "{absent}");
        }
    }

    #[test]
    fn download_allows_other_task_types_but_never_skips_profile_validation() {
        let mut app = BdmApp::from_preferences(crate::model::Preferences::default(), false, None);
        let path =
            std::env::temp_dir().join(format!("bdm-ingest-gate-{}.sqlite3", std::process::id()));
        app.catalog.path = Some(path.clone());
        let (_sender, receiver) = mpsc::channel();
        app.pending_for_test(receiver);
        let ctx = egui::Context::default();
        app.start_background_analysis(&ctx);
        assert!(!app.workflow_active());
        let error = app
            .start_workflow(&ctx, "optimize", vec![1], None)
            .unwrap_err();
        assert!(error.contains("API 配置"), "{error}");
        assert!(app.workflows.jobs.is_empty());
        std::fs::remove_file(path).unwrap();
    }
}
