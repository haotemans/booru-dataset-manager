mod private_import;
mod standard;
mod statistics;
use crate::{app::BdmApp, model::*, theme::*, widgets::*};
use bdm_infrastructure::catalog::projection::tag_counts::{key, Samples};
use eframe::egui::{self, vec2, RichText};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::Arc,
};

#[derive(Clone)]
struct TagRow {
    tag: String,
    count: usize,
    kind: &'static str,
    search: String,
}

#[derive(Default)]
struct TagSummary {
    rows: Vec<TagRow>,
}

impl TagSummary {
    #[cfg(test)]
    fn build(app: &BdmApp) -> Self {
        let index = statistics::sample(app, None);
        Self::from_samples(app, &index.raw, true)
    }

    fn from_samples(app: &BdmApp, samples: &Samples, dictionary: bool) -> Self {
        let rules = &app.workflows.rules;
        let mut names = BTreeMap::new();
        for (collections, kind) in [
            (&app.library.artists, "画师"),
            (&app.library.characters, "角色"),
        ] {
            for c in collections {
                names.insert(key(&c.tag), kind);
            }
        }
        let mut counts: BTreeMap<_, _> = samples
            .words
            .iter()
            .map(|(tag, ids)| (tag.clone(), ids.len()))
            .collect();
        if dictionary {
            for tag in &rules.protected {
                counts.entry(tag.clone()).or_default();
            }
            for tag in &rules.private_visual {
                if rules.allows_private_visual(tag) {
                    counts.entry(tag.clone()).or_default();
                }
            }
            for name in names.keys() {
                counts.entry(name.clone()).or_default();
            }
        }
        let mut rows: Vec<_> = counts
            .into_iter()
            .map(|(tag, count)| {
                let kind = match rules.categories.get(&tag) {
                    Some(1) => "画师",
                    Some(4) => "角色",
                    Some(3) => "作品",
                    Some(5) => "元数据",
                    Some(0) => "通用",
                    _ if rules.allows_private_visual(&tag) => "私人视觉词",
                    _ if names.contains_key(&tag) => names[&tag],
                    _ if app.demo || app.is_capture() => "通用",
                    _ => "未解析",
                };
                TagRow {
                    search: tag.to_lowercase(),
                    tag,
                    count,
                    kind,
                }
            })
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.count));
        Self { rows }
    }
}

#[derive(Default)]
pub struct TagPageState {
    pub(crate) rules_view: bool,
    stats: statistics::State,
    standard: standard::State,
    private_input: String,
    private_import: Option<private_import::Draft>,
    private_status: Option<String>,
    summary: Option<Arc<TagSummary>>,
    filtered_summary: Option<Arc<TagSummary>>,
    filtered: Vec<usize>,
    query: String,
    tab: usize,
    page: usize,
    warning_page: usize,
    reset_scroll: bool,
    #[cfg(test)]
    rendered_rows: usize,
}

impl TagPageState {
    pub fn invalidate(&mut self) {
        self.stats.invalidate();
        self.reset_rows();
    }

    fn reset_rows(&mut self) {
        self.summary = None;
        self.filtered_summary = None;
        self.filtered.clear();
        self.reset_scroll = true;
    }

    fn filter(&mut self, summary: &Arc<TagSummary>, query: &str, tab: usize) -> bool {
        let query = key(query);
        let new_summary = self
            .filtered_summary
            .as_ref()
            .is_none_or(|old| !Arc::ptr_eq(old, summary));
        let changed = self.query != query || self.tab != tab;
        if !new_summary && !changed {
            return false;
        }
        if changed {
            self.page = 0;
            self.warning_page = 0;
            self.reset_scroll = true;
        }
        self.filtered = summary
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.search.contains(&query)
                    && match tab {
                        1 => matches!(row.kind, "通用" | "私人视觉词"),
                        2 => matches!(row.kind, "画师" | "角色" | "作品"),
                        3 => row.kind == "未解析",
                        _ => true,
                    }
            })
            .map(|(index, _)| index)
            .collect();
        self.query = query;
        self.tab = tab;
        self.filtered_summary = Some(summary.clone());
        true
    }
}

fn page_range(total: usize, size: usize, page: &mut usize) -> Range<usize> {
    let size = size.max(1);
    *page = (*page).min(total.div_ceil(size).max(1) - 1);
    let start = *page * size;
    start..(start + size).min(total)
}

fn tag_pagination(ui: &mut egui::Ui, total: usize, size: usize, page: &mut usize, id: &str) {
    let range = page_range(total, size, page);
    let pages = total.div_ceil(size.max(1)).max(1);
    ui.push_id(id, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{}–{} / {total}",
                if total == 0 { 0 } else { range.start + 1 },
                range.end
            ));
            if ui
                .add_enabled(*page > 0, egui::Button::new("上一页"))
                .clicked()
            {
                *page -= 1;
            }
            let mut number = *page + 1;
            ui.add(
                egui::DragValue::new(&mut number)
                    .range(1..=pages)
                    .suffix(format!(" / {pages}")),
            );
            *page = number - 1;
            if ui
                .add_enabled(*page + 1 < pages, egui::Button::new("下一页"))
                .clicked()
            {
                *page += 1;
            }
        })
    });
}

impl BdmApp {
    pub fn tags_page(&mut self, ui: &mut egui::Ui) {
        if !self.demo && !self.is_capture() {
            if private_import::action(
                ui,
                !self.workflow_active() && !self.ingest_active(),
                "解析标签与 Danbooru 别名",
            )
            .clicked()
            {
                if let Err(e) = self.resolve_tags(ui.ctx()) {
                    self.workflows.error = Some(e);
                }
            }
            egui::CollapsingHeader::new("Danbooru 标准词库").show(ui, |ui| {
                self.tags.standard.show(
                    ui,
                    &crate::paths::project_root(),
                    self.catalog.path.as_deref(),
                )
            });
            egui::CollapsingHeader::new("私人视觉词")
                .show(ui, |ui| {
                    ui.label("仅确认画面中可观察到的普通用词，不用于画师或角色身份。移除词条不会更改已有标注。");
                    let can_edit = !self.workflow_active() && !self.ingest_active();
                    ui.horizontal_wrapped(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.tags.private_input)
                            .desired_width(180.0).hint_text("输入本地标签"));
                        for (label, approved) in [("确认添加", true), ("移除词条", false)] {
                            if private_import::action(ui, can_edit && !self.tags.private_input.trim().is_empty(), label).clicked() {
                                let result = self.workflow_repo().and_then(|mut repo|
                                    repo.set_private_visual_tag(&self.tags.private_input, approved)
                                        .map_err(|e| e.to_string()));
                                match result {
                                    Ok(rules) => {
                                        self.workflows.rules = rules;
                                        self.tags.invalidate();
                                        self.tags.private_status = Some(if approved {"词条已确认"} else {"词条已移除或原本不存在"}.into());
                                    }
                                    Err(error) => self.tags.private_status = Some(error),
                                }
                            }
                        }
                    });
                    private_import::show(self, ui, can_edit);
                    if let Some(status) = &self.tags.private_status {
                        ui.label(status);
                    }
                });
            if let Some(error) = &self.workflows.error {
                ui.colored_label(AMBER, error);
            }
        }
        if self.workflows.metadata_active {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("正在解析标签并发现角色关系…");
            });
        }
    }

    pub(crate) fn open_tag_statistics(&mut self) {
        self.navigate(Page::Tags);
        if self.prefs.page == Page::Tags && self.tags.rules_view {
            self.tags.rules_view = false;
            self.tags.invalidate();
        }
    }

    pub(crate) fn tag_workspace(&mut self, ui: &mut egui::Ui) {
        let section = match self.prefs.page {
            Page::Downloads => 1,
            _ if self.tags.rules_view => 2,
            _ => 0,
        };
        let mut next = section;
        ui.horizontal_wrapped(|ui| {
            ui.heading("标签");
            ui.add_space(12.0);
            for (i, label) in ["统计", "合集", "词库与规则"].into_iter().enumerate() {
                ui.selectable_value(&mut next, i, label);
            }
            if section == 1 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if primary(ui, "添加合集").clicked() {
                        self.begin_add_collection();
                    }
                });
            }
        });
        if next != section && self.can_leave_member_caption() {
            self.navigate(if next == 1 {
                Page::Downloads
            } else {
                Page::Tags
            });
            self.tags.rules_view = next == 2;
            self.tags.page = 0;
            self.tag_tab = 0;
            self.tags.invalidate();
        }
        ui.add_space(14.0);
        if self.prefs.page == Page::Downloads {
            self.collections_page(ui);
            return;
        }
        if self.tags.rules_view {
            self.tags_page(ui);
            ui.add_space(12.0);
        }
        self.tag_statistics(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_visual_dictionary_is_searchable_without_matching_images() {
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.workflows
            .rules
            .private_visual
            .insert("纸纹_雾光".into());
        let summary = Arc::new(TagSummary::build(&app));
        let mut state = TagPageState::default();
        assert!(state.filter(&summary, "雾光", 1));
        assert_eq!(state.filtered.len(), 1);
        let row = &summary.rows[state.filtered[0]];
        assert_eq!(
            (row.tag.as_str(), row.kind, row.count),
            ("纸纹_雾光", "私人视觉词", 0)
        );
        assert!(state.filter(&summary, "雾光", 2));
        assert!(state.filtered.is_empty());
    }

    #[test]
    fn artist_page_query_collections_do_not_become_artist_tags() {
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        let query = "official_art zenless_zone_zero";
        app.library.queries.push(Collection {
            provider: bdm_domain::sources::SourceProvider::Danbooru,
            id: 500,
            tag: query.into(),
            api_count: None,
        });
        assert!(app.library.collection(Page::Artist, 500).is_some());
        assert!(!TagSummary::build(&app)
            .rows
            .iter()
            .any(|row| row.tag == query));
    }

    fn large_app() -> BdmApp {
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.library.artists.clear();
        app.library.characters.clear();
        app.library.media.truncate(1);
        app.library.media[0].keep = true;
        app.library.media[0].tags = (0..793).map(|i| format!("tag_{i:04}")).collect();
        app.navigate(Page::Tags);
        app
    }

    fn render(ctx: &egui::Context, app: &mut BdmApp, size: [f32; 2]) {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(size[0], size[1]),
                )),
                ..Default::default()
            },
            |ctx| app.shell(ctx),
        );
    }

    #[test]
    fn every_tag_is_reachable_once_and_shrinking_results_clamps_page() {
        let app = large_app();
        let summary = Arc::new(TagSummary::build(&app));
        let mut state = TagPageState::default();
        state.filter(&summary, "", 0);
        for size in [20, 50, 100] {
            let mut all = Vec::new();
            for mut page in 0..state.filtered.len().div_ceil(size) {
                all.extend_from_slice(
                    &state.filtered[page_range(state.filtered.len(), size, &mut page)],
                );
            }
            assert_eq!(all, (0..793).collect::<Vec<_>>());
        }
        state.page = 15;
        assert!(state.filter(&summary, " TAG_0792 ", 0));
        assert_eq!(state.page, 0);
        assert_eq!(state.filtered.len(), 1);
        assert!(!state.filter(&summary, "tag_0792", 0));
        state.page = 100;
        assert_eq!(page_range(1, 50, &mut state.page), 0..1);
        assert_eq!(state.page, 0);
        assert_eq!(page_range(0, 50, &mut state.page), 0..0);
    }

    #[test]
    fn counts_are_unique_images_and_category_filter_uses_full_list() {
        let mut app = large_app();
        app.library.media[0].tags.push("tag_0000".into());
        app.library.media[0].tags.push("mixed_CASE".into());
        app.workflows.rules.categories.insert("tag_0700".into(), 4);
        let summary = Arc::new(TagSummary::build(&app));
        assert_eq!(
            summary
                .rows
                .iter()
                .find(|r| r.tag == "tag_0000")
                .unwrap()
                .count,
            1
        );
        let mut state = TagPageState::default();
        state.filter(&summary, "", 2);
        assert_eq!(state.filtered.len(), 1);
        assert_eq!(summary.rows[state.filtered[0]].tag, "tag_0700");
        state.filter(&summary, "MIXED_case", 1);
        assert_eq!(state.filtered.len(), 1);
    }

    #[test]
    fn idle_frames_reuse_summary_and_draw_only_visible_rows_for_793_tags() {
        for size in [[1050.0, 720.0], [1440.0, 960.0]] {
            let ctx = egui::Context::default();
            crate::theme::setup(&ctx);
            let mut app = large_app();
            render(&ctx, &mut app, size);
            let summary = app.tags.summary.as_ref().unwrap().clone();
            let started = std::time::Instant::now();
            for _ in 0..100 {
                render(&ctx, &mut app, size);
                assert!(Arc::ptr_eq(app.tags.summary.as_ref().unwrap(), &summary));
                assert!(app.tags.rendered_rows > 0);
                assert!(
                    app.tags.rendered_rows < 20,
                    "drew {} rows at {size:?}",
                    app.tags.rendered_rows
                );
            }
            eprintln!(
                "793-tag cached page at {size:?}: {:.3} ms/frame, {} visible rows",
                started.elapsed().as_secs_f64() * 10.0,
                app.tags.rendered_rows
            );
            app.tags.page = 15;
            render(&ctx, &mut app, size);
            assert_eq!(page_range(793, 50, &mut app.tags.page), 750..793);
            app.query = "tag_0792".into();
            render(&ctx, &mut app, size);
            assert_eq!(app.tags.page, 0);
            assert_eq!(app.tags.filtered.len(), 1);
            app.query = "no-match".into();
            render(&ctx, &mut app, size);
            assert_eq!(app.tags.rendered_rows, 0);
        }
    }

    #[test]
    fn media_deletion_invalidates_cached_counts_and_rules_refresh_changes_categories() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = large_app();
        render(&ctx, &mut app, [1050.0, 720.0]);
        app.workflows.rules.categories.insert("tag_0000".into(), 4);
        app.tags.invalidate();
        app.tag_tab = 2;
        render(&ctx, &mut app, [1050.0, 720.0]);
        assert_eq!(app.tags.filtered.len(), 1);
        app.remove_sample_media(&BTreeSet::from([0]));
        render(&ctx, &mut app, [1050.0, 720.0]);
        assert_eq!(app.tags.summary.as_ref().unwrap().rows.len(), 0);
    }
}
