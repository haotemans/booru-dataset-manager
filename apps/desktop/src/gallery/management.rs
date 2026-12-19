//! Inline, optional tools for the current gallery. The panel owns no query,
//! media selection or jobs; all actions use the existing gallery services.
use super::GalleryCard;
use crate::{app::BdmApp, model::Page, theme::*, widgets::*};
use eframe::egui::{self, vec2, Sense};

fn management_id() -> egui::Id {
    egui::Id::new("bdm_gallery_management_expanded")
}

impl BdmApp {
    // True if an action left the gallery and the old frame must stop drawing.
    pub(super) fn gallery_management(
        &mut self,
        ui: &mut egui::Ui,
        visible: &[GalleryCard],
    ) -> bool {
        let mut expanded = ui
            .ctx()
            .data_mut(|data| data.get_persisted::<bool>(management_id()))
            .unwrap_or(false);
        let (download, processing) = (
            self.ingest
                .jobs
                .iter()
                .rev()
                .find(|job| !job.dismissed && job.state != "completed")
                .map(|job| (job.state.clone(), job.progress.imported)),
            self.workflows
                .jobs
                .iter()
                .rev()
                .find(|job| !job.dismissed && job.state != "completed")
                .map(|job| job.state.clone()),
        );

        ui.horizontal_wrapped(|ui| {
            let toggle = ui.button(if expanded {
                "收起图库管理"
            } else {
                "图库管理"
            });
            if toggle.clicked() {
                expanded = !expanded;
                ui.ctx()
                    .data_mut(|data| data.insert_persisted(management_id(), expanded));
            }
            if self.ingest_active() || self.workflow_active() || self.workflows.metadata_active {
                badge(ui, "后台任务运行中", ACCENT);
            } else if download.is_some() || processing.is_some() {
                // These are real local records, not a count of actionable jobs.
                badge(ui, "有未完成的记录", AMBER);
            }
        });
        if !expanded {
            return false;
        }

        let mut show_tasks = false;
        let mut detail = None;
        card().inner_margin(12.0).show(ui, |ui| {
            // Snapshot the small summary only; no DB queries or cloning job scopes.
            ui.horizontal_wrapped(|ui| {
                if let Some((state, imported)) = download.as_ref() {
                    ui.small("图片下载");
                    task_badge(ui, state);
                    task_metric(ui, "已入库", imported, MUTED);
                }
                if let Some(state) = processing.as_deref() {
                    ui.small("数据处理");
                    task_badge(ui, state);
                }
                if download.is_none()
                    && processing.is_none()
                    && !self.ingest_active()
                    && !self.workflow_active()
                    && !self.workflows.metadata_active
                {
                    ui.colored_label(MUTED, "没有未完成的任务");
                }
                show_tasks = ui
                    .small_button("任务中心")
                    .on_hover_text("前往概览查看完整任务；普通图库视图保留筛选、位置和选图。")
                    .clicked();
            });
            ui.add_space(6.0);
            ui.separator();
            if self.selected_media.len() == 1 {
                let selected = self.selected_media.iter().next().copied();
                if let Some(media) = visible.iter().find(|m| Some(m.id) == selected) {
                    ui.horizontal_wrapped(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                        icon(ui, rect.shrink(3.0), "image", MUTED);
                        ui.label(format!(
                            "#{} · {} × {}",
                            media.id, media.width, media.height
                        ));
                        if ui
                            .button("打开图片详情")
                            .on_hover_text("使用图库现有详情；不会改变选择。")
                            .clicked()
                        {
                            detail = Some(media.id);
                        }
                    });
                } else {
                    ui.colored_label(MUTED, "所选图片不在本页。选中本页图片可直接查看详情。");
                }
            } else if self.selected_media.is_empty() {
                ui.colored_label(MUTED, "选中一张图片可在这里查看详情。");
            } else {
                ui.colored_label(MUTED, format!("已选 {} 张图片", self.selected_media.len()));
            }
        });
        ui.add_space(8.0);

        if let Some(id) = detail {
            if self.can_leave_member_caption() {
                self.open_media(id);
            }
        }
        if show_tasks {
            self.navigate(Page::Dashboard);
            return !self.gallery;
        }
        matches!(self.dialog, Some(crate::app::Dialog::Media(_)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::Dialog, model::Preferences};
    use bdm_infrastructure::workflows::WorkflowJob;

    fn frame(app: &mut BdmApp, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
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
                egui::CentralPanel::default().show(ctx, |ui| app.gallery_page(ui));
            },
        )
    }

    fn label(output: &egui::FullOutput, expected: &str) -> Option<egui::Pos2> {
        fn find(shape: &egui::Shape, expected: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(t) if t.galley.text() == expected => {
                    Some(t.pos + t.galley.size() / 2.0)
                }
                egui::Shape::Vec(children) => children.iter().find_map(|s| find(s, expected)),
                _ => None,
            }
        }
        output.shapes.iter().find_map(|s| find(&s.shape, expected))
    }

    fn click(app: &mut BdmApp, ctx: &egui::Context, pos: egui::Pos2) -> egui::FullOutput {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(app, ctx, vec![egui::Event::PointerMoved(pos), button(true)]);
        let _ = frame(app, ctx, vec![button(false)]);
        frame(app, ctx, Vec::new())
    }

    #[test]
    fn unopened_management_does_not_hide_training_or_recipe_entry_points() {
        let isolated = tempfile::tempdir().unwrap();
        let catalog = isolated.path().join("catalog.sqlite3");
        drop(bdm_infrastructure::catalog::SqliteCatalog::open(&catalog).unwrap());
        let root = isolated.path().join("library");
        std::fs::create_dir(&root).unwrap();
        let prefs = Preferences {
            root: root.to_string_lossy().into_owned(),
            ..Preferences::default()
        };
        let mut app = BdmApp::from_preferences(prefs, false, None);
        app.open_catalog(&catalog);
        assert!(app.catalog.error.is_none());
        app.navigate(Page::Artist);
        app.gallery = true;
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);

        let output = frame(&mut app, &ctx, Vec::new());
        assert!(label(&output, "图库管理").is_some());
        assert!(label(&output, "虚拟训练集").is_some());
        let recipe = label(&output, "配方导出").expect("recipe available without disclosure");
        let output = click(&mut app, &ctx, recipe);
        assert!(app.dataset_panel.is_some());
        assert!(label(&output, "配方导出").is_some());
        assert!(label(&output, "图库管理").is_none());
    }

    #[test]
    fn inline_management_keeps_gallery_filter_and_uses_real_detail_action() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.gallery = true;
        app.prefs.page = Page::Artist;
        let media = app.library.media.last().unwrap();
        let id = media.id;
        app.query = media.tags[0].clone();
        app.selected_media.insert(id);
        let query = app.query.clone();
        app.workflows.jobs.push(WorkflowJob {
            state: "deferred".into(),
            ..Default::default()
        });

        let output = frame(&mut app, &ctx, Vec::new());
        let initial = label(&output, "图库管理").expect("collapsed management button");
        assert!(label(&output, "打开图片详情").is_none());
        let output = click(&mut app, &ctx, initial);
        assert!(app.gallery && app.dialog.is_none());
        assert_eq!(app.query, query);
        assert!(app.selected_media.contains(&id));
        assert!(label(&output, "待重试").is_some());
        let collapse = label(&output, "收起图库管理").expect("expanded management button");
        let output = click(&mut app, &ctx, collapse);
        assert!(label(&output, "打开图片详情").is_none());
        assert_eq!(app.query, query);
        assert!(app.selected_media.contains(&id));

        let output = click(&mut app, &ctx, label(&output, "图库管理").unwrap());
        let detail = label(&output, "打开图片详情").expect("selected image detail button");
        click(&mut app, &ctx, detail);
        assert!(matches!(app.dialog, Some(Dialog::Media(chosen)) if chosen == id));
        assert!(app.selected_media.contains(&id));
    }
}
