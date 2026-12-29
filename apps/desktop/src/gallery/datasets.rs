//! Virtual training sets are references, never download collections or deletion marks.
mod caption;
#[cfg(any(debug_assertions, test))]
pub(crate) mod capture;
mod intake;
mod recipe;
#[cfg(test)]
mod tests;

use crate::{app::BdmApp, theme::*};
use bdm_infrastructure::{
    catalog::SqliteCatalog,
    datasets::{Command, Metadata},
};
use bdm_ports::IngestError;
use eframe::egui::{self, vec2, Sense};
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
};

#[derive(PartialEq, Clone)]
struct Scope {
    catalog: PathBuf,
    library: PathBuf,
}

#[derive(Deserialize)]
struct Summary {
    dataset_id: i64,
    metadata: Metadata,
    revision: i64,
    member_count: usize,
    cover_media_id: Option<i64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum View {
    List {
        datasets: Vec<Summary>,
        next_after_id: Option<i64>,
    },
    Detail {
        dataset: Summary,
        media_ids: Vec<usize>,
        next_after_media_id: Option<i64>,
    },
}

#[derive(Deserialize)]
struct Receipt {
    dataset_id: i64,
    revision: i64,
    changed_count: usize,
}

type Result<T> = std::result::Result<T, &'static str>;

const BUSY_NOTICE: &str =
    "图库或空间预留账本正被其他任务占用。请核对当前结果，稍后重新预检；不会自动重试。";

fn friendly(error: IngestError) -> &'static str {
    if matches!(error, IngestError::DatabaseBusy) {
        return BUSY_NOTICE;
    }
    if let IngestError::Feedback { code, .. } = error {
        return match code {
            "dataset_conflict" => "训练集已被修改。请刷新并重新核对，不会自动重试。",
            "dataset_not_found" => "训练集已被移除，请返回列表。",
            "dataset_text_in_use" => "成员有独立训练文本，未移出。请先核对并处理独立文本。",
            "dataset_name_taken" => "名称已使用，请换一个名称。",
            "media_unavailable" => "图片缺失、不在当前图库或待删除。整批未加入。",
            "dataset_schema_mismatch" => "训练集结构不兼容，已停止操作。",
            "invalid_arguments" => "请检查名称和选图范围。",
            _ => "操作未确认，请刷新核对。",
        };
    }
    "无法访问训练集，请检查图库、磁盘空间和写入权限后刷新。"
}

fn detail(id: i64, revision: Option<i64>, after: i64) -> Command {
    Command::Get {
        dataset_id: id,
        expected_revision: revision,
        after_media_id: after,
    }
}
fn first() -> Command {
    Command::List { after_id: 0 }
}

struct Loaded {
    // After a successful commit a failed refresh must not be reported as a failed write.
    notice: Option<String>,
    view: Result<View>,
}

impl Scope {
    fn request(&self, command: Command) -> Result<Loaded> {
        let mut db = SqliteCatalog::connect_existing(&self.catalog, command.read_only())
            .map_err(|_| "无法打开当前图库。请重新打开数据库后再试。")?;
        let mut read = |cmd| {
            serde_json::from_value::<View>(db.dataset(&self.library, cmd).map_err(friendly)?)
                .map_err(|_| "训练集响应不兼容，未更新视图。")
        };
        if command.read_only() {
            return Ok(Loaded {
                notice: None,
                view: read(command),
            });
        }
        let verb = match &command {
            Command::Create { .. } => None,
            Command::Members { remove, .. } if remove.is_empty() => Some("加入"),
            Command::Members { .. } => Some("移出"),
            _ => return Err("此操作不在训练集面板授权范围内。"),
        };
        let result = db.dataset(&self.library, command).map_err(friendly)?;
        let receipt: Receipt =
            serde_json::from_value(result).map_err(|_| "操作已提交，回执无法读取。请刷新核对。")?;
        let notice = Some(match verb {
            None => format!("已创建训练集 #{}，尚未添加图片。", receipt.dataset_id),
            Some(op) => format!(
                "#{} 实际{} {} 张，原图不变。",
                receipt.dataset_id, op, receipt.changed_count
            ),
        });
        let view = db
            .dataset(
                &self.library,
                detail(receipt.dataset_id, Some(receipt.revision), 0),
            )
            .map_err(friendly)
            .and_then(|v| serde_json::from_value(v).map_err(|_| "回读失败，请刷新核对。"));
        Ok(Loaded { notice, view })
    }
}

struct Review {
    adding: bool,
    ids: BTreeSet<usize>,
}

pub(crate) struct Panel {
    scope: Scope,
    recipe: recipe::Editor,
    intake: Option<intake::Editor>,
    caption: Option<caption::Editor>,
    identity: Option<caption::Identity>,
    name: String,
    view: Option<View>,
    busy: Option<Receiver<Result<Loaded>>>,
    notice: Option<String>,
    error: Option<&'static str>,
    // A separate selection prevents removals from entering the physical deletion toolbar.
    marked: BTreeSet<usize>,
    review: Option<Review>,
}

impl Panel {
    fn new(scope: Scope) -> Self {
        let identity = bdm_infrastructure::agent::CatalogObserver::file_identity(&scope.catalog);
        Self {
            scope,
            caption: None,
            identity,
            recipe: recipe::Editor::default(),
            intake: None,
            name: String::new(),
            view: None,
            busy: None,
            notice: None,
            error: None,
            marked: BTreeSet::new(),
            review: None,
        }
    }
    fn start(&mut self, ctx: &egui::Context, cmd: Command) {
        if self.busy.is_some() {
            return;
        }
        let scope = self.scope.clone();
        let repaint = ctx.clone();
        let (tx, rx) = mpsc::channel();
        self.notice = None;
        self.error = None;
        self.review = None;
        if std::thread::Builder::new()
            .name("dataset-panel".into())
            .spawn(move || {
                let _ = tx.send(scope.request(cmd));
                repaint.request_repaint();
            })
            .is_ok()
        {
            self.busy = Some(rx);
            ctx.request_repaint();
        } else {
            self.error = Some("无法启动任务，未执行操作。");
        }
    }
    fn poll(&mut self) {
        let Some(rx) = &self.busy else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("任务中断，结果未知。请先刷新核对。"),
        };
        self.busy = None;
        match result.and_then(|r| {
            self.notice = r.notice;
            r.view
        }) {
            Ok(view) => {
                if matches!(view, View::Detail { .. }) {
                    self.name.clear();
                }
                self.view = Some(view);
                self.marked.clear();
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn show(&mut self, app: &mut BdmApp, ui: &mut egui::Ui) {
        if let Some(editor) = &mut self.caption {
            if editor.show(ui) {
                let dataset = editor.dataset_id();
                self.caption = None;
                self.start(ui.ctx(), detail(dataset, None, 0));
            }
            return;
        }
        if let Some(editor) = &mut self.intake {
            if editor.show(app, &self.scope, ui) {
                let id = editor.dataset_id();
                self.intake = None;
                self.start(ui.ctx(), detail(id, None, 0));
            }
            return;
        }
        if self.recipe.open {
            self.recipe.show(app, &self.scope, ui);
            return;
        }
        self.poll();
        if self.busy.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("正在处理训练集…");
            });
            return;
        }
        if let Some(message) = &self.notice {
            ui.colored_label(ACCENT, message);
        }
        if let Some(message) = self.error {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(DANGER, message);
                if ui.button("刷新列表").clicked() {
                    self.start(ui.ctx(), first());
                }
            });
            return;
        }
        let mut action = None;
        match &self.view {
            None => {
                action = Some(first());
            }
            Some(View::List {
                datasets,
                next_after_id,
            }) => {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.name)
                            .desired_width(180.)
                            .hint_text("训练集名称"),
                    );
                    let name = self.name.trim();
                    if ui
                        .add_enabled(
                            !name.is_empty() && name.len() <= 256,
                            egui::Button::new("新建空集"),
                        )
                        .clicked()
                    {
                        action = Some(Command::Create {
                            metadata: Metadata {
                                name: name.into(),
                                description: String::new(),
                                trigger_word: String::new(),
                            },
                        });
                    }
                    if name.len() > 256 {
                        ui.colored_label(DANGER, "名称最多 256 字节");
                    }
                    if ui.button("刷新首页").clicked() {
                        action = Some(first());
                    }
                    if let Some(cursor) = next_after_id {
                        if ui.button("下一页").clicked() {
                            action = Some(Command::List { after_id: *cursor });
                        }
                    }
                });
                if datasets.is_empty() {
                    ui.colored_label(
                        MUTED,
                        "本页没有训练集。新建后可从图库选图加入，不复制原图。",
                    );
                }
                egui::ScrollArea::vertical()
                    .id_salt("dataset-list")
                    .max_height(128.)
                    .show(ui, |ui| {
                        for item in datasets {
                            let label = format!(
                                "#{} · {} 张   {}",
                                item.dataset_id, item.member_count, item.metadata.name
                            );
                            if ui
                                .add(egui::Button::new(label).truncate().frame(false))
                                .on_hover_text(&item.metadata.name)
                                .clicked()
                            {
                                action = Some(detail(item.dataset_id, None, 0));
                            }
                        }
                    });
            }
            Some(View::Detail {
                dataset,
                media_ids,
                next_after_media_id,
            }) => {
                let id = dataset.dataset_id;
                let rev = dataset.revision;
                ui.horizontal_wrapped(|ui| {
                    if ui.button("全部训练集").clicked() {
                        action = Some(first());
                    }
                    ui.strong(format!("#{id} · {} 张 · v{rev}", dataset.member_count));
                    if dataset.member_count > 0
                        && self.review.is_none()
                        && ui
                            .button("整集本地分桶")
                            .on_hover_text("核对整集而非当前页；确认前不创建任务")
                            .clicked()
                    {
                        app.open_dataset_bucket_handoff(ui.ctx(), id, rev);
                    }

                    if ui
                        .button("本地导入")
                        .on_hover_text("预检图像，可选同名 TXT；确认后保留源文件")
                        .clicked()
                    {
                        self.intake = Some(intake::Editor::new(id, rev, &self.scope.catalog));
                    }
                    if ui.button("刷新成员").clicked() {
                        action = Some(detail(id, None, 0));
                    }
                    if let Some(cursor) = next_after_media_id {
                        if ui.button("下一页").clicked() {
                            action = Some(detail(id, Some(rev), *cursor));
                        }
                    }
                    ui.add(egui::Label::new(&dataset.metadata.name).truncate())
                        .on_hover_text(&dataset.metadata.name);
                });
                if media_ids.is_empty() {
                    ui.colored_label(MUTED, "暂无成员。进入图库勾选图片后加入。");
                } else {
                    if let Some(pages) = &app.ingest.pages {
                        let active: Vec<_> = media_ids
                            .iter()
                            .copied()
                            .filter(|id| pages.has(*id))
                            .collect();
                        if let Err(error) = app.cache_rows(&active) {
                            ui.colored_label(DANGER, error);
                        }
                    }
                    egui::ScrollArea::horizontal()
                        .id_salt(("members", id, media_ids[0]))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                for &m in media_ids {
                                    let (rect, response) =
                                        ui.allocate_exact_size(vec2(66., 66.), Sense::click());
                                    app.paint_media(ui, rect.shrink(2.), m);
                                    if self.marked.contains(&m)
                                        || response.has_focus()
                                        || response.hovered()
                                    {
                                        ui.painter().rect_stroke(
                                            rect,
                                            6.,
                                            if self.marked.contains(&m) {
                                                (2., ACCENT)
                                            } else {
                                                (1., HOVER_LINE)
                                            },
                                        );
                                    }
                                    let label = if app.ingest.stored.contains_key(&m) {
                                        app.media_name(m)
                                    } else {
                                        "当前视图缺少缩略图".into()
                                    };
                                    if response
                                        .on_hover_text(format!("#{m} · {label} · 选择成员"))
                                        .clicked()
                                        && !self.marked.remove(&m)
                                    {
                                        self.marked.insert(m);
                                    }
                                }
                            });
                        });
                }
                if self.review.is_none() && !media_ids.is_empty() {
                    let target = self
                        .marked
                        .iter()
                        .next()
                        .copied()
                        .filter(|m| self.marked.len() == 1 && media_ids.contains(m))
                        .zip(self.identity);
                    if let Some((media, identity)) = target {
                        if ui.button("编辑本集成员 Caption").clicked() {
                            self.caption = Some(caption::Editor::open(
                                &self.scope,
                                identity,
                                dataset,
                                media,
                                ui.ctx(),
                            ));
                        }
                    } else {
                        ui.colored_label(MUTED, "选中一张本页成员后，可编辑该图的本集 Caption。");
                    }
                }
                let selected = &app.selected_media;
                if let Some(review) = &self.review {
                    let changed = if review.adding {
                        selected != &review.ids
                    } else {
                        self.marked != review.ids
                    };
                    if changed {
                        self.review = None;
                        ui.colored_label(DANGER, "选择已变化，已取消确认。");
                    } else {
                        let adding = review.adding;
                        let op = if adding { "加入" } else { "移出" };
                        ui.label(format!(
                            "训练集 #{id}：{op} {} 张，仅修改引用，原图不变。",
                            review.ids.len()
                        ));
                        if !adding
                            && dataset
                                .cover_media_id
                                .is_some_and(|c| review.ids.contains(&(c as usize)))
                        {
                            ui.colored_label(DANGER, "本次移出含封面，训练集封面会被清空。");
                        }
                        let ids: Vec<i64> = review.ids.iter().map(|&x| x as i64).collect();
                        egui::ScrollArea::vertical()
                            .id_salt("review-ids")
                            .max_height(52.)
                            .show(ui, |ui| {
                                ui.label(format!("全部选中 ID（含跨页选择）：{ids:?}"));
                            });
                        ui.horizontal(|ui| {
                            if ui.button(format!("确认{op}")).clicked() {
                                let (add, remove) =
                                    if adding { (ids, vec![]) } else { (vec![], ids) };
                                action = Some(Command::Members {
                                    dataset_id: id,
                                    expected_revision: rev,
                                    add,
                                    remove,
                                });
                            }
                            if ui.button("取消").clicked() {
                                self.review = None;
                            }
                        });
                    }
                } else {
                    ui.horizontal_wrapped(|ui| {
                        let can_add = app.gallery
                            && (1..=256).contains(&selected.len())
                            && selected.iter().all(|id| {
                                app.ingest.pages.as_ref().map_or_else(
                                    || app.ingest.stored.contains_key(id),
                                    |p| p.has(*id),
                                )
                            });
                        if ui
                            .add_enabled(
                                can_add,
                                egui::Button::new(format!("加入图库所选 ({})", selected.len())),
                            )
                            .on_disabled_hover_text("在图库勾选 1–256 张本地图片，含跨页选择")
                            .clicked()
                        {
                            self.review = Some(Review {
                                adding: true,
                                ids: selected.iter().copied().collect(),
                            });
                        }
                        if ui
                            .add_enabled(
                                !self.marked.is_empty(),
                                egui::Button::new(format!("移出成员 ({})", self.marked.len())),
                            )
                            .on_disabled_hover_text("先点击上方成员缩略图，只移出引用，不删原图")
                            .clicked()
                        {
                            self.review = Some(Review {
                                adding: false,
                                ids: self.marked.clone(),
                            });
                        }
                        if selected.len() > 256 {
                            ui.colored_label(DANGER, "每次最多加入 256 张，请减少选择。");
                        } else if !media_ids.is_empty() {
                            ui.colored_label(
                                MUTED,
                                "点击缩略图选择成员，可编辑本集文字或移出。移出不删原图。",
                            );
                        }
                    });
                }
            }
        }
        if let Some(command) = action {
            self.start(ui.ctx(), command);
        }
    }
}

impl BdmApp {
    pub(crate) fn visible_dataset_bucket_target(&self) -> Option<(i64, i64)> {
        let panel = self.dataset_panel.as_ref()?;
        if panel.busy.is_some()
            || panel.review.is_some()
            || panel.caption.is_some()
            || panel.intake.is_some()
            || panel.recipe.open
        {
            return None;
        }
        match panel.view.as_ref()? {
            View::Detail { dataset, .. } => Some((dataset.dataset_id, dataset.revision)),
            _ => None,
        }
    }

    // Keep unrelated navigation unchanged. Only the present caption editor
    // can veto an action that would dispose of or hide it.
    pub(crate) fn can_leave_member_caption(&mut self) -> bool {
        self.dataset_panel
            .as_mut()
            .and_then(|panel| panel.caption.as_mut())
            .is_none_or(caption::Editor::can_leave)
    }

    pub(super) fn open_training_panel(&mut self) {
        if self.demo
            || self.is_capture()
            || self.catalog.error.is_some()
            || crate::paths::viewing_received_catalog()
            || !self.can_leave_member_caption()
        {
            return;
        }
        if self.dataset_panel.is_none() {
            if let Some(path) = &self.catalog.path {
                self.dataset_panel = Some(Panel::new(Scope {
                    catalog: path.clone(),
                    library: self.prefs.root.clone().into(),
                }));
            }
        }
    }

    pub(super) fn training_panel(&mut self, ui: &mut egui::Ui) {
        if self.dataset_panel.is_some() {
            self.training_choices(ui, false);
        }
        if let Some(mut panel) = self.dataset_panel.take() {
            if self.catalog.path.as_ref() == Some(&panel.scope.catalog)
                && panel.scope.library == std::path::PathBuf::from(&self.prefs.root)
                && !self.demo
                && !self.is_capture()
            {
                ui.push_id("training-sets", |ui| panel.show(self, ui));
                self.dataset_panel = Some(panel);
                ui.add_space(6.);
            }
        }
    }

    pub(super) fn training_sets(&mut self, ui: &mut egui::Ui) {
        self.training_choices(ui, true);
    }

    fn training_choices(&mut self, ui: &mut egui::Ui, menu: bool) {
        let Some(path) = self.catalog.path.as_ref() else {
            self.dataset_panel = None;
            return;
        };
        if self.demo
            || self.is_capture()
            || self.catalog.error.is_some()
            || crate::paths::viewing_received_catalog()
        {
            self.dataset_panel = None;
            return;
        }
        let scope = Scope {
            catalog: path.clone(),
            library: self.prefs.root.clone().into(),
        };
        if self
            .dataset_panel
            .as_ref()
            .is_some_and(|p| p.scope != scope)
        {
            self.dataset_panel = None;
        }
        ui.push_id(("training-tabs", menu), |ui| {
            let exporting = self.dataset_panel.as_ref().is_some_and(|p| p.recipe.open);
            let busy = self.dataset_panel.as_ref().is_some_and(|p| {
                p.recipe.busy()
                    || p.busy.is_some()
                    || p.intake.as_ref().is_some_and(intake::Editor::busy)
            });
            ui.add_enabled_ui(!busy, |ui| {
                let layout = if menu {
                    egui::Layout::top_down(egui::Align::Min)
                } else {
                    egui::Layout::left_to_right(egui::Align::Center)
                };
                ui.with_layout(layout, |ui| {
                    if !menu {
                        ui.set_max_height(34.);
                    }
                    if ui
                        .selectable_label(self.dataset_panel.is_some() && !exporting, "虚拟训练集")
                        .on_hover_text("管理图片引用，不复制原图")
                        .clicked()
                        && self.can_leave_member_caption()
                    {
                        if menu {
                            ui.close_menu()
                        }
                        if self.dataset_panel.is_some() && !exporting {
                            self.dataset_panel = None;
                        } else {
                            self.dataset_panel = Some(Panel::new(scope.clone()));
                        }
                    }
                    if (self.gallery || exporting)
                        && ui
                            .selectable_label(exporting, "配方导出")
                            .on_hover_text("按图库所选图片制作训练包和离线快照")
                            .clicked()
                        && self.can_leave_member_caption()
                    {
                        if menu {
                            ui.close_menu()
                        }
                        if exporting {
                            self.dataset_panel = None;
                        } else {
                            let mut panel = Panel::new(scope);
                            panel.recipe.open = true;
                            self.dataset_panel = Some(panel);
                        }
                    }
                });
            });
        });
        ui.add_space(6.);
    }
}
