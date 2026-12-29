//! Read-only receipts for downloads, including those no longer on the dashboard.
use crate::{
    theme::*,
    widgets::{task_badge, task_metric},
};
use bdm_domain::ingest::IngestJob;
use eframe::egui::{self, RichText};

const PAGE_SIZE: usize = 4;

#[derive(Default)]
pub(super) struct DownloadHistory {
    source: Option<&'static str>,
    page: usize,
}

impl DownloadHistory {
    pub(super) fn show(&mut self, ui: &mut egui::Ui, jobs: &[IngestJob]) {
        let count = jobs.iter().filter(|job| !job.dismissed).count();
        if count == 0 {
            *self = Self::default();
            return;
        }
        egui::CollapsingHeader::new(format!("下载记录 · {count}"))
            .id_salt("download-history-logs")
            .default_open(true)
            .show(ui, |ui| {
                // One active source per job. After a fallback, counters still
                // describe the whole job, not just the latest provider.
                let mut sources = Vec::new();
                for job in jobs.iter().filter(|job| !job.dismissed) {
                    let source = job.source_label();
                    if !sources.contains(&source) {
                        sources.push(source);
                    }
                }
                sources.sort_unstable();
                if self.source.is_some_and(|s| !sources.contains(&s)) {
                    *self = Self::default();
                }
                if sources.len() > 1 {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .selectable_value(&mut self.source, None, "全部图源")
                            .changed()
                        {
                            self.page = 0;
                        }
                        for source in sources {
                            if ui
                                .selectable_value(&mut self.source, Some(source), source)
                                .changed()
                            {
                                self.page = 0;
                            }
                        }
                    });
                }
                // Only borrow jobs; never clone failed-post lists or open a
                // catalog from the render loop. Live events may append newer IDs.
                let mut rows: Vec<_> = jobs
                    .iter()
                    .filter(|job| {
                        !job.dismissed && self.source.is_none_or(|s| s == job.source_label())
                    })
                    .collect();
                rows.sort_unstable_by_key(|job| std::cmp::Reverse(job.id));
                let pages = rows.len().div_ceil(PAGE_SIZE);
                self.page = self.page.min(pages.saturating_sub(1));
                if pages > 1 {
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(self.page > 0, egui::Button::new("上一页"))
                            .clicked()
                        {
                            self.page -= 1;
                        }
                        ui.label(format!("{} / {pages}", self.page + 1));
                        if ui
                            .add_enabled(self.page + 1 < pages, egui::Button::new("下一页"))
                            .clicked()
                        {
                            self.page += 1;
                        }
                    });
                }
                for job in rows.into_iter().skip(self.page * PAGE_SIZE).take(PAGE_SIZE) {
                    ui.separator();
                    ui.horizontal(|ui| {
                        task_badge(ui, &job.state);
                        ui.label(format!("#{} · {}", job.id, job.source_label()));
                        if job.fallback_reason.is_some() {
                            ui.label(RichText::new("已切源").color(AMBER).size(12.0))
                                .on_hover_text(
                                    "按最后使用的图源筛选；计数包含切换前后的整项任务。",
                                );
                        }
                        ui.add(egui::Label::new(&job.tag).truncate())
                            .on_hover_text(&job.tag);
                    });
                    ui.horizontal_wrapped(|ui| {
                        let progress = &job.progress;
                        ui.label(
                            RichText::new(format!("短边 ≥ {} px", job.minimum_short_side))
                                .size(12.0)
                                .color(MUTED),
                        );
                        task_metric(ui, "检查", progress.examined, MUTED);
                        task_metric(ui, "入库", progress.imported, ACCENT);
                        task_metric(ui, "重复", progress.duplicates, MUTED);
                        task_metric(
                            ui,
                            "跳过",
                            progress.skipped.saturating_sub(progress.previously_deleted),
                            MUTED,
                        );
                        if progress.previously_deleted > 0 {
                            task_metric(ui, "已删除跳过", progress.previously_deleted, MUTED);
                        }
                        task_metric(
                            ui,
                            "失败",
                            progress.failed,
                            if progress.failed > 0 { DANGER } else { MUTED },
                        );
                    });
                }
            });
        ui.add_space(8.0);
    }
}

impl crate::app::BdmApp {
    /// Called only by the native capture harness after it builds its synthetic jobs.
    pub(crate) fn capture_download_history(&mut self) {
        if !self.is_capture() {
            return;
        }
        self.navigate(crate::model::Page::Logs);
        if let [first, second] = self.ingest.jobs.as_mut_slice() {
            first.tag = "demo_sky".into();
            first.source_mode = bdm_domain::sources::DownloadSource::Safebooru;
            first.state = "completed".into();
            second.tag = "demo_garden".into();
            second.provider = bdm_domain::sources::SourceProvider::Gelbooru;
            second.fallback_reason = Some("synthetic".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::BdmApp, model::Preferences};
    use bdm_domain::{
        catalog::{CollectionKind, SourceTag},
        ingest::SourcePost,
        sources::{DownloadSource, SourceProvider},
    };
    use bdm_infrastructure::catalog::SqliteCatalog;
    use bdm_ports::{CollectionRepository, IngestError, IngestRepository, MediaProvider};
    use std::{collections::BTreeMap, sync::atomic::AtomicBool};

    fn fixture() -> (tempfile::TempDir, BdmApp, SqliteCatalog, i64) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.sqlite3");
        let mut repo = SqliteCatalog::open(&path).unwrap();
        let id = repo
            .add(
                CollectionKind::Artist,
                &SourceTag {
                    provider: SourceProvider::Danbooru,
                    id: 11,
                    name: "sample".into(),
                    category: 1,
                    post_count: 2,
                },
            )
            .unwrap()
            .record
            .id;
        let mut app = BdmApp::from_preferences(Preferences::default(), false, None);
        app.catalog.path = Some(path);
        (dir, app, repo, id)
    }

    fn frame(
        ctx: &egui::Context,
        app: &mut BdmApp,
        events: Vec<egui::Event>,
    ) -> BTreeMap<String, egui::Pos2> {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1050.0, 720.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_max_width(620.0);
                    app.logs_page(ui);
                });
            },
        )
        .shapes
        .into_iter()
        .filter_map(|s| match s.shape {
            egui::Shape::Text(t) => {
                Some((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.0))
            }
            _ => None,
        })
        .collect()
    }

    #[test]
    fn completed_download_survives_reopen_without_workflow_history_or_network() {
        // An ineligible synthetic post exercises the real application engine,
        // including the persisted short-side check. No image body is requested.
        struct Offline;
        impl MediaProvider for Offline {
            fn posts(
                &self,
                tag: &str,
                before: Option<i64>,
            ) -> Result<Vec<SourcePost>, IngestError> {
                if before.is_some() {
                    return Ok(vec![]);
                }
                Ok(vec![SourcePost {
                    created_at: None,
                    provider: SourceProvider::Danbooru,
                    id: 21,
                    md5: String::new(),
                    file_url: Some("https://invalid.example/synthetic.png".into()),
                    file_size: 100,
                    file_ext: "png".into(),
                    image_width: 800,
                    image_height: 799,
                    tag_string: tag.into(),
                    tag_string_artist: tag.into(),
                    tag_string_character: String::new(),
                    tag_string_general: String::new(),
                    tag_string_copyright: String::new(),
                    tag_string_meta: String::new(),
                    rating: "g".into(),
                    is_deleted: false,
                }])
            }
            fn download(
                &self,
                _: &SourcePost,
                _: &std::path::Path,
                _: &AtomicBool,
            ) -> Result<(), IngestError> {
                panic!("below-minimum image requested")
            }
        }
        let (dir, mut app, mut repo, id) = fixture();
        let mut job = repo
            .new_job(id, "sample".into(), dir.path().join("library"), 800)
            .unwrap();
        job.source_mode = DownloadSource::Safebooru;
        bdm_application::ingest::run(
            &Offline,
            &mut repo,
            &mut job,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        drop(repo);
        app.prefs.download_source = DownloadSource::Gelbooru;
        app.prefs.minimum_short_side = 400;
        app.reload_media().unwrap();
        assert!(app.workflows.jobs.is_empty());
        app.capture_download_history(); // No effect outside the explicit capture harness.
        assert_ne!(app.prefs.page, crate::model::Page::Logs);
        let ctx = egui::Context::default();
        setup(&ctx);
        let labels = frame(&ctx, &mut app, vec![]);
        for label in [
            "下载记录 · 1",
            "#1 · Safebooru",
            "已完成",
            "短边 ≥ 800 px",
            "检查 1",
            "入库 0",
            "重复 0",
            "跳过 1",
            "失败 0",
        ] {
            assert!(labels.contains_key(label), "missing {label}: {labels:?}");
        }
        assert!(!app.ingest_active());
        assert!(app.library.media.is_empty());
        app.toggle_demo();
        assert!(!frame(&ctx, &mut app, vec![]).contains_key("下载记录 · 1"));
        app.toggle_demo();
        assert!(frame(&ctx, &mut app, vec![]).contains_key("下载记录 · 1"));
        app.dismiss_dashboard_task(true, job.id);
        assert!(!frame(&ctx, &mut app, vec![]).contains_key("下载记录 · 1"));
    }

    #[test]
    fn synthetic_capture_reuses_the_logs_renderer_without_a_live_catalog() {
        let (dir, _, mut repo, id) = fixture();
        let mut capture = BdmApp::from_preferences(
            Preferences::default(),
            false,
            Some(dir.path().join("capture")),
        );
        for _ in 0..2 {
            capture.ingest.jobs.push(
                repo.new_job(id, "fixture".into(), dir.path().join("library"), 800)
                    .unwrap(),
            );
        }
        capture.capture_download_history();
        assert_eq!(capture.prefs.page, crate::model::Page::Logs);
        assert!(capture.catalog.path.is_none());
        let ctx = egui::Context::default();
        setup(&ctx);
        let labels = frame(&ctx, &mut capture, vec![]);
        for label in ["demo_sky", "demo_garden", "已完成", "已切源"] {
            assert!(labels.contains_key(label));
        }
        assert!(repo
            .list_jobs()
            .unwrap()
            .iter()
            .all(|job| job.tag == "fixture"));
    }

    #[test]
    fn receipts_page_latest_first_filter_by_effective_source_and_hide_dismissed() {
        let (dir, mut app, mut repo, id) = fixture();
        for n in 1..=6 {
            let mut job = repo
                .new_job(id, format!("item_{n}"), dir.path().join("library"), 800)
                .unwrap();
            if n == 1 {
                job.provider = SourceProvider::Gelbooru;
                job.fallback_reason = Some("private_fallback_details".into());
                job.progress.duplicates = 8;
                job.progress.failed = 2;
                job.state = "deferred".into();
            } else {
                job.state = "cancelled".into();
            }
            job.error = Some("private_error_details".into());
            job.dismissed = n == 6;
            repo.save_job(&job).unwrap();
        }
        app.reload_media().unwrap();
        app.ingest.jobs.reverse(); // A live update may append rather than prepend.
        let ctx = egui::Context::default();
        setup(&ctx);
        frame(&ctx, &mut app, vec![]);
        let page = frame(&ctx, &mut app, vec![]);
        assert!(page.contains_key("下载记录 · 5") && page.contains_key("已取消"));
        assert!(page["item_5"].y < page["item_4"].y);
        assert!(!page.contains_key("item_6") && !page.contains_key("item_1"));
        let mut click = |pos| {
            for pressed in [true, false] {
                frame(
                    &ctx,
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
            frame(&ctx, &mut app, vec![])
        };
        let last = click(page["下一页"]);
        assert!(last.contains_key("item_1") && last.contains_key("2 / 2"));
        let dan = click(last["Danbooru"]);
        assert!(dan.contains_key("item_5") && !dan.contains_key("item_1"));
        let gel = click(dan["Gelbooru"]);
        for label in ["#1 · Gelbooru", "已切源", "待重试", "重复 8", "失败 2"] {
            assert!(gel.contains_key(label), "missing {label}: {gel:?}");
        }
        assert!(!gel.contains_key("item_5"));
        assert!(!gel.keys().any(|s| s.contains("private_")));
        assert!(!app.ingest_active());
        assert_eq!(repo.list_jobs().unwrap().len(), 6);
    }
}
