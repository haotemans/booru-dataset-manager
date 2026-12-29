use super::*;
use bdm_infrastructure::{
    catalog::SqliteCatalog,
    export::full::{self, ArtistStock, Overview, NEW, NEW_SIZE, OLD, OLD_SIZE},
};
use egui::{Align2, FontId, Rect, Stroke, Ui};
use std::{
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
};

const TEAL: Color32 = Color32::from_rgb(26, 125, 112);
const PURPLE: Color32 = Color32::from_rgb(112, 90, 169);

#[derive(Default)]
pub(crate) struct Dashboard {
    pub(crate) index: crate::gallery::inventory::Index,
    data: Option<Overview>,
    worker: Option<Receiver<Result<Overview, String>>>,
    dirty: bool,
    failed: bool,
    text: full::Text,
    footprint: bool,
}

impl Dashboard {
    pub(crate) fn invalidate(&mut self) {
        self.index.invalidate();
        self.dirty = true;
        self.failed = false;
    }

    fn poll(&mut self, ctx: &egui::Context, path: Option<&Path>, library: &Library) {
        let Some(path) = path else {
            self.data = Some(sample(library, self.text));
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
        let text = self.text;
        let repaint = ctx.clone();
        let thread = std::thread::Builder::new()
            .name("dashboard-stock".into())
            .spawn(move || {
                let result = SqliteCatalog::connect_existing(&path, true)
                    .map_err(|e| e.to_string())
                    .and_then(|repo| full::overview_for(&repo, text).map_err(|e| e.to_string()));
                let _ = tx.send(result);
                repaint.request_repaint();
            });
        if thread.is_ok() {
            self.worker = Some(rx);
        } else {
            self.failed = true;
        }
    }

    fn mode(&mut self, ui: &mut Ui) {
        let before = self.text;
        egui::ComboBox::from_id_salt("overview-text")
            .width(110.0)
            .selected_text(before.label())
            .show_ui(ui, |ui| {
                for text in full::Text::ALL {
                    ui.selectable_value(&mut self.text, text, text.label());
                }
            });
        if before != self.text {
            self.data = None;
            self.invalidate();
            ui.ctx().request_repaint();
        }
    }

    pub(crate) fn full_gap(&self, c: &Collection, old: bool) -> bool {
        let record = self.data.as_ref().and_then(|d| {
            d.artists
                .iter()
                .find(|a| a.tag == c.tag && (a.collection == c.id || c.provider.key() != "pixiv"))
        });
        record.map_or(!old, |s| {
            s.old == old && s.eligible < if old { OLD_SIZE } else { NEW_SIZE }
        })
    }
}
fn sample(library: &Library, mode: full::Text) -> Overview {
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
            let text = match mode {
                full::Text::Caption => m.caption,
                full::Text::Tags => m.optimized,
                _ => false,
            };
            stock.eligible += usize::from(m.keep && text);
        }
        if stock.total > 0 {
            overview.fifty += usize::from(stock.kept >= NEW_SIZE);
            overview.ready[0] += usize::from(stock.eligible >= NEW_SIZE);
            overview.artists.push(stock);
        }
    }
    overview.ready[0] = overview.ready[0].min(NEW);
    overview
}

fn ratio(count: usize, total: usize) -> f32 {
    count as f32 / total.max(1) as f32
}

fn ring(ui: &mut Ui, kept: usize, total: usize) {
    let (rect, _) = ui.allocate_exact_size(vec2(96.0, 102.0), Sense::hover());
    let center = rect.center();
    let fraction = ratio(kept, total);
    let radius = 37.0;
    ui.painter()
        .circle_stroke(center, radius, Stroke::new(7.0_f32, LINE));
    if kept > 0 {
        let points = (0..=100)
            .map(|i| {
                let angle = std::f32::consts::TAU * (fraction * i as f32 / 100.0 - 0.25);
                center + egui::Vec2::angled(angle) * radius
            })
            .collect();
        ui.painter()
            .add(egui::Shape::line(points, Stroke::new(7.0_f32, TEAL)));
    }
    ui.painter().text(
        center - vec2(0.0, 8.0),
        Align2::CENTER_CENTER,
        format!("{:.0}%", fraction * 100.0),
        medium(18.0),
        INK,
    );
    ui.painter().text(
        center + vec2(0.0, 15.0),
        Align2::CENTER_CENTER,
        "已审核",
        FontId::proportional(12.0),
        MUTED,
    );
}

use crate::gallery::{inventory::Counts, surface::Extra};
mod history;
mod tasks;

fn bytes(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.2} GB", n as f64 / (1_u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1_u64 << 20) as f64)
    } else {
        format!("{} KB", n.div_ceil(1024))
    }
}
fn panel(ui: &mut Ui, width: f32, height: f32, show: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        vec2(width, height),
        egui::Layout::top_down(egui::Align::LEFT),
        |ui| {
            ui.set_width(width);
            egui::Frame::none()
                .fill(PANEL)
                .stroke(Stroke::new(1.0_f32, LINE))
                .inner_margin(vec2(14., 11.))
                .rounding(12.)
                .show(ui, |ui| {
                    ui.set_width((width - 28.).max(60.));
                    ui.set_min_height((height - 22.).max(1.));
                    ui.spacing_mut().interact_size.y = 21.0;
                    ui.spacing_mut().button_padding = vec2(6., 2.);
                    ui.spacing_mut().item_spacing = vec2(5., 3.);
                    show(ui);
                });
        },
    );
}

fn headline(ui: &mut Ui, title: &str) {
    ui.label(RichText::new(title).size(16.).strong().color(INK));
}
fn metric(ui: &mut Ui, label: &str, value: &str, kind: &str, tint: Color32) -> bool {
    let (r, response) = ui.allocate_exact_size(vec2(ui.available_width(), 52.), Sense::click());
    let painter = ui.painter();
    let circle = r.right_top() + vec2(-14., 14.);
    painter.circle_filled(circle, 14., tint.linear_multiply(0.09));
    icon(
        ui,
        Rect::from_center_size(circle, vec2(17., 17.)),
        kind,
        tint,
    );
    painter.text(
        r.min,
        Align2::LEFT_TOP,
        label,
        FontId::proportional(13.),
        MUTED,
    );
    painter.text(
        r.left_bottom(),
        Align2::LEFT_BOTTOM,
        value,
        medium(if value.len() > 8 { 20. } else { 24. }),
        if response.hovered() { tint } else { INK },
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{label} {value}"))
    });
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

fn short_link(ui: &mut Ui, label: &str, tint: Color32) -> bool {
    ui.add(
        egui::Label::new(RichText::new(label).color(tint).size(12.5))
            .selectable(false)
            .sense(Sense::click()),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

impl BdmApp {
    pub fn dashboard(&mut self, ui: &mut Ui) {
        self.poll_inventory(ui.ctx());
        let path = if self.demo || self.is_capture() {
            None
        } else {
            self.catalog.path.as_deref()
        };
        self.ingest.dashboard.poll(ui.ctx(), path, &self.library);
        self.surface.agent_index.poll(
            ui.ctx(),
            path,
            self.surface.show_tasks && self.surface.tasks_tab == 2,
        );
        if self.surface.show_tasks {
            self.tasks_page(ui);
            return;
        }
        if self.surface.show_rounds {
            self.rounds_page(ui);
            return;
        }
        let index = &self.ingest.dashboard.index;
        let all = index.totals;
        let counts = if self.sfw { index.public } else { all };
        let ready = index.ready;
        let usage = index.usage;
        let stats = [Page::Artist, Page::Character].map(|page| {
            let mut n = [0; 3];
            for c in self.library.gallery_cards(page, "") {
                if self.library.is_query(c.id) {
                    continue;
                }
                let item = index.stock(page, c.id);
                n[0] += 1;
                n[1] += usize::from(item.kept() >= 20);
                n[2] += usize::from(item.kept() >= 50);
            }
            n
        });
        ui.spacing_mut().item_spacing.y = 4.;
        ui.horizontal(|ui| {
            ui.heading("总览");
            if !ready {
                if let Some(error) = self.ingest.dashboard.index.error.clone() {
                    if ui.link("统计失败 · 重试").on_hover_text(error).clicked() {
                        self.ingest.dashboard.invalidate();
                    }
                } else {
                    ui.spinner();
                    ui.weak("正在统计库存");
                }
            } else if all.total == 0 && ui.button("＋ 添加画师").clicked() {
                self.navigate(Page::Artist);
                self.begin_add_collection();
            }
        });
        ui.add_space(7.);
        let w = ui.available_width() - 6.0;
        let gap = 11.;
        let tile = (w - 3. * gap) * 0.25;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            panel(ui, tile, 99., |ui| {
                if metric(
                    ui,
                    "图库图片",
                    &if ready {
                        all.total.to_string()
                    } else {
                        "—".into()
                    },
                    "image",
                    ACCENT,
                ) {
                    self.dashboard_gallery(0, Extra::default());
                }
                if short_link(ui, &format!("当前可见 {} 张", counts.total), ACCENT) {
                    self.dashboard_gallery(0, Extra::default());
                }
            });
            for (i, page) in [Page::Artist, Page::Character].into_iter().enumerate() {
                panel(ui, tile, 99., |ui| {
                    let tint = if i == 0 { TEAL } else { PURPLE };
                    if metric(
                        ui,
                        page.title(),
                        &if ready {
                            stats[i][0].to_string()
                        } else {
                            "—".into()
                        },
                        page.icon(),
                        tint,
                    ) {
                        self.open_stock(page, 0);
                    }
                    ui.horizontal(|ui| {
                        for (j, n) in [20, 50].into_iter().enumerate() {
                            if j == 1 {
                                ui.colored_label(LINE, "│");
                            }
                            let label = format!("≥{n}  {}", stats[i][j + 1]);
                            if ui
                                .add(
                                    egui::Label::new(RichText::new(label).color(tint).size(12.5))
                                        .selectable(false)
                                        .sense(Sense::click()),
                                )
                                .on_hover_text(format!("已保留 ≥{n} 张的{}", page.title()))
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                self.open_stock(page, n);
                            }
                        }
                    });
                });
            }
            panel(ui, tile, 99., |ui| {
                let text = usage.map_or_else(
                    || "—".to_owned(),
                    |s| bytes(s.images + s.previews + s.database),
                );
                if metric(ui, "图库占用", &text, "folder", AMBER)
                    || short_link(ui, "查看明细  ›", AMBER)
                {
                    self.ingest.dashboard.footprint = true;
                }
            });
        });
        ui.add_space(7.);
        let left = (w * 0.40).clamp(262., 440.);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            panel(ui, left, 164., |ui| self.review_summary(ui, counts));
            panel(ui, w - left - gap, 164., |ui| {
                self.annotation_summary(ui, counts)
            });
        });
        ui.add_space(7.);
        let right = (w * 0.33).clamp(263., 386.);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            panel(ui, w - right - gap, 156., |ui| self.task_summary(ui));
            panel(ui, right, 156., |ui| self.full_card(ui));
        });
        if self.ingest.dashboard.footprint {
            let mut open = true;
            egui::Window::new("图库占用")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    if let Some(s) = usage {
                        ui.set_min_width(260.);
                        for (title, size) in [
                            ("本地图片", s.images),
                            ("缩略图", s.previews),
                            ("数据库及日志", s.database),
                        ] {
                            ui.horizontal(|ui| {
                                ui.label(title);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.strong(bytes(size));
                                    },
                                );
                            });
                        }
                        if s.missing > 0 {
                            ui.weak(format!("{} 个文件未能读取，未计入", s.missing));
                        }
                        ui.weak("按实际文件大小统计，不包含导出、备份和模型。");
                    } else {
                        ui.weak("暂无文件统计");
                    }
                    if ui.button("刷新占用").clicked() {
                        self.ingest.dashboard.index.refresh_usage(ui.ctx());
                    }
                });
            self.ingest.dashboard.footprint = open;
        }
    }
    fn dashboard_gallery(&mut self, review: usize, extra: Extra) {
        self.open_global_gallery(Some(review));
        self.surface.extra = extra;
        self.surface.back_home = true;
    }
    fn review_summary(&mut self, ui: &mut Ui, n: Counts) {
        ui.horizontal(|ui| {
            headline(ui, "图片审核");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(
                        n.review[2] > 0,
                        egui::Button::new(RichText::new("继续审核  ›").color(Color32::WHITE))
                            .fill(ACCENT)
                            .rounding(7.),
                    )
                    .clicked()
                {
                    self.continue_dashboard_review();
                }
            });
        });
        ui.add_space(6.);
        ui.horizontal(|ui| {
            ring(ui, n.kept() + n.review[3], n.total);
            ui.add_space(7.);
            ui.vertical(|ui| {
                for (title, count, mark, tint) in [
                    ("已保留", n.kept(), 1, TEAL),
                    ("待审核", n.review[2], 2, ACCENT),
                    ("待删除", n.review[3], 8, DANGER),
                    ("今日已审", n.today, 0, PURPLE),
                ] {
                    let (r, resp) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 21.), Sense::click());
                    ui.painter()
                        .circle_filled(r.left_center() + vec2(4., 0.), 3.2, tint);
                    ui.painter().text(
                        r.left_center() + vec2(14., 0.),
                        Align2::LEFT_CENTER,
                        title,
                        FontId::proportional(13.),
                        MUTED,
                    );
                    ui.painter().text(
                        r.right_center(),
                        Align2::RIGHT_CENTER,
                        count.to_string(),
                        medium(14.),
                        if resp.hovered() { tint } else { INK },
                    );
                    if resp
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.dashboard_gallery(
                            mark,
                            Extra {
                                today: mark == 0,
                                ..Extra::default()
                            },
                        );
                    }
                }
            });
        });
    }
    fn annotation_summary(&mut self, ui: &mut Ui, n: Counts) {
        let kept = n.kept();
        ui.horizontal(|ui| {
            headline(ui, "标注覆盖");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak(format!("已保留 {kept} 张"));
            });
        });
        if kept == 0 {
            ui.add_space(30.);
            ui.vertical_centered(|ui| {
                ui.weak("暂无已保留图片");
            });
            return;
        }
        ui.add_space(7.);
        for (kind, name, counts, tint) in [
            (0, "优化标签", n.tags, ACCENT),
            (1, "自然语言", n.captions, TEAL),
            (2, "美学评分", [kept - n.scored, n.scored, 0], PURPLE),
        ] {
            let frac = ratio(counts[1], kept);
            ui.horizontal(|ui| {
                ui.label(RichText::new(name).size(13.5));
                let mut go = None;
                let first = if kind == 2 { "已评分" } else { "完成" };
                if short_link(
                    ui,
                    &format!("{first} {}  {:.0}%", counts[1], 100. * frac),
                    tint,
                ) {
                    go = Some(1);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let missing = if kind == 2 { "未评分" } else { "未标注" };
                    if short_link(ui, &format!("{missing} {}", counts[0]), MUTED) {
                        go = Some(3);
                    }
                    if kind < 2 && short_link(ui, &format!("待复核 {}", counts[2]), AMBER) {
                        go = Some(2);
                    }
                });
                if let Some(mark) = go {
                    let mut extra = Extra::default();
                    match kind {
                        0 => extra.tags = mark,
                        1 => extra.caption = mark,
                        _ => extra.aesthetic = if mark == 1 { 1 } else { 2 },
                    }
                    self.dashboard_gallery(1, extra);
                }
            });
            let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 5.), Sense::hover());
            ui.painter().rect_filled(bar, 2.5, LINE);
            if frac > 0. {
                ui.painter().rect_filled(
                    Rect::from_min_size(bar.min, vec2(bar.width() * frac, 5.)),
                    2.5,
                    tint,
                );
            }
            ui.add_space(1.);
        }
    }

    fn full_card(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            headline(ui, "Full 训练");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.ingest.dashboard.mode(ui);
            });
        });
        let rounds = self.ingest.dashboard.index.data.rounds.len();
        if self.ingest.dashboard.failed {
            if ui.link("库存读取失败 · 重试").clicked() {
                self.ingest.dashboard.invalidate();
            }
        } else if let Some(data) = &self.ingest.dashboard.data {
            let ready = data.ready;
            let available = ready[0] * NEW_SIZE + ready[1] * OLD_SIZE;
            for (label, target, number, index) in
                [("新画师", NEW, NEW_SIZE, 0), ("老画师", OLD, OLD_SIZE, 1)]
            {
                ui.horizontal(|ui| {
                    ui.label(format!("{label} × {number}"));
                    let gap = target.saturating_sub(ready[index]);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .link(format!("{} / {target}", ready[index]))
                            .on_hover_text(format!("还缺 {gap} 位 · 查看文本或审核缺口"))
                            .clicked()
                        {
                            self.open_stock(Page::Artist, 0);
                            self.surface.stock_filter = index + 5;
                        }
                    });
                });
            }
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{available} / 3,000 张"))
                        .strong()
                        .color(TEAL),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .link(if available >= full::TOTAL {
                            "预览导出"
                        } else {
                            "查看缺口"
                        })
                        .clicked()
                    {
                        if available >= full::TOTAL {
                            self.open_full_export();
                        } else {
                            self.open_stock(Page::Artist, 0);
                            self.surface.stock_filter = if ready[0] < NEW { 5 } else { 6 };
                        }
                    }
                });
            });
        } else {
            ui.weak("正在计算可用库存…");
        }
        if ui.link(format!("已导出 {rounds} 轮  ›")).clicked() {
            self.surface.show_rounds = true;
        }
    }

    fn open_full_export(&mut self) {
        self.open_action("导出");
        self.action_mode = self.ingest.dashboard.text as usize;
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
        for (index, text) in full::Text::ALL.into_iter().enumerate() {
            app.ingest.dashboard.text = text;
            app.open_full_export();
            assert_eq!(app.action_snapshot.len(), app.library.media.len());
            assert_eq!(app.action_mode, index);
            assert!(app.workflows.export_full);
            assert!(!app.workflows.export_multires);
            assert!(app.workflows.jobs.is_empty());
        }
    }

    #[test]
    fn inventory_counts_kept_images_independently_of_annotation_thresholds() {
        let mut library = Library::demo();
        let mut media = library.media[0].clone();
        media.artist = Some(0);
        media.keep = true;
        media.optimized = true;
        media.caption = false;
        library.media = vec![media; NEW_SIZE];
        let stock = sample(&library, full::Text::Tags);
        assert_eq!((stock.fifty, stock.ready), (1, [1, 0]));
        assert_eq!(sample(&library, full::Text::Caption).ready, [0, 0]);
        library.media[0].keep = false;
        let stock = sample(&library, full::Text::Tags);
        assert_eq!((stock.fifty, stock.ready), (0, [0, 0]));
        assert_eq!(stock.artists[0].kept, 49);
    }
}
