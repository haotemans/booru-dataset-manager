use super::*;
use bdm_infrastructure::catalog::{
    projection::tag_counts::{Comparison, TagIndex},
    SqliteCatalog,
};
use std::sync::mpsc::{self, Receiver, TryRecvError};

mod table;
#[cfg(test)]
mod tests;

type Scope = Option<(Page, usize)>;

#[derive(Default)]
pub(super) struct State {
    scope: Scope,
    optimized: bool,
    search: [String; 3],
    index: Option<Arc<TagIndex>>,
    pending: Option<Pending>,
    error: Option<String>,
    detail: Option<Detail>,
}

struct Pending {
    _active: Arc<()>,
    result: Receiver<Result<TagIndex, String>>,
}

struct Detail {
    tag: String,
    partners: Vec<(String, usize)>,
    comparison: Comparison,
}

impl State {
    pub(super) fn invalidate(&mut self) {
        self.pending = None;
        self.index = None;
        self.error = None;
        self.detail = None;
    }
}

fn scope_ids(app: &BdmApp, scope: Scope) -> Option<BTreeSet<usize>> {
    scope.map(|(page, id)| app.library.gallery_scope(page, &BTreeSet::from([id])))
}

// Demo/capture libraries are entirely in memory. A real catalog always uses
// the read-only SQLite snapshot, even before the first gallery page loads.
pub(super) fn sample(app: &BdmApp, scope: Scope) -> TagIndex {
    let mut index = TagIndex::default();
    let media = if let (Some((page, _)), Some(ids)) = (scope, scope_ids(app, scope)) {
        app.library.associated(page, &ids)
    } else {
        app.library.media.iter().collect()
    };
    for m in media {
        if !m.keep || app.pending_deletion.contains(&m.id) {
            continue;
        }
        index.kept += 1;
        index.raw.add(m.id, m.tags.iter().map(String::as_str));
        if app
            .workflows
            .artifacts
            .get(&(m.id, "tags".into()))
            .is_some_and(|artifact| artifact.is_generated_output() && artifact.state == "complete")
        {
            index
                .optimized
                .add(m.id, app.review_text(m, 1).split([',', '\n']));
        }
    }
    index
}

impl BdmApp {
    pub(crate) fn show_query_statistics(&mut self, id: usize) {
        if self.library.is_query(id) && self.can_leave_member_caption() {
            self.open_tag_statistics();
            self.tag_tab = 0;
            self.select_tag_scope(Some((Page::Downloads, id)));
        }
    }

    fn select_tag_scope(&mut self, scope: Scope) {
        self.tags.stats.scope = scope;
        self.tags.stats.search = Default::default();
        self.tags.stats.optimized = matches!(scope, Some((Page::Artist | Page::Character, _)));
        self.tags.page = 0;
        self.tags.invalidate();
    }

    fn tag_scope_picker(&mut self, ui: &mut egui::Ui) {
        let current = self.tags.stats.scope;
        let mut next = current;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut next, None, "全库");
            for (slot, page, title) in [
                (0, Page::Artist, "画师"),
                (1, Page::Character, "角色"),
                (2, Page::Downloads, "合集"),
            ] {
                let selected = current
                    .filter(|(p, _)| *p == page)
                    .and_then(|(_, id)| self.library.collection(page, id));
                let label = selected.map_or_else(
                    || RichText::new(format!("{title} ▼")),
                    |c| {
                        let mut name: String = c.tag.chars().take(22).collect();
                        if name.len() < c.tag.len() {
                            name.push('…');
                        }
                        RichText::new(format!("{title} · {name} ▼"))
                            .color(ACCENT)
                            .strong()
                    },
                );
                ui.menu_button(label, |ui| {
                    ui.set_width(258.);
                    let text = &mut self.tags.stats.search[slot];
                    search(ui, text, &format!("搜索{title}"), 232.);
                    let query = text.trim().replace('_', " ").to_lowercase();
                    let mut cards = self.library.gallery_cards(page, &query);
                    if page == Page::Artist {
                        cards.retain(|c| !self.library.is_query(c.id));
                    }
                    if cards.is_empty() {
                        ui.weak(if query.is_empty() {
                            format!("暂无{title}")
                        } else {
                            format!("没有匹配的{title}")
                        });
                    }
                    egui::ScrollArea::vertical()
                        .id_salt(("tag-choices", page as u8, &query))
                        .max_height(258.)
                        .show_rows(ui, 26., cards.len(), |ui, rows| {
                            for c in &cards[rows] {
                                let value = Some((page, c.id));
                                if ui
                                    .add_sized(
                                        [250., 26.],
                                        egui::Button::new(&c.tag)
                                            .selected(current == value)
                                            .frame(false)
                                            .truncate(),
                                    )
                                    .on_hover_text(&c.tag)
                                    .clicked()
                                {
                                    next = value;
                                    ui.close_menu();
                                }
                            }
                        });
                });
            }
            ui.add_space(12.);
            ui.separator();
            ui.add_space(12.);
            let source = &mut self.tags.stats.optimized;
            let raw = ui.selectable_value(source, false, "原始 Tag").changed();
            let optimized = ui.selectable_value(source, true, "优化 Tag").changed();
            if raw || optimized {
                self.tags.page = 0;
                self.tags.stats.detail = None;
                self.tags.reset_rows();
            }
        });
        if next != current {
            self.select_tag_scope(next);
        }
    }

    fn load_tag_index(&mut self, ctx: &egui::Context) -> Option<Arc<TagIndex>> {
        let scope = if self.tags.rules_view {
            None
        } else {
            self.tags.stats.scope
        };
        if self.tags.stats.error.is_some() {
            return None;
        }
        if let Some(index) = &self.tags.stats.index {
            return Some(index.clone());
        }
        if let Some(pending) = &self.tags.stats.pending {
            let outcome = match pending.result.try_recv() {
                Ok(outcome) => outcome,
                Err(TryRecvError::Disconnected) => Err("统计任务已停止".into()),
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                    return None;
                }
            };
            self.tags.stats.pending = None;
            match outcome {
                Ok(index) => self.tags.stats.index = Some(Arc::new(index)),
                Err(error) => self.tags.stats.error = Some(error),
            }
            return self.tags.stats.index.clone();
        }
        let Some(path) = self
            .catalog
            .path
            .clone()
            .filter(|_| !self.demo && !self.is_capture())
        else {
            let index = Arc::new(sample(self, scope));
            self.tags.stats.index = Some(index.clone());
            return Some(index);
        };
        let scope = scope_ids(self, scope);
        let warnings = self.tags.rules_view;
        let (send, result) = mpsc::channel();
        let active = Arc::new(());
        let cancel = Arc::downgrade(&active);
        let repaint = ctx.clone();
        let thread = std::thread::Builder::new()
            .name("tag-statistics".into())
            .spawn(move || {
                let data = SqliteCatalog::connect_existing(&path, true)
                    .map_err(|e| e.to_string())
                    .and_then(|repo| {
                        repo.tag_index(scope.as_ref(), warnings, || cancel.strong_count() == 0)
                            .map_err(|e| e.to_string())
                    });
                if send.send(data).is_ok() {
                    repaint.request_repaint();
                }
            });
        match thread {
            Ok(_) => {
                self.tags.stats.pending = Some(Pending {
                    _active: active,
                    result,
                })
            }
            Err(error) => self.tags.stats.error = Some(error.to_string()),
        }
        None
    }

    pub(super) fn tag_statistics(&mut self, ui: &mut egui::Ui) {
        let dictionary = self.tags.rules_view;
        if !dictionary {
            if self
                .tags
                .stats
                .scope
                .is_some_and(|(page, id)| self.library.collection(page, id).is_none())
            {
                self.select_tag_scope(None);
            }
            self.tag_scope_picker(ui);
            ui.add_space(10.);
        }
        let Some(index) = self.load_tag_index(ui.ctx()) else {
            ui.horizontal(|ui| {
                if let Some(error) = &self.tags.stats.error {
                    ui.colored_label(DANGER, format!("无法读取标签统计 · {error}"));
                    if ui.button("重试").clicked() {
                        self.tags.invalidate();
                    }
                } else {
                    ui.spinner();
                    ui.weak("正在统计已保留图片…");
                }
            });
            return;
        };
        let samples = index.samples(!dictionary && self.tags.stats.optimized);
        if dictionary {
            self.tag_warnings(ui, &index);
        }
        if self.tags.summary.is_none() {
            self.tags.summary = Some(Arc::new(TagSummary::from_samples(
                self, samples, dictionary,
            )));
        }
        let summary = self.tags.summary.as_ref().unwrap().clone();
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                search(ui, &mut self.query, "搜索标签", 200.);
                for (i, label) in ["全部", "通用", "名称", "未解析"].into_iter().enumerate()
                {
                    ui.selectable_value(&mut self.tag_tab, i, label);
                }
                if !dictionary {
                    ui.add_space(10.);
                    ui.colored_label(
                        MUTED,
                        format!("有效 {} 张  /  已保留 {} 张", samples.ids.len(), index.kept),
                    )
                    .on_hover_text("占比只按当前来源有有效标签的图片计算，每张图同一个词只计一次");
                }
                if icon_button(ui, "reset", "刷新统计", false).clicked() {
                    self.tags.invalidate();
                    ui.ctx().request_repaint();
                }
            });
            if self.tags.summary.is_none() {
                return;
            }
            let changed = self.tags.filter(&summary, &self.query, self.tag_tab);
            if changed {
                self.tags.stats.detail = None;
            }
            ui.add_space(10.);
            self.tag_table(ui, &index, samples, &summary);
        });
    }
}
