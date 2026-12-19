//! Unsubmitted local refinement hints are not captions. Keep them in volatile
//! window memory across navigation (including a catalog switch), never in eframe storage.
use super::*;
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub(crate) struct RefineTarget {
    pub(crate) gallery: PathBuf,
    pub(crate) id: usize,
    pub(crate) sha: String,
}
impl RefineTarget {
    pub(crate) fn current(app: &BdmApp, id: usize) -> Option<Self> {
        let sha = &app.ingest.stored.get(&id)?.sha256;
        if sha.is_empty() {
            return None;
        }
        Some(Self {
            gallery: app.catalog.path.clone()?,
            id,
            sha: sha.clone(),
        })
    }
}
#[derive(Default, Clone)]
struct Hints(BTreeMap<RefineTarget, String>);
const LIMIT: usize = 64;
fn with_hints<T>(ctx: &egui::Context, f: impl FnOnce(&mut Hints) -> T) -> T {
    ctx.data_mut(|d| f(d.get_temp_mut_or_default(egui::Id::new("bdm-review-local-hints-v1"))))
}
impl Hints {
    fn read(&self, key: &RefineTarget) -> (String, bool) {
        match self.0.get(key) {
            Some(v) => (v.clone(), true),
            None => (String::new(), self.0.len() < LIMIT),
        }
    }
    fn set(&mut self, key: &RefineTarget, value: String) {
        if value.is_empty() {
            self.0.remove(key);
        } else if self.0.contains_key(key) || self.0.len() < LIMIT {
            self.0.insert(key.clone(), value);
        }
    }
}
pub(super) fn input(ui: &mut egui::Ui, key: &RefineTarget) -> String {
    let (mut hint, writable) = with_hints(ui.ctx(), |h| h.read(key));
    let response = ui.add_enabled(
        writable,
        egui::TextEdit::singleline(&mut hint)
            .id(egui::Id::new(("refine-one-working-image", key)))
            .char_limit(2048)
            .hint_text("仅用于此图的补充提示（非 Caption）")
            .desired_width(f32::INFINITY),
    );
    let response =
        response.on_hover_text("草稿仅在当前窗口保留；不会写入 Caption，退出应用后清空。");
    if response.changed() {
        with_hints(ui.ctx(), |h| h.set(key, hint.clone()));
    }
    if !writable {
        ui.weak("已有 64 份提示草稿。请先清空一份，未移除任何旧草稿。");
    }
    // Older working versions may have different pixels: read/copy their text
    // only on demand. Never insert it into this image's dispatch automatically.
    let other = |k: &RefineTarget| k.gallery == key.gallery && k.id == key.id && k.sha != key.sha;
    if with_hints(ui.ctx(), |h| h.0.keys().any(other)) {
        egui::CollapsingHeader::new("此图其他版本的提示")
            .id_salt(("prior-refinement", key))
            .show(ui, |ui| {
                let versions: Vec<_> = with_hints(ui.ctx(), |h| {
                    h.0.iter()
                        .filter(|(k, _)| other(k))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect()
                });
                for (k, v) in versions {
                    ui.label(&v);
                    ui.horizontal(|ui| {
                        ui.weak(k.sha.chars().take(12).collect::<String>());
                        if ui.small_button("复制").clicked() {
                            ui.output_mut(|o| o.copied_text = v);
                        }
                        if ui.small_button("移除此提示").clicked() {
                            with_hints(ui.ctx(), |h| h.set(&k, String::new()));
                        }
                    });
                }
            });
    }
    hint
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::Dialog, image_editor::tests::imported_app};
    use bdm_infrastructure::{catalog::SqliteCatalog, ingest::LocalImportSpec};
    fn render(app: &mut BdmApp, ctx: &egui::Context, events: Vec<egui::Event>) {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1050., 720.))),
                events,
                ..Default::default()
            },
            |ctx| app.show_dialog(ctx),
        );
    }
    fn enter(app: &mut BdmApp, ctx: &egui::Context, id: usize, text: &str) -> RefineTarget {
        app.open_media(id);
        app.media_review.sidebar = true;
        app.media_review.tab = 2;
        app.image_editor.visible = false;
        render(app, ctx, vec![]);
        let key = RefineTarget::current(app, id).unwrap();
        ctx.memory_mut(|m| m.request_focus(egui::Id::new(("refine-one-working-image", &key))));
        render(app, ctx, vec![egui::Event::Text(text.into())]);
        assert_eq!(with_hints(ctx, |h| h.read(&key).0), text);
        key
    }
    #[test]
    fn refinement_drafts_survive_a_b_a_and_same_id_other_gallery_without_sending() {
        let (dir, mut app, a) = imported_app();
        let (_other, another, a2) = imported_app();
        assert_eq!((a.id, &a.sha256), (a2.id, &a2.sha256));
        let first = app.catalog.path.clone().unwrap();
        let second = another.catalog.path.clone().unwrap();
        assert_ne!(first, second);
        let mut repo = SqliteCatalog::open(&first).unwrap();
        let file = dir.path().join("second.png");
        image::RgbImage::from_pixel(100, 120, image::Rgb([2, 48, 68]))
            .save(&file)
            .unwrap();
        let b = repo
            .import_local_file(
                &dir.path().join("library"),
                &LocalImportSpec {
                    path: file,
                    collection_id: *a.collections.iter().next().unwrap(),
                    minimum_short_side: 1,
                    flatten_transparency: false,
                    keep: false,
                    artist: String::new(),
                    character: String::new(),
                    general_tags: String::new(),
                    rating: "g".into(),
                },
            )
            .unwrap()
            .media;
        // Local import already creates text artifacts. Prove exact preservation,
        // including saved captions in both catalogs, rather than assuming emptiness.
        repo.write_ai_artifact(&a, "caption", "Existing first-gallery caption.", "fixture")
            .unwrap();
        let mut other_repo = SqliteCatalog::open(&second).unwrap();
        other_repo
            .write_ai_artifact(
                &a2,
                "caption",
                "Existing second-gallery caption.",
                "fixture",
            )
            .unwrap();
        let snapshot =
            |r: &SqliteCatalog| serde_json::to_value(r.list_artifacts().unwrap()).unwrap();
        let before = snapshot(&repo);
        let other_before = snapshot(&other_repo);
        app.reload_media().unwrap();
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let ka = enter(&mut app, &ctx, a.id as usize, "甲图：蓝色外套");
        let kb = enter(&mut app, &ctx, b.id as usize, "乙图：红色背景");
        app.open_media(a.id as usize);
        render(&mut app, &ctx, vec![]);
        assert_eq!(with_hints(&ctx, |h| h.read(&ka).0), "甲图：蓝色外套");
        app.open_catalog(&second);
        let ka2 = enter(&mut app, &ctx, a2.id as usize, "另一图库");
        assert_ne!(ka, ka2);
        assert!(app.start_review_refinement(&ctx, &ka, "不应发送").is_err());
        app.open_catalog(&first);
        app.open_media(a.id as usize);
        assert_eq!(RefineTarget::current(&app, a.id as usize), Some(ka.clone()));
        assert_eq!(with_hints(&ctx, |h| h.read(&ka).0), "甲图：蓝色外套");
        assert_eq!(with_hints(&ctx, |h| h.read(&ka2).0), "另一图库");
        app.action_mode = 0;
        app.workflows.optimize_hint = "批量筛选提示".into();
        app.workflows.overwrite_optimized = false;
        app.prefs.profiles = vec![crate::model::ApiProfile {
            id: "fixture".into(),
            name: "offline".into(),
            model: "test".into(),
            endpoint: "http://127.0.0.1:1/v1".into(),
            concurrency: 1,
            ..Default::default()
        }];
        assert!(app.prefs.profiles[0].request.send_images);
        for target in [&ka, &kb] {
            let text = with_hints(&ctx, |h| h.read(target).0);
            app.start_review_refinement(&ctx, target, &text).unwrap();
            assert!(
                matches!(&app.dialog,Some(Dialog::ImageUpload(scope)) if scope.mode=="joint" && scope.user_hint==text && scope.ids.iter().copied().collect::<Vec<_>>()==[target.id as i64])
            );
            assert_eq!(app.workflows.optimize_hint, "批量筛选提示");
            assert_eq!(app.action_mode, 0);
            assert!(!app.workflows.overwrite_optimized);
            assert!(!app.workflow_active());
        }
        assert!(repo.list_workflows().unwrap().is_empty());
        assert!(other_repo.list_workflows().unwrap().is_empty());
        assert_eq!(snapshot(&repo), before);
        assert_eq!(snapshot(&other_repo), other_before);
    }
    #[test]
    fn drafts_capacity_never_evicts_or_reuses_other_pixel_versions() {
        let mut hints = Hints::default();
        let key = |n| RefineTarget {
            gallery: "demo".into(),
            id: 1,
            sha: format!("{n}"),
        };
        for n in 0..LIMIT {
            hints.set(&key(n), n.to_string());
        }
        assert_eq!(hints.read(&key(LIMIT)), (String::new(), false));
        hints.set(&key(LIMIT), "no slot".into());
        assert_eq!(hints.0.len(), LIMIT);
        for n in 0..LIMIT {
            assert_eq!(hints.read(&key(n)).0, n.to_string());
        }
        hints.set(&key(0), String::new());
        assert_eq!(hints.read(&key(LIMIT)), (String::new(), true));
    }
}
