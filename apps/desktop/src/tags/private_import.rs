//! Human-only pasted dictionary import; no Agent authorization or file transfer.
use super::*;
use bdm_infrastructure::{
    agent::CatalogObserver, catalog::SqliteCatalog, workflows::PrivateVisualBatch,
};
use std::{path::PathBuf, time::SystemTime};

const CHANGED: &str = "当前图库已更换或不可用，本次未导入。请重新开始。";

pub(super) struct Draft {
    path: PathBuf,
    identity: (u64, u64, SystemTime),
    text: String,
    preview: Option<PrivateVisualBatch>,
}

impl Draft {
    fn start(app: &mut BdmApp) -> Result<Self, String> {
        app.check_catalog_identity()?;
        let path = app.catalog.path.clone().ok_or(CHANGED)?;
        let identity = CatalogObserver::file_identity(&path).ok_or(CHANGED)?;
        Ok(Self {
            path,
            identity,
            text: String::new(),
            preview: None,
        })
    }

    fn current(&self, app: &BdmApp) -> bool {
        app.catalog.path.as_ref() == Some(&self.path)
            && CatalogObserver::file_identity(&self.path) == Some(self.identity)
    }

    fn repo(&self, app: &mut BdmApp, read_only: bool) -> Result<SqliteCatalog, String> {
        app.check_catalog_identity()?;
        if !self.current(app) {
            return Err(CHANGED.into());
        }
        // Never implicitly create a new catalog for a stale form. Check identity
        // again after open, and keep using this connection for the transaction.
        let db = SqliteCatalog::connect_existing_metadata(&self.path, read_only)
            .map_err(|e| e.to_string())?;
        if !self.current(app) {
            return Err(CHANGED.into());
        }
        Ok(db)
    }

    fn check(&mut self, app: &mut BdmApp) -> Result<(), String> {
        self.preview = None;
        let db = self.repo(app, true)?;
        self.preview = Some(
            db.preview_private_visual_batch(&self.text)
                .map_err(|e| e.to_string())?,
        );
        Ok(())
    }

    fn confirm(&mut self, app: &mut BdmApp) -> Result<usize, String> {
        let plan = self.preview.take().ok_or("请先预检本批词条。")?;
        let mut db = self.repo(app, false)?;
        app.workflows.rules = db
            .confirm_private_visual_batch(&plan)
            .map_err(|e| e.to_string())?;
        app.tags.invalidate();
        Ok(plan.added().len())
    }
}

/// In egui 0.29 a disabled Button with click sense can still claim the
/// pending Tab focus before it is surrendered, trapping focus at the editor
/// above it. Keep the disabled appearance without registering a focus target.
pub(super) fn action(ui: &mut egui::Ui, enabled: bool, label: &str) -> egui::Response {
    let mut widget = egui::Button::new(label);
    if !enabled {
        widget = widget.sense(egui::Sense::hover());
    }
    ui.add_enabled(enabled, widget)
}

pub(super) fn show(app: &mut BdmApp, ui: &mut egui::Ui, can_edit: bool) {
    let Some(mut draft) = app.tags.private_import.take() else {
        if action(ui, can_edit, "批量导入词条").clicked() {
            match Draft::start(app) {
                Ok(draft) => {
                    app.tags.private_status = None;
                    app.tags.private_import = Some(draft);
                }
                Err(e) => app.tags.private_status = Some(e),
            }
        }
        return;
    };
    if !draft.current(app) {
        app.tags.private_status = Some(CHANGED.into());
        return;
    }
    ui.label("每行一个视觉词，最多 64 行。仅更新当前图库词典，不改写图片标注。");
    if ui
        .add(
            egui::TextEdit::multiline(&mut draft.text)
                // One sentinel beyond the accepted byte budget: an oversized paste
                // remains invalid rather than silently importing a truncated prefix.
                .char_limit(16 * 1024 + 1)
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .hint_text("粘贴普通视觉词，每行一个"),
        )
        .changed()
    {
        draft.preview = None;
        app.tags.private_status = None;
    }
    let mut keep_open = true;
    ui.horizontal_wrapped(|ui| {
        if action(ui, can_edit && !draft.text.trim().is_empty(), "预检本批").clicked() {
            app.tags.private_status = draft.check(app).err();
        }
        if ui.button("取消批量导入").clicked() {
            keep_open = false;
            app.tags.private_status = None;
        }
    });
    if keep_open {
        if let Some(plan) = &draft.preview {
            ui.label(format!(
                "新增 {} · 已确认 {} · 重复行 {}",
                plan.added().len(),
                plan.unchanged().len(),
                plan.duplicate_lines()
            ));
            if !plan.added().is_empty() {
                egui::ScrollArea::vertical()
                    .id_salt("private_visual_batch_changes")
                    .max_height(100.0)
                    .show(ui, |ui| {
                        ui.label(format!("将新增：{}", plan.added().join("、")));
                    });
                if action(ui, can_edit, "确认导入上述词条").clicked() {
                    match draft.confirm(app) {
                        Ok(n) => {
                            keep_open = false;
                            app.tags.private_status = Some(format!("已导入 {n} 个本地视觉词。"));
                        }
                        Err(e) => app.tags.private_status = Some(e),
                    }
                }
            }
        }
    }
    if keep_open {
        app.tags.private_import = Some(draft);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_visual_batch_desktop_cancel_confirm_and_catalog_switch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.sqlite3");
        let db = SqliteCatalog::open(&path).unwrap();
        let other = dir.path().join("other.sqlite3");
        let db2 = SqliteCatalog::open(&other).unwrap();
        let mut app = BdmApp::from_preferences(Preferences::default(), false, None);
        app.catalog.path = Some(path.clone());

        let mut draft = Draft::start(&mut app).unwrap();
        draft.text = "soft edges\n渐层 纹理".into();
        draft.check(&mut app).unwrap();
        drop(draft); // cancel
        assert!(db.tag_rules().unwrap().private_visual.is_empty());

        let mut draft = Draft::start(&mut app).unwrap();
        draft.text = "soft edges\n渐层 纹理".into();
        draft.check(&mut app).unwrap();
        app.catalog.path = Some(other);
        assert!(draft.confirm(&mut app).is_err());
        assert!(db2.tag_rules().unwrap().private_visual.is_empty());
        app.catalog.path = Some(path.clone());
        assert!(draft.confirm(&mut app).is_err()); // requires new preview
        draft.check(&mut app).unwrap();
        assert_eq!(draft.confirm(&mut app).unwrap(), 2);
        assert!(app.workflows.rules.allows_private_visual("渐层_纹理"));
        drop(db);
        assert!(SqliteCatalog::connect_existing(&path, true)
            .unwrap()
            .tag_rules()
            .unwrap()
            .allows_private_visual("soft_edges"));
    }

    #[test]
    fn private_visual_batch_locked_confirmation_has_no_directory_or_catalog_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.sqlite3");
        let observer = SqliteCatalog::open(&path).unwrap();
        let mut app = BdmApp::from_preferences(Preferences::default(), false, None);
        app.catalog.path = Some(path.clone());
        let mut draft = Draft::start(&mut app).unwrap();
        draft.text = "fixture detail".into();
        draft.check(&mut app).unwrap();

        let lock = rusqlite::Connection::open(&path).unwrap();
        lock.execute_batch("PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE")
            .unwrap();
        let snapshot = || {
            std::fs::read_dir(dir.path())
                .unwrap()
                .map(|p| {
                    let p = p.unwrap().path();
                    let content = std::fs::read(&p).unwrap();
                    (p, content)
                })
                .collect::<BTreeMap<_, _>>()
        };
        let before = snapshot();
        assert!(draft.confirm(&mut app).is_err());
        assert_eq!(snapshot(), before);
        lock.execute_batch("ROLLBACK").unwrap();
        assert!(observer.tag_rules().unwrap().private_visual.is_empty());
        let missing = dir.path().join("absent").join("catalog.sqlite3");
        assert!(SqliteCatalog::connect_existing_metadata(&missing, false).is_err());
        assert!(!missing.parent().unwrap().exists());
    }

    #[test]
    fn private_visual_batch_keyboard_previews_and_commits_from_real_tag_page() {
        // Exercise actual egui controls via keyboard, not the handler directly.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("catalog.sqlite3");
        let observer = SqliteCatalog::open(&path).unwrap();
        let mut app = BdmApp::from_preferences(Preferences::default(), false, None);
        app.catalog.path = Some(path);
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        ctx.style_mut(|style| style.animation_time = 0.0);
        let frame = |app: &mut BdmApp, events: Vec<egui::Event>| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1050., 720.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| app.tags_page(ui));
                },
            )
        };
        let key = |which| {
            [true, false]
                .map(|pressed| egui::Event::Key {
                    key: which,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .to_vec()
        };
        let focus = |app: &mut BdmApp, title: &str| {
            let output = frame(app, vec![]);
            let pos = output
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == title => {
                        Some(t.pos + t.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("not visible: {title}"));
            for _ in 0..48 {
                let id = ctx.memory(|m| m.focused());
                if id
                    .and_then(|id| ctx.read_response(id))
                    .is_some_and(|r| r.rect.contains(pos))
                {
                    return;
                }
                frame(app, key(egui::Key::Tab));
            }
            panic!("not keyboard reachable: {title}")
        };
        let activate = |app: &mut BdmApp, title: &str| {
            focus(app, title);
            frame(app, key(egui::Key::Enter));
        };
        activate(&mut app, "私人视觉词");
        activate(&mut app, "批量导入词条");
        // The empty editor's disabled preflight must not eat Tab before cancel.
        focus(&mut app, "粘贴普通视觉词，每行一个");
        activate(&mut app, "取消批量导入");
        assert!(app.tags.private_import.is_none());
        assert!(observer.tag_rules().unwrap().private_visual.is_empty());

        activate(&mut app, "批量导入词条");
        focus(&mut app, "粘贴普通视觉词，每行一个");
        frame(
            &mut app,
            vec![egui::Event::Paste("soft edges\n渐层 纹理".into())],
        );
        activate(&mut app, "预检本批");
        assert!(observer.tag_rules().unwrap().private_visual.is_empty());
        activate(&mut app, "确认导入上述词条");
        let saved = observer.tag_rules().unwrap();
        assert!(
            saved.allows_private_visual("soft_edges") && saved.allows_private_visual("渐层_纹理")
        );
        assert!(app.tags.private_import.is_none());
    }

    #[test]
    fn private_visual_batch_desktop_replacement_at_same_path_requires_new_draft() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.sqlite3");
        drop(SqliteCatalog::open(&path).unwrap());
        let replacement = dir.path().join("replacement.sqlite3");
        drop(SqliteCatalog::open(&replacement).unwrap());
        let mut app = BdmApp::from_preferences(Preferences::default(), false, None);
        app.catalog.path = Some(path.clone());
        let mut draft = Draft::start(&mut app).unwrap();
        draft.text = "private term".into();
        draft.check(&mut app).unwrap();
        std::fs::rename(&path, dir.path().join("former.sqlite3")).unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        assert!(draft.confirm(&mut app).is_err());
        assert!(SqliteCatalog::connect_existing(&path, true)
            .unwrap()
            .tag_rules()
            .unwrap()
            .private_visual
            .is_empty());
    }
}
