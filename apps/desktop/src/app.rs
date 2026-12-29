use crate::{model::*, theme::*, widgets::*};
use eframe::egui::{self, vec2, Color32, RichText};
use std::collections::BTreeSet;

pub enum Dialog {
    Add,
    Action(String),
    Profile(Option<usize>),
    ImageUpload(Box<crate::workflows::ImageUploadConfirmation>),
    CharacterRelations,
    Similarity,
    Media(usize),
    Recycle,
    Delete { return_media: Option<usize> },
    DeleteCollections(crate::collections::CollectionDeletion),
}

pub struct BdmApp {
    pub prefs: Preferences,
    pub library: Library,
    pub demo: bool,
    pub gallery: bool,
    pub(crate) sfw: bool,
    pub(crate) surface: crate::gallery::surface::Surface,
    pub(crate) browse: crate::gallery::browse::Browse,
    pub(crate) board: Option<crate::agent_board::Board>,
    standby_worker: bdm_infrastructure::agent::standby::Worker,
    pub(crate) quality: Option<crate::quality::Center>,
    pub context: Option<usize>,
    pub query: String,
    pub selected: BTreeSet<usize>,
    pub collection_delete_mode: bool,
    pub(crate) selected_media: crate::gallery::selection::MediaSelection,
    pub(crate) dataset_panel: Option<crate::gallery::datasets::Panel>,
    pub(crate) artist_style: crate::artist_style::Panel,
    pub(crate) timelines: crate::artist_style::timeline::Timelines,
    pub pending_deletion: BTreeSet<usize>,
    pub review_order: Vec<usize>,
    pub media_review: crate::media_review::ReviewState,
    pub(crate) original_preview: Option<crate::redownload::OriginalPreview>,
    pub image_editor: crate::image_editor::EditorState,
    pub similarity_review: crate::similarity_review::SimilarityReview,
    pub page_number: usize,
    pub sort: usize,
    pub review_filter: usize,
    pub source_filter: usize,
    pub minimum_only: bool,
    pub tag_tab: usize,
    pub tags: crate::tags::TagPageState,
    pub log_filter: usize,
    pub logs: Vec<LogEntry>,
    pub dialog: Option<Dialog>,
    pub input_tag: String,
    pub form_error: String,
    pub profile_draft: ApiProfile,
    pub api_profiles: crate::api_profiles::ApiProfileSettings,
    pub action_mode: usize,
    pub action_selected: bool,
    pub action_snapshot: Vec<usize>,
    pub(crate) action_screened: std::collections::BTreeMap<usize, (std::path::PathBuf, String)>,
    pub root_draft: String,
    pub model_draft: String,
    pub minimum_short_side_draft: u32,
    pub danbooru: crate::sources::DanbooruSettings,
    pub gelbooru: crate::gelbooru_settings::GelbooruSettings,
    pub modelscope: crate::modelscope_settings::ModelScopeSettings,
    pub(crate) remote: crate::pages::remote::Panel,
    pub(crate) storage: crate::pages::storage::Panel,
    pub(crate) settings: crate::pages::SettingsUi,
    pub catalog: crate::catalog::CatalogSettings,
    pub ingest: crate::ingest::IngestSettings,
    pub(crate) schedule: Option<bdm_infrastructure::catalog::desktop_queue::DesktopQueue>,
    pub workflows: crate::workflows::WorkflowSettings,
    pub(crate) agent_sync: crate::agent_sync::AgentSync,
    pub notice: Option<(String, f64)>,
    capture_dir: Option<std::path::PathBuf>,
    capture_step: usize,
    capture_frames: usize,
    capture_waiting: bool,
}

impl BdmApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup(&cc.egui_ctx);
        let args: Vec<String> = std::env::args().collect();
        let capture_dir = args
            .iter()
            .position(|a| a == "--capture")
            .and_then(|i| args.get(i + 1))
            .map(std::path::PathBuf::from);
        if capture_dir.is_some() {
            cc.egui_ctx.style_mut(|style| style.animation_time = 0.0);
        }
        let mut prefs: Preferences = if capture_dir.is_none() {
            cc.storage
                .and_then(|s| eframe::get_value(s, eframe::APP_KEY))
                .unwrap_or_default()
        } else {
            Preferences::default()
        };
        prefs.normalize();
        let preview = args.iter().any(|a| a == "--preview");
        let mut app = Self::from_preferences(prefs, preview, capture_dir);
        // The visibility switch is deliberately session-only, including a crash restart.
        app.sfw = true;
        if app.capture_dir.is_none() && !app.demo {
            app.load_danbooru_settings();
            app.load_gelbooru_settings();
            app.modelscope.load(&crate::paths::project_root());
            if !app.demo {
                app.open_catalog(&crate::paths::data_directory().join("catalog.sqlite3"));
            }
        }
        app
    }

    pub fn from_preferences(
        mut prefs: Preferences,
        demo: bool,
        capture_dir: Option<std::path::PathBuf>,
    ) -> Self {
        prefs.normalize();
        if prefs.root.is_empty() {
            prefs.root = crate::paths::library_directory().display().to_string();
        }
        let root_draft = prefs.root.clone();
        let model_draft = prefs.model_path.clone();
        let minimum_short_side_draft = prefs.minimum_short_side;
        let danbooru = crate::sources::DanbooruSettings::new(prefs.danbooru_username.clone());
        let gelbooru =
            crate::gelbooru_settings::GelbooruSettings::new(prefs.gelbooru_user_id.clone());
        Self {
            prefs,
            library: if demo {
                Library::demo()
            } else {
                Library::default()
            },
            demo,
            gallery: false,
            sfw: false,
            surface: Default::default(),
            browse: Default::default(),
            board: None,
            standby_worker: Default::default(),
            quality: None,
            context: None,
            query: String::new(),
            selected: BTreeSet::new(),
            collection_delete_mode: false,
            selected_media: Default::default(),
            dataset_panel: None,
            artist_style: Default::default(),
            timelines: Default::default(),
            pending_deletion: BTreeSet::new(),
            review_order: Vec::new(),
            media_review: crate::media_review::ReviewState::default(),
            original_preview: None,
            image_editor: crate::image_editor::EditorState::default(),
            similarity_review: crate::similarity_review::SimilarityReview::default(),
            page_number: 0,
            sort: 0,
            review_filter: 0,
            source_filter: 0,
            minimum_only: false,
            tag_tab: 0,
            tags: crate::tags::TagPageState::default(),
            log_filter: 0,
            logs: Vec::new(),
            dialog: None,
            input_tag: String::new(),
            form_error: String::new(),
            profile_draft: ApiProfile::default(),
            api_profiles: crate::api_profiles::ApiProfileSettings::default(),
            action_mode: 0,
            action_selected: false,
            action_snapshot: Vec::new(),
            action_screened: Default::default(),
            root_draft,
            model_draft,
            minimum_short_side_draft,
            danbooru,
            gelbooru,
            modelscope: crate::modelscope_settings::ModelScopeSettings::default(),
            remote: Default::default(),
            storage: Default::default(),
            settings: Default::default(),
            catalog: crate::catalog::CatalogSettings::default(),
            ingest: crate::ingest::IngestSettings::default(),
            schedule: None,
            workflows: crate::workflows::WorkflowSettings::default(),
            agent_sync: crate::agent_sync::AgentSync::default(),
            notice: None,
            capture_dir,
            capture_step: 0,
            capture_frames: 0,
            capture_waiting: false,
        }
    }

    pub fn navigate(&mut self, page: Page) {
        if !self.can_leave_member_caption() {
            return;
        }
        self.modelscope.cancel_upload_confirmation();
        self.cancel_tag_lookup();
        self.catalog.kind = None;
        if self.catalog.edit_credentials {
            self.danbooru.api_key.clear();
            self.danbooru.error = None;
            self.catalog.edit_credentials = false;
        }
        if matches!(self.dialog, Some(Dialog::Add)) {
            self.dialog = None;
        }
        self.park_browse();
        self.surface.navigate();
        self.board = None;
        self.quality = None;
        self.dataset_panel = None;
        self.prefs.page = page;
        self.gallery = false;
        self.context = None;
        self.query.clear();
        self.selected.clear();
        self.collection_delete_mode = false;
        self.selected_media.clear();
        self.page_number = 0;
        self.review_filter = 0;
        self.source_filter = 0;
        self.minimum_only = false;
    }

    pub(crate) fn open_settings_section(&mut self, section: crate::pages::SettingsSection) {
        self.navigate(Page::Settings);
        self.settings.section = section;
    }

    pub fn toggle_demo(&mut self) {
        if !self.can_leave_member_caption() {
            return;
        }
        self.tags.invalidate();
        self.pending_deletion.clear();
        self.review_order.clear();
        self.ingest.pages = None;
        self.demo = !self.demo;
        self.library = if self.demo {
            Library::demo()
        } else {
            Library::default()
        };
        self.navigate(Page::Dashboard);
        self.browse = Default::default();
        self.log(
            "INFO",
            if self.demo {
                "已进入示例预览，展示数据仅保存在内存中。"
            } else {
                "已退出示例预览，示例内容已清空。"
            },
        );
    }

    pub fn log(&mut self, level: &'static str, text: &str) {
        self.logs.push(LogEntry {
            time: crate::diagnostics::utc_time_label(),
            level,
            message: text.to_owned(),
        });
        if self.logs.len() > 500 {
            self.logs.remove(0);
        }
    }
    pub fn is_capture(&self) -> bool {
        self.capture_dir.is_some()
    }
    pub fn notify(&mut self, ctx: &egui::Context, text: &str) {
        self.notice = Some((text.to_owned(), ctx.input(|i| i.time) + 4.0));
    }

    pub fn open_action(&mut self, kind: &str) {
        if kind == "去重" {
            if let Err(error) = self.load_duplicate_review() {
                self.form_error = error;
                return;
            }
        }
        self.action_screened.clear();
        self.action_mode = if kind == "优化" { 2 } else { 0 };
        self.action_selected = false;
        self.workflows.optimize_hint.clear();
        self.action_snapshot = if let Some(ids) = self.installed_gallery_ids() {
            let selection = !self.selected_media.is_empty();
            let snapshot = ids
                .iter()
                .copied()
                .filter(|id| !selection || self.selected_media.contains(id))
                .collect();
            self.action_selected = selection;
            snapshot
        } else if self.gallery
            && (self.ingest.dashboard.index.ready
                || self.surface.extra.count() > 0
                || self.surface.tag_result.is_some()
                || self.surface.style_members.is_some())
        {
            self.form_error = "图库范围正在更新，请稍后重试。".into();
            return;
        } else if let Some(pages) = &self.ingest.pages {
            let scope = if self.gallery || self.prefs.page == Page::Dashboard {
                self.context.map(|id| self.artist_scope(id))
            } else if !self.selected.is_empty() {
                Some(self.library.gallery_scope(self.prefs.page, &self.selected))
            } else {
                Some(
                    self.library
                        .collections(self.prefs.page)
                        .iter()
                        .map(|c| c.id)
                        .collect(),
                )
            };
            if let Some(scope) = scope {
                match self.scoped_gallery_ids(&scope) {
                    Ok(ids) => ids,
                    Err(e) => {
                        self.form_error = e;
                        return;
                    }
                }
            } else {
                pages.active.as_ref().clone()
            }
        } else if self.gallery || self.prefs.page == Page::Dashboard {
            self.scope_media().iter().map(|m| m.id).collect()
        } else if !self.selected.is_empty() {
            self.associated_media(
                self.prefs.page,
                &self.library.gallery_scope(self.prefs.page, &self.selected),
            )
            .iter()
            .map(|m| m.id)
            .collect()
        } else {
            self.associated_media(
                self.prefs.page,
                &self
                    .library
                    .collections(self.prefs.page)
                    .iter()
                    .map(|c| c.id)
                    .collect(),
            )
            .iter()
            .map(|m| m.id)
            .collect()
        };
        if self.sfw && self.prefs.page != Page::Dashboard {
            let ids = std::mem::take(&mut self.action_snapshot);
            self.action_snapshot = ids.into_iter().filter(|id| self.can_display(*id)).collect();
        }
        self.dialog = Some(Dialog::Action(kind.to_owned()));
    }

    pub(crate) fn shell(&mut self, ctx: &egui::Context) {
        crate::textures::release_unused(ctx);
        self.poll_redownload(ctx);
        self.poll_original_preview(ctx);
        self.poll_inventory(ctx);
        self.ingest.thumbnails.begin_viewport();
        self.shell_content(ctx);
        self.show_notice(ctx);
        self.show_redownload_notice(ctx);
        self.show_original_preview(ctx);
        self.ingest.thumbnails.end_viewport();
    }

    fn workspace_navigation(&mut self, ctx: &egui::Context) {
        let preference = egui::Id::new("bdm_workspace_rail_expanded");
        let expanded = ctx.data_mut(|d| d.get_persisted::<bool>(preference).unwrap_or(false));
        egui::SidePanel::left("navigation")
            .exact_width(if expanded { 148.0 } else { 60.0 })
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(PANEL)
                    .inner_margin(vec2(10.0, 8.0)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                let toggle_label = if expanded {
                    "收起导航"
                } else {
                    "展开导航"
                };
                if nav_button(ui, "sidebar", toggle_label, false, expanded).clicked() {
                    ctx.data_mut(|d| d.insert_persisted(preference, !expanded));
                    ctx.request_repaint();
                }
                // The toggle stays reachable even when the user has scrolled
                // down to the secondary destinations.
                let height = ui.available_height();
                egui::ScrollArea::vertical()
                    .id_salt("workspace_rail")
                    .auto_shrink([false, false])
                    // Only real destinations should take keyboard focus.
                    .drag_to_scroll(false)
                    .animated(false)
                    .show(ui, |ui| {
                        let top = ui.cursor().top();
                        let tag_gallery = self.gallery && self.surface.tag_result.is_some();
                        let global_gallery = self.gallery
                            && !tag_gallery
                            && self.context.is_none()
                            && self.board.is_none()
                            && self.quality.is_none();
                        let destination = if tag_gallery || self.prefs.page == Page::Downloads {
                            Page::Tags
                        } else {
                            self.prefs.page
                        };
                        let (primary, secondary) = Page::ALL.split_at(4);
                        for &page in primary {
                            let selected = self.board.is_none()
                                && !self.surface.show_tasks
                                && self.quality.is_none()
                                && destination == page
                                && !global_gallery;
                            if nav_button(ui, page.icon(), page.title(), selected, expanded)
                                .clicked()
                            {
                                if page == Page::Tags {
                                    self.open_tag_statistics();
                                } else {
                                    self.navigate(page);
                                }
                            }
                            if page == Page::Dashboard
                                && nav_button(ui, "image", "图库", global_gallery, expanded)
                                    .clicked()
                                && !global_gallery
                                && self.can_leave_member_caption()
                            {
                                self.open_global_gallery(None);
                            }
                        }
                        if nav_button(
                            ui,
                            "spark",
                            "任务中心",
                            self.board.is_some() || self.surface.show_tasks,
                            expanded,
                        )
                        .clicked()
                            && self.can_leave_member_caption()
                        {
                            self.open_task_center();
                        }

                        // Keep settings at the foot of a tall rail. With a short logical
                        // viewport the whole rail scrolls instead of overlapping controls.
                        let gap = height
                            - (ui.cursor().top() - top)
                            - secondary.len() as f32 * 41.0
                            - 9.0;
                        ui.add_space(gap.max(3.0));
                        ui.separator();
                        for &page in secondary {
                            let selected = self.board.is_none()
                                && self.quality.is_none()
                                && self.prefs.page == page;
                            if nav_button(ui, page.icon(), page.title(), selected, expanded)
                                .clicked()
                            {
                                self.navigate(page);
                            }
                        }
                    });
                ui.painter().vline(
                    ui.max_rect().right() + 9.0,
                    ui.max_rect().y_range(),
                    egui::Stroke::new(1.0_f32, LINE),
                );
            });
    }

    fn shell_content(&mut self, ctx: &egui::Context) {
        if matches!(self.dialog, Some(Dialog::Media(_) | Dialog::Similarity)) {
            egui::CentralPanel::default()
                .frame(egui::Frame::none().fill(PANEL))
                .show(ctx, |_| {});
            self.show_dialog(ctx);
            return;
        }
        self.workspace_navigation(ctx);
        let page_margin = if self.gallery
            || matches!(
                self.prefs.page,
                Page::Dashboard | Page::Artist | Page::Character
            ) {
            if ctx.screen_rect().width() < 1200. {
                16.0
            } else {
                22.0
            }
        } else if ctx.screen_rect().width() < 1200.0 {
            24.0
        } else {
            32.0
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG).inner_margin(page_margin))
            .show(ctx, |ui| {
                let browsing = self.gallery && self.board.is_none() && self.quality.is_none();
                if browsing {
                    self.gallery_page(ui);
                    return;
                }
                egui::ScrollArea::vertical()
                    .id_salt((
                        "page",
                        self.context,
                        self.prefs.page as u8,
                        self.gallery,
                        self.board.is_some(),
                        self.quality.is_some(),
                        self.surface.show_tasks,
                        self.surface.show_rounds,
                    ))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.board.is_some() {
                            self.board_page(ui);
                            return;
                        }
                        if self.quality.is_some() {
                            self.quality_page(ui);
                            return;
                        }
                        if self.prefs.page == Page::Dashboard {
                            self.dashboard(ui);
                            return;
                        }
                        if matches!(self.prefs.page, Page::Artist | Page::Character) {
                            self.collections_page(ui);
                            return;
                        }
                        if matches!(self.prefs.page, Page::Tags | Page::Downloads) {
                            self.tag_workspace(ui);
                            return;
                        }
                        ui.horizontal(|ui| {
                            ui.heading(self.prefs.page.title());
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if self.prefs.page == Page::Api
                                        && tool_icon(ui, "plus", "添加 API 配置", false).clicked()
                                    {
                                        self.begin_api_profile(None);
                                        self.form_error.clear();
                                    }
                                },
                            );
                        });
                        ui.add_space(20.0);
                        match self.prefs.page {
                            Page::Dashboard
                            | Page::Artist
                            | Page::Character
                            | Page::Downloads
                            | Page::Tags => unreachable!(),
                            Page::Api => self.api_page(ui),
                            Page::Logs => self.logs_page(ui),
                            Page::Backup => self.backup_sync_page(ui),
                            Page::Settings => self.settings_page(ui),
                        }
                    });
            });
        self.show_dialog(ctx);
    }

    fn show_notice(&self, ctx: &egui::Context) {
        if let Some((message, deadline)) = &self.notice {
            if ctx.input(|i| i.time) < *deadline {
                egui::Area::new("toast".into())
                    .anchor(egui::Align2::CENTER_BOTTOM, vec2(36.0, -24.0))
                    .order(egui::Order::Tooltip)
                    .show(ctx, |ui| {
                        egui::Frame::none()
                            .fill(ACCENT)
                            .rounding(7.0)
                            .inner_margin(vec2(18.0, 12.0))
                            .show(ui, |ui| {
                                ui.label(RichText::new(message).color(Color32::WHITE));
                            });
                    });
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
    }

    fn capture(&mut self, ctx: &egui::Context) {
        let Some(dir) = self.capture_dir.clone() else {
            return;
        };
        let library = std::env::args().any(|arg| arg == "--capture-library");
        if library && self.capture_step == 0 && self.capture_frames == 0 {
            self.library = crate::model::Library::demo();
            self.navigate(Page::Dashboard);
        }
        let collections = std::env::args().any(|arg| arg == "--capture-collections");
        if collections && self.capture_step == 0 && self.capture_frames == 0 {
            self.library = crate::model::Library::demo();
            self.navigate(Page::Artist);
        }
        let board = std::env::args().any(|arg| arg == "--capture-agent-board");
        let details = board && std::env::args().any(|arg| arg == "--capture-task-details");
        let board_views = [
            "agent-board",
            "agent-review",
            "standby",
            "receipts",
            "rollback",
            "api-standby",
        ];
        if board && self.capture_step == 0 && self.capture_frames == 0 {
            self.library = crate::model::Library::demo();
            self.capture_board();
        }
        let download_history = std::env::args().any(|arg| arg == "--capture-download-history");
        let task_status =
            download_history || std::env::args().any(|arg| arg == "--capture-task-status");
        let training_idle = std::env::args().any(|arg| arg == "--capture-training-idle");
        let training_crop =
            training_idle || std::env::args().any(|arg| arg == "--capture-training-crop");
        if training_crop && self.capture_step == 0 && self.capture_frames == 0 {
            self.library = crate::model::Library::demo();
            self.open_media(3);
            self.capture_review_content();
            let media = self
                .library
                .media
                .iter_mut()
                .find(|media| media.id == 3)
                .unwrap();
            media.width = 2000;
            media.height = 1600;
            self.image_editor.reset(3);
            if !training_idle {
                self.image_editor.visible = true;
                self.image_editor.cropping = true;
                self.image_editor.crop.ratio = 11;
                self.image_editor.crop.center(egui::vec2(2000.0, 1600.0));
            }
        }
        let source_settings = std::env::args().any(|arg| arg == "--capture-source-settings");
        if source_settings && self.capture_step == 0 && self.capture_frames == 0 {
            self.open_settings_section(crate::pages::SettingsSection::Sources);
        }
        let modelscope_upload = std::env::args().any(|arg| arg == "--capture-modelscope-upload");
        if modelscope_upload && self.capture_step == 0 && self.capture_frames == 0 {
            self.navigate(Page::Backup);
            self.modelscope.capture_upload(false, false);
        }
        let download_queries = std::env::args().any(|arg| arg == "--capture-download-queries");
        if download_queries && self.capture_step == 0 && self.capture_frames == 0 {
            self.library = crate::model::Library::demo();
            self.library.queries.push(crate::model::Collection {
                provider: bdm_domain::sources::SourceProvider::Danbooru,
                id: 500,
                tag: "official_art zenless_zone_zero".into(),
                api_count: None,
            });
            self.navigate(Page::Downloads);
        }
        if task_status && self.capture_step == 0 && self.capture_frames == 0 {
            self.prefs.page = Page::Dashboard;
            self.library = crate::model::Library::demo();
            self.ingest.jobs = ["phoenix_reffaella", "z3zz4"]
                .into_iter()
                .enumerate()
                .map(|(index, tag)| bdm_domain::ingest::IngestJob {
                    submission: None,
                    batch_paused: false,
                    training_master_only: false,
                    pixiv_max_works: None,
                    provider: bdm_domain::sources::SourceProvider::Danbooru,
                    source_mode: bdm_domain::sources::DownloadSource::Automatic,
                    primary_before_id: None,
                    fallback_reason: None,
                    dismissed: false,
                    id: index as i64 + 1,
                    tag: tag.into(),
                    state: ["cancelled", "interrupted"][index].into(),
                    progress: bdm_domain::ingest::IngestProgress {
                        examined: 1129,
                        imported: 1021,
                        duplicates: 3,
                        skipped: 105,
                        ..Default::default()
                    },
                    minimum_short_side: 800,
                    collection_id: 1,
                    root: Default::default(),
                    flatten_transparency: true,
                    before_id: None,
                    error: None,
                    failed_posts: Vec::new(),
                })
                .collect();
            self.workflows.jobs = ["dedup", "optimize", "export"]
                .into_iter()
                .enumerate()
                .map(|(index, kind)| bdm_infrastructure::workflows::WorkflowJob {
                    id: index as i64 + 1,
                    kind: kind.into(),
                    ids: vec![3, 8],
                    cursor: 2,
                    state: "paused".into(),
                    mode: "caption".into(),
                    deferred: vec![3, 8],
                    error: if kind == "optimize" {
                        Some("API 服务端内容过滤拦截，未生成有效结果。".into())
                    } else {
                        None
                    },
                    ..Default::default()
                })
                .collect();
        }
        if download_history && self.capture_step == 0 && self.capture_frames == 0 {
            self.capture_download_history();
        }
        if self.capture_step == 0
            && self.capture_frames == 0
            && std::env::args().any(|arg| {
                matches!(
                    arg.as_str(),
                    "--capture-redownload" | "--capture-redownload-confirmation"
                )
            })
        {
            self.capture_step = 54;
            self.capture_redownload_notice();
        }
        let groups = std::env::args().any(|arg| arg == "--capture-groups");
        if groups && self.capture_step == 0 && self.capture_frames == 0 {
            self.library = crate::model::Library::demo();
            self.workflows.candidates = (1..13)
                .map(|id| bdm_domain::dedup::DuplicateCandidate {
                    first: 0,
                    second: id,
                    phash_distance: Some(8),
                    cosine: Some(0.985),
                    category: Some(bdm_domain::dedup::ReviewKind::Variant),
                    model_version: Some("synthetic-capture".into()),
                    state: "pending".into(),
                })
                .collect();
            self.open_pair_review(&self.workflows.candidates[0].clone());
        }
        let review_layout = std::env::args().any(|arg| arg == "--capture-review-layout");
        if review_layout && self.capture_step == 0 && self.capture_frames == 0 {
            self.capture_step = 37;
            self.library = crate::model::Library::demo();
            self.open_media(3);
            self.capture_review_content();
            self.image_editor.visible = false;
            self.media_review.sidebar = false;
            let args: Vec<_> = std::env::args().collect();
            if let Some(path) = args
                .iter()
                .position(|arg| arg == "--capture-review-image")
                .and_then(|i| args.get(i + 1))
            {
                if let Ok(image) = image::open(path) {
                    if let Some(media) = self.library.media.iter_mut().find(|m| m.id == 3) {
                        media.width = image.width() as usize;
                        media.height = image.height() as usize;
                    }
                    let pixels = image.thumbnail(1800, 1800).to_rgba8();
                    self.ingest.textures.insert(
                        3,
                        crate::textures::load(
                            ctx,
                            "capture-review-reference",
                            egui::ColorImage::from_rgba_unmultiplied(
                                [pixels.width() as usize, pixels.height() as usize],
                                pixels.as_raw(),
                            ),
                            egui::TextureOptions::LINEAR,
                        ),
                    );
                }
            }
        }
        if self.capture_step
            >= if library {
                7
            } else if modelscope_upload || collections {
                3
            } else if details {
                board_views.len()
            } else if board || download_queries {
                2
            } else if groups || task_status || source_settings || training_crop {
                1
            } else if review_layout {
                44
            } else {
                57
            }
        {
            let _ = std::fs::write(
                dir.join("capture.complete"),
                format!(
                    "Native capture completed at {} x {} logical pixels",
                    ctx.screen_rect().width(),
                    ctx.screen_rect().height()
                ),
            );
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        for event in ctx.input(|i| i.events.clone()) {
            if let egui::Event::Screenshot { image, .. } = event {
                if !self.capture_waiting {
                    continue;
                }
                let names = [
                    "01-overview-empty",
                    "02-overview-demo",
                    "03-artists",
                    "04-characters",
                    "05-gallery",
                    "06-tags",
                    "07-api",
                    "08-logs",
                    "09-settings",
                    "10-export",
                    "11-masonry",
                    "12-detail",
                    "13-review-rejected",
                    "14-delete-confirmation",
                    "15-review-after-delete",
                    "16-profile",
                    "17-select-delete-artists",
                    "18-delete-artists",
                    "19-artists-after-delete",
                    "20-delete-character",
                    "21-add-tag",
                    "22-tag-query-pending",
                    "23-tag-query-failed",
                    "24-tag-query-result",
                    "25-tag-website-verification",
                    "26-tag-authentication",
                    "27-tag-credentials-recovery",
                    "28-character-hierarchy",
                    "29-optimization",
                    "30-dedup-candidates",
                    "31-workflow-progress",
                    "32-review-caption",
                    "33-review-zoom",
                    "34-review-tags-unstarted",
                    "35-review-caption-unstarted",
                    "36-review-inpainting-selection",
                    "37-review-inpainting-preview",
                    "38-review-raw-categories",
                    "39-review-crop-free",
                    "40-review-crop-ratio",
                    "41-review-crop-preview",
                    "42-character-pending-relations",
                    "43-crop-direct-save",
                    "44-inpainting-direct-save",
                    "45-similarity-summary",
                    "46-similarity-candidates",
                    "47-character-relations-settings-entry",
                    "48-character-relations-settings",
                    "49-image-view-settings-enabled",
                    "50-discovered-artists",
                    "51-dedup-completed-clean",
                    "52-similarity-review-large",
                    "53-similarity-review-zoom",
                    "54-similarity-review-finished",
                    "55-redownload-progress",
                    "56-redownload-failed",
                    "57-redownload-complete",
                ];
                if let Err(error) = std::fs::create_dir_all(&dir).and_then(|_| {
                    image::save_buffer(
                        dir.join(format!(
                            "{}.png",
                            if library {
                                match self.capture_step {
                                    0 => "overview",
                                    1 => "gallery",
                                    2 => "selection",
                                    3 => "artists",
                                    4 => "artist",
                                    5 => "details",
                                    _ => "tasks",
                                }
                            } else if collections {
                                ["artists", "characters", "artist-style"][self.capture_step]
                            } else if groups {
                                "group-review"
                            } else if board {
                                board_views[self.capture_step]
                            } else if download_history {
                                "download-history"
                            } else if training_crop {
                                "training-crop"
                            } else if modelscope_upload {
                                match self.capture_step {
                                    0 => "modelscope-upload",
                                    1 => "modelscope-upload-confirm",
                                    _ => "modelscope-connection-settings",
                                }
                            } else if source_settings {
                                "source-settings"
                            } else if download_queries {
                                if self.capture_step == 0 {
                                    "download-queries"
                                } else {
                                    "download-query-add"
                                }
                            } else if self.capture_step == 54
                                && std::env::args()
                                    .any(|arg| arg == "--capture-redownload-confirmation")
                            {
                                "55-redownload-confirmation"
                            } else {
                                names[self.capture_step]
                            }
                        )),
                        &image
                            .pixels
                            .iter()
                            .flat_map(|p| p.to_array())
                            .collect::<Vec<_>>(),
                        image.width() as u32,
                        image.height() as u32,
                        image::ColorType::Rgba8,
                    )
                    .map_err(std::io::Error::other)
                }) {
                    eprintln!("Screenshot failed: {error}");
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
                if board {
                    let screen = ctx.screen_rect();
                    let monitor = ctx
                        .input(|input| input.viewport().monitor_size.map(|size| [size.x, size.y]));
                    let name = format!("{}.png", board_views[self.capture_step]);
                    crate::diagnostics::event(format!(
                        "gui_capture_geometry={}",
                        serde_json::json!({
                            "name": name,
                            "render_size_px": image.size,
                            "screen_size_points": [screen.width(), screen.height()],
                            "monitor_size_points": monitor,
                            "native_pixels_per_point": ctx.native_pixels_per_point(),
                            "effective_pixels_per_point": ctx.pixels_per_point(),
                            "app_zoom_factor": ctx.zoom_factor(),
                        })
                    ));
                }
                self.capture_step += 1;
                self.capture_frames = 0;
                self.capture_waiting = false;
                if collections {
                    if self.capture_step == 1 {
                        self.navigate(Page::Character);
                    } else if self.capture_step == 2 {
                        self.navigate(Page::Artist);
                        self.gallery = true;
                        self.context = Some(self.library.artists[0].id);
                        self.artist_style.visible = true;
                    }
                    continue;
                }
                if library {
                    match self.capture_step {
                        1 => self.open_global_gallery(Some(0)),
                        2 => self
                            .selected_media
                            .extend(self.surface.visible.iter().take(3).copied()),
                        3 => self.navigate(Page::Artist),
                        4 => {
                            self.gallery = true;
                            self.context = self.library.artists.first().map(|c| c.id);
                            self.resume_browse();
                        }
                        5 => self.surface.stock_detail = true,
                        6 => {
                            self.open_tasks(0);
                            self.surface.agent_index.capture_sample();
                        }
                        _ => {}
                    }
                    continue;
                }
                if board {
                    if details && self.capture_step == 5 {
                        self.navigate(Page::Api);
                        self.capture_standby_settings();
                    } else if details && self.capture_step >= 2 {
                        self.capture_batch_details(ctx, self.capture_step);
                    } else {
                        self.capture_review_filter();
                    }
                    continue;
                }
                if modelscope_upload {
                    let confirming = self.capture_step == 1;
                    let config_open = self.capture_step == 2;
                    if config_open {
                        self.open_settings_section(crate::pages::SettingsSection::Sources);
                    }
                    self.modelscope.capture_upload(confirming, config_open);
                    continue;
                }
                if download_queries {
                    if self.capture_step == 1 {
                        self.begin_add_collection();
                        self.catalog.kind = Some(bdm_domain::catalog::CollectionKind::Query);
                        self.input_tag = "official_art zenless_zone_zero".into();
                    }
                    continue;
                }
                if groups || task_status || source_settings || training_crop {
                    let _ = std::fs::write(
                        dir.join("capture.complete"),
                        "Task status capture completed",
                    );
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
                match self.capture_step {
                    1 => self.toggle_demo(),
                    2 => self.navigate(Page::Artist),
                    3 => self.navigate(Page::Character),
                    4 => {
                        self.navigate(Page::Artist);
                        self.gallery = true;
                        self.context = None;
                    }
                    5 => {
                        self.navigate(Page::Tags);
                        if std::env::args().any(|arg| arg == "--capture-large-tags") {
                            self.library.media[0].keep = true;
                            self.library.media[0]
                                .tags
                                .extend((0..793).map(|i| format!("tag_{i:04}")));
                            self.tags.invalidate();
                        }
                    }
                    6 => self.navigate(Page::Api),
                    7 => self.navigate(Page::Logs),
                    8 => self.navigate(Page::Settings),
                    9 => {
                        self.navigate(Page::Artist);
                        self.gallery = true;
                        self.context = Some(0);
                    }
                    10 => {
                        self.dialog = None;
                        self.navigate(Page::Artist);
                        self.gallery = true;
                        self.prefs.layout = GalleryLayout::Masonry;
                    }
                    11 => {
                        if std::env::args().any(|arg| arg == "--capture-review-tags") {
                            self.capture_review_content();
                        }
                        self.open_media(3);
                    }
                    12 => {
                        if std::env::args().any(|arg| arg == "--capture-review-tags") {
                            self.media_review.tab = 1;
                        }
                        self.reject_media(3);
                        self.reject_media(8);
                    }
                    13 => self.open_deletion_review(Some(3)),
                    14 => {
                        if let Err(error) = self.confirm_sample_deletion(Some(3)) {
                            eprintln!("Capture deletion failed: {error}");
                        }
                    }
                    15 => {
                        self.navigate(Page::Api);
                        self.begin_api_profile(None);
                    }
                    16 => {
                        self.dialog = None;
                        self.navigate(Page::Artist);
                        self.collection_delete_mode = true;
                        self.selected = BTreeSet::from([4, 5]);
                    }
                    17 => {
                        self.open_collection_deletion(Page::Artist, &self.selected.clone());
                    }
                    18 => {
                        if let Some(Dialog::DeleteCollections(scope)) = self.dialog.take() {
                            if let Err(error) = self.confirm_sample_collection_deletion(&scope) {
                                eprintln!("Collection capture deletion failed: {error}");
                            }
                        }
                    }
                    19 => {
                        self.navigate(Page::Character);
                        self.open_collection_deletion(Page::Character, &BTreeSet::from([0]));
                    }
                    20 => {
                        self.dialog = None;
                        self.navigate(Page::Character);
                        self.begin_add_collection();
                        self.input_tag = "synthetic_character_(series)".into();
                    }
                    21 => self.capture_tag_state(0),
                    22 => self.capture_tag_state(1),
                    23 => self.capture_tag_state(2),
                    24 => self.capture_tag_state(3),
                    25 => self.capture_tag_state(4),
                    26 => self.catalog.edit_credentials = true,
                    27 => {
                        self.dialog = None;
                        self.navigate(Page::Character);
                        self.workflows.rules.characters = vec![
                            bdm_domain::tags::CharacterRelation {
                                base: "ganyu_(genshin_impact)".into(),
                                variant: "ganyu_(twilight_blossom)_(genshin_impact)".into(),
                                verified: true,
                                exclusive_group: "costume".into(),
                                evidence: "synthetic human-confirmed capture".into(),
                            },
                            bdm_domain::tags::CharacterRelation {
                                base: "aria_(zenless_zone_zero)".into(),
                                variant: "aria_(human)_(zenless_zone_zero)".into(),
                                verified: true,
                                exclusive_group: String::new(),
                                evidence: bdm_domain::tags::DANBOORU_CHARACTER_IMPLICATION.into(),
                            },
                            bdm_domain::tags::CharacterRelation {
                                base: "aria_(zenless_zone_zero)".into(),
                                variant: "aria_(robot)_(zenless_zone_zero)".into(),
                                verified: true,
                                exclusive_group: String::new(),
                                evidence: bdm_domain::tags::DANBOORU_CHARACTER_IMPLICATION.into(),
                            },
                        ];
                    }
                    28 => {
                        self.gallery = true;
                        self.context = Some(1);
                    }
                    29 => {
                        self.open_action("去重");
                        self.context = None;
                        self.action_snapshot = self.library.media.iter().map(|m| m.id).collect();
                        self.workflows.candidates = vec![bdm_domain::dedup::DuplicateCandidate {
                            first: 1,
                            second: 2,
                            phash_distance: Some(1),
                            cosine: None,
                            category: None,
                            model_version: None,
                            state: "pending".into(),
                        }];
                    }
                    30 => {
                        self.dialog = None;
                        self.navigate(Page::Dashboard);
                        self.workflows.jobs = vec![bdm_infrastructure::workflows::WorkflowJob {
                            id: 1,
                            kind: "dedup".into(),
                            ids: (0..24).collect(),
                            cursor: 12,
                            state: "paused".into(),
                            ..Default::default()
                        }];
                    }
                    31 => {
                        self.workflows.artifacts.insert(
                            (2, "caption".into()),
                            bdm_infrastructure::workflows::TextArtifact {
                                media_id: 2,
                                kind: "caption".into(),
                                content: "A landscape with layered mountains and a warm sun."
                                    .into(),
                                state: "needs_review".into(),
                                reviewed: false,
                                provenance: "synthetic-capture:caption:bdm-text-v1".into(),
                            },
                        );
                        self.open_media(2);
                        self.media_review.sidebar = true;
                        self.media_review.tab = 2;
                    }
                    32 => {
                        self.media_review.tab = 0;
                        self.media_review.view.zoom = 3.0;
                    }
                    33 => {
                        self.workflows.artifacts.remove(&(2, "caption".into()));
                        self.workflows.artifacts.insert(
                            (2, "tags".into()),
                            bdm_infrastructure::workflows::TextArtifact {
                                media_id: 2,
                                kind: "tags".into(),
                                content: "landscape, mountains, sun".into(),
                                state: "complete".into(),
                                reviewed: false,
                                provenance: "local-normalization-v1".into(),
                            },
                        );
                        self.media_review.view = crate::media_review::CanvasView::default();
                        self.media_review.tab = 1;
                    }
                    34 => self.media_review.tab = 2,
                    35 => {
                        self.media_review.sidebar = false;
                        self.image_editor.visible = true;
                        self.image_editor.tool = crate::image_editor::Tool::Rectangle;
                        self.image_editor.regions =
                            vec![bdm_domain::editing::MaskRegion::Rectangle {
                                start: [650.0, 280.0],
                                end: [1050.0, 680.0],
                            }];
                    }
                    36 => {
                        if let Ok(directory) = tempfile::tempdir() {
                            let image = directory.path().join("preview.png");
                            let mask = directory.path().join("mask.png");
                            let pixels = image::RgbaImage::from_fn(480, 480, |x, y| {
                                image::Rgba([170 + (x / 10) as u8, 190, 200 + (y / 16) as u8, 255])
                            });
                            let _ = pixels.save(&image);
                            let _ = image::GrayImage::from_pixel(480, 480, image::Luma([255]))
                                .save(&mask);
                            self.image_editor.texture = Some(crate::textures::load(
                                ctx,
                                "capture-inpainting-preview",
                                egui::ColorImage::from_rgba_unmultiplied(
                                    [480, 480],
                                    pixels.as_raw(),
                                ),
                                egui::TextureOptions::LINEAR,
                            ));
                            self.image_editor.preview =
                                Some(bdm_infrastructure::editing::RepairPreview {
                                    directory,
                                    image,
                                    mask,
                                    parent_sha256: "synthetic".into(),
                                    model: "synthetic".into(),
                                    regions: self.image_editor.regions.clone(),
                                    crop: None,
                                    training: None,
                                });
                        }
                    }
                    37 => {
                        self.image_editor.discard();
                        self.library = crate::model::Library::demo();
                        self.open_media(3);
                        self.capture_review_content();
                        self.image_editor.visible = false;
                        self.media_review.tab = 0;
                        self.media_review.view = crate::media_review::CanvasView::default();
                    }
                    38 => {
                        self.image_editor.visible = true;
                        self.image_editor.cropping = true;
                        self.image_editor.crop.ratio = 0;
                        self.image_editor.crop.selection = Some(egui::Rect::from_min_max(
                            egui::pos2(170.0, 90.0),
                            egui::pos2(650.0, 700.0),
                        ));
                    }
                    39 => {
                        self.image_editor.crop.ratio = if review_layout { 8 } else { 7 };
                        let media = self.library.media.iter().find(|m| m.id == 3).unwrap();
                        self.image_editor
                            .crop
                            .center(egui::vec2(media.width as f32, media.height as f32));
                    }
                    40 => {
                        let directory = tempfile::tempdir().unwrap();
                        let image = directory.path().join("preview.png");
                        let pixels = image::RgbaImage::from_fn(270, 480, |x, y| {
                            image::Rgba([170 + (x / 10) as u8, 190, 200 + (y / 16) as u8, 255])
                        });
                        pixels.save(&image).unwrap();
                        self.image_editor.texture = Some(crate::textures::load(
                            ctx,
                            "capture-crop-preview",
                            egui::ColorImage::from_rgba_unmultiplied([270, 480], pixels.as_raw()),
                            egui::TextureOptions::LINEAR,
                        ));
                        self.image_editor.preview =
                            Some(bdm_infrastructure::editing::RepairPreview {
                                directory,
                                image,
                                mask: std::path::PathBuf::new(),
                                parent_sha256: "synthetic".into(),
                                model: "local-crop-v1".into(),
                                regions: Vec::new(),
                                crop: Some(bdm_domain::editing::CropRect {
                                    x: 0,
                                    y: 0,
                                    width: 270,
                                    height: 480,
                                }),
                                training: None,
                            });
                        self.image_editor.show_preview = true;
                        self.media_review.view = crate::media_review::CanvasView::default();
                    }
                    41 if review_layout => {
                        self.image_editor.discard();
                        self.image_editor.visible = false;
                        self.media_review.sidebar = true;
                    }
                    41 => {
                        self.image_editor.discard();
                        self.dialog = None;
                        self.navigate(Page::Character);
                        self.workflows
                            .rules
                            .characters
                            .push(bdm_domain::tags::CharacterRelation {
                                base: "synthetic_pending_base".into(),
                                variant: "synthetic_pending_variant".into(),
                                verified: false,
                                exclusive_group: String::new(),
                                evidence: "synthetic ambiguous capture".into(),
                            });
                    }
                    42 => {
                        self.media_review.sidebar = false;
                        self.dialog = None;
                        self.open_media(3);
                        self.image_editor.reset(3);
                        self.image_editor.visible = true;
                        self.image_editor.cropping = true;
                        self.prefs.confirm_image_edits = false;
                        self.image_editor.crop.ratio = 1;
                        if let Some(media) = self.library.media.iter().find(|m| m.id == 3) {
                            self.image_editor
                                .crop
                                .center(egui::vec2(media.width as f32, media.height as f32));
                        }
                    }
                    43 => {
                        self.image_editor.cropping = false;
                        self.image_editor.tool = crate::image_editor::Tool::Rectangle;
                        self.image_editor.regions =
                            vec![bdm_domain::editing::MaskRegion::Rectangle {
                                start: [650.0, 280.0],
                                end: [1050.0, 680.0],
                            }];
                    }
                    44 => {
                        self.image_editor.discard();
                        self.dialog = None;
                        self.navigate(Page::Dashboard);
                        self.workflows.jobs = (1..=5)
                            .map(|id| bdm_infrastructure::workflows::WorkflowJob {
                                id,
                                kind: "dedup-auto".into(),
                                ids: (0..24).collect(),
                                cursor: 24,
                                state: "completed".into(),
                                review_similarity: Some(0.95),
                                dedup_removed: 2,
                                dedup_stats_recorded: true,
                                dedup_review_pairs: std::collections::BTreeSet::from([
                                    (1, 2),
                                    (2, 3),
                                ]),
                                ..Default::default()
                            })
                            .collect();
                        self.workflows.candidates = vec![bdm_domain::dedup::DuplicateCandidate {
                            first: 1,
                            second: 2,
                            phash_distance: Some(12),
                            cosine: Some(0.95957),
                            category: None,
                            model_version: Some("synthetic-capture".into()),
                            state: "pending".into(),
                        }];
                    }
                    45 => {
                        self.open_action("去重");
                        self.action_snapshot = self.library.media.iter().map(|m| m.id).collect();
                    }
                    46 => {
                        self.dialog = None;
                        self.open_settings_section(crate::pages::SettingsSection::Editing);
                        self.workflows
                            .rules
                            .characters
                            .retain(|relation| relation.verified);
                        self.workflows.relationship_summary = Some("关系与本地标签已更新。".into());
                    }
                    47 => self.dialog = Some(Dialog::CharacterRelations),
                    48 => {
                        self.dialog = None;
                        self.open_settings_section(crate::pages::SettingsSection::Viewing);
                        self.prefs.auto_load_review_original = true;
                    }
                    49 => {
                        self.navigate(Page::Artist);
                        if let Some(artist) = self.library.artists.last_mut() {
                            artist.api_count = None;
                        }
                    }
                    50 => {
                        self.dialog = None;
                        self.navigate(Page::Dashboard);
                        self.workflows.candidates.clear();
                    }
                    51 => {
                        let ids: Vec<_> = self
                            .library
                            .media
                            .iter()
                            .map(|media| media.id)
                            .take(2)
                            .collect();
                        let pair = bdm_domain::dedup::DuplicateCandidate {
                            first: ids[0] as i64,
                            second: ids[1] as i64,
                            phash_distance: Some(12),
                            cosine: Some(0.96),
                            category: None,
                            model_version: Some("synthetic-capture".into()),
                            state: "pending".into(),
                        };
                        self.workflows.candidates = vec![pair.clone()];
                        self.open_pair_review(&pair);
                    }
                    52 => self.similarity_review.capture_zoom(),
                    53 => {
                        self.workflows.candidates.clear();
                    }
                    54 => self.capture_redownload_notice(),
                    55 => {
                        if let Some(notice) = &mut self.media_review.redownload_notice {
                            notice.confirming = false;
                            notice.result = Some(Err("来源暂时不可用，请稍后重试。".into()));
                        }
                    }
                    56 => {
                        if let Some(notice) = &mut self.media_review.redownload_notice {
                            notice.confirming = false;
                            notice.result = Some(Ok(()));
                        }
                    }
                    _ => {
                        let _ = std::fs::write(
                            dir.join("capture.complete"),
                            format!(
                                "Native capture completed at {} x {} logical pixels",
                                ctx.screen_rect().width(),
                                ctx.screen_rect().height()
                            ),
                        );
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        return;
                    }
                }
            }
        }
        // Navigation invalidates the old gallery snapshot. Wait for the same
        // scope a user click would use before opening the captured action.
        if matches!(self.capture_step, 9 | 28) && self.dialog.is_none() {
            if self.installed_gallery_ids().is_none() {
                ctx.request_repaint();
                return;
            }
            if self.capture_step == 9 {
                self.open_action("导出");
            } else {
                self.open_action("优化");
            }
        }
        self.capture_frames += 1;
        if self.capture_frames >= 5 && !self.capture_waiting {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
            self.capture_waiting = true;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(60));
    }
}

impl eframe::App for BdmApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_tag_lookup(ctx);
        self.poll_danbooru_verification(ctx);
        self.poll_gelbooru_verification(ctx);
        self.modelscope.shared.update(ctx);
        self.poll_modelscope_transfer(ctx);
        self.poll_ingest(ctx);
        self.poll_timelines(ctx);
        self.ingest.thumbnails.poll(ctx, &mut self.ingest.textures);
        self.poll_workflows(ctx);
        self.poll_similarity_review(ctx);
        self.editor_poll(ctx);
        self.poll_agent_changes(ctx);
        if !self.demo && !self.is_capture() {
            if let Some(catalog) = self.catalog.path.as_deref() {
                if self.standby_worker.poll_desktop(
                    catalog,
                    &crate::paths::project_root(),
                    std::path::Path::new(&self.prefs.root),
                ) {
                    ctx.request_repaint_after(std::time::Duration::from_secs(3));
                }
            }
        }
        self.capture(ctx);
        if self.capture_dir.is_some() {
            // Native snapshots represent idle pages, without accidental cursor hover/tooltips.
            ctx.input_mut(|input| input.pointer = Default::default());
        }
        let previous = self.sfw;
        crate::window_chrome::show(ctx, &mut self.sfw);
        if previous != self.sfw {
            self.surface.reset_scope();
            self.surface.previous = None;
            self.browse.clear_selections();
            self.selected_media.clear();
            self.selected.clear();
            self.page_number = 0;
            self.browse.restore_scroll = Some(0.);
            if self.sfw {
                self.close_original_preview();
                self.clear_review_original();
                if matches!(
                    self.dialog,
                    Some(Dialog::Action(_) | Dialog::ImageUpload(_))
                ) {
                    self.dialog = None;
                    self.action_snapshot.clear();
                }
            }
            ctx.request_repaint();
        }
        self.shell(ctx);
    }
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.capture_dir.is_none() {
            self.flush_paged_stats(true);
            eframe::set_value(storage, eframe::APP_KEY, &self.prefs);
        }
    }
    fn auto_save_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(10)
    }
    fn persist_egui_memory(&self) -> bool {
        self.capture_dir.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::{App, Storage};
    use std::collections::BTreeMap;
    #[derive(Default)]
    struct MemoryStorage(BTreeMap<String, String>);
    impl eframe::Storage for MemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.into(), value);
        }
        fn flush(&mut self) {}
    }
    fn navigation_input(screen: egui::Rect, key: Option<(egui::Key, bool)>) -> egui::RawInput {
        let mut input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        if let Some((key, pressed)) = key {
            input.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
        input
    }

    fn navigation_response(ctx: &egui::Context, kind: &str) -> egui::Response {
        ctx.read_response(egui::Id::new(("bdm_navigation", kind)))
            .unwrap()
    }

    // Exercise actual page dispatch with keyboard input; this isn't Windows
    // screenshot, native keyboard, or DPI acceptance.
    #[test]
    fn workspace_rail_keyboard_opens_global_gallery_without_resetting_its_filters() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        // Ensure a five-column wall still has multiple viewports of matches.
        let samples = app.library.media.clone();
        for mut m in samples {
            m.id += 24;
            app.library.media.push(m);
        }
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1050.0, 720.0));
        let frame = |app: &mut BdmApp, key| {
            let mut bounds = egui::Rect::NOTHING;
            let _ = ctx.run(navigation_input(screen, key), |ctx| {
                app.shell(ctx);
                // Outside the pass, read_response can still report the
                // previous pass's geometry rather than the frame just drawn.
                bounds = navigation_response(ctx, "image").rect;
            });
            bounds.width()
        };
        let press = |app: &mut BdmApp, key| {
            frame(app, Some((key, true)));
            frame(app, Some((key, false)))
        };

        let compact = frame(&mut app, None);
        press(&mut app, egui::Key::Tab);
        assert!(navigation_response(&ctx, "sidebar").has_focus());
        let expanded = press(&mut app, egui::Key::Enter);
        assert!(expanded > compact + 60.0, "{expanded} versus {compact}");

        press(&mut app, egui::Key::Tab);
        assert!(navigation_response(&ctx, "dashboard").has_focus());
        press(&mut app, egui::Key::Tab);
        assert!(navigation_response(&ctx, "image").has_focus());
        press(&mut app, egui::Key::Enter);
        assert!(app.gallery && app.context.is_none());
        assert_eq!(app.prefs.page, Page::Artist);
        app.query = "mountain".into();
        app.browse.restore_scroll = Some(230.);
        app.selected_media.extend([7, 8]);
        press(&mut app, egui::Key::Enter);
        assert_eq!(app.query, "mountain");
        // 7 is ocean and must not leak into a filtered batch.
        assert!(!app.selected_media.contains(&7));
        assert!(app.selected_media.contains(&8));

        let saved_y = app.browse.scroll;
        assert!(
            saved_y > 100.0,
            "gallery must actually scroll before leaving: {saved_y}"
        );
        navigation_response(&ctx, "settings").request_focus();
        press(&mut app, egui::Key::Enter);
        assert_eq!(app.prefs.page, Page::Settings);
        assert!(!app.gallery);
        navigation_response(&ctx, "sidebar").request_focus();
        assert_eq!(press(&mut app, egui::Key::Enter), compact);
        navigation_response(&ctx, "image").request_focus();
        press(&mut app, egui::Key::Enter);
        assert_eq!(app.query, "mountain");
        assert!(app.selected_media.contains(&8));
        assert!(!app.selected_media.contains(&7));
        assert!(
            (app.browse.scroll - saved_y).abs() < 1.0,
            "{} vs {saved_y}",
            app.browse.scroll
        );
    }

    #[test]
    fn workspace_rail_scrolls_focused_settings_into_a_short_viewport() {
        let ctx = egui::Context::default();
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(525.0, 360.0));
        let frame = |app: &mut BdmApp, key| {
            let mut snapshot = (egui::Rect::NOTHING, false, egui::Rect::NOTHING);
            let _ = ctx.run(navigation_input(screen, key), |ctx| {
                app.workspace_navigation(ctx);
                let settings = navigation_response(ctx, "settings");
                snapshot = (
                    settings.rect,
                    settings.has_focus(),
                    navigation_response(ctx, "sidebar").rect,
                );
            });
            snapshot
        };

        let (initial, _, toggle) = frame(&mut app, None);
        assert!(initial.bottom() > screen.bottom());
        // Traverse the controls as a keyboard user would. Pre-seeding focus
        // between passes isn't a focus transition from egui's perspective.
        for _ in 0..=Page::ALL.len() + 2 {
            frame(&mut app, Some((egui::Key::Tab, true)));
            let (rect, focused, current_toggle) = frame(&mut app, Some((egui::Key::Tab, false)));
            if focused {
                assert!(rect.bottom() <= screen.bottom(), "{rect:?}");
                assert!(rect.top() >= current_toggle.bottom(), "{rect:?}");
                assert_eq!(current_toggle, toggle);
                return;
            }
        }
        panic!("Tab did not reach system settings");
    }

    #[test]
    fn preferences_persist_without_sample_library_or_review_data() {
        let mut prefs = Preferences {
            root: "D:\\资料库".into(),
            layout: GalleryLayout::Masonry,
            ..Default::default()
        };
        prefs.normalize();
        let mut app = BdmApp::from_preferences(prefs, true, None);
        let mut storage = MemoryStorage::default();
        app.save(&mut storage);
        let saved: Preferences = eframe::get_value(&storage, eframe::APP_KEY).unwrap();
        assert_eq!(saved.root, "D:\\资料库");
        assert_eq!(saved.layout, GalleryLayout::Masonry);
        assert_eq!(saved.minimum_short_side, 800);
        assert!(saved.confirm_image_edits);
        assert!(!saved.auto_load_review_original);
        assert!(saved.similar_image_review);
        assert_eq!(saved.review_similarity, 0.95);
        app.prefs.review_similarity = 0.999;
        app.prefs.similar_image_review = false;
        app.prefs.confirm_image_edits = false;
        app.prefs.auto_load_review_original = true;
        app.prefs.repair_tool = crate::image_editor::Tool::Brush;
        app.prefs.review_auto_advance = false;
        app.prefs.review_positions.push((u64::MAX, 37));
        app.save(&mut storage);
        let saved: Preferences = eframe::get_value(&storage, eframe::APP_KEY).unwrap();
        let restarted = BdmApp::from_preferences(saved, false, None);
        assert!(!restarted.prefs.confirm_image_edits);
        assert!(restarted.prefs.auto_load_review_original);
        assert_eq!(
            restarted.prefs.repair_tool,
            crate::image_editor::Tool::Brush
        );
        assert!(restarted.prefs.browse_auto_advance);
        assert!(!restarted.prefs.review_auto_advance);
        assert_eq!(restarted.prefs.review_positions, vec![(u64::MAX, 37)]);
        assert_eq!(restarted.prefs.review_similarity, 0.999);
        assert!(!restarted.prefs.similar_image_review);
        assert_eq!(
            restarted.prefs.download_media,
            bdm_config::DownloadMediaPolicy::StaticImagesOnly
        );
        assert!(!storage
            .0
            .values()
            .any(|s| s.contains("sample_artist") || s.contains("sample_character")));
        storage.set_string(
            eframe::APP_KEY,
            "(root:\"D:\\\\legacy\",page_size:20)".into(),
        );
        let legacy: Preferences = eframe::get_value(&storage, eframe::APP_KEY).unwrap();
        assert_eq!(legacy.root, "D:\\legacy");
        assert_eq!(legacy.minimum_short_side, 800);
        assert!(legacy.confirm_image_edits);
        assert!(legacy.browse_auto_advance && legacy.review_auto_advance);
        assert!(legacy.review_positions.is_empty());
        assert!(!legacy.auto_load_review_original);
        assert!(legacy.similar_image_review);
        assert_eq!(legacy.review_similarity, 0.95);
        assert_eq!(
            legacy.download_media,
            bdm_config::AppConfig::default().download_media
        );
    }
    #[test]
    fn edited_download_minimum_survives_save_and_restart() {
        let mut app = BdmApp::from_preferences(Preferences::default(), false, None);
        app.minimum_short_side_draft = 1200;
        assert_eq!(app.prefs.minimum_short_side, 800);
        app.save_download_settings().unwrap();
        let mut storage = MemoryStorage::default();
        app.save(&mut storage);
        let saved: Preferences = eframe::get_value(&storage, eframe::APP_KEY).unwrap();
        let mut restarted = BdmApp::from_preferences(saved, false, None);
        assert_eq!(restarted.prefs.minimum_short_side, 1200);
        assert_eq!(restarted.minimum_short_side_draft, 1200);
        for invalid in [0, 16385] {
            restarted.minimum_short_side_draft = invalid;
            assert!(restarted.save_download_settings().is_err());
            assert_eq!(restarted.prefs.minimum_short_side, 1200);
        }
        restarted.minimum_short_side_draft = 800;
        restarted.save_download_settings().unwrap();
        assert_eq!(restarted.prefs.minimum_short_side, 800);
    }

    #[test]
    fn screenshot_run_does_not_save_user_preferences() {
        let mut app =
            BdmApp::from_preferences(Preferences::default(), false, Some("target/capture".into()));
        let mut storage = MemoryStorage::default();
        app.save(&mut storage);
        assert!(storage.0.is_empty());
    }
}
