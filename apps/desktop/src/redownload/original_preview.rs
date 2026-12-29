use super::{source_provider, BdmApp};
use crate::{app::Dialog, theme::*};
use bdm_domain::{
    ingest::StoredMedia,
    sources::{DownloadSource, SourceProvider},
};
use bdm_infrastructure::{
    agent::CatalogObserver, catalog::SqliteCatalog, editing::check_source_original_preview,
};
use bdm_ports::IngestError;
use eframe::egui::{self, vec2, RichText};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, SystemTime},
};

#[cfg(test)]
pub(crate) type PreviewProvider = Box<dyn FnOnce() -> Box<dyn bdm_ports::MediaProvider> + Send>;

type PreviewResult = Result<VerifiedPreview, String>;
struct VerifiedPreview {
    requested: PreviewBinding,
    pixels: image::RgbaImage,
}
const REOPEN: &str = "图库、图片版本或来源已变化，请关闭后重新打开来源原图。";

/// The source the user actually saw in the chooser, not the same numeric ID
/// later resolved in whoever's catalog happens to be open.
pub(super) struct PreviewBinding {
    catalog: PathBuf,
    file_id: (u64, u64, SystemTime),
    media: StoredMedia,
    mode: DownloadSource,
}

impl PreviewBinding {
    pub(super) fn capture(app: &BdmApp, id: usize) -> Option<Self> {
        let catalog = app.catalog.path.as_ref()?.clone();
        let file_id = CatalogObserver::file_identity(&catalog)?;
        Some(Self {
            catalog,
            file_id,
            media: app.ingest.stored.get(&id)?.clone(),
            mode: app.prefs.download_source,
        })
    }

    pub(super) fn label(&self) -> String {
        let site = if self.media.post.provider == SourceProvider::Danbooru
            && self.mode == DownloadSource::Safebooru
        {
            "Danbooru（Safebooru 限制）"
        } else {
            self.media.post.provider.label()
        };
        let revision: String = self.media.sha256.chars().take(12).collect();
        format!(
            "{site} · 作品 #{} · 当前版本 {revision}",
            self.media.post.id
        )
    }

    pub(super) fn unavailable_reason(&self) -> Option<String> {
        check_source_original_preview(&self.media)
            .err()
            .map(|error| error.to_string())
    }

    fn file_is_current(&self) -> bool {
        CatalogObserver::file_identity(&self.catalog) == Some(self.file_id)
    }

    fn ensure_current(&self, app: &BdmApp, id: usize) -> Result<(), String> {
        let current = app.ingest.stored.get(&id).ok_or(REOPEN)?;
        if app.catalog.path.as_ref() != Some(&self.catalog)
            || app.prefs.download_source != self.mode
            || !self.file_is_current()
            || current.id != self.media.id
            || current.path != self.media.path
            || current.sha256 != self.media.sha256
            || current.post != self.media.post
            || current.source_sha256 != self.media.source_sha256
            || current.edit != self.media.edit
        {
            return Err(REOPEN.into());
        }
        Ok(())
    }
}

pub(crate) struct OriginalPreview {
    id: usize,
    source_label: Option<String>,
    catalog: Option<PathBuf>,
    visible: bool,
    state: State,
}

enum State {
    Downloading(Download),
    Ready(egui::TextureHandle),
    Failed(String),
}

struct Download {
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<PreviewResult>>,
}

impl Drop for Download {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl OriginalPreview {
    pub(crate) fn visible(&self) -> bool {
        self.visible
    }

    pub(super) fn pending(&self) -> bool {
        matches!(self.state, State::Downloading(_))
    }
}

impl BdmApp {
    pub(super) fn request_original_preview(
        &mut self,
        ctx: &egui::Context,
        id: usize,
        binding: Option<PreviewBinding>,
    ) {
        if self.sfw {
            self.notify(ctx, "来源原图尚未单独核验分级，已隐藏预览。");
            return;
        }
        if self
            .original_preview
            .as_ref()
            .is_some_and(OriginalPreview::pending)
        {
            self.notify(ctx, "上一个来源原图下载正在结束，请稍后再试。");
            return;
        }
        let catalog = self.catalog.path.clone();
        let source_label = binding.as_ref().map(PreviewBinding::label);
        let state = self
            .start_original_preview(ctx, id, binding)
            .map_or_else(State::Failed, State::Downloading);
        self.original_preview = Some(OriginalPreview {
            id,
            source_label,
            catalog,
            visible: true,
            state,
        });
        ctx.request_repaint();
    }

    fn start_original_preview(
        &mut self,
        ctx: &egui::Context,
        id: usize,
        binding: Option<PreviewBinding>,
    ) -> Result<Download, String> {
        if self.demo || self.is_capture() {
            return Err("示例预览模式不会下载来源原图。".into());
        }
        let binding = binding.ok_or("未能确认图库和来源身份，请重新打开图片。")?;
        check_source_original_preview(&binding.media).map_err(|error| error.to_string())?;
        binding.ensure_current(self, id)?;
        let source = binding.media.post.provider;
        let mode = binding.mode;
        if mode == DownloadSource::Safebooru
            && source == SourceProvider::Danbooru
            && binding.media.post.rating != "g"
        {
            return Err("当前选择 Safebooru，仅允许查看全年龄（General）图片。".into());
        }
        #[cfg(test)]
        let test_provider = self.media_review.original_preview_provider.take();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let repaint = ctx.clone();
        let worker = std::thread::Builder::new()
            .name("preview-source-original".into())
            .spawn(move || {
                let result = (|| {
                    if stop.load(Ordering::Relaxed) || !binding.file_is_current() {
                        return Err(REOPEN.into());
                    }
                    let repo = SqliteCatalog::connect_existing(&binding.catalog, true)
                        .map_err(|error| error.to_string())?;
                    if !binding.file_is_current() {
                        return Err(REOPEN.into());
                    }
                    // Direct media requests do not require saved account
                    // credentials. Do not even read them for this action.
                    #[cfg(test)]
                    let provider = test_provider.map_or_else(
                        || source_provider(source, mode, None),
                        |provider| Ok(provider()),
                    )?;
                    #[cfg(not(test))]
                    let provider = source_provider(source, mode, None)?;
                    let preview = repo
                        .preview_source_original(&binding.media, provider.as_ref(), &stop)
                        .map_err(|error| match error {
                            IngestError::Integrity => {
                                "来源内容与已记录的原图校验值不符，未显示或替换图片。".into()
                            }
                            other => other.to_string(),
                        })?;
                    if !binding.file_is_current() {
                        return Err(REOPEN.into());
                    }
                    Ok(preview)
                })();
                repaint.request_repaint();
                result.map(|pixels| VerifiedPreview {
                    requested: binding,
                    pixels,
                })
            })
            .map_err(|_| "无法启动来源原图预览任务。")?;
        Ok(Download {
            cancel,
            worker: Some(worker),
        })
    }

    pub(crate) fn close_original_preview(&mut self) {
        let Some(preview) = self.original_preview.as_mut() else {
            return;
        };
        if let State::Downloading(job) = &preview.state {
            // The top-level slot survives replacing ReviewState on catalog
            // switch. Hold it until the thread and its cleanup actually exit.
            job.cancel.store(true, Ordering::Relaxed);
            preview.visible = false;
        } else {
            self.original_preview = None;
        }
    }

    pub(crate) fn poll_original_preview(&mut self, ctx: &egui::Context) {
        if self.original_preview.as_ref().is_some_and(|preview| {
            !matches!(self.dialog, Some(Dialog::Media(id)) if id == preview.id)
                || self.catalog.path != preview.catalog
        }) {
            self.close_original_preview();
        }
        let Some(preview) = self.original_preview.as_mut() else {
            return;
        };
        let State::Downloading(job) = &mut preview.state else {
            return;
        };
        if !job
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        let Some(worker) = job.worker.take() else {
            return;
        };
        let result = worker
            .join()
            .unwrap_or_else(|_| Err("来源原图预览任务意外结束。".into()));
        if !preview.visible {
            self.original_preview = None;
            return;
        }
        let id = preview.id;
        let result = result.and_then(|verified| {
            // The worker verified the catalog too, but may have finished before
            // another catalog took its path or the UI observed a source change.
            // At delivery use one existing metadata identity check and the
            // already-loaded UI record. Never reopen SQLite or force a sync here.
            verified.requested.ensure_current(self, id).map_err(|_| {
                "下载完成后图库、图片版本或来源已变化，未显示预览。请重新打开来源原图。".to_owned()
            })?;
            Ok(verified.pixels)
        });
        let Some(preview) = self.original_preview.as_mut() else {
            return;
        };
        preview.state = match result {
            Ok(pixels) => {
                let size = [pixels.width() as usize, pixels.height() as usize];
                let color = egui::ColorImage::from_rgba_unmultiplied(size, pixels.as_raw());
                State::Ready(crate::textures::load(
                    ctx,
                    "transient-source-original",
                    color,
                    egui::TextureOptions::LINEAR,
                ))
            }
            Err(error) => State::Failed(error),
        };
    }

    pub(crate) fn show_original_preview(&mut self, ctx: &egui::Context) {
        if self.sfw {
            return;
        }
        let Some(preview) = self.original_preview.as_ref().filter(|p| p.visible) else {
            return;
        };
        let screen = ctx.screen_rect();
        let width = (screen.width() - 90.0).clamp(245.0, 790.0);
        let height = (screen.height() - 170.0).clamp(98.0, 520.0);
        let mut close = false;
        egui::Window::new("来源原图临时预览")
            .id(egui::Id::new("source_original_preview"))
            .order(egui::Order::Tooltip)
            .collapsible(false)
            .resizable(false)
            .movable(false)
            .title_bar(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .frame(card().inner_margin(18.0))
            .show(ctx, |ui| {
                ui.set_max_width(width);
                ui.label(RichText::new("来源原图临时预览").font(medium(18.0)));
                ui.label(format!("图片 #{} · 不保存或替换当前图片", preview.id));
                if let Some(label) = &preview.source_label {
                    ui.label(label);
                }
                ui.add_space(8.0);
                match &preview.state {
                    State::Downloading(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("正在下载并校验来源原图…");
                        });
                    }
                    State::Ready(texture) => {
                        ui.label("已核对原图 SHA-256。以下仅为缩略显示。");
                        let size = texture.size_vec2();
                        let scale = (width / size.x).min(height / size.y).min(1.0);
                        ui.image((texture.id(), size * scale));
                    }
                    State::Failed(error) => {
                        ui.label(RichText::new("未能预览来源原图").color(DANGER));
                        ui.label(error);
                    }
                }
                ui.add_space(8.0);
                close = ui
                    .button(if preview.pending() {
                        "取消"
                    } else {
                        "关闭"
                    })
                    .clicked();
            });
        if close
            || ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.close_original_preview();
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Preferences;
    use std::{sync::mpsc, time::Instant};

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn redownload_preview_drops_completed_result_if_catalog_file_or_source_changed_before_delivery()
    {
        use crate::image_editor::tests::imported_app;
        use bdm_domain::ingest::SourcePost;
        use bdm_ports::MediaProvider;
        use std::{fs, path::Path};

        struct Synthetic(Vec<u8>);
        impl MediaProvider for Synthetic {
            fn posts(&self, _: &str, _: Option<i64>) -> Result<Vec<SourcePost>, IngestError> {
                panic!("preview must not fetch a list")
            }
            fn open_preview_stream(
                &self,
                _: &SourcePost,
                _: &AtomicBool,
            ) -> Result<Box<dyn std::io::Read + '_>, IngestError> {
                Ok(Box::new(self.0.as_slice()))
            }
            #[cfg(windows)]
            fn download(
                &self,
                _: &SourcePost,
                _: &Path,
                _: &AtomicBool,
            ) -> Result<(), IngestError> {
                panic!("Windows must not stage preview files");
            }
            #[cfg(target_os = "linux")]
            fn download(
                &self,
                _: &SourcePost,
                path: &Path,
                _: &AtomicBool,
            ) -> Result<(), IngestError> {
                fs::write(path, &self.0).map_err(|_| IngestError::Storage)
            }
        }

        for replace_catalog in [true, false] {
            let (dir, mut app, initial) = imported_app();
            let id = initial.id as usize;
            let catalog = dir.path().join("catalog.sqlite3");
            let original_identity = CatalogObserver::file_identity(&catalog).unwrap();
            let ctx = egui::Context::default();
            let bytes = fs::read(&initial.path).unwrap();
            app.image_editor.draft.push([32.0, 48.0]);
            app.media_review.original_preview_provider =
                Some(Box::new(move || Box::new(Synthetic(bytes))));
            let binding = PreviewBinding::capture(&app, id).unwrap();
            app.request_original_preview(&ctx, id, Some(binding));

            // The real worker must pass its last DB and file checks *before*
            // the change below. Keep the UI from polling until after it exits.
            let worker = match &app.original_preview.as_ref().unwrap().state {
                State::Downloading(job) => job.worker.as_ref().unwrap(),
                _ => panic!("expected started source preview"),
            };
            let deadline = Instant::now() + Duration::from_secs(5);
            while !worker.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(worker.is_finished());

            if replace_catalog {
                let next = dir.path().join("replacement.sqlite3");
                let conn = rusqlite::Connection::open(&catalog).unwrap();
                conn.execute("VACUUM INTO ?1", [next.to_str().unwrap()])
                    .unwrap();
                drop(conn);
                let next_repo = SqliteCatalog::connect_existing(&next, true).unwrap();
                assert_eq!(
                    next_repo.media_by_id(initial.id).unwrap(),
                    Some(initial.clone())
                );
                drop(next_repo);
                fs::rename(&catalog, dir.path().join("retained-original.sqlite3")).unwrap();
                fs::rename(next, &catalog).unwrap();
                assert_ne!(
                    CatalogObserver::file_identity(&catalog).unwrap(),
                    original_identity
                );
                assert_eq!(app.ingest.stored.get(&id), Some(&initial));
                assert_eq!(app.catalog.path.as_ref(), Some(&catalog));
            } else {
                app.ingest.stored.get_mut(&id).unwrap().post.id += 1;
                assert_eq!(
                    CatalogObserver::file_identity(&catalog).unwrap(),
                    original_identity
                );
            }
            let projected = app.ingest.stored.get(&id).unwrap().clone();
            app.poll_original_preview(&ctx);
            // This wording exists only in the UI's successful-receipt fence,
            // so it also proves the worker did not already fail the request.
            assert!(matches!(&app.original_preview.as_ref().unwrap().state,
                State::Failed(error) if error.starts_with("下载完成后图库、图片版本或来源已变化")));
            assert_eq!(app.ingest.stored.get(&id), Some(&projected));
            assert_eq!(app.image_editor.draft, vec![[32.0, 48.0]]);
            assert!(matches!(app.dialog, Some(Dialog::Media(current)) if current == id));
        }
    }

    #[test]
    fn redownload_preview_slot_survives_catalog_reset_until_worker_exits() {
        let ctx = egui::Context::default();
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.open_media(3);
        let (release, blocked) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker = std::thread::spawn(move || {
            blocked.recv().unwrap();
            Err("合成：跨图库回执".into())
        });
        app.original_preview = Some(OriginalPreview {
            id: 3,
            source_label: None,
            catalog: app.catalog.path.clone(),
            visible: true,
            state: State::Downloading(Download {
                cancel: cancel.clone(),
                worker: Some(worker),
            }),
        });
        app.reset_catalog_projection();
        assert!(app.dialog.is_none());
        assert!(cancel.load(Ordering::Relaxed));
        app.library = crate::model::Library::demo();
        app.open_media(2);
        assert!(matches!(app.dialog, Some(Dialog::Media(2))));
        app.poll_original_preview(&ctx);
        assert!(!app.original_source_popup_visible());
        app.request_original_preview(&ctx, 2, None);
        assert!(app.original_preview.as_ref().unwrap().pending());
        assert_eq!(app.original_preview.as_ref().unwrap().id, 3);
        // No new slot until the cancelled old worker has completed shutdown.
        // Late success is covered separately with the real preview worker.
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.original_preview.is_some() && Instant::now() < deadline {
            app.poll_original_preview(&ctx);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(app.original_preview.is_none());
        assert!(matches!(app.dialog, Some(Dialog::Media(2))));
    }
}
