//! Isolated synthetic fixture. The native debug capture drives the real desktop shell,
//! local image importer, thumbnail decoder and dataset service, never an existing gallery.
#[cfg(debug_assertions)]
mod import;
use super::{first, BdmApp, Command, Metadata, Panel, Review, Scope, SqliteCatalog, View};
use crate::model::{Page, Preferences};
use bdm_domain::{
    catalog::{CollectionKind, SourceTag},
    sources::SourceProvider,
};
use bdm_infrastructure::ingest::LocalImportSpec;
use bdm_ports::CollectionRepository;
use std::path::PathBuf;

type Error = Box<dyn std::error::Error + Send + Sync>;

pub(super) struct Fixture {
    pub(super) app: BdmApp,
    pub(super) scope: Scope,
    pub(super) ids: Vec<i64>,
    _temp: tempfile::TempDir,
}
impl Fixture {
    pub(super) fn new() -> Result<Self, Error> {
        let temp = tempfile::tempdir()?;
        let scope = Scope {
            catalog: temp.path().join("catalog.sqlite3"),
            library: temp.path().join("library"),
        };
        let mut db = SqliteCatalog::open(&scope.catalog)?;
        let collection = db
            .add(
                CollectionKind::Artist,
                &SourceTag {
                    provider: SourceProvider::Danbooru,
                    id: 1,
                    name: "dataset_fixture".into(),
                    category: 1,
                    post_count: 3,
                },
            )?
            .record
            .id;
        let mut ids = vec![];
        for n in 0..3 {
            let path = temp.path().join(format!("合成{n}.png"));
            image::RgbImage::from_fn(240, 180, |x, y| image::Rgb([x as u8, y as u8, 70 + n * 70]))
                .save(&path)?;
            let outcome = db.import_local_file(
                &scope.library,
                &LocalImportSpec {
                    path,
                    collection_id: collection,
                    minimum_short_side: 1,
                    flatten_transparency: true,
                    keep: true,
                    artist: "dataset_fixture".into(),
                    character: String::new(),
                    general_tags: "color_gradient".into(),
                    rating: "g".into(),
                },
            )?;
            ids.push(outcome.media.id);
        }
        let prefs = Preferences {
            root: scope.library.to_string_lossy().into(),
            ..Preferences::default()
        };
        let mut app = BdmApp::from_preferences(prefs, false, None);
        app.open_catalog(&scope.catalog);
        if app.catalog.error.is_some() || app.ingest.stored.len() != 3 {
            return Err("synthetic gallery unavailable".into());
        }
        app.navigate(Page::Artist);
        app.gallery = true;
        let mut panel = Panel::new(scope.clone());
        panel.view = Some(scope.request(first())?.view?);
        app.dataset_panel = Some(panel);
        Ok(Self {
            app,
            scope,
            ids,
            _temp: temp,
        })
    }
    pub(super) fn create(&mut self) -> Result<i64, Error> {
        let result = self.scope.request(Command::Create {
            metadata: Metadata {
                name: "合成测试 · 渐变色".into(),
                description: String::new(),
                trigger_word: String::new(),
            },
        })?;
        let view = result.view?;
        let View::Detail { dataset, .. } = &view else {
            return Err("missing dataset".into());
        };
        let id = dataset.dataset_id;
        self.app.dataset_panel.as_mut().unwrap().view = Some(view);
        Ok(id)
    }
    #[cfg(debug_assertions)]
    pub(super) fn advance(&mut self, step: usize) -> Result<(), Error> {
        if step == 6 {
            let mut repo = SqliteCatalog::connect_existing(&self.scope.catalog, false)?;
            let mut panel = Panel::new(self.scope.clone());
            panel.recipe.open = true;
            let dest = self._temp.path().join("training-set");
            std::fs::create_dir(&dest)?;
            panel.recipe.output = dest.display().to_string();
            for &id in &self.ids {
                let media = repo.media_by_id(id)?.ok_or("missing fixture image")?;
                repo.write_artifact(&media, "tags", "gradient, colorful", "fixture", "complete")?;
                repo.review_artifact(id, "tags")?;
                self.app.selected_media.insert(id as usize);
            }
            self.app.dataset_panel = Some(panel);
            return Ok(());
        }
        if (7..=8).contains(&step) {
            let mut panel = self
                .app
                .dataset_panel
                .take()
                .ok_or("missing recipe editor")?;
            panel.recipe.advance(&self.app, &self.scope, step)?;
            self.app.dataset_panel = Some(panel);
            return Ok(());
        }
        if step == 1 {
            self.create()?;
            return Ok(());
        }
        let panel = self.app.dataset_panel.as_mut().unwrap();
        let Some(View::Detail { dataset, .. }) = &panel.view else {
            return Err("missing detail".into());
        };
        let batch = |count| Command::Members {
            dataset_id: dataset.dataset_id,
            expected_revision: dataset.revision,
            add: self.ids[..count].to_vec(),
            remove: vec![],
        };
        match step {
            2 | 3 => {
                let result = self.scope.request(batch(step - 1))?;
                panel.view = Some(result.view?);
                panel.notice = result.notice;
            }
            4 => {
                panel.marked.insert(self.ids[0] as usize);
                panel.review = Some(Review {
                    adding: false,
                    ids: panel.marked.clone(),
                });
                panel.notice = None;
            }
            5 => {
                panel.review = None;
                panel.marked.clear();
                self.scope.request(batch(3))?.view?;
                panel.error = Some(
                    self.scope
                        .request(batch(3))
                        .err()
                        .ok_or("stale update accepted")?,
                );
            }
            _ => return Err("invalid capture stage".into()),
        }
        Ok(())
    }
}

#[cfg(debug_assertions)]
pub(crate) fn launch(
    cc: &eframe::CreationContext<'_>,
    dir: PathBuf,
    import_only: bool,
) -> Result<Box<dyn eframe::App>, Error> {
    use eframe::egui;
    const FILES: [&str; 9] = [
        "datasets-empty",
        "datasets-created",
        "datasets-members",
        "datasets-duplicate",
        "datasets-review",
        "datasets-conflict",
        "datasets-recipe",
        "datasets-preflight",
        "datasets-frozen",
    ];
    let files: &[&str] = if import_only {
        &["import-preflight", "import-cancelled"]
    } else {
        &FILES
    };
    if dir.join("capture.complete").exists()
        || dir.join("wide-exif6.png").exists()
        || dir.join("intake.json").exists()
        || files
            .iter()
            .any(|name| dir.join(format!("{name}.png")).exists())
    {
        return Err("capture output already present; choose a new directory".into());
    }
    struct Run {
        fixture: Fixture,
        files: &'static [&'static str],
        import: Option<import::Probe>,
        dir: PathBuf,
        step: usize,
        frames: usize,
    }
    impl eframe::App for Run {
        fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
            if self.step == self.files.len() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            let mut cancel = false;
            if let Some(image) = ctx.input(|i| {
                i.events.iter().find_map(|event| match event {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            }) {
                image::save_buffer(
                    self.dir.join(format!("{}.png", self.files[self.step])),
                    &image
                        .pixels
                        .iter()
                        .flat_map(|p| p.to_array())
                        .collect::<Vec<_>>(),
                    image.width() as u32,
                    image.height() as u32,
                    image::ColorType::Rgba8,
                )
                .expect("save dataset screenshot");
                self.step += 1;
                self.frames = 0;
                if self.step == self.files.len() {
                    if let Some(probe) = &self.import {
                        probe
                            .verify(&self.fixture, &self.dir)
                            .expect("preflight cancel invariants");
                    }
                    std::fs::write(
                        self.dir.join("capture.complete"),
                        "BDM native dataset capture · synthetic assets",
                    )
                    .expect("capture receipt");
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
                if self.import.is_some() {
                    cancel = true;
                } else {
                    self.fixture
                        .advance(self.step)
                        .expect("advance native fixture");
                }
            }
            ctx.input_mut(|i| {
                i.events.clear();
                i.pointer = Default::default();
            });
            if cancel {
                import::press_cancel(&self.fixture, ctx)
                    .expect("bound cancel button must own keyboard focus");
            }
            let app = &mut self.fixture.app;
            app.ingest.thumbnails.poll(ctx, &mut app.ingest.textures);
            crate::window_chrome::show(ctx);
            app.shell(ctx);
            let ready = if let Some(probe) = &self.import {
                probe.ready(&self.fixture, ctx, self.step)
                    && (self.step != 0 || import::visible_geometry(&self.fixture, ctx))
            } else {
                app.dataset_panel.is_some() && app.ingest.textures.len() == 3
            };
            if ready {
                self.frames += 1;
                if self.frames == 4 {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }
    crate::theme::setup(&cc.egui_ctx);
    let mut fixture = Fixture::new()?;
    let import = if import_only {
        Some(import::Probe::begin(&mut fixture, &cc.egui_ctx)?)
    } else {
        None
    };
    Ok(Box::new(Run {
        fixture,
        files,
        import,
        dir,
        step: 0,
        frames: 0,
    }))
}
