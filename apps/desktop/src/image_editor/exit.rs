//! Navigation is not a write. Only an explicit save and the matching worker
//! receipt may continue to the destination; errors leave the original draft open.
use super::*;
use crate::app::Dialog;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditorTarget {
    Review,
    Crop(usize),
    Repair,
    Inspector,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitSave {
    #[default]
    Idle,
    Waiting,
    Committed,
}

impl BdmApp {
    pub(crate) fn change_editor_tool(
        &mut self,
        ctx: &egui::Context,
        id: usize,
        next: EditorTarget,
    ) {
        if self.image_editor.active()
            || self.image_editor.pending_exit.is_some()
            || self.media_review.session.newer == Some(id)
        {
            return;
        }
        self.image_editor.reset(id);
        if self.image_editor.cropping && matches!(next, EditorTarget::Crop(_)) {
            // Changing preset keeps the current edit and its dirty state.
            if self.image_editor.preview.is_none() {
                self.enter_editor_tool(ctx, id, next);
                return;
            }
        }
        if self.image_editor.has_draft(id) {
            self.image_editor.next_tool = Some(next);
            self.image_editor.pending_exit = Some((id, Some(Dialog::Media(id))));
            ctx.request_repaint();
            return;
        }
        self.image_editor.discard();
        self.enter_editor_tool(ctx, id, next);
    }

    fn enter_editor_tool(&mut self, ctx: &egui::Context, id: usize, next: EditorTarget) {
        self.image_editor.reset(id);
        if matches!(next, EditorTarget::Crop(_) | EditorTarget::Repair)
            && self.image_editor.protection.is_none()
            && !self.demo
            && !self.is_capture()
        {
            if let (Some(path), Some(media)) = (&self.catalog.path, self.ingest.stored.get(&id)) {
                match bdm_infrastructure::agent::DesktopEdit::acquire(path, media.id, &media.sha256)
                {
                    Ok(guard) => self.image_editor.protection = Some(guard),
                    Err(error) => {
                        self.form_error = error;
                        return;
                    }
                }
            }
        }
        match next {
            EditorTarget::Crop(index) => {
                let Some(media) = self.review_media(id) else {
                    return;
                };
                let size = vec2(media.width as f32, media.height as f32);
                self.image_editor.visible = true;
                self.image_editor.cropping = true;
                self.image_editor.crop.choose(index, size);
            }
            EditorTarget::Repair => {
                self.image_editor.visible = true;
                self.image_editor.tool = self.prefs.repair_tool;
            }
            EditorTarget::Inspector => self.media_review.sidebar = true,
            EditorTarget::Review => {}
        }
        ctx.request_repaint();
    }

    fn exit_save_action(&self, id: usize) -> Result<&'static str, &'static str> {
        let state = &self.image_editor;
        if state.media_id != Some(id) || state.stale_pixels {
            return Err("工作图已变化，旧草稿不能覆盖新版本。");
        }
        if self.demo || self.is_capture() || self.ingest_active() || self.workflow_active() {
            return Err("示例模式或其他任务进行中，无法保存。");
        }
        if state.active() {
            return Err("请等待当前任务结束。");
        }
        let media = self.ingest.stored.get(&id).ok_or("无法读取工作图。")?;
        if state.fill.has_changes() && state.draft.is_empty() && state.regions.is_empty() {
            return Ok("保存填色并离开");
        }
        if !state.draft.is_empty() || (state.fill.enabled && !state.regions.is_empty()) {
            return Err("请先完成当前选区或填充，再保存修复。");
        }
        if let Some(preview) = &state.preview {
            return (preview.parent_sha256 == media.sha256)
                .then_some("保存预览并离开")
                .ok_or("工作图已变化，旧预览不能覆盖新版本。");
        }
        if state.cropping {
            let (w, h) = media.dimensions();
            let crop = state
                .crop
                .pixels(vec2(w as f32, h as f32))
                .ok_or("没有有效裁剪框。")?;
            bdm_domain::training::automatic_plan(crop.width, crop.height)?;
            Ok("保存裁剪并离开")
        } else if !state.regions.is_empty() {
            if !editing::model_ready(&crate::paths::project_root(), state.model_name()) {
                return Err("修复模型未就绪。返回编辑可保留选区。");
            }
            if self.prefs.confirm_image_edits {
                return Err("请先在修复面板生成并检查预览，再保存。");
            }
            Ok("运行修复、保存并离开")
        } else {
            Err("没有可保存的结果。")
        }
    }

    fn begin_exit_save(&mut self, ctx: &egui::Context, id: usize) -> Result<(), String> {
        self.exit_save_action(id)?;
        if self.image_editor.preview.is_some() || self.image_editor.fill.has_changes() {
            self.editor_commit(ctx, id)?;
        } else {
            self.editor_start_with_mode(ctx, id, false, true);
        }
        if !self.image_editor.active() {
            return Err("未启动保存，已保留当前草稿。".into());
        }
        self.image_editor.exit_save = ExitSave::Waiting;
        Ok(())
    }

    pub(crate) fn confirm_editor_exit(
        &mut self,
        ctx: &egui::Context,
        id: usize,
        next: Option<Dialog>,
    ) {
        // Also poll when the confirmation replaces the review canvas.
        self.editor_poll(ctx);
        let mut leave = self.image_editor.exit_save == ExitSave::Committed;
        if self.image_editor.exit_save == ExitSave::Waiting && !self.image_editor.active() {
            self.image_editor.exit_save = ExitSave::Idle; // failure is not consent to leave
        }
        let mut stay = false;
        if !leave {
            stay = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
            let save = self.exit_save_action(id);
            let mut submit = false;
            let busy = self.image_editor.active();
            egui::Window::new("离开图片编辑？")
                .id(egui::Id::new("review_discard_edits"))
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(self.media_name(id));
                    if busy {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("正在处理当前图片…");
                        });
                    } else if !self.image_editor.error.is_empty() {
                        ui.colored_label(DANGER, &self.image_editor.error);
                    } else if let Err(reason) = save {
                        ui.weak(reason);
                    } else {
                        ui.weak("只更新这张工作图，返回编辑会保留草稿。");
                    }
                    ui.horizontal_wrapped(|ui| {
                        stay |= ui.button("继续编辑").clicked();
                        let discard = ui.add_enabled(
                            !self.image_editor.saving
                                && self.image_editor.exit_save != ExitSave::Waiting,
                            egui::Button::new("放弃编辑并离开"),
                        );
                        #[cfg(test)]
                        {
                            self.image_editor.discard_button = Some(discard.rect);
                        }
                        leave = discard.clicked();
                        submit = ui
                            .add_enabled(
                                save.is_ok(),
                                egui::Button::new(save.unwrap_or("保存并离开")),
                            )
                            .on_hover_text(crate::widgets::confirm_shortcut())
                            .clicked();
                    });
                });
            submit |= save.is_ok()
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
            if submit && !stay && !leave {
                if let Err(error) = self.begin_exit_save(ctx, id) {
                    self.image_editor.error = error;
                }
            }
        }
        if leave && !stay {
            if let Some(tool) = self.image_editor.next_tool.take() {
                self.image_editor.discard();
                self.dialog = Some(Dialog::Media(id));
                self.enter_editor_tool(ctx, id, tool);
                return;
            }
            if let Some(order) = self.image_editor.next_order.take() {
                self.review_order = order;
            }
            self.dialog = next;
            self.finish_media_exit(id);
        } else {
            if stay {
                self.image_editor.next_order = None;
                self.image_editor.next_tool = None;
                self.image_editor.exit_save = ExitSave::Idle;
            } else {
                self.image_editor.pending_exit = Some((id, next));
            }
            self.dialog = Some(Dialog::Media(id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_editor::tests::imported_app;
    use bdm_infrastructure::catalog::SqliteCatalog;
    fn frame(app: &mut BdmApp, ctx: &egui::Context, key: Option<(egui::Key, egui::Modifiers)>) {
        let events = key
            .map(|(key, modifiers)| egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed: true,
                repeat: false,
                modifiers,
            })
            .into_iter()
            .collect();
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1050., 720.))),
                modifiers: key.map(|v| v.1).unwrap_or_default(),
                events,
                ..Default::default()
            },
            |ctx| app.show_dialog(ctx),
        );
    }
    fn crop(app: &mut BdmApp) {
        app.image_editor.cropping = true;
        app.image_editor.visible = true;
        app.image_editor.crop.selection =
            Some(Rect::from_min_size(egui::pos2(8., 16.), vec2(768., 768.)));
    }
    #[test]
    fn exit_save_keyboard_stays_until_matching_commit_and_preserves_archive() {
        let (_home, mut app, media) = imported_app();
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let id = media.id as usize;
        let original = std::fs::read(&media.path).unwrap();
        crop(&mut app);
        frame(
            &mut app,
            &ctx,
            Some((egui::Key::Escape, egui::Modifiers::NONE)),
        );
        assert!(app.image_editor.pending_exit.is_some());
        frame(
            &mut app,
            &ctx,
            Some((egui::Key::Escape, egui::Modifiers::NONE)),
        );
        assert!(app.image_editor.pending_exit.is_none());
        assert!(app.image_editor.crop.selection.is_some());
        assert_eq!(std::fs::read(&media.path).unwrap(), original);
        frame(
            &mut app,
            &ctx,
            Some((egui::Key::Escape, egui::Modifiers::NONE)),
        );
        let modifiers = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        frame(&mut app, &ctx, Some((egui::Key::Enter, modifiers)));
        assert!(app.image_editor.exit_save == ExitSave::Waiting);
        assert!(matches!(app.dialog,Some(Dialog::Media(current)) if current==id));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while app.dialog.is_some() && std::time::Instant::now() < deadline {
            frame(&mut app, &ctx, None);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.dialog.is_none(), "{}", app.image_editor.error);
        let repo =
            SqliteCatalog::connect_existing(app.catalog.path.as_ref().unwrap(), true).unwrap();
        let after = repo.list_media().unwrap().remove(0);
        assert_eq!(after.dimensions(), (768, 768));
        assert_ne!(after.sha256, media.sha256);
        let archive = after.edit.unwrap().source_archive.unwrap();
        assert_eq!(std::fs::read(archive.path).unwrap(), original);
    }
    #[test]
    fn exit_save_stale_preview_failed_commit_keeps_draft_and_destination() {
        let (_home, mut app, media) = imported_app();
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let id = media.id as usize;
        crop(&mut app);
        // A concurrently committed new crop is real DB state, not a mocked worker error.
        let mk = |x| {
            editing::crop_preview(
                &media,
                bdm_domain::editing::CropRect {
                    x,
                    y: 0,
                    width: 768,
                    height: 768,
                },
                &AtomicBool::new(false),
            )
            .unwrap()
        };
        let stale = mk(8);
        let other = mk(16);
        let mut repo = SqliteCatalog::open(app.catalog.path.as_ref().unwrap()).unwrap();
        let current = repo.commit_repair(media.id, &other).unwrap();
        app.image_editor.preview = Some(stale);
        app.image_editor.pending_exit = Some((id, None));
        app.begin_exit_save(&ctx, id).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while app.image_editor.active() && std::time::Instant::now() < deadline {
            frame(&mut app, &ctx, None);
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        frame(&mut app, &ctx, None);
        assert!(matches!(app.dialog,Some(Dialog::Media(current)) if current==id));
        assert!(app.image_editor.pending_exit.is_some() && app.image_editor.preview.is_some());
        assert!(!app.image_editor.error.is_empty());
        assert_eq!(repo.list_media().unwrap()[0].sha256, current.sha256);
    }
    #[test]
    fn late_receipt_inside_reopened_media_does_not_clear_or_rebase_new_draft() {
        let (_home, mut app, media) = imported_app();
        let ctx = egui::Context::default();
        let id = media.id as usize;
        let preview = editing::crop_preview(
            &media,
            bdm_domain::editing::CropRect {
                x: 16,
                y: 0,
                width: 768,
                height: 768,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        let path = app.catalog.path.clone().unwrap();
        let mut repo = SqliteCatalog::open(&path).unwrap();
        let edited = repo.commit_repair(media.id, &preview).unwrap();
        let session = app.image_editor.session;
        let (send, recv) = mpsc::channel();
        app.image_editor.pending = Some(recv);
        app.image_editor.saving = true;
        app.image_editor.reset(id + 1);
        app.image_editor.reset(id);
        let draft = vec![[2., 3.], [10., 18.]];
        app.image_editor.tool = Tool::Polygon;
        app.image_editor.draft = draft.clone();
        send.send(ResultEvent::Saved(Box::new(SaveResult {
            session,
            catalog: path,
            id,
            preview,
            media: Ok(edited.clone()),
        })))
        .unwrap();
        app.editor_poll(&ctx);
        assert_eq!(app.ingest.stored[&id].sha256, edited.sha256);
        assert!(app.image_editor.stale_pixels);
        assert_eq!(app.image_editor.draft, draft);
        assert!(app.exit_save_action(id).is_err());
        assert!(app.restore_last_edit(&ctx, id).is_err());
        assert_eq!(repo.list_media().unwrap()[0].sha256, edited.sha256);
    }
}
