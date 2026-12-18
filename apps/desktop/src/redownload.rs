use crate::{app::BdmApp, theme::*};
use eframe::egui::{self, vec2, RichText};
use std::sync::mpsc::{self, TryRecvError};

use bdm_domain::sources::{DownloadSource, SourceProvider};
use bdm_ports::{MediaProvider, SourceCredentials};

mod original_preview;
pub(crate) use original_preview::OriginalPreview;
use original_preview::PreviewBinding;
#[cfg(test)]
pub(crate) use original_preview::PreviewProvider;

fn source_provider(
    source: SourceProvider,
    mode: DownloadSource,
    credentials: Option<SourceCredentials>,
) -> Result<Box<dyn MediaProvider>, String> {
    match source {
        SourceProvider::Danbooru => {
            bdm_infrastructure::danbooru::DanbooruProvider::for_source(credentials, mode)
                .map(|provider| Box::new(provider) as Box<dyn MediaProvider>)
                .map_err(|e| e.to_string())
        }
        SourceProvider::Gelbooru => {
            bdm_infrastructure::gelbooru::GelbooruProvider::new(credentials)
                .map(|provider| Box::new(provider) as Box<dyn MediaProvider>)
                .map_err(|e| e.to_string())
        }
        SourceProvider::Pixiv => {
            bdm_infrastructure::pixiv::PixivProvider::new(0, String::new(), None)
                .map(|provider| Box::new(provider) as Box<dyn MediaProvider>)
                .map_err(|e| e.to_string())
        }
    }
}

pub(crate) struct RedownloadNotice {
    pub(crate) id: usize,
    pub(crate) confirming: bool,
    expected_working_sha256: Option<String>,
    preview_binding: Option<PreviewBinding>,
    // None during confirmation or download; retain outcomes until dismissed.
    pub(crate) result: Option<Result<(), String>>,
}

impl BdmApp {
    pub(crate) fn original_source_popup_visible(&self) -> bool {
        self.media_review.redownload_notice.is_some()
            || self
                .original_preview
                .as_ref()
                .is_some_and(OriginalPreview::visible)
    }

    pub(crate) fn redownload_blocks_review(&self, id: usize) -> bool {
        self.original_source_popup_visible()
            || self
                .media_review
                .redownload
                .as_ref()
                .is_some_and(|(active, _)| *active == id)
    }

    fn redownload_credentials(
        &self,
        source: SourceProvider,
    ) -> Result<Option<SourceCredentials>, String> {
        match source {
            SourceProvider::Danbooru => self.saved_danbooru_credentials(),
            SourceProvider::Gelbooru => self.saved_gelbooru_credentials(),
            SourceProvider::Pixiv => Ok(None),
        }
        .map_err(|error| error.to_string())
    }

    pub(crate) fn capture_redownload_notice(&mut self) {
        if !self.is_capture() {
            return;
        }
        self.library = crate::model::Library::demo();
        self.open_media(3);
        self.image_editor.reset(3);
        self.image_editor.visible = true;
        self.image_editor.cropping = false;
        self.media_review.redownload_notice = Some(RedownloadNotice {
            confirming: std::env::args().any(|arg| arg == "--capture-redownload-confirmation"),
            id: 3,
            expected_working_sha256: None,
            preview_binding: None,
            result: None,
        });
    }

    pub(crate) fn request_redownload(&mut self, ctx: &egui::Context, id: usize) {
        if let Some((active_id, _)) = &self.media_review.redownload {
            self.media_review.redownload_notice = Some(RedownloadNotice {
                confirming: false,
                id: *active_id,
                expected_working_sha256: None,
                preview_binding: None,
                result: None,
            });
            return;
        }
        self.media_review.redownload_notice = Some(RedownloadNotice {
            id,
            confirming: true,
            expected_working_sha256: self.ingest.stored.get(&id).map(|m| m.sha256.clone()),
            preview_binding: PreviewBinding::capture(self, id),
            result: None,
        });
        crate::diagnostics::event(format!("redownload_confirmation_open media={id}"));
        ctx.request_repaint();
    }

    pub(crate) fn confirm_redownload(&mut self, ctx: &egui::Context, id: usize) {
        let Some(notice) = self
            .media_review
            .redownload_notice
            .as_ref()
            .filter(|notice| notice.id == id && notice.confirming)
        else {
            return;
        };
        let expected_sha = notice.expected_working_sha256.clone();
        crate::diagnostics::event(format!("redownload_confirmed media={id}"));
        self.image_editor.error.clear();
        self.form_error.clear();
        let result = self.start_redownload(ctx, id, expected_sha);
        if let Err(error) = &result {
            self.image_editor.error = error.clone();
            self.notify(ctx, error);
        }
        self.media_review.redownload_notice = Some(RedownloadNotice {
            confirming: false,
            expected_working_sha256: None,
            preview_binding: None,
            id,
            result: result.err().map(Err),
        });
        ctx.request_repaint();
    }

    fn start_redownload(
        &mut self,
        ctx: &egui::Context,
        id: usize,
        expected_sha: Option<String>,
    ) -> Result<(), String> {
        if self.demo || self.is_capture() {
            return Err("当前处于示例预览模式，不能下载真实原图。".into());
        }
        if self.image_editor.active() {
            return Err("当前有图片处理任务正在运行，请等待完成。".into());
        }
        if self.ingest_active() {
            return Err("当前正在导入图片，请等待导入完成。".into());
        }
        if self.workflow_active() {
            return Err("当前有工作流正在运行，请等待完成。".into());
        }
        if self.image_editor.has_draft(id) || self.media_review.region_editor_open() {
            return Err("当前存在未保存的图片编辑，请先保存或明确放弃，再重新下载。".into());
        }
        if !self.ingest.stored.get(&id).is_some_and(|media| {
            media
                .post
                .file_url
                .as_ref()
                .is_some_and(|url| !url.trim().is_empty())
        }) {
            return Err("当前记录没有来源原图地址，无法自动下载。".into());
        }
        let expected_sha = expected_sha.ok_or("无法确认当前图片版本。请重新查看后再试。")?;
        let path = self.catalog.path.clone().ok_or("本地数据库未打开。")?;
        let source = self.ingest.stored[&id].post.provider;
        let source_mode = self.prefs.download_source;
        if source_mode == bdm_domain::sources::DownloadSource::Safebooru
            && source == bdm_domain::sources::SourceProvider::Danbooru
            && self.ingest.stored[&id].post.rating != "g"
        {
            return Err(
                "当前选择 Safebooru，仅支持 General 图片；重新下载这张原图请切换 Danbooru。".into(),
            );
        }
        if self
            .original_preview
            .as_ref()
            .is_some_and(OriginalPreview::pending)
        {
            return Err("正在结束临时预览的下载，请稍后再试。".into());
        }
        let credentials = self.redownload_credentials(source)?;
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("redownload-original".into())
            .spawn(move || {
                let result = (|| {
                    let mut repo = bdm_infrastructure::catalog::SqliteCatalog::open(&path)
                        .map_err(|error| error.to_string())?;
                    let provider = source_provider(source, source_mode, credentials)?;
                    repo.redownload_original_if_current(
                        id as i64,
                        &expected_sha,
                        provider.as_ref(),
                        &std::sync::atomic::AtomicBool::new(false),
                    )
                    .map_err(|error| error.to_string())
                })();
                let _ = sender.send(result);
                repaint.request_repaint();
            })
            .map_err(|_| "无法启动重新下载任务。".to_owned())?;
        self.media_review.redownload = Some((id, receiver));
        Ok(())
    }

    pub(crate) fn poll_redownload(&mut self, ctx: &egui::Context) {
        let Some((id, receiver)) = &self.media_review.redownload else {
            return;
        };
        let id = *id;
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                return;
            }
            Err(TryRecvError::Disconnected) => Err("重新下载任务意外结束，请重试。".into()),
        };
        self.media_review.redownload = None;
        let outcome = match result {
            Ok(media) => {
                self.editor_apply_saved(ctx, media);
                self.form_error.clear();
                self.notify(ctx, "来源原图已通过校验并替换当前图片。");
                Ok(())
            }
            Err(error) => {
                if matches!(self.dialog, Some(crate::app::Dialog::Media(current)) if current == id)
                {
                    self.image_editor.error = error.clone();
                    self.form_error = error.clone();
                }
                self.notify(ctx, &format!("原图下载失败：{error}"));
                Err(error)
            }
        };
        self.media_review.redownload_notice = Some(RedownloadNotice {
            confirming: false,
            expected_working_sha256: None,
            preview_binding: None,
            id,
            result: Some(outcome),
        });
    }

    pub(crate) fn show_redownload_notice(&mut self, ctx: &egui::Context) {
        let Some(notice) = &self.media_review.redownload_notice else {
            return;
        };
        let id = notice.id;
        let confirming = notice.confirming;
        let running = !confirming && notice.result.is_none();
        let mut close = false;
        let mut confirm = false;
        let mut preview = false;
        egui::Window::new("来源原图")
            .id(egui::Id::new("redownload_notice"))
            .order(egui::Order::Tooltip)
            .collapsible(false)
            .resizable(false)
            .movable(false)
            .title_bar(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .fixed_size(vec2(420.0, 245.0))
            .frame(card().inner_margin(22.0))
            .show(ctx, |ui| {
                ui.label(RichText::new("来源原图").font(medium(18.0)));
                ui.label(
                    RichText::new(format!("图片 #{}", notice.id))
                        .size(12.0)
                        .color(MUTED),
                );
                ui.add_space(12.0);
                if confirming {
                    if let Some(binding) = &notice.preview_binding {
                        ui.label(binding.label());
                    }
                    ui.label("临时预览仅显示校验通过的来源原图，不替换当前图片。");
                    let unavailable = notice.preview_binding.as_ref().map_or_else(
                        || {
                            Some(if cfg!(target_os = "linux") {
                                "未能确认图库和来源身份。".to_owned()
                            } else {
                                "来源原图临时预览目前仅支持 Linux，未开始下载。".to_owned()
                            })
                        },
                        PreviewBinding::unavailable_reason,
                    );
                    let view =
                        ui.add_enabled(unavailable.is_none(), egui::Button::new("下载并临时预览"));
                    if let Some(reason) = unavailable {
                        ui.label(RichText::new(reason).size(12.0).color(MUTED));
                    }
                    #[cfg(test)]
                    {
                        self.media_review.original_preview_button = Some(view.rect);
                    }
                    preview = view.clicked();
                    ui.add_space(7.0);
                    ui.separator();
                    ui.label(RichText::new("确认用来源原图替换当前图片？").font(medium(15.0)));
                    ui.label("来源原图将替换当前图片，撤销当前裁剪和局部修复结果。");
                    ui.label("不会为当前编辑版本保留备份；若要保留，请先另行备份。");
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        let accept = ui.button("确认替换");
                        let cancel = ui.button("取消");
                        #[cfg(test)]
                        {
                            self.media_review.redownload_confirm_button = Some(accept.rect);
                            self.media_review.redownload_cancel_button = Some(cancel.rect);
                        }
                        confirm = accept.clicked();
                        close = cancel.clicked();
                    });
                } else {
                    match &notice.result {
                        None => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("正在下载原图并校验…");
                            });
                            ui.label("校验通过后才替换当前图片，不保留被替换的编辑版本。");
                        }
                        Some(Ok(())) => {
                            ui.label(RichText::new("原图下载完成").color(ACCENT));
                            ui.label("已替换当前图片并刷新预览。");
                        }
                        Some(Err(error)) => {
                            ui.label(RichText::new("未能完成原图下载").color(DANGER));
                            ui.label(error);
                        }
                    }
                    ui.add_space(16.0);
                    close = ui
                        .add_enabled(!running, egui::Button::new("关闭"))
                        .clicked();
                }
            });
        // Escape belongs to this popup, never to the underlying review window.
        let escape =
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if !running && (close || escape) {
            crate::diagnostics::event(format!(
                "redownload_popup_closed media={id} confirming={confirming}"
            ));
            self.media_review.redownload_notice = None;
        } else if confirming && preview {
            let binding = self
                .media_review
                .redownload_notice
                .take()
                .and_then(|notice| notice.preview_binding);
            self.request_original_preview(ctx, id, binding);
        } else if confirming && confirm {
            self.confirm_redownload(ctx, id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::Dialog, model::Preferences};

    fn frame(ctx: &egui::Context, app: &mut BdmApp, events: Vec<egui::Event>) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(1050.0, 720.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| app.shell(ctx),
        )
    }

    fn text_in(shape: &egui::Shape, expected: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.text().contains(expected),
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| text_in(shape, expected)),
            _ => false,
        }
    }

    fn key(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }
    }

    #[test]
    fn redownload_click_requires_confirmation_and_cancel_preserves_review() {
        fn click(ctx: &egui::Context, app: &mut BdmApp, pos: egui::Pos2) {
            frame(ctx, app, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(
                    ctx,
                    app,
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    }],
                );
            }
        }
        for cropping in [false, true] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
            app.open_media(3);
            app.image_editor.visible = true;
            app.image_editor.cropping = cropping;
            app.prefs.confirm_image_edits = false;
            let before = app.library.media.clone();
            for _ in 0..3 {
                frame(&ctx, &mut app, vec![]);
            }
            let pos = app.image_editor.redownload_button.unwrap().center();
            click(&ctx, &mut app, pos);
            assert!(
                app.media_review
                    .redownload_notice
                    .as_ref()
                    .unwrap()
                    .confirming
            );
            assert!(app.media_review.redownload.is_none());
            let output = frame(&ctx, &mut app, vec![]);
            let popup =
                egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("redownload_notice"));
            let rect = ctx.memory(|memory| memory.area_rect(popup.id)).unwrap();
            assert_eq!(ctx.layer_id_at(rect.center()), Some(popup));
            assert!(output
                .shapes
                .iter()
                .any(|shape| text_in(&shape.shape, "确认用来源原图替换当前图片")));
            assert!(output
                .shapes
                .iter()
                .any(|shape| text_in(&shape.shape, "不会为当前编辑版本保留备份")));
            frame(
                &ctx,
                &mut app,
                vec![key(egui::Key::ArrowRight), key(egui::Key::Num3)],
            );
            assert!(matches!(app.dialog, Some(Dialog::Media(3))));
            assert_eq!(app.library.media, before);
            let cancel = app.media_review.redownload_cancel_button.unwrap().center();
            click(&ctx, &mut app, cancel);
            assert!(app.media_review.redownload_notice.is_none());
            assert!(app.media_review.redownload.is_none());
            assert_eq!(app.library.media, before);

            app.request_redownload(&ctx, 3);
            frame(&ctx, &mut app, vec![]);
            frame(&ctx, &mut app, vec![key(egui::Key::Escape)]);
            assert!(app.media_review.redownload_notice.is_none());
            assert!(matches!(app.dialog, Some(Dialog::Media(3))));
            assert!(app.media_review.redownload.is_none());

            app.request_redownload(&ctx, 3);
            for _ in 0..3 {
                frame(&ctx, &mut app, vec![]);
            }
            let confirm = app.media_review.redownload_confirm_button.unwrap().center();
            click(&ctx, &mut app, confirm);
            // Demo mode is rejected only after the explicit confirmation.
            assert!(
                !app.media_review
                    .redownload_notice
                    .as_ref()
                    .unwrap()
                    .confirming
            );
            assert!(matches!(
                app.media_review.redownload_notice.as_ref().unwrap().result,
                Some(Err(_))
            ));
            let output = frame(&ctx, &mut app, vec![]);
            assert!(output
                .shapes
                .iter()
                .any(|shape| text_in(&shape.shape, "未能完成原图下载")));
            assert!(ctx
                .memory(|memory| memory.area_rect(egui::Id::new("toast")))
                .is_some());
            assert_eq!(app.library.media, before);
            frame(&ctx, &mut app, vec![key(egui::Key::Escape)]);
            assert!(app.media_review.redownload_notice.is_none());
            assert!(matches!(app.dialog, Some(Dialog::Media(3))));
        }
    }

    #[test]
    fn redownload_progress_blocks_review_shortcuts_and_keeps_async_errors_visible() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.open_media(3);
        frame(&ctx, &mut app, vec![]);
        let (sender, receiver) = mpsc::channel();
        app.media_review.redownload = Some((3, receiver));
        app.request_redownload(&ctx, 3);
        let media = app.library.media.clone();
        for key_code in [egui::Key::ArrowRight, egui::Key::Num3, egui::Key::Escape] {
            frame(&ctx, &mut app, vec![key(key_code)]);
            assert!(matches!(app.dialog, Some(Dialog::Media(3))));
            assert!(app
                .media_review
                .redownload_notice
                .as_ref()
                .unwrap()
                .result
                .is_none());
            assert_eq!(app.library.media, media);
        }
        sender.send(Err("测试：来源暂时不可用".into())).unwrap();
        frame(&ctx, &mut app, vec![]);
        let output = frame(&ctx, &mut app, vec![]);
        assert!(app.media_review.redownload.is_none());
        assert!(output
            .shapes
            .iter()
            .any(|shape| text_in(&shape.shape, "测试：来源暂时不可用")));
        assert_eq!(app.image_editor.error, "测试：来源暂时不可用");
        assert_eq!(app.library.media, media);
    }

    #[test]
    fn running_redownload_blocks_real_canvas_input_even_without_notice() {
        fn click(ctx: &egui::Context, app: &mut BdmApp, pos: egui::Pos2) {
            frame(ctx, app, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(
                    ctx,
                    app,
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    }],
                );
            }
        }

        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.library = crate::model::Library::demo();
        app.open_media(3);
        app.image_editor.reset(3);
        app.image_editor.visible = true;
        app.image_editor.cropping = false;
        app.image_editor.tool = crate::image_editor::Tool::Polygon;
        frame(&ctx, &mut app, vec![]);
        frame(&ctx, &mut app, vec![]);
        let pos = app.media_review.canvas.unwrap().center();

        // Worker remains in flight, with no popup to protect the canvas.
        let (sender, receiver) = mpsc::channel();
        app.media_review.redownload = Some((3, receiver));
        frame(&ctx, &mut app, vec![]);
        click(&ctx, &mut app, pos);
        assert!(app.image_editor.draft.is_empty());
        assert!(app.media_review.redownload.is_some());

        // The same input is accepted after the worker reports back and the
        // outcome is dismissed, proving this was a usable canvas hit.
        sender.send(Err("合成测试：来源不可用".into())).unwrap();
        frame(&ctx, &mut app, vec![]);
        frame(&ctx, &mut app, vec![key(egui::Key::Escape)]);
        frame(&ctx, &mut app, vec![]);
        assert!(app.media_review.redownload_notice.is_none());
        click(&ctx, &mut app, pos);
        assert_eq!(app.image_editor.draft.len(), 1);
    }

    #[test]
    fn redownload_disconnect_is_reported_even_after_review_closes() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        let (sender, receiver) = mpsc::channel();
        app.media_review.redownload = Some((3, receiver));
        drop(sender);
        frame(&ctx, &mut app, vec![]);
        let notice = app.media_review.redownload_notice.as_ref().unwrap();
        assert_eq!(notice.id, 3);
        assert!(notice
            .result
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap_err()
            .contains("意外结束"));
        assert!(app.media_review.redownload.is_none());
    }
}
