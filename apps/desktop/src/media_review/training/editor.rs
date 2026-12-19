//! The reviewer works on a draft, never on live shared annotation state.
use crate::media_review::{BdmApp, CanvasView, Media, ReviewLayout, ACCENT, DANGER, MUTED, PANEL};
use bdm_infrastructure::{
    ai::{AnnotationDetails, SubjectInstance},
    catalog::SqliteCatalog,
};
use eframe::egui::{self, vec2, Rect, Sense};
use std::{collections::BTreeSet, path::PathBuf, sync::mpsc::Receiver};

mod canvas;
type Save = Receiver<Result<AnnotationDetails, String>>;

pub(crate) struct Editor {
    path: PathBuf,
    id: usize,
    revision: String,
    sha: String,
    original: Vec<SubjectInstance>,
    rows: Vec<SubjectInstance>,
    selected: usize,
    original_locks: BTreeSet<String>,
    locks: BTreeSet<String>,
    confirm_discard: bool,
    sheet: bool,
    view: CanvasView,
    drag: Option<canvas::Drag>,
    error: String,
    saving: Option<Save>,
    protect_changes: bool,
}

impl Editor {
    pub(crate) fn open(app: &BdmApp, id: usize) -> Result<Self, String> {
        let path = app.catalog.path.clone().ok_or("请先打开本地图库。")?;
        let d = app
            .current_review_details(id)
            .ok_or("请重新载入当前标注。")?;
        let repo = SqliteCatalog::connect_existing(&path, true).map_err(|e| e.to_string())?;
        let revision = repo
            .region_revision(id as i64, d)
            .map_err(|_| "请刷新图片，并确认最终画面已通过审核且没有未解决的争议。")?;
        let training = d.training.as_ref().ok_or("缺少最终标注。")?;
        if super::subjects(training).count() != training.instances.len() {
            return Err("存在异常区域，请先复核标注。".into());
        }
        Ok(Self {
            path,
            id,
            revision,
            sha: d.image_sha256.clone().ok_or("缺少图像版本。")?,
            original: training.instances.clone(),
            rows: training.instances.clone(),
            selected: 0,
            original_locks: d.locked_instances.iter().cloned().collect(),
            locks: d.locked_instances.iter().cloned().collect(),
            confirm_discard: false,
            sheet: !training.expression_sheet.is_empty(),
            view: CanvasView::default(),
            drag: None,
            error: String::new(),
            saving: None,
            protect_changes: true,
        })
    }

    fn save(&mut self, ctx: &egui::Context) {
        let (send, receive) = std::sync::mpsc::channel();
        let (path, id, sha, revision, rows) = (
            self.path.clone(),
            self.id,
            self.sha.clone(),
            self.revision.clone(),
            self.rows.clone(),
        );
        let mut locks = self.locks.clone();
        if self.protect_changes {
            for row in &rows {
                if !self.original.contains(row) {
                    locks.insert(row.instance_id.clone());
                }
            }
        }
        self.saving = Some(receive);
        self.error.clear();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = SqliteCatalog::connect_existing(&path, false)
                .map_err(|e| e.to_string())
                .and_then(|repo| {
                    repo.commit_manual_regions(
                        id as i64,
                        &sha,
                        &revision,
                        rows,
                        locks.into_iter().collect(),
                    )
                    .map_err(|e| match e {
                        bdm_ports::IngestError::Feedback {
                            code: "annotation_conflict",
                            ..
                        } => "图片或标注已变化，未覆盖。请取消后刷新。".to_owned(),
                        bdm_ports::IngestError::Feedback {
                            code: "invalid_training",
                            next,
                            ..
                        } => format!("请检查身份、标签、描述与区域：{}", next.unwrap_or_default()),
                        bdm_ports::IngestError::InvalidMedia => {
                            "人数与已保存标签冲突，请检查人数与锁定项。".to_owned()
                        }
                        _ => e.to_string(),
                    })
                });
            let _ = send.send(result);
            ctx.request_repaint();
        });
    }

    pub(crate) fn show(&mut self, app: &mut BdmApp, ctx: &egui::Context, media: &Media) -> bool {
        if self.id != media.id || app.catalog.path.as_ref() != Some(&self.path) {
            return false;
        }
        let mut open = true;
        let current = app
            .ingest
            .stored
            .get(&self.id)
            .is_some_and(|m| m.sha256 == self.sha);
        if let Some(saving) = &self.saving {
            match saving.try_recv() {
                Ok(Ok(details)) => {
                    if current {
                        app.workflows.annotation_details.insert(self.id, details);
                        app.media_review.show_annotation_boxes = true;
                    }
                    return false;
                }
                Ok(Err(e)) => {
                    self.error = e;
                    self.saving = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.error = "保存任务中断，请刷新确认。".into();
                    self.saving = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(200));
                }
            }
        }
        let escape = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if self.confirm_discard {
            if escape {
                self.confirm_discard = false;
                return true;
            }
            let mut discard = false;
            let can_save = current && self.saving.is_none();
            let mut save = can_save
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
            egui::Window::new("离开人物区域编辑？")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label("区域位置、描述和锁定状态尚未保存。");
                    ui.horizontal(|ui| {
                        if ui.button("继续编辑").clicked() {
                            self.confirm_discard = false;
                        }
                        discard = ui.button("放弃修改").clicked();
                        save |= ui
                            .add_enabled(can_save, egui::Button::new("校验并保存"))
                            .on_hover_text(crate::widgets::confirm_shortcut())
                            .clicked();
                    });
                });
            if save {
                self.confirm_discard = false;
                self.save(ctx);
            }
            return !discard;
        }
        if escape && self.saving.is_none() {
            return self.keep_draft_on_exit();
        }
        let screen = crate::window_chrome::content_rect(ctx);
        let size = screen.size() - vec2(16.0, 16.0);
        egui::Window::new("编辑人物区域")
            .id(egui::Id::new("region_editor"))
            .order(egui::Order::Foreground)
            .title_bar(false)
            .movable(false)
            .collapsible(false)
            .resizable(false)
            .fixed_pos(screen.min)
            .fixed_size(size)
            .frame(egui::Frame::none().inner_margin(8.0).fill(PANEL))
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                let l = ReviewLayout::new(rect, true);
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(l.header), |ui| {
                    ui.heading("人物区域 · 最终画面");
                });
                let stage =
                    Rect::from_min_max(l.image.min, egui::pos2(l.image.right(), l.ratios.bottom()));
                let texture = app
                    .review_texture(ctx, self.id)
                    .or_else(|| app.ingest.textures.get(&self.id).cloned());
                let ready = current && texture.is_some() && self.saving.is_none();
                if let Some(texture) = texture.filter(|_| current) {
                    self.canvas(ui, stage, texture.id(), app.review_dimensions(media), ready);
                } else {
                    ui.painter().text(
                        stage.center(),
                        egui::Align2::CENTER_CENTER,
                        if current {
                            "正在等待图片，请检查原图可用性。"
                        } else {
                            "画面已改变，请关闭后重新核对。"
                        },
                        egui::FontId::proportional(14.0),
                        MUTED,
                    );
                }
                if let Some(mut info) = l.info {
                    info.max.y = l.tools.bottom();
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(info), |ui| {
                        ui.add_enabled_ui(ready, |ui| {
                            egui::ScrollArea::vertical().show(ui, |ui| self.form(ui));
                        });
                    });
                }
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(l.tools), |ui| {
                    ui.colored_label(MUTED, "左键选框或拖动角点调整范围，右键平移，滚轮缩放。");
                });
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(l.footer), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(ready, egui::Button::new("校验并保存"))
                            .clicked()
                        {
                            self.save(ctx);
                        }
                        if ui
                            .add_enabled(self.saving.is_none(), egui::Button::new("取消"))
                            .clicked()
                        {
                            open = false;
                        }
                        ui.checkbox(&mut self.protect_changes, "锁定新增与修改的人物");
                        if self.saving.is_some() {
                            ui.spinner();
                        }
                        if !self.error.is_empty() {
                            ui.colored_label(DANGER, &self.error);
                        }
                    });
                });
            });
        open || self.keep_draft_on_exit()
    }

    fn keep_draft_on_exit(&mut self) -> bool {
        // Saving checks the revision; dismissing a dirty editor must never write it.
        self.confirm_discard = self.rows != self.original || self.locks != self.original_locks;
        self.confirm_discard
    }

    fn form(&mut self, ui: &mut egui::Ui) {
        ui.set_width(ui.available_width());
        ui.label("同一角色的不同服装请分别建框。");
        ui.horizontal_wrapped(|ui| {
            for (i, row) in self.rows.iter().enumerate() {
                if ui
                    .selectable_label(self.selected == i, &row.instance_id)
                    .clicked()
                {
                    self.selected = i;
                }
            }
        });
        let n = self.rows.len();
        let locked = self
            .rows
            .get(self.selected)
            .is_some_and(|r| self.locks.contains(&r.instance_id));
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.sheet && n < 64, egui::Button::new("新增"))
                .clicked()
            {
                // At most 64 original and 63 current IDs are occupied.
                let Some(id) = (1..=128).map(|i| format!("person_{i}")).find(|id| {
                    !self
                        .rows
                        .iter()
                        .chain(&self.original)
                        .any(|r| &r.instance_id == id)
                }) else {
                    return;
                };
                self.rows.push(SubjectInstance {
                    instance_id: id,
                    character_tag: None,
                    variant_tag: None,
                    bbox_1000_xyxy: [250, 250, 750, 750],
                    tags: vec![],
                    caption: String::new(),
                });
                self.selected = n;
            }
            if ui
                .add_enabled(
                    !self.sheet && n > 0 && !locked,
                    egui::Button::new("删除所选框"),
                )
                .clicked()
            {
                self.rows.remove(self.selected);
                self.selected = self.selected.min(self.rows.len().saturating_sub(1));
            }
        });
        if self.sheet {
            ui.label("表情合集保留原有格数和格子对应关系。");
        }
        if !self.sheet && self.rows == self.original && !locked {
            if let Some(row) = self.rows.get(self.selected) {
                if ui.button("复制所选框复核请求")
                    .on_hover_text("仅复制 ID、版本及区域。不会上传图片或调用模型。保存后请重新打开以获取最新版本。")
                    .clicked() {
                    let request = serde_json::json!({
                        "mode":"standalone_instance_recheck",
                        "view":{"tool":"bdm_view_image","args":{"media_id":self.id,"original":false}},
                        "verify_before_write":{"expected_sha256":self.sha,"expected_annotation_revision":self.revision},
                        "detail":{"tool":"bdm_view_image","args":{"media_id":self.id,"original":false,"bbox_1000_xyxy":row.bbox_1000_xyxy}},
                        "instance_id":row.instance_id,
                        "instruction":"Inspect the full view and the tile. Stop on a version mismatch, projected crop, disputed result or human lock. Only if independently authorized, use bdm_save_annotation with overwrite=true, the verified SHA and revision, actual model and reason, and instance_patch for this single existing ID with full-image coordinates. Never send other outputs."
                    });
                    ui.output_mut(|o|o.copied_text=request.to_string());
                }
            }
        }
        let Some(row) = self.rows.get_mut(self.selected) else {
            return;
        };
        let mut protect = self.locks.contains(&row.instance_id);
        if ui
            .checkbox(&mut protect, "锁定此人物，禁止自动覆盖")
            .changed()
        {
            if protect {
                self.locks.insert(row.instance_id.clone());
            } else {
                self.locks.remove(&row.instance_id);
            }
        }
        ui.add_enabled_ui(!protect, |ui| {
            ui.label("坐标 · 左、上、右、下（0–1000）");
            ui.horizontal_wrapped(|ui| {
                for x in &mut row.bbox_1000_xyxy {
                    ui.add(egui::DragValue::new(x).range(0..=1000));
                }
            });
            for (label, tag) in [
                ("角色原名", &mut row.character_tag),
                ("已核实的服装变体", &mut row.variant_tag),
            ] {
                ui.label(label);
                let mut text = tag.clone().unwrap_or_default();
                if ui.text_edit_singleline(&mut text).changed() {
                    *tag = (!text.is_empty()).then_some(text);
                }
            }
            ui.colored_label(MUTED, "填写图库中的精确标签。不确定时两项都留空。");
            ui.label("可见属性（英文逗号分隔）");
            let mut tags = row.tags.join(",");
            let tags_response = ui.text_edit_multiline(&mut tags);
            if tags_response.changed() || tags_response.lost_focus() {
                row.tags = tags
                    .split(',')
                    .map(|t| t.trim_start().to_string())
                    .collect();
                if tags_response.lost_focus() {
                    row.tags.retain(|t| !t.is_empty());
                }
            }
            ui.label("区域描述（不含身份名）");
            ui.text_edit_multiline(&mut row.caption);
        });
        if !self.sheet && !protect && self.rows.len() > 1 {
            let mut swap = None;
            ui.label("与另一框交换身份、属性和描述");
            ui.horizontal_wrapped(|ui| {
                for (i, r) in self.rows.iter().enumerate() {
                    if i != self.selected
                        && !self.locks.contains(&r.instance_id)
                        && ui.small_button(&r.instance_id).clicked()
                    {
                        swap = Some(i);
                    }
                }
            });
            if let Some(i) = swap {
                swap_bindings(&mut self.rows, self.selected, i);
            }
        }
    }
}

fn swap_bindings(rows: &mut [SubjectInstance], a: usize, b: usize) {
    let first = (rows[a].instance_id.clone(), rows[a].bbox_1000_xyxy);
    let second = (rows[b].instance_id.clone(), rows[b].bbox_1000_xyxy);
    rows.swap(a, b);
    (rows[a].instance_id, rows[a].bbox_1000_xyxy) = first;
    (rows[b].instance_id, rows[b].bbox_1000_xyxy) = second;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exit_save_region_caption_and_geometry_reopen_from_same_database() {
        use bdm_infrastructure::ai::TrainingAnnotation;
        let (_dir, mut app, media) = crate::image_editor::tests::imported_app();
        let path = app.catalog.path.clone().unwrap();
        let mut repo = SqliteCatalog::open(&path).unwrap();
        repo.set_media_keep(media.id, true).unwrap();
        // Seed an already-reviewed final frame; the editor and every write under test are real.
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute("INSERT INTO agent_reviews(media_id,image_sha256,decision,report) VALUES (?1,?2,'keep',?3)",
            rusqlite::params![media.id,media.sha256,r#"{"stage":"final","retained_elements":[]}"#]).unwrap();
        let row = SubjectInstance {
            instance_id: "person_1".into(),
            bbox_1000_xyxy: [10, 10, 320, 800],
            character_tag: None,
            variant_tag: None,
            tags: Vec::new(),
            caption: "Standing to the left.".into(),
        };
        let details = AnnotationDetails {
            image_sha256: Some(media.sha256.clone()),
            training: Some(TrainingAnnotation {
                instances: vec![row],
                ..Default::default()
            }),
            ..Default::default()
        };
        repo.save_annotation_details(media.id, &details).unwrap();
        let id = media.id as usize;
        app.workflows.annotation_details.insert(id, details);
        app.image_editor.visible = false;
        let mut editor = Editor::open(&app, id).unwrap();
        editor.rows[0].bbox_1000_xyxy = [30, 15, 420, 900];
        editor.rows[0].caption = "站在左侧，蓝色外套。".into();
        app.media_review.region_editor = Some(editor);
        let original = std::fs::read(&media.path).unwrap();
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let frame = |app: &mut BdmApp, key: Option<(egui::Key, egui::Modifiers)>| {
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
        };
        frame(&mut app, Some((egui::Key::Escape, egui::Modifiers::NONE)));
        assert!(
            app.media_review
                .region_editor
                .as_ref()
                .unwrap()
                .confirm_discard
        );
        frame(
            &mut app,
            Some((
                egui::Key::Enter,
                egui::Modifiers {
                    ctrl: true,
                    command: true,
                    ..Default::default()
                },
            )),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while app.media_review.region_editor.is_some() && std::time::Instant::now() < deadline {
            frame(&mut app, None);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.media_review.region_editor.is_none());
        assert!(matches!(app.dialog,Some(crate::app::Dialog::Media(current)) if current==id));
        let reopened = SqliteCatalog::connect_existing(&path, true)
            .unwrap()
            .list_annotation_details()
            .unwrap()
            .remove(&media.id)
            .unwrap();
        assert_eq!(reopened.manual_region_revision, Some(1));
        assert_eq!(reopened.locked_instances, ["person_1"]);
        let row = &reopened.training.as_ref().unwrap().instances[0];
        assert_eq!(row.bbox_1000_xyxy, [30, 15, 420, 900]);
        assert_eq!(row.caption, "站在左侧，蓝色外套。");
        assert_eq!(std::fs::read(&media.path).unwrap(), original);
    }

    #[test]
    fn dirty_bbox_escape_preserves_caption_and_lock_until_discard_click() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(crate::model::Preferences::default(), true, None);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unused.sqlite");
        app.catalog.path = Some(path.clone());
        app.open_review_order(3, vec![3]);
        let person = SubjectInstance {
            instance_id: "left".into(),
            bbox_1000_xyxy: [20, 40, 400, 900],
            character_tag: None,
            variant_tag: None,
            tags: Vec::new(),
            caption: "before".into(),
        };
        app.media_review.region_editor = Some(Editor {
            path,
            id: 3,
            revision: "fixture".into(),
            sha: "synthetic".into(),
            original: vec![person.clone()],
            rows: vec![person],
            selected: 0,
            original_locks: BTreeSet::new(),
            locks: BTreeSet::new(),
            confirm_discard: false,
            sheet: false,
            view: CanvasView::default(),
            drag: None,
            error: String::new(),
            saving: None,
            protect_changes: true,
        });
        let frame = |app: &mut BdmApp, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1050., 720.))),
                    events,
                    ..Default::default()
                },
                |ctx| app.show_dialog(ctx),
            )
        };
        let escape = |app: &mut BdmApp| {
            for pressed in [true, false] {
                frame(
                    app,
                    vec![egui::Event::Key {
                        key: egui::Key::Escape,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                );
            }
        };
        let editor = app.media_review.region_editor.as_mut().unwrap();
        editor.rows[0].caption = "人工修订".into();
        app.open_review_order(2, vec![2, 3]); // alternate review entry must not wipe the open editor
        assert!(matches!(app.dialog, Some(crate::app::Dialog::Media(3))));
        assert_eq!(
            app.media_review.region_editor.as_ref().unwrap().rows[0].caption,
            "人工修订"
        );
        escape(&mut app);
        assert!(
            app.media_review.region_editor.is_some(),
            "the outer review must not silently drop a changed BBox"
        );
        escape(&mut app); // dismiss confirmation without losing text or coordinate bindings
        let editor = app.media_review.region_editor.as_mut().unwrap();
        assert_eq!(editor.rows[0].caption, "人工修订");
        assert_eq!(editor.rows[0].bbox_1000_xyxy, [20, 40, 400, 900]);
        editor.rows.clone_from(&editor.original);
        editor.locks.insert("left".into()); // locking alone changes the saved annotation
        escape(&mut app);
        assert!(app
            .media_review
            .region_editor
            .as_ref()
            .unwrap()
            .locks
            .contains("left"));
        frame(&mut app, vec![]);
        let out = frame(&mut app, vec![]);
        let discard = out
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == "放弃修改" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("a live, explicit discard action");
        for pressed in [true, false] {
            frame(
                &mut app,
                vec![
                    egui::Event::PointerMoved(discard),
                    egui::Event::PointerButton {
                        pos: discard,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert!(app.media_review.region_editor.is_none());
        assert!(matches!(app.dialog, Some(crate::app::Dialog::Media(3))));
        assert!(
            app.workflows.annotation_details.is_empty(),
            "discard must not persist an annotation"
        );
    }

    #[test]
    fn instance_drag_on_live_egui_canvas_moves_only_unlocked_person_and_swap_keeps_ids() {
        let person = |id: &str, variant: &str, bbox| SubjectInstance {
            instance_id: id.to_owned(),
            character_tag: Some("alex".into()),
            variant_tag: Some(variant.into()),
            tags: vec![variant.into()],
            caption: variant.into(),
            bbox_1000_xyxy: bbox,
        };
        let mut rows = vec![
            person("left", "hat", [100, 100, 400, 900]),
            person("right", "coat", [600, 100, 900, 900]),
        ];
        swap_bindings(&mut rows, 0, 1);
        assert_eq!(rows[0], person("left", "coat", [100, 100, 400, 900]));
        assert_eq!(rows[1], person("right", "hat", [600, 100, 900, 900]));
        let mut editor = Editor {
            path: PathBuf::new(),
            id: 3,
            revision: String::new(),
            sha: String::new(),
            original: rows.clone(),
            rows,
            selected: 1,
            original_locks: BTreeSet::from(["right".into()]),
            locks: BTreeSet::from(["right".into()]),
            confirm_discard: false,
            sheet: false,
            view: CanvasView::default(),
            drag: None,
            error: String::new(),
            saving: None,
            protect_changes: true,
        };
        let ctx = egui::Context::default();
        let stage = Rect::from_min_size(egui::pos2(20., 20.), vec2(500., 500.));
        let mut frame = |events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(650., 650.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        editor.canvas(ui, stage, egui::TextureId::Managed(0), stage.size(), true);
                    });
                },
            );
        };
        frame(vec![]);
        for x in [145., 395.] {
            let start = egui::pos2(x, 270.);
            let end = start + vec2(25., 25.);
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(vec![egui::Event::PointerMoved(start), button(start, true)]);
            frame(vec![egui::Event::PointerMoved(end)]);
            frame(vec![button(end, false)]);
        }
        assert_eq!(editor.rows[0].bbox_1000_xyxy, [150, 150, 450, 950]);
        assert_eq!(editor.rows[1], editor.original[1]);
    }
}
