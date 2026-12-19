//! Local member Caption overlay. Never edits a global artifact or writes a sidecar.
use super::{friendly, Scope, SqliteCatalog, Summary, ACCENT, DANGER, MUTED};
use bdm_infrastructure::{
    agent::CatalogObserver,
    datasets::{Command, TextKind, TextOverride},
};
use bdm_ports::IngestError;
use eframe::egui;
use serde::Deserialize;
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::SystemTime,
};

pub(super) type Identity = (u64, u64, SystemTime);
const MAX_BYTES: usize = 64 * 1024;

#[derive(Clone)]
struct Target {
    scope: Scope,
    identity: Identity,
    dataset: i64,
    media: i64,
}

impl Target {
    fn still_current(&self) -> bool {
        CatalogObserver::file_identity(&self.scope.catalog) == Some(self.identity)
    }

    fn request(&self, cmd: Command) -> Result<Member, &'static str> {
        let value = SqliteCatalog::dataset_member_text_action(
            &self.scope.catalog,
            self.identity,
            &self.scope.library,
            cmd,
        )
        .map_err(message)?;
        let view: Member =
            serde_json::from_value(value).map_err(|_| "无法读取本集文字，请刷新核对。")?;
        if view.dataset_id != self.dataset || view.media_id != self.media || view.kind != "caption"
        {
            return Err("回执的图片或训练集身份不符，请刷新核对。");
        }
        Ok(view)
    }

    fn read(&self) -> Result<Member, &'static str> {
        self.request(Command::MemberText {
            dataset_id: self.dataset,
            media_id: self.media,
            kind: TextKind::Caption,
        })
    }

    fn write(
        &self,
        revision: i64,
        text_revision: String,
        draft: Draft,
    ) -> Result<Member, &'static str> {
        self.request(Command::SetMemberText {
            dataset_id: self.dataset,
            media_id: self.media,
            kind: TextKind::Caption,
            expected_revision: revision,
            expected_text_revision: text_revision,
            text: match draft.mode {
                Mode::Inherit => TextOverride::Inherit {},
                Mode::Blank => TextOverride::Blank {},
                Mode::Custom => TextOverride::Custom {
                    content: draft.text,
                },
            },
        })
    }
}

fn message(error: IngestError) -> &'static str {
    match error {
        IngestError::Feedback {
            code: "dataset_conflict" | "dataset_text_conflict" | "not_a_member",
            ..
        } => "训练集、图片或全局文字已改变，未覆盖。请核对后重新读取。",
        IngestError::Feedback {
            code: "media_leased",
            ..
        } => "Agent 正在处理这张图片，未保存。请在处理结束后重新读取。",
        IngestError::Feedback {
            code: "catalog_identity_changed",
            ..
        } => "图库文件已更换，本次未保存。请关闭面板后重新打开图库。",
        other => friendly(other),
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Inherit,
    Blank,
    Custom,
}

#[derive(Deserialize)]
struct Global {
    content: String,
}
#[derive(Deserialize)]
struct Member {
    dataset_id: i64,
    media_id: i64,
    kind: String,
    revision: i64,
    text_revision: String,
    mode: Mode,
    effective_text: Option<String>,
    global: Option<Global>,
    source_changed: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct Draft {
    mode: Mode,
    text: String,
}

impl Draft {
    fn differs_from(&self, view: &Member) -> bool {
        self.mode != view.mode
            || (self.mode == Mode::Custom
                && self.text != view.effective_text.as_deref().unwrap_or_default())
    }
}

impl Member {
    fn draft(&self) -> Draft {
        Draft {
            mode: self.mode,
            text: if self.mode == Mode::Custom {
                self.effective_text.clone().unwrap_or_default()
            } else {
                String::new()
            },
        }
    }
}

enum Request {
    Load(Option<i64>),
    Save {
        revision: i64,
        etag: String,
        draft: Draft,
    },
    Copy {
        revision: i64,
        etag: String,
    },
}
enum Reply {
    Loaded(Member),
    Saved(Member),
    Copy(String),
}
type ResultMessage = Result<Reply, &'static str>;
struct Pending {
    receiver: Receiver<ResultMessage>,
    saving: bool,
}

pub(super) struct Editor {
    target: Target,
    name: String,
    loaded: Option<Member>,
    draft: Option<Draft>,
    pending: Option<Pending>,
    error: Option<&'static str>,
    saved: bool,
    retry_required: bool,
    confirm_discard: bool,
}
impl Editor {
    pub(super) fn open(
        scope: &Scope,
        identity: Identity,
        dataset: &Summary,
        media: usize,
        ctx: &egui::Context,
    ) -> Self {
        let mut editor = Self {
            target: Target {
                scope: scope.clone(),
                identity,
                dataset: dataset.dataset_id,
                media: media as i64,
            },
            name: dataset.metadata.name.clone(),
            loaded: None,
            draft: None,
            pending: None,
            error: None,
            saved: false,
            retry_required: false,
            confirm_discard: false,
        };
        editor.start(ctx, Request::Load(Some(dataset.revision)));
        editor
    }

    pub(super) fn dataset_id(&self) -> i64 {
        self.target.dataset
    }

    fn dirty(&self) -> bool {
        matches!((&self.loaded, &self.draft), (Some(view), Some(draft)) if draft.differs_from(view))
    }

    /// All outer switches must either keep this editor or pass this gate.
    /// A queued write may already have committed; retain its receiver until
    /// the actual model-free SQLite receipt has been displayed in this editor.
    pub(super) fn can_leave(&mut self) -> bool {
        if self.pending.as_ref().is_some_and(|work| work.saving) {
            return false;
        }
        if self.dirty() {
            self.confirm_discard = true;
            return false;
        }
        true
    }

    fn start(&mut self, ctx: &egui::Context, request: Request) {
        if self.pending.is_some() {
            return;
        }
        self.error = None;
        if matches!(request, Request::Load(None)) {
            // A different revision may include a renamed dataset; keep its
            // stable ID rather than presenting an older display name as current.
            self.name = "已选训练集".into();
        }
        let saving = matches!(request, Request::Save { .. });
        let target = self.target.clone();
        let repaint = ctx.clone();
        let (send, recv) = mpsc::channel();
        if std::thread::Builder::new()
            .name("dataset-caption".into())
            .spawn(move || {
                let response = match request {
                    Request::Load(expected) => target.read().and_then(|view| {
                        if expected.is_some_and(|rev| rev != view.revision) {
                            return Err("成员页已过期。请返回训练集并刷新，未改动文字。");
                        }
                        Ok(Reply::Loaded(view))
                    }),
                    Request::Save {
                        revision,
                        etag,
                        draft,
                    } => target.write(revision, etag, draft).map(Reply::Saved),
                    Request::Copy { revision, etag } => target.read().and_then(|view| {
                        if view.revision != revision || view.text_revision != etag {
                            return Err("已保存文字发生变动。请先重新读取，未复制旧内容。");
                        }
                        if view.mode != Mode::Custom {
                            return Err("当前没有已保存的本集独立文字。");
                        }
                        view.effective_text
                            .map(Reply::Copy)
                            .ok_or("未找到已保存的本集文字。")
                    }),
                };
                let _ = send.send(response);
                repaint.request_repaint();
            })
            .is_ok()
        {
            self.pending = Some(Pending {
                receiver: recv,
                saving,
            });
        } else {
            self.error = Some("无法启动，未执行操作。");
        }
    }

    fn poll(&mut self, ui: &mut egui::Ui) {
        let Some(work) = &self.pending else { return };
        let reply = match work.receiver.try_recv() {
            Ok(reply) => reply,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("任务中断，结果未知。请重新读取核对。"),
        };
        self.pending = None;
        if !self.target.still_current() {
            self.error = Some("图库文件已更换，请重新打开图库。");
            self.loaded = None;
            self.draft = None;
            self.retry_required = true;
            return;
        }
        match reply {
            Ok(Reply::Copy(value)) => ui.output_mut(|o| o.copied_text = value),
            Ok(value @ (Reply::Loaded(_) | Reply::Saved(_))) => {
                self.saved = matches!(value, Reply::Saved(_));
                let (Reply::Loaded(view) | Reply::Saved(view)) = value else {
                    unreachable!()
                };
                self.draft = Some(view.draft());
                self.loaded = Some(view);
                self.retry_required = false;
            }
            Err(e) => {
                self.error = Some(e);
                self.retry_required = true;
            }
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) -> bool {
        self.poll(ui);
        ui.strong(format!(
            "本集 Caption · {} #{} · 图片 #{}",
            self.name, self.target.dataset, self.target.media
        ));
        ui.colored_label(MUTED, "只保存当前训练集的成员文字。全局 Caption、原图、文字原文及区域不变。此处的桌面配方导出和平铺 TXT 不会读取本集独立文字。");
        if let Some(work) = &self.pending {
            ui.spinner();
            ui.label(if work.saving {
                "正在保存本集文字，等待保存回执后即可切换。"
            } else {
                "正在读取本集文字…"
            });
            return false;
        }
        if !self.target.still_current() {
            ui.colored_label(DANGER, "图库已更换，未继续执行。");
            return ui.button("返回训练集").clicked();
        }
        if let Some(e) = self.error {
            ui.colored_label(DANGER, e);
        }
        if self.saved && self.error.is_none() {
            ui.colored_label(ACCENT, "已保存并回读当前训练集文字。");
        }
        let mut request = None;
        if let (Some(view), Some(draft)) = (&self.loaded, &mut self.draft) {
            if view.source_changed {
                ui.colored_label(
                    MUTED,
                    "全局 Caption 或当前图片版本已更新，本集已保存文字仍保留，请核对。",
                );
            }
            egui::CollapsingHeader::new("当前全局 Caption（只读原文）").show(ui, |ui| {
                let global = view
                    .global
                    .as_ref()
                    .map(|g| g.content.as_str())
                    .unwrap_or("暂无全局 Caption");
                ui.add(egui::Label::new(global).wrap().selectable(true));
            });
            ui.horizontal_wrapped(|ui| {
                for (mode, label) in [
                    (Mode::Inherit, "继承全局"),
                    (Mode::Custom, "本集独立文字"),
                    (Mode::Blank, "本集明确留空"),
                ] {
                    ui.radio_value(&mut draft.mode, mode, label);
                }
            });
            match draft.mode {
                Mode::Inherit => {
                    ui.label("保存继承将移除本集覆盖，跟随当前及未来的全局原文。");
                }
                Mode::Blank => {
                    ui.label("保存后，本集 Caption 保持为空，不读取全局原文。");
                }
                Mode::Custom => {
                    egui::ScrollArea::vertical()
                        .id_salt("member_caption_edit")
                        .max_height(140.)
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut draft.text)
                                    .char_limit(MAX_BYTES + 1)
                                    .desired_width(ui.available_width())
                                    .desired_rows(4)
                                    .hint_text("输入本集独立文本，例如中文说明"),
                            );
                        });
                    ui.label(format!("{} / 65536 字节 · 保留原始字符", draft.text.len()));
                }
            }
            let legal = draft.mode != Mode::Custom
                || (!draft.text.trim().is_empty()
                    && draft.text.len() <= MAX_BYTES
                    && !draft.text.contains('\0'));
            ui.horizontal_wrapped(|ui| {
                if action(
                    ui,
                    legal
                        && !self.retry_required
                        && (draft.differs_from(view) || view.source_changed),
                    "确认保存本集 Caption",
                )
                .clicked()
                {
                    request = Some(Request::Save {
                        revision: view.revision,
                        etag: view.text_revision.clone(),
                        draft: draft.clone(),
                    });
                }
                if action(
                    ui,
                    view.mode == Mode::Custom && !self.retry_required,
                    "复制已保存本集文字",
                )
                .clicked()
                {
                    request = Some(Request::Copy {
                        revision: view.revision,
                        etag: view.text_revision.clone(),
                    });
                }
            });
        }
        let dirty = self.dirty();
        if self.confirm_discard {
            ui.colored_label(DANGER, "本集文字还有未保存的修改。");
            ui.horizontal(|ui| {
                if ui.button("放弃草稿并重新读取").clicked() {
                    request = Some(Request::Load(None));
                    self.confirm_discard = false;
                }
                if ui.button("继续编辑").clicked() {
                    self.confirm_discard = false;
                }
            });
            if ui.button("放弃草稿，返回训练集").clicked() {
                return true;
            }
        } else {
            ui.horizontal(|ui| {
                if ui.button("重新读取本集文字").clicked() {
                    if dirty {
                        self.confirm_discard = true;
                    } else {
                        request = Some(Request::Load(None));
                    }
                }
            });
            if ui.button("返回训练集").clicked() {
                if dirty {
                    self.confirm_discard = true;
                } else {
                    return true;
                }
            }
        }
        if let Some(request) = request {
            self.start(ui.ctx(), request);
        }
        false
    }
}

pub(super) fn action(ui: &mut egui::Ui, enabled: bool, label: &str) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(label).sense(if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        }),
    )
}

#[cfg(test)]
mod navigation_tests;

#[cfg(test)]
mod tests {
    use super::super::{capture::Fixture, detail, Metadata, View};
    use super::*;
    use bdm_infrastructure::ai::{AnnotationDetails, TextRegion, VisualRegion};
    use std::time::{Duration, Instant};

    fn add_set(db: &mut SqliteCatalog, scope: &Scope, name: &str, media: i64) -> i64 {
        let id = db
            .dataset(
                &scope.library,
                Command::Create {
                    metadata: Metadata {
                        name: name.into(),
                        description: String::new(),
                        trigger_word: String::new(),
                    },
                },
            )
            .unwrap()["dataset_id"]
            .as_i64()
            .unwrap();
        db.dataset(
            &scope.library,
            Command::Members {
                dataset_id: id,
                expected_revision: 1,
                add: vec![media],
                remove: vec![],
            },
        )
        .unwrap();
        id
    }

    #[test]
    fn local_member_caption_keyboard_persists_and_restores_without_touching_global_ocr_or_boxes() {
        let mut f = Fixture::new().unwrap();
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        ctx.style_mut(|s| s.animation_time = 0.);
        let mut db = SqliteCatalog::connect_existing_metadata(&f.scope.catalog, false).unwrap();
        let media = db.media_by_id(f.ids[0]).unwrap().unwrap();
        db.write_artifact(
            &media,
            "caption",
            "An original English sentence.",
            "manual",
            "complete",
        )
        .unwrap();
        db.review_artifact(media.id, "caption").unwrap();
        let legacy = serde_json::to_value(db.list_artifacts().unwrap()).unwrap();
        let ocr = AnnotationDetails {
            schema_version: "agent-regions-v1".into(),
            image_sha256: Some(media.sha256.clone()),
            text_regions: vec![TextRegion {
                text: "ありがとう".into(),
                bbox_1000_xyxy: [10, 20, 301, 402],
                kind: "dialog".into(),
                legibility: "readable".into(),
                language: Some("ja".into()),
                ..Default::default()
            }],
            visual_regions: vec![VisualRegion {
                description: "blue inset".into(),
                kind: "detail_inset".into(),
                relation: "top left".into(),
                bbox_1000_xyxy: [90, 30, 440, 330],
                ..Default::default()
            }],
            ..Default::default()
        };
        db.save_annotation_details(media.id, &ocr).unwrap();
        let sidecar = std::fs::read(media.path.with_extension("txt")).unwrap();
        let original = std::fs::read(&media.path).unwrap();
        let first = add_set(&mut db, &f.scope, "角色训练集", media.id);
        let other = add_set(&mut db, &f.scope, "画师训练集", media.id);
        let identity = CatalogObserver::file_identity(&f.scope.catalog).unwrap();
        let target = |dataset| Target {
            scope: f.scope.clone(),
            identity,
            dataset,
            media: media.id,
        };
        let first_target = target(first);
        let second_target = target(other);
        let reopen = |t: &Target| t.read().unwrap();
        let mut panel = f.app.dataset_panel.take().unwrap();
        panel.view = Some(
            f.scope
                .request(detail(first, None, 0))
                .unwrap()
                .view
                .unwrap(),
        );
        assert!(matches!(&panel.view, Some(View::Detail { .. })));
        panel.marked.insert(media.id as usize);
        let mut frame = |events| {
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
                    egui::CentralPanel::default().show(ctx, |ui| panel.show(&mut f.app, ui));
                },
            )
        };
        let key = |key: egui::Key| {
            [true, false]
                .map(|pressed| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .to_vec()
        };
        let find = |frame: &egui::FullOutput, text: &str| {
            frame.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == text => {
                    Some(t.pos + t.galley.size() * 0.5)
                }
                _ => None,
            })
        };
        let focus = |frame: &mut dyn FnMut(Vec<egui::Event>) -> egui::FullOutput, text: &str| {
            let mut o = frame(vec![]);
            let deadline = Instant::now() + Duration::from_secs(5);
            let pos = loop {
                if let Some(p) = find(&o, text) {
                    break p;
                }
                assert!(Instant::now() < deadline, "not visible: {text}");
                std::thread::sleep(Duration::from_millis(1));
                o = frame(vec![]);
            };
            for _ in 0..72 {
                if ctx
                    .memory(|m| m.focused())
                    .and_then(|id| ctx.read_response(id))
                    .is_some_and(|r| r.rect.contains(pos))
                {
                    return;
                }
                frame(key(egui::Key::Tab));
            }
            panic!("not keyboard reachable: {text}");
        };
        let press = |frame: &mut dyn FnMut(Vec<egui::Event>) -> egui::FullOutput, text: &str| {
            focus(frame, text);
            frame(key(egui::Key::Enter));
        };
        press(&mut frame, "编辑本集成员 Caption");
        press(&mut frame, "本集独立文字");
        focus(&mut frame, "输入本集独立文本，例如中文说明");
        let value = "  蓝色渐变。
有日文“ありがとう”的气泡。  ";
        frame(vec![egui::Event::Paste(value.into())]);
        assert_eq!(reopen(&first_target).mode, Mode::Inherit);
        press(&mut frame, "确认保存本集 Caption");
        focus(&mut frame, "复制已保存本集文字");
        let stored = reopen(&first_target);
        assert_eq!(stored.effective_text.as_deref(), Some(value));
        assert_eq!(
            reopen(&second_target).effective_text.as_deref(),
            Some("An original English sentence.")
        );
        let copy = frame(key(egui::Key::Enter));
        let mut clipboard = copy.platform_output.copied_text;
        let deadline = Instant::now() + Duration::from_secs(5);
        while clipboard.is_empty() {
            assert!(Instant::now() < deadline, "saved text copy did not finish");
            std::thread::sleep(Duration::from_millis(1));
            clipboard = frame(vec![]).platform_output.copied_text;
        }
        assert_eq!(clipboard, value);
        press(&mut frame, "本集明确留空");
        press(&mut frame, "确认保存本集 Caption");
        let wait_receipt = |frame: &mut dyn FnMut(Vec<egui::Event>) -> egui::FullOutput| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while find(&frame(vec![]), "已保存并回读当前训练集文字。").is_none() {
                assert!(Instant::now() < deadline, "missing caption save receipt");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        wait_receipt(&mut frame);
        let restored = reopen(&first_target);
        assert_eq!(restored.mode, Mode::Blank);
        assert_eq!(restored.effective_text.as_deref(), Some(""));
        press(&mut frame, "继承全局");
        press(&mut frame, "确认保存本集 Caption");
        wait_receipt(&mut frame);
        let after = reopen(&first_target);
        assert_eq!(after.mode, Mode::Inherit);
        assert_eq!(
            after.effective_text.as_deref(),
            Some("An original English sentence.")
        );
        press(&mut frame, "本集独立文字");
        focus(&mut frame, "输入本集独立文本，例如中文说明");
        frame(vec![egui::Event::Paste("不保存的草稿".into())]);
        press(&mut frame, "返回训练集");
        press(&mut frame, "放弃草稿，返回训练集");
        let canceled = reopen(&first_target);
        assert_eq!(canceled.revision, after.revision);
        assert_eq!(canceled.text_revision, after.text_revision);
        assert_eq!(canceled.mode, Mode::Inherit);
        assert_eq!(db.list_annotation_details().unwrap()[&media.id], ocr);
        assert_eq!(
            serde_json::to_value(db.list_artifacts().unwrap()).unwrap(),
            legacy
        );
        assert_eq!(
            std::fs::read(media.path.with_extension("txt")).unwrap(),
            sidecar
        );
        assert_eq!(std::fs::read(&media.path).unwrap(), original);
    }

    #[test]
    fn local_member_caption_conflicts_on_agent_global_revision_and_preserves_two_sets() {
        let f = Fixture::new().unwrap();
        let mut db = SqliteCatalog::connect_existing_metadata(&f.scope.catalog, false).unwrap();
        let id = f.ids[0];
        let first = add_set(&mut db, &f.scope, "角色集", id);
        let second = add_set(&mut db, &f.scope, "画师集", id);
        let make = |dataset| Target {
            scope: f.scope.clone(),
            identity: CatalogObserver::file_identity(&f.scope.catalog).unwrap(),
            dataset,
            media: id,
        };
        let a = make(first);
        let b = make(second);
        let initial_a = a.read().unwrap();
        let initial_b = b.read().unwrap();
        let draft = |text: &str| Draft {
            mode: Mode::Custom,
            text: text.into(),
        };
        a.write(
            initial_a.revision,
            initial_a.text_revision.clone(),
            draft("角色中文"),
        )
        .unwrap();
        b.write(
            initial_b.revision,
            initial_b.text_revision,
            draft("画师中文"),
        )
        .unwrap();
        assert!(a
            .write(
                initial_a.revision,
                initial_a.text_revision,
                draft("陈旧客户端")
            )
            .is_err());
        let fresh_a = a.read().unwrap();
        let fresh_b = b.read().unwrap();
        let current = db.media_by_id(id).unwrap().unwrap();
        db.write_ai_artifact(
            &current,
            "caption",
            "A newer English description.",
            "test agent",
        )
        .unwrap();
        assert!(a
            .write(
                fresh_a.revision,
                fresh_a.text_revision,
                draft("陈旧图片说明")
            )
            .is_err());
        assert!(b
            .write(
                fresh_b.revision,
                fresh_b.text_revision,
                draft("不能覆盖另一套")
            )
            .is_err());
        for (set, value) in [(a, "角色中文"), (b, "画师中文")] {
            let got = set.read().unwrap();
            assert!(got.source_changed);
            assert_eq!(got.effective_text.as_deref(), Some(value));
            assert_eq!(got.global.unwrap().content, "A newer English description.");
        }
    }
}
