//! App-owned, cross-gallery public dictionary. User lookup is always offline.
mod auto_sync;
use bdm_infrastructure::danbooru::standard::{
    Dictionary, Error, PrefixSuggestions, Progress, Suggestion, FILE,
};
use bdm_infrastructure::{agent::CatalogObserver, catalog::SqliteCatalog};
use eframe::egui;
use std::{
    path::PathBuf,
    time::{Duration, Instant, SystemTime},
};
type Identity = (u64, u64, SystemTime);
struct LocalEdit {
    path: PathBuf,
    identity: Identity,
    tag: i64,
    expected: Option<String>,
    input: String,
}
impl LocalEdit {
    fn start(path: &Path, tag: i64) -> Result<Self, String> {
        let identity = CatalogObserver::file_identity(path).ok_or("无法确认图库身份。")?;
        let repo =
            SqliteCatalog::connect_existing_metadata(path, true).map_err(|e| e.to_string())?;
        let expected = repo
            .local_tag_display_name(tag)
            .map_err(|e| e.to_string())?;
        if CatalogObserver::file_identity(path) != Some(identity) {
            return Err("图库已替换。".into());
        }
        Ok(Self {
            path: path.to_owned(),
            identity,
            tag,
            input: expected.clone().unwrap_or_default(),
            expected,
        })
    }
    fn save(&mut self, path: Option<&Path>) -> Result<(), String> {
        if path != Some(self.path.as_path())
            || CatalogObserver::file_identity(&self.path) != Some(self.identity)
        {
            return Err("图库已切换，请重新查词。".into());
        }
        let mut repo = SqliteCatalog::connect_existing_metadata(&self.path, false)
            .map_err(|e| e.to_string())?;
        if CatalogObserver::file_identity(&self.path) != Some(self.identity) {
            return Err("图库已替换。".into());
        }
        repo.set_local_tag_display_name(self.tag, self.expected.as_deref(), &self.input)
            .map_err(|e| e.to_string())?;
        self.expected = Some(self.input.trim().to_owned()).filter(|s| !s.is_empty());
        Ok(())
    }
}
use std::{path::Path, sync::mpsc};
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Availability {
    #[default]
    Unknown,
    Missing,
    Unpublished,
    Published,
    Unavailable,
}

impl Availability {
    fn after_read_error(root: &Path) -> Self {
        match std::fs::symlink_metadata(root.join(FILE)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::Missing,
            _ => Self::Unavailable,
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    shown_gallery: Option<(PathBuf, Identity)>,
    local: Option<LocalEdit>,
    query: String,
    message: String,
    suggestions: Vec<Suggestion>,
    prefix_missed: bool,
    dictionary_root: Option<PathBuf>,
    availability: Availability,
    suggest_after: Option<Instant>,
    worker: Option<mpsc::Receiver<(bool, String)>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    extended: bool,
    auto_sync: auto_sync::AutoSync,
}
fn status(p: Progress) -> String {
    let published = if p.published_since_utc == 0 {
        "尚无已发布词库".to_owned()
    } else {
        format!("已发布 · 来源 UTC 水位 {}", p.published_since_utc)
    };
    if p.stream == 3 {
        published
    } else if p.stream == 4 {
        format!("{published}；正在分批回收旧版空间")
    } else {
        format!(
            "{published}；{}同步中 · {} 已暂存 · 下页 ID < {}",
            ["标签", "别名", "推导关系"]
                .get(p.stream)
                .unwrap_or(&"未知数据流"),
            p.staged_rows,
            p.before_id
        )
    }
}
impl State {
    pub(super) fn poll_auto_sync(&mut self, root: &Path, ctx: &egui::Context) {
        if self.auto_sync.poll(root, ctx, self.worker.is_some()) {
            self.dictionary_root = None; // Refresh read-only hints when the panel next renders.
        }
    }

    fn read_dictionary_status(&mut self, root: &Path) -> Result<Progress, Error> {
        let result = Dictionary::open(root, false).and_then(|d| d.progress());
        self.availability = match &result {
            Ok(p) if p.published_since_utc == 0 => Availability::Unpublished,
            Ok(_) => Availability::Published,
            Err(_) => Availability::after_read_error(root),
        };
        if self.availability != Availability::Published {
            self.prefix_missed = false;
            self.suggestions.clear();
        }
        result
    }

    fn empty_hint(&self) -> Option<&'static str> {
        match self.availability {
            Availability::Missing => Some("标准词库尚未建立。完成首次同步后可离线查词。"),
            Availability::Unpublished => Some("首次同步尚未发布。继续同步，发布后可离线查词。"),
            Availability::Unavailable => Some("无法读取标准词库，请检查词库状态。"),
            Availability::Published if self.prefix_missed => {
                Some("已发布词库中没有该前缀的官方标签。")
            }
            Availability::Unknown | Availability::Published => None,
        }
    }

    fn schedule_suggestions(&mut self, ctx: &egui::Context) {
        self.prefix_missed = false;
        self.suggestions.clear();
        self.suggest_after = None;
        if self.query.trim().chars().nth(1).is_some() {
            let delay = Duration::from_millis(150);
            self.suggest_after = Some(Instant::now() + delay);
            ctx.request_repaint_after(delay);
        }
    }

    fn refresh_suggestions(&mut self, root: &Path, now: Instant, ctx: &egui::Context) {
        let Some(when) = self.suggest_after else {
            return;
        };
        if now < when {
            ctx.request_repaint_after(when - now);
            return;
        }
        self.suggest_after = None;
        match Dictionary::open(root, false).and_then(|d| d.suggestions(&self.query)) {
            Ok(PrefixSuggestions::InvalidInput) => {}
            Ok(PrefixSuggestions::Unpublished) => self.availability = Availability::Unpublished,
            Ok(PrefixSuggestions::Published(matches)) => {
                self.availability = Availability::Published;
                self.prefix_missed = matches.is_empty();
                self.suggestions = matches;
            }
            Err(_) => self.availability = Availability::after_read_error(root),
        }
    }

    fn select_suggestion(&mut self, index: usize, root: &Path, gallery: Option<&Path>) {
        if let Some(choice) = self.suggestions.get(index) {
            self.query.clone_from(&choice.spelling);
            self.lookup(root, gallery);
        }
    }

    fn lookup(&mut self, root: &Path, gallery: Option<&Path>) {
        self.prefix_missed = false;
        self.suggestions.clear();
        self.suggest_after = None;
        self.local = None;
        if matches!(std::fs::symlink_metadata(root.join(FILE)), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            self.availability = Availability::Missing;
            self.message.clear();
            return;
        }
        self.message = match Dictionary::open(root, false).and_then(|d| d.lookup(&self.query)) {
            Ok(r) => {
                // Exact lookup may beat debounce after an external publication.
                self.availability = Availability::Published;
                if let Some(tag) = r.record {
                    let category = match tag.category {
                        1 => "画师",
                        4 => "角色",
                        3 => "作品",
                        5 => "元数据",
                        _ => "通用",
                    };
                    let mut s = format!(
                        "{} · {} · tag ID {} · {} 帖",
                        tag.canonical_name, category, tag.tag_id, tag.post_count
                    );
                    if let Some(path) = gallery {
                        match LocalEdit::start(path, tag.tag_id) {
                            Ok(edit) => self.local = Some(edit),
                            Err(e) => s.push_str(&format!("；人工译名不可编辑：{e}")),
                        }
                    }
                    if tag.deprecated {
                        s.push_str(" · 已弃用");
                    }
                    if !r.aliases.is_empty() {
                        s.push_str(&format!("\n来源别名：{}", r.aliases.join(" → ")));
                    }
                    if !r.implies.is_empty() {
                        s.push_str(&format!(
                            "\n官方标签蕴含（不自动认定同一角色、角色变体或画师身份）：{}",
                            r.implies.join("、")
                        ));
                    }
                    s
                } else {
                    let local = gallery
                        .and_then(|path| SqliteCatalog::connect_existing_metadata(path, true).ok())
                        .map(|db| db.local_display_tag_ids(self.query.trim()));
                    match local {
                        Some(Ok(ids)) if !ids.is_empty() => match Dictionary::open(root, false)
                            .and_then(|d| {
                                ids.into_iter()
                                    .map(|id| {
                                        Ok(format!(
                                            "{} (tag ID {id})",
                                            d.current_name(id)?
                                                .unwrap_or_else(|| "已不在标准词库中".to_owned())
                                        ))
                                    })
                                    .collect::<Result<Vec<_>, _>>()
                            }) {
                            Ok(names) => {
                                format!("当前图库人工译名（非官方）：{}", names.join("、"))
                            }
                            Err(e) => e.to_string(),
                        },
                        Some(Err(e)) => e.to_string(),
                        _ => "已发布词库中未找到；不会改写输入。".into(),
                    }
                }
            }
            Err(e) => e.to_string(),
        };
    }
    fn start(&mut self, root: &Path, full: bool, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let path = root.to_owned();
        let ctx = ctx.clone();
        self.stop = std::sync::Arc::default();
        let stop = self.stop.clone();
        let steps = if self.extended { 1024 } else { 8 };
        self.worker = Some(rx);
        self.message = "正在获取公开元数据…".into();
        std::thread::spawn(move || {
            let result = Dictionary::open(&path, true).and_then(|mut d| {
                d.sync_session(steps, full, &stop, |p| {
                    let _ = tx.send((false, status(p)));
                    ctx.request_repaint();
                })
            });
            let _ = tx.send((
                true,
                result
                    .map(status)
                    .unwrap_or_else(|e| format!("{e} 未发布本批；已发布词库不受影响。")),
            ));
            ctx.request_repaint();
        });
    }
    pub(super) fn show(&mut self, ui: &mut egui::Ui, root: &Path, gallery: Option<&Path>) {
        if self.dictionary_root.as_deref() != Some(root) {
            self.dictionary_root = Some(root.to_owned());
            self.prefix_missed = false;
            self.suggestions.clear();
            let _ = self.read_dictionary_status(root);
        }
        if self.local.as_ref().is_some_and(|e| {
            Some(e.path.as_path()) != gallery
                || CatalogObserver::file_identity(&e.path) != Some(e.identity)
        }) {
            self.local = None;
            self.message.clear();
        }
        let identity =
            gallery.and_then(|p| CatalogObserver::file_identity(p).map(|id| (p.to_owned(), id)));
        if self.shown_gallery != identity {
            self.query.clear();
            self.message.clear();
            self.prefix_missed = false;
            self.suggestions.clear();
            self.suggest_after = None;
            self.local = None;
            self.shown_gallery = identity;
        }
        if let Some(rx) = &self.worker {
            let mut finished = false;
            loop {
                match rx.try_recv() {
                    Ok((done, s)) => {
                        self.message = s;
                        if done {
                            finished = true;
                            break;
                        }
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        finished = true;
                        self.message = "同步已停止，可从检查点继续。".into();
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            if finished {
                self.worker = None;
                let _ = self.read_dictionary_status(root);
            } else {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(200));
            }
        }
        ui.label("全图库共享官方元数据；搜索仅在本机进行，不会发送输入的词。");
        ui.horizontal_wrapped(|ui| {
            let input = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("规范名或别名，至少两字建议")
                    .char_limit(256),
            );
            if input.changed() {
                self.local = None;
                self.message.clear();
                self.schedule_suggestions(ui.ctx());
            }
            if ui.button("离线查词").clicked() {
                self.lookup(root, gallery);
            }
            if ui.button("词库状态").clicked() {
                let result = self.read_dictionary_status(root);
                self.message = if self.availability == Availability::Missing {
                    String::new() // Already explained inline.
                } else {
                    result.map(status).unwrap_or_else(|e| e.to_string())
                };
            }
        });
        self.refresh_suggestions(root, Instant::now(), ui.ctx());
        if let Some(hint) = self.empty_hint() {
            ui.colored_label(crate::theme::MUTED, hint);
        }
        let mut chosen = None;
        if !self.suggestions.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label("官方建议");
                for (index, term) in self.suggestions.iter().enumerate() {
                    let mut label = term.spelling.clone();
                    if term.spelling != term.canonical_name {
                        label.push_str(" → ");
                        label.push_str(&term.canonical_name);
                    }
                    if term.deprecated {
                        label.push_str(" · 已弃用");
                    }
                    if ui
                        .add(egui::Button::new(label.as_str()).truncate())
                        .on_hover_text(label)
                        .clicked()
                    {
                        chosen = Some(index);
                    }
                }
            });
        }
        if let Some(index) = chosen {
            self.select_suggestion(index, root, gallery);
        }
        self.auto_sync.show(ui, root, self.worker.is_some());
        let can_start = self.worker.is_none() && !self.auto_sync.blocks_manual();
        ui.add_enabled_ui(can_start, |ui| {
            ui.checkbox(&mut self.extended, "连续分段同步（最多 1024 页 / 256 MiB）")
        });
        if self.worker.is_some() && ui.button("本页后暂停").clicked() {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(can_start, egui::Button::new("从 Danbooru 同步"))
                .clicked()
            {
                self.start(root, false, ui.ctx());
            }
            if ui
                .add_enabled(can_start, egui::Button::new("全量重校"))
                .clicked()
            {
                self.start(root, true, ui.ctx());
            }
        });
        ui.label(
            "默认最多 8 页（2 MiB）。首次分段建立词库；三类均完成才发布。以后按更新时间同步，硬删除和热度变化需全量重校。",
        );
        if let Some(edit) = &mut self.local {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("本图库译名 · ID {}", edit.tag));
                ui.add(
                    egui::TextEdit::singleline(&mut edit.input)
                        .hint_text("人工译名（非官方）")
                        .char_limit(256),
                );
                if ui.button("保存人工译名").clicked() {
                    self.message = edit
                        .save(gallery)
                        .map(|_| "已保存，仅影响当前图库。".into())
                        .unwrap_or_else(|e| e);
                }
            });
        }
        if !self.message.is_empty() {
            ui.label(&self.message);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use bdm_infrastructure::danbooru::standard::FILE;

    #[test]
    fn desktop_first_run_staging_and_published_prefix_miss_have_distinct_rendered_hints() {
        fn labels(shape: &egui::Shape, texts: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => texts.push(text.galley.text().to_owned()),
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        labels(shape, texts);
                    }
                }
                _ => {}
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dict = root.join(FILE);
        let ctx = egui::Context::default();
        let mut state = State::default();
        let frame = |state: &mut State, root: &Path| {
            let out = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| state.show(ui, root, None));
            });
            let mut texts = Vec::new();
            for clipped in out.shapes {
                labels(&clipped.shape, &mut texts);
            }
            texts
        };
        let search = |state: &mut State, input: &str| {
            state.query = input.to_owned();
            state.schedule_suggestions(&ctx);
            state.suggest_after = Some(Instant::now());
            frame(state, root)
        };
        let missing = "标准词库尚未建立。完成首次同步后可离线查词。";
        let unpublished = "首次同步尚未发布。继续同步，发布后可离线查词。";
        let no_match = "已发布词库中没有该前缀的官方标签。";
        assert!(frame(&mut state, root).iter().any(|s| s == missing));
        assert!(search(&mut state, "known").iter().any(|s| s == missing));
        assert!(
            !dict.exists(),
            "opening the panel and typing cannot install a database"
        );

        drop(Dictionary::open(root, true).unwrap());
        let sql = rusqlite::Connection::open(&dict).unwrap();
        sql.execute_batch("
            INSERT INTO entries VALUES(1,0,13,'known_after_publish',NULL,0,4,NULL,0,'2023-01-01T00:00:00Z');
            UPDATE sync SET stream=0,staged=1,cutoff=1700000000,mode=1,before_id=13;
        ").unwrap();
        let staged = search(&mut state, "known");
        assert!(staged.iter().any(|s| s == unpublished));
        assert!(!staged.iter().any(|s| s == no_match));
        assert!(
            state.suggestions.is_empty(),
            "staged entries never appear in search"
        );
        sql.execute_batch("UPDATE sync SET active=1,watermark=1700000000,stream=3,staged=0,cutoff=0,mode=0,before_id=2147483648;").unwrap();
        drop(sql);
        let before = std::fs::read(&dict).unwrap();
        state.query = "known_after_publish".into();
        state.lookup(root, None); // Explicit lookup before debounce recognizes publication too.
        let exact = frame(&mut state, root);
        assert!(exact.iter().any(|s| s.contains("known_after_publish ·")));
        assert!(!exact.iter().any(|s| s == unpublished));
        let unmatched = search(&mut state, "unknown");
        assert!(unmatched.iter().any(|s| s == no_match));
        assert!(!unmatched.iter().any(|s| s == unpublished || s == missing));
        let matched = search(&mut state, "known");
        assert!(matched.iter().any(|s| s == "known_after_publish"));
        assert!(!matched.iter().any(|s| s == no_match));
        assert_eq!(std::fs::read(&dict).unwrap(), before);

        let broken = tempfile::tempdir().unwrap();
        let invalid = broken.path().join(FILE);
        std::fs::write(&invalid, b"unrelated file").unwrap();
        assert!(frame(&mut state, broken.path())
            .iter()
            .any(|s| s == "无法读取标准词库，请检查词库状态。"));
        assert_eq!(std::fs::read(invalid).unwrap(), b"unrelated file");
    }

    #[test]
    fn desktop_prefix_panel_reads_published_choices_and_click_keeps_gallery_translation_separate() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        drop(Dictionary::open(root, true).unwrap());
        let sql = rusqlite::Connection::open(root.join(FILE)).unwrap();
        sql.execute_batch("
            INSERT INTO entries VALUES(0,0,13,'rain_coat',NULL,0,4,NULL,0,'2023-01-01T00:00:00Z');
            INSERT INTO entries VALUES(0,0,15,'rain_old',NULL,0,4,NULL,1,'2023-01-01T00:00:00Z');
            INSERT INTO entries VALUES(0,1,19,'rain_jacket','rain_coat',NULL,NULL,'active',NULL,'2023-01-01T00:00:00Z');
            INSERT INTO entries VALUES(1,0,13,'rain_staged',NULL,0,4,NULL,0,'2023-01-01T00:00:00Z');
            UPDATE sync SET watermark=1700000000;
        ").unwrap();
        drop(sql);
        let a = root.join("gallery-a.sqlite");
        let b = root.join("gallery-b.sqlite");
        for (path, translation) in [(&a, "雨披甲"), (&b, "雨披乙")] {
            let mut db = SqliteCatalog::open(path).unwrap();
            db.set_local_tag_display_name(13, None, translation)
                .unwrap();
        }
        let watched = [root.join(FILE), a.clone(), b.clone()];
        let before = watched.each_ref().map(|path| std::fs::read(path).unwrap());
        let ctx = egui::Context::default();
        let mut state = State::default();
        let frame = |state: &mut State, gallery: &Path| {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| state.show(ui, root, Some(gallery)));
            });
        };
        frame(&mut state, &a); // Initialize the actual panel's gallery binding.
        state.query = "Rai".into();
        state.schedule_suggestions(&ctx);
        let when = state.suggest_after.unwrap();
        state.refresh_suggestions(root, when - Duration::from_millis(1), &ctx);
        assert!(state.suggestions.is_empty());
        assert_eq!(state.suggest_after, Some(when));
        state.suggest_after = Some(Instant::now());
        frame(&mut state, &a);
        assert_eq!(state.query, "Rai");
        assert!(state.local.is_none());
        let visible = state
            .suggestions
            .iter()
            .map(|s| (s.spelling.as_str(), s.canonical_name.as_str(), s.deprecated))
            .collect::<Vec<_>>();
        assert_eq!(
            visible,
            [
                ("rain_coat", "rain_coat", false),
                ("rain_jacket", "rain_coat", false),
                ("rain_old", "rain_old", true),
            ]
        );
        frame(&mut state, &a);
        assert!(
            state.suggest_after.is_none(),
            "idle frames do not reopen the dictionary"
        );
        state.select_suggestion(1, root, Some(&a));
        assert!(state.suggestions.is_empty());
        assert_eq!(state.query, "rain_jacket");
        assert!(state.message.contains("rain_coat"));
        assert!(state.message.contains("来源别名：rain_jacket"));
        assert_eq!(state.local.as_ref().unwrap().input, "雨披甲");
        frame(&mut state, &b);
        assert!(state.local.is_none());
        state.query = "雨披乙".into();
        state.schedule_suggestions(&ctx);
        state.suggest_after = Some(Instant::now());
        frame(&mut state, &b);
        assert!(
            state.suggestions.is_empty(),
            "private translations never appear in public suggestions"
        );
        state.lookup(root, Some(&b));
        assert!(state
            .message
            .contains("当前图库人工译名（非官方）：rain_coat (tag ID 13)"));
        assert_eq!(
            watched.each_ref().map(|path| std::fs::read(path).unwrap()),
            before
        );
    }

    #[test]
    fn desktop_offline_lookup_edits_just_one_gallery_and_rejects_replacement() {
        let tmp = tempfile::tempdir().unwrap();
        drop(Dictionary::open(tmp.path(), true).unwrap());
        let sql = rusqlite::Connection::open(tmp.path().join(FILE)).unwrap();
        sql.execute_batch("INSERT INTO entries VALUES(0,0,13,'example_artist',NULL,1,4,NULL,0,'2023-01-01T00:00:00Z');UPDATE sync SET watermark=1700000000;").unwrap();
        drop(sql);
        let a = tmp.path().join("a.db");
        let b = tmp.path().join("b.db");
        drop(SqliteCatalog::open(&a).unwrap());
        drop(SqliteCatalog::open(&b).unwrap());
        let mut state = State {
            query: "example_artist".into(),
            ..Default::default()
        };
        state.lookup(tmp.path(), Some(&a));
        assert!(state.message.contains("tag ID 13"));
        let mut edit = state.local.take().unwrap();
        edit.input = "本地试译".into();
        edit.save(Some(&a)).unwrap();
        assert!(edit.save(Some(&b)).is_err());
        assert_eq!(
            SqliteCatalog::connect_existing_metadata(&b, true)
                .unwrap()
                .local_tag_display_name(13)
                .unwrap(),
            None
        );
        state.query = "本地试译".into();
        state.lookup(tmp.path(), Some(&a));
        assert!(state.message.contains("example_artist (tag ID 13)"));
        std::fs::rename(&a, tmp.path().join("old.db")).unwrap();
        std::fs::rename(&b, &a).unwrap();
        edit.input = "不应写入".into();
        assert!(edit.save(Some(&a)).is_err());
        assert_eq!(
            SqliteCatalog::connect_existing_metadata(&a, true)
                .unwrap()
                .local_tag_display_name(13)
                .unwrap(),
            None
        );
    }
}
