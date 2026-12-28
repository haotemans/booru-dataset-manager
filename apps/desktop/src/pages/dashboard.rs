use super::*;
use bdm_infrastructure::{
    catalog::SqliteCatalog,
    export::full::{self, ArtistStock, Overview, NEW, NEW_SIZE, OLD, OLD_SIZE},
};
use egui::{Align2, FontId, Rect, Response, Stroke, Ui};
use std::{
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
};

const TEAL: Color32 = Color32::from_rgb(26, 125, 112);
const PURPLE: Color32 = Color32::from_rgb(112, 90, 169);

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Fifty,
    New,
    Old,
}

#[derive(Default)]
pub(crate) struct Dashboard {
    data: Option<Overview>,
    worker: Option<Receiver<Result<Overview, String>>>,
    dirty: bool,
    failed: bool,
    captions: bool,
    filter: Option<Filter>,
    search: String,
}

impl Dashboard {
    pub(crate) fn invalidate(&mut self) {
        self.dirty = true;
        self.failed = false;
    }

    fn poll(&mut self, ctx: &egui::Context, path: Option<&Path>, library: &Library) {
        let Some(path) = path else {
            self.data = Some(sample(library, self.captions));
            return;
        };
        if let Some(rx) = &self.worker {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(Ok(data)) if !self.dirty => self.data = Some(data),
                _ => self.failed = !self.dirty,
            }
            self.worker = None;
        }
        if self.failed || (self.data.is_some() && !self.dirty) {
            return;
        }
        self.dirty = false;
        let (tx, rx) = mpsc::channel();
        let path = path.to_path_buf();
        let captions = self.captions;
        let repaint = ctx.clone();
        let thread = std::thread::Builder::new()
            .name("dashboard-stock".into())
            .spawn(move || {
                let result = SqliteCatalog::connect_existing(&path, true)
                    .map_err(|e| e.to_string())
                    .and_then(|repo| full::overview(&repo, captions).map_err(|e| e.to_string()));
                let _ = tx.send(result);
                repaint.request_repaint();
            });
        if thread.is_ok() {
            self.worker = Some(rx);
        } else {
            self.failed = true;
        }
    }

    fn show(&mut self, filter: Filter) {
        self.search.clear();
        self.filter = Some(filter);
    }

    fn mode(&mut self, ui: &mut Ui) {
        let before = self.captions;
        egui::ComboBox::from_id_salt("overview-text")
            .width(92.0)
            .selected_text(if before {
                "自然语言"
            } else {
                "优化标签"
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.captions, false, "优化标签");
                ui.selectable_value(&mut self.captions, true, "自然语言");
            });
        if before != self.captions {
            self.data = None;
            self.invalidate();
            ui.ctx().request_repaint();
        }
    }

    fn artist_list(&mut self, ctx: &egui::Context) -> Option<usize> {
        let mut filter = self.filter?;
        let mut open = true;
        let mut clicked = None;
        egui::Window::new("画师库存")
            .open(&mut open)
            .collapsible(false)
            .default_width(640.0)
            .min_width(530.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    for (group, title) in [
                        (Filter::All, "全部"),
                        (Filter::Fifty, "满 50 张"),
                        (Filter::New, "新画师"),
                        (Filter::Old, "老画师"),
                    ] {
                        ui.selectable_value(&mut filter, group, title);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.mode(ui);
                    });
                });
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("搜索画师")
                        .desired_width(f32::INFINITY),
                );
                let Some(data) = &self.data else {
                    ui.label("正在读取库存…");
                    return;
                };
                let query = self.search.trim().to_lowercase().replace(' ', "_");
                let mut rows: Vec<_> = data
                    .artists
                    .iter()
                    .filter(|a| match filter {
                        Filter::All => true,
                        Filter::Fifty => a.total >= NEW_SIZE,
                        Filter::New => !a.old,
                        Filter::Old => a.old,
                    })
                    .filter(|a| query.is_empty() || a.tag.to_lowercase().contains(&query))
                    .collect();
                if matches!(filter, Filter::New | Filter::Old) {
                    rows.sort_by_key(|a| std::cmp::Reverse(a.eligible));
                }
                let count = rows.len();
                stock_row(
                    ui,
                    &format!("画师 · {count} 位"),
                    ["库存", "已保留", "可用", "配额"],
                );
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height(ctx.screen_rect().height() * 0.45)
                    .show_rows(ui, 26.0, count, |ui, range| {
                        for a in &rows[range] {
                            let (kind, size) = if a.old {
                                ("老", OLD_SIZE)
                            } else {
                                ("新", NEW_SIZE)
                            };
                            let status = if a.eligible >= size {
                                "达标".into()
                            } else {
                                format!("差 {}", size - a.eligible)
                            };
                            let fields = [
                                a.total.to_string(),
                                a.kept.to_string(),
                                a.eligible.to_string(),
                                status,
                            ];
                            let label = format!("{kind}   {}", a.tag);
                            if stock_row(ui, &label, fields.each_ref().map(String::as_str))
                                .on_hover_text(format!("查看 {} 的图库", a.tag))
                                .clicked()
                            {
                                clicked = Some(a.collection);
                            }
                        }
                    });
                ui.small("成功导出过作品的画师算老画师。可用数按已保留且所选文本已完成预估。");
            });
        self.filter = (open && clicked.is_none()).then_some(filter);
        clicked
    }
}

fn sample(library: &Library, captions: bool) -> Overview {
    let mut overview = Overview::default();
    for a in &library.artists {
        let mut stock = ArtistStock {
            collection: a.id,
            tag: a.tag.clone(),
            total: 0,
            kept: 0,
            eligible: 0,
            old: false,
        };
        for m in library.media.iter().filter(|m| m.artist == Some(a.id)) {
            stock.total += 1;
            stock.kept += usize::from(m.keep);
            let text = if captions { m.caption } else { m.optimized };
            stock.eligible += usize::from(m.keep && text);
        }
        if stock.total > 0 {
            overview.fifty += usize::from(stock.total >= NEW_SIZE);
            overview.ready[0] += usize::from(stock.eligible >= NEW_SIZE);
            overview.artists.push(stock);
        }
    }
    overview.ready[0] = overview.ready[0].min(NEW);
    overview
}

fn stock_row(ui: &mut Ui, title: &str, fields: [&str; 4]) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 5.0, SOFT);
    }
    let mut name = rect;
    name.max.x -= 320.0;
    ui.painter_at(name).text(
        rect.left_center() + vec2(6.0, 0.0),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(13.0),
        INK,
    );
    for (i, value) in fields.iter().rev().enumerate() {
        ui.painter().text(
            rect.right_center() - vec2(12.0 + 80.0 * i as f32, 0.0),
            Align2::RIGHT_CENTER,
            *value,
            FontId::proportional(13.0),
            if *value == "达标" { TEAL } else { MUTED },
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn tile(ui: &mut Ui, title: &str, kind: &str, value: Option<usize>, color: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 82.0), Sense::click());
    let hover = response.hovered() || response.has_focus();
    ui.painter().rect(
        rect,
        10.0,
        if hover { SOFT } else { NAV },
        Stroke::new(1.0_f32, if hover { HOVER_LINE } else { LINE }),
    );
    let origin = rect.min + vec2(16.0, 21.0);
    icon(
        ui,
        Rect::from_center_size(origin + vec2(8.0, 0.0), vec2(16.0, 16.0)),
        kind,
        color,
    );
    ui.painter().text(
        origin + vec2(24.0, 0.0),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(13.0),
        MUTED,
    );
    ui.painter().text(
        origin + vec2(0.0, 33.0),
        Align2::LEFT_CENTER,
        value.map_or_else(|| "—".into(), |n| n.to_string()),
        medium(26.0),
        INK,
    );
    icon(
        ui,
        Rect::from_center_size(rect.right_bottom() - vec2(20.0, 26.0), vec2(13.0, 13.0)),
        "forward",
        if hover { ACCENT } else { MUTED },
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, title));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn ratio(count: usize, total: usize) -> f32 {
    count as f32 / total.max(1) as f32
}

fn meter(ui: &mut Ui, label: &str, count: usize, total: usize, tint: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
    let hover = response.hovered() || response.has_focus();
    let fraction = ratio(count, total);
    let track = Rect::from_min_max(
        rect.left_center() + vec2(90.0, -3.0),
        rect.right_center() - vec2(98.0, -3.0),
    );
    ui.painter().rect_filled(track, 3.0, LINE);
    if fraction > 0.0 {
        let filled = Rect::from_min_size(track.min, vec2(track.width() * fraction, 6.0));
        ui.painter().rect_filled(filled, 3.0, tint);
    }
    ui.painter().text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.0),
        if hover { ACCENT } else { INK },
    );
    let text = format!("{count} / {total}");
    ui.painter().text(
        rect.right_center(),
        Align2::RIGHT_CENTER,
        &text,
        medium(13.0),
        if hover { ACCENT } else { MUTED },
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{label} {text}"))
    });
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn ring(ui: &mut Ui, kept: usize, total: usize) {
    let (rect, _) = ui.allocate_exact_size(vec2(124.0, 120.0), Sense::hover());
    let center = rect.center();
    let fraction = ratio(kept, total);
    let radius = 47.0;
    ui.painter()
        .circle_stroke(center, radius, Stroke::new(10.0_f32, LINE));
    if kept > 0 {
        let points = (0..=100)
            .map(|i| {
                let angle = std::f32::consts::TAU * (fraction * i as f32 / 100.0 - 0.25);
                center + egui::Vec2::angled(angle) * radius
            })
            .collect();
        ui.painter()
            .add(egui::Shape::line(points, Stroke::new(10.0_f32, TEAL)));
    }
    ui.painter().text(
        center - vec2(0.0, 8.0),
        Align2::CENTER_CENTER,
        format!("{:.0}%", fraction * 100.0),
        medium(21.0),
        INK,
    );
    ui.painter().text(
        center + vec2(0.0, 15.0),
        Align2::CENTER_CENTER,
        "已保留",
        FontId::proportional(12.0),
        MUTED,
    );
}

impl BdmApp {
    pub(super) fn overview(&mut self, ui: &mut Ui, counts: [usize; 4], pending: usize) {
        let path = if self.demo || self.is_capture() {
            None
        } else {
            self.catalog.path.as_deref()
        };
        self.ingest.dashboard.poll(ui.ctx(), path, &self.library);
        let dashboard = &self.ingest.dashboard;
        let artists = dashboard.data.as_ref().map(|d| d.artists.len());
        let fifty = dashboard.data.as_ref().map(|d| d.fifty);
        let total = counts[0];
        let kept = total.saturating_sub(pending);
        ui.columns(4, |cols| {
            if tile(&mut cols[0], "图库图片", "image", Some(total), ACCENT).clicked() {
                self.open_global_gallery(Some(0));
            }
            if tile(&mut cols[1], "有图画师", "artist", artists, TEAL)
                .on_hover_text("同名站点画师合并统计，点击查看库存")
                .clicked()
            {
                self.ingest.dashboard.show(Filter::All);
            }
            if tile(&mut cols[2], "满 50 张画师", "layers", fifty, PURPLE)
                .on_hover_text("每位画师至少有 50 张本地图片，包含待审核图片")
                .clicked()
            {
                self.ingest.dashboard.show(Filter::Fifty);
            }
            let characters = self.library.characters.len();
            if tile(
                &mut cols[3],
                "角色收藏",
                "character",
                Some(characters),
                AMBER,
            )
            .clicked()
            {
                self.navigate(Page::Character);
            }
        });
        ui.add_space(8.0);
        ui.columns(2, |cols| {
            card().inner_margin(16.0).show(&mut cols[0], |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.set_min_height(30.0);
                    section(ui, "图片审核", "");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !self.demo
                            && !self.is_capture()
                            && tool_button(ui, "trash", "回收站", false).clicked()
                        {
                            self.open_recycle(ui.ctx());
                        }
                        if tool_button(ui, "checklist", "质量中心", false).clicked()
                            && self.can_leave_member_caption()
                        {
                            self.open_quality(ui.ctx());
                        }
                    });
                });
                ui.horizontal(|ui| {
                    let inset = (ui.available_width() * 0.12 - 30.0).max(0.0);
                    ui.add_space(inset);
                    ring(ui, kept, total);
                    ui.add_space(inset + 10.0);
                    ui.vertical(|ui| {
                        ui.add_space(10.0);
                        if ui.link(format!("已保留    {kept} 张")).clicked() {
                            self.open_global_gallery(Some(1));
                        }
                        ui.colored_label(AMBER, format!("待审核    {pending} 张"));
                        ui.add_enabled_ui(pending > 0, |ui| {
                            if primary(ui, "继续审核").clicked() {
                                self.open_global_gallery(Some(2));
                                self.media_review.session.start_on_gallery = self.gallery;
                            }
                        });
                    });
                });
            });
            card().inner_margin(16.0).show(&mut cols[1], |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.set_min_height(30.0);
                    section(ui, "标注覆盖", "");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if tool_button(ui, "text", "缺描述", false).clicked() {
                            self.open_global_gallery(Some(4));
                        }
                        if tool_button(ui, "tag", "缺标签", false).clicked() {
                            self.open_global_gallery(Some(3));
                        }
                    });
                });
                for (i, (label, filter, tint)) in [
                    ("原始标签", 0, ACCENT),
                    ("优化标签", 5, PURPLE),
                    ("自然语言", 6, ACCENT),
                    ("三份齐全", 7, TEAL),
                ]
                .into_iter()
                .enumerate()
                {
                    let percent = ratio(counts[i], total) * 100.0;
                    if meter(ui, label, counts[i], total, tint)
                        .on_hover_text(format!("{percent:.1}% · 含待确认结果，点击查看图片"))
                        .clicked()
                    {
                        self.open_global_gallery(Some(filter));
                    }
                }
            });
        });
        if let Some(id) = self.ingest.dashboard.artist_list(ui.ctx()) {
            self.open_global_gallery(Some(0));
            self.context = Some(id);
        }
    }

    pub(super) fn full_card(&mut self, ui: &mut Ui) {
        let mut export = false;
        let dashboard = &mut self.ingest.dashboard;
        card().inner_margin(14.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                section(ui, "Full 训练", "");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    export = tool_icon(ui, "export", "Full 导出 · 3000 张", false).clicked();
                    dashboard.mode(ui);
                });
            });
            if dashboard.failed {
                if ui.link("读取库存失败，点击重试").clicked() {
                    dashboard.invalidate();
                }
            } else if let Some(data) = &dashboard.data {
                let ready = data.ready;
                let rows = [
                    (Filter::New, "新画师 · 50 张", NEW, ACCENT),
                    (Filter::Old, "老画师 · 20 张", OLD, TEAL),
                ];
                for (i, (filter, label, target, tint)) in rows.into_iter().enumerate() {
                    if meter(ui, label, ready[i], target, tint)
                        .on_hover_text("按已保留且文本完成预估，导出时核对文件。点击查看画师。")
                        .clicked()
                    {
                        dashboard.show(filter);
                    }
                }
            } else {
                ui.small("正在统计画师库存…");
                ui.add_space(30.0);
            }
        });
        if export {
            self.open_full_export();
        }
    }

    fn open_full_export(&mut self) {
        self.open_action("导出");
        self.action_mode = usize::from(!self.ingest.dashboard.captions);
        self.workflows.export_full = true;
        self.workflows.export_multires = false;
        self.workflows.export_folders = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_shortcut_uses_the_entire_gallery_and_selected_text_without_exporting() {
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.library.media[0].artist = None;
        app.library.media[0].character = None;
        app.workflows.export_multires = true;
        for captions in [false, true] {
            app.ingest.dashboard.captions = captions;
            app.open_full_export();
            assert_eq!(app.action_snapshot.len(), app.library.media.len());
            assert_eq!(app.action_mode, usize::from(!captions));
            assert!(app.workflows.export_full);
            assert!(!app.workflows.export_multires);
            assert!(app.workflows.jobs.is_empty());
        }
    }

    #[test]
    fn inventory_is_independent_of_review_and_annotation_thresholds() {
        let mut library = Library::demo();
        let mut media = library.media[0].clone();
        media.artist = Some(0);
        media.keep = true;
        media.optimized = true;
        media.caption = false;
        library.media = vec![media; NEW_SIZE];
        let stock = sample(&library, false);
        assert_eq!((stock.fifty, stock.ready), (1, [1, 0]));
        assert_eq!(sample(&library, true).ready, [0, 0]);
        library.media[0].keep = false;
        let stock = sample(&library, false);
        assert_eq!((stock.fifty, stock.ready), (1, [0, 0]));
        assert_eq!(stock.artists[0].kept, 49);
    }
}
