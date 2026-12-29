use super::*;
use crate::model::Page;
use std::time::{Duration, Instant};

struct Outer {
    f: super::super::capture::Fixture,
    ctx: egui::Context,
}

impl Outer {
    fn open() -> Self {
        let mut f = super::super::capture::Fixture::new().unwrap();
        let dataset = f.create().unwrap();
        // Start in the actual synthetic album, not in the all-photos state
        // whose unrelated disabled download control can trap toolbar Tab.
        f.app.context = Some(f.app.library.artists[0].id);
        let mut db = SqliteCatalog::connect_existing_metadata(&f.scope.catalog, false).unwrap();
        db.dataset(
            &f.scope.library,
            Command::Members {
                dataset_id: dataset,
                expected_revision: 1,
                add: vec![f.ids[0]],
                remove: vec![],
            },
        )
        .unwrap();
        let panel = f.app.dataset_panel.as_mut().unwrap();
        panel.view = Some(
            f.scope
                .request(super::super::detail(dataset, None, 0))
                .unwrap()
                .view
                .unwrap(),
        );
        panel.marked.insert(f.ids[0] as usize);
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        ctx.style_mut(|s| s.animation_time = 0.);
        let mut outer = Self { f, ctx };
        outer.press("编辑本集成员 Caption");
        outer.label("本集独立文字");
        // The editor's own keyboard input is covered separately. Set up a
        // dirty editor so each test exercises only the real outer controls.
        outer.editor_mut().draft = Some(Draft {
            mode: Mode::Custom,
            text: "未保存的合成说明".into(),
        });
        outer
    }

    fn editor(&self) -> &Editor {
        self.f
            .app
            .dataset_panel
            .as_ref()
            .expect("caption panel lost")
            .caption
            .as_ref()
            .expect("caption editor lost")
    }

    fn editor_mut(&mut self) -> &mut Editor {
        self.f
            .app
            .dataset_panel
            .as_mut()
            .expect("caption panel lost")
            .caption
            .as_mut()
            .expect("caption editor lost")
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        self.ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280., 900.),
                )),
                events,
                ..Default::default()
            },
            |ctx| self.f.app.shell(ctx),
        )
    }

    fn key(&mut self, key: egui::Key) {
        for pressed in [true, false] {
            self.frame(vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
    }

    fn label(&mut self, text: &str) -> egui::Pos2 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(p) = self
                .frame(vec![])
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == text => {
                        Some(t.pos + t.galley.size() * 0.5)
                    }
                    _ => None,
                })
            {
                return p;
            }
            assert!(Instant::now() < deadline, "not visible: {text}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn focus(&mut self, position: egui::Pos2) {
        self.key(egui::Key::Escape);
        for _ in 0..100 {
            if self
                .ctx
                .memory(|m| m.focused())
                .and_then(|id| self.ctx.read_response(id))
                .is_some_and(|r| r.enabled() && r.sense.click && r.rect.contains(position))
            {
                return;
            }
            self.key(egui::Key::Tab);
        }
        panic!("actual control not reachable by Tab at {position:?}");
    }

    fn focus_label(&mut self, label: &str) {
        let position = self.label(label);
        self.focus(position);
    }

    fn press(&mut self, label: &str) {
        self.focus_label(label);
        self.key(egui::Key::Enter);
    }

    fn press_rail(&mut self, kind: &str) {
        self.frame(vec![]);
        let rect = self
            .ctx
            .read_response(egui::Id::new(("bdm_navigation", kind)))
            .expect("real navigation control")
            .rect;
        self.focus(rect.center());
        self.key(egui::Key::Enter);
    }
}

#[test]
fn caption_outer_paths_keep_draft_until_explicit_discard() {
    let mut outer = Outer::open();
    for name in ["虚拟训练集", "配方导出"] {
        outer.press(name);
        assert_eq!(
            outer.editor().draft.as_ref().unwrap().text,
            "未保存的合成说明",
            "{name}"
        );
        assert!(!outer.f.app.dataset_panel.as_ref().unwrap().recipe.open);
        outer.press("继续编辑");
    }

    // Activate named destinations on the integrated V6 collapsible rail.
    outer.press_rail("dashboard");
    assert_eq!(outer.f.app.prefs.page, Page::Artist);
    outer.press("继续编辑");

    // The task center would hide the editor.
    outer.press_rail("spark");
    assert!(outer.f.app.board.is_none());
    assert!(!outer.f.app.surface.show_tasks);
    assert_eq!(outer.f.app.prefs.page, Page::Artist);
    assert_eq!(
        outer.editor().draft.as_ref().unwrap().text,
        "未保存的合成说明"
    );

    let target = outer.editor().target.clone();
    outer.press("放弃草稿，返回训练集");
    assert_eq!(target.read().unwrap().mode, Mode::Inherit);
    outer.label("刷新成员");
    outer.press_rail("spark");
    assert!(
        outer.f.app.surface.show_tasks && outer.f.app.board.is_none(),
        "same shell entry is usable after explicit discard"
    );
    outer.press_rail("dashboard");
    assert!(!outer.f.app.surface.show_tasks);
    assert_eq!(outer.f.app.prefs.page, Page::Dashboard);
    assert!(outer.f.app.dataset_panel.is_none());
}

#[test]
fn caption_outer_shell_keeps_pending_save_receipt_until_it_can_be_shown() {
    let mut outer = Outer::open();
    let target = outer.editor().target.clone();
    let loaded = target.read().unwrap();
    // Gate only delivery to the editor. The receipt itself comes from a real
    // committed SQLite save with the exact loaded versions.
    let saved = target
        .write(
            loaded.revision,
            loaded.text_revision,
            outer.editor().draft.clone().unwrap(),
        )
        .unwrap();
    let (send, recv) = mpsc::channel();
    // A save may be in flight even if the editor has no dirty text (e.g.
    // explicitly reconfirming an unchanged Caption against a new source).
    let clean = outer.editor().loaded.as_ref().unwrap().draft();
    outer.editor_mut().draft = Some(clean);
    // The writer still owns the old editor's receipt until it is consumed.
    outer.editor_mut().pending = Some(Pending {
        receiver: recv,
        saving: true,
    });

    outer.press("配方导出");
    assert!(
        outer.editor().pending.is_some(),
        "could not observe save receipt"
    );
    outer.press_rail("dashboard");
    assert_eq!(outer.f.app.prefs.page, Page::Artist);
    assert!(
        outer.editor().pending.is_some(),
        "navigation dropped pending receipt"
    );

    send.send(Ok(Reply::Saved(saved))).unwrap();
    outer.label("已保存并回读当前训练集文字。");
    assert_eq!(
        target.read().unwrap().effective_text.as_deref(),
        Some("未保存的合成说明")
    );
    outer.press("配方导出");
    assert!(outer.f.app.dataset_panel.as_ref().unwrap().recipe.open);
}
