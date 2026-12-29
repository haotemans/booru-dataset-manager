use crate::{app::BdmApp, theme::*, widgets::*};
use bdm_infrastructure::{
    aesthetic_screen::{
        preferences::{local_reason, tag_hits, Flags, ALL, RULES},
        Client, Decision, ScreenError,
    },
    ai::AestheticReview,
    catalog::SqliteCatalog,
    editing::hash,
    export::{available_texts, full::Text},
};
use eframe::egui::{self, vec2, RichText, Sense};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pixels {
    Good,
    Missing,
    Changed,
    Unreadable,
    Flat,
}

fn inspect(path: &Path, expected: &str, size: (u32, u32)) -> Pixels {
    if !path.is_file() {
        return Pixels::Missing;
    }
    match hash(path) {
        Err(_) => return Pixels::Unreadable,
        Ok(actual) if actual != expected => return Pixels::Changed,
        _ => {}
    }
    let Ok(image) = image::open(path) else {
        return Pixels::Unreadable;
    };
    if (image.width(), image.height()) != size {
        return Pixels::Changed;
    }
    let sample = image.thumbnail(96, 96).to_luma8();
    let (lo, hi) = sample
        .iter()
        .fold((255u8, 0u8), |(lo, hi), &p| (lo.min(p), hi.max(p)));
    if hi.saturating_sub(lo) < 8 {
        Pixels::Flat
    } else {
        Pixels::Good
    }
}

struct Row {
    id: usize,
    size: (u32, u32),
    keep: bool,
    texts: [bool; Text::ALL.len()],
    duplicate: bool,
    pixels: Pixels,
    hits: Flags,
    source: Option<(PathBuf, String)>,
    aesthetics: Option<AestheticReview>,
    tags: BTreeSet<String>,
    characters: BTreeSet<String>,
}

fn rating_matches(score: Option<f64>, filter: usize, minimum: f64) -> bool {
    match filter {
        1 => score.is_some_and(|s| s >= minimum),
        2 => score.is_none(),
        _ => true,
    }
}

fn rating_order(a: Option<f64>, b: Option<f64>, descending: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Some(x), Some(y)) if descending => y.total_cmp(&x),
        (Some(x), Some(y)) => x.total_cmp(&y),
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        _ => Ordering::Equal,
    }
}

impl Row {
    fn technical_pass(&self, minimum: u32, deleting: bool) -> bool {
        !deleting
            && self.pixels == Pixels::Good
            && !self.duplicate
            && self.size.0.min(self.size.1) >= minimum
    }

    fn screened_pass(
        &self,
        minimum_side: u32,
        deleting: bool,
        decision: Option<Decision>,
        minimum_aesthetic: f64,
        enabled: Flags,
    ) -> bool {
        self.technical_pass(minimum_side, deleting)
            && local_reason(self.hits, enabled).is_none()
            && decision.is_some_and(|value| value.hold(minimum_aesthetic, enabled).is_none())
    }

    fn rating(&self) -> Option<f64> {
        self.aesthetics.as_ref().map(|a| a.rating.aesthetic_score)
    }

    fn assess(&self, mode: usize, minimum: u32, deleting: bool) -> (u32, Vec<&'static str>) {
        let mut reasons = Vec::new();
        let mut score = 100;
        match self.pixels {
            Pixels::Missing => reasons.push("缺少原图"),
            Pixels::Changed => reasons.push("文件或尺寸已变"),
            Pixels::Unreadable => reasons.push("无法读取"),
            Pixels::Flat => {
                reasons.push("明暗变化小");
                score -= 10;
            }
            Pixels::Good => {}
        }
        if deleting {
            reasons.push("待删除");
        }
        let blocked = deleting || !matches!(self.pixels, Pixels::Good | Pixels::Flat);
        if !self.keep {
            reasons.push("待审核");
            score -= 30;
        }
        if !self.texts[mode] {
            reasons.push(match Text::ALL[mode] {
                Text::Caption => "描述未就绪",
                Text::Tags => "标签未就绪",
                _ => "所选训练标注未就绪",
            });
            score -= 30;
        }
        if self.size.0.min(self.size.1) < minimum {
            reasons.push("短边不足");
            score -= 20;
        }
        if self.duplicate {
            reasons.push("疑似重复");
            score -= 10;
        }
        (if blocked { 0 } else { score }, reasons)
    }
}

fn ranking<'a>(items: impl Iterator<Item = &'a BTreeSet<String>>) -> Vec<(String, usize)> {
    let mut counts = BTreeMap::new();
    for name in items.flatten() {
        *counts.entry(name.clone()).or_insert(0usize) += 1;
    }
    let mut ranked: Vec<_> = counts.into_iter().collect();
    ranked.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    ranked
}

struct Report {
    rows: Vec<Row>,
    tags: Vec<(String, usize)>,
    characters: Vec<(String, usize)>,
}

impl Report {
    fn new(rows: Vec<Row>) -> Self {
        Self {
            tags: ranking(rows.iter().map(|r| &r.tags)),
            characters: ranking(rows.iter().map(|r| &r.characters)),
            rows,
        }
    }
}

enum Update {
    Progress(usize),
    Done(Result<Report, String>),
}

fn scan(
    path: &Path,
    ids: &BTreeSet<usize>,
    progress: impl Fn(usize) -> bool,
) -> Result<Report, String> {
    let repo = SqliteCatalog::connect_existing(path, true).map_err(|e| e.to_string())?;
    let rules = repo.tag_rules().map_err(|e| e.to_string())?;
    // Hydrate only the frozen page. A small review selection must never
    // materialize every source record, tag and caption in the library.
    let page = repo.desktop_rows(ids).map_err(|e| e.to_string())?;
    let pairs = repo.list_candidates().map_err(|e| e.to_string())?;
    let duplicates: BTreeSet<_> = pairs
        .into_iter()
        .filter(|p| p.state == "pending")
        .flat_map(|p| [p.first, p.second])
        .collect();
    let mut rows = Vec::new();
    for (id, current) in page {
        let current = current.ok_or("图库已变化，请刷新后重新检查。")?;
        let m = current.stored;
        if !progress(rows.len()) {
            return Err("已停止检查".into());
        }
        let texts = available_texts(&repo, &m, &rules);
        let names = |s: &str| s.split_whitespace().map(str::to_lowercase).collect();
        let pixels = inspect(&m.path, &m.sha256, m.dimensions());
        let aesthetics = current
            .details
            .filter(|d| {
                matches!(pixels, Pixels::Good | Pixels::Flat)
                    && d.image_sha256.as_ref() == Some(&m.sha256)
            })
            .and_then(|d| d.aesthetics)
            .filter(|a| a.rating.valid());
        rows.push(Row {
            id,
            size: m.dimensions(),
            keep: m.keep,
            texts,
            duplicate: duplicates.contains(&m.id),
            pixels,
            hits: tag_hits(&m.post.tag_string),
            source: Some((m.path.clone(), m.sha256.clone())),
            aesthetics,
            tags: names(&m.post.tag_string),
            characters: names(&m.post.tag_string_character),
        });
    }
    Ok(Report::new(rows))
}

#[derive(Default)]
struct Scores {
    mode: usize,
    minimum: u32,
    deleting: BTreeSet<usize>,
    order: Vec<(usize, u32, Vec<&'static str>)>,
}

impl Scores {
    fn update(&mut self, rows: &[Row], mode: usize, minimum: u32, deleting: &BTreeSet<usize>) {
        if self.order.len() == rows.len()
            && self.mode == mode
            && self.minimum == minimum
            && self.deleting == *deleting
        {
            return;
        }
        self.deleting.clone_from(deleting);
        self.mode = mode;
        self.minimum = minimum;
        self.order.clear();
        for (i, row) in rows.iter().enumerate() {
            let (score, reasons) = row.assess(mode, minimum, deleting.contains(&row.id));
            self.order.push((i, score, reasons));
        }
        self.order
            .sort_by_key(|(i, score, _)| (*score, rows[*i].id));
    }
}

const DECISION_BATCH: usize = 20;

enum DecisionUpdate {
    Item(usize, String, Result<Decision, &'static str>),
    Done(Option<&'static str>),
}

struct DecisionJob {
    receiver: Receiver<DecisionUpdate>,
    cancel: Arc<AtomicBool>,
}

impl Drop for DecisionJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

struct ScreeningResult {
    sha: String,
    verdict: Result<Decision, &'static str>,
}

struct Screening {
    enabled: Flags,
    held_only: bool,
    minimum: f64,
    results: BTreeMap<usize, ScreeningResult>,
    job: Option<DecisionJob>,
    error: Option<&'static str>,
    approved_upload: bool,
}

impl Default for Screening {
    fn default() -> Self {
        Self {
            minimum: 7.0,
            enabled: ALL,
            held_only: false,
            results: BTreeMap::new(),
            job: None,
            error: None,
            approved_upload: false,
        }
    }
}

impl Screening {
    fn result(&self, row: &Row) -> Option<&Result<Decision, &'static str>> {
        let (_, sha) = row.source.as_ref()?;
        let result = self.results.get(&row.id)?;
        (result.sha == *sha).then_some(&result.verdict)
    }

    fn decision(&self, row: &Row) -> Option<Decision> {
        self.result(row)
            .and_then(|result| result.as_ref().ok())
            .copied()
    }

    fn start(&mut self, ctx: &egui::Context, candidates: Vec<(usize, PathBuf, String)>) {
        self.approved_upload = false;
        self.error = None;
        let Some(key) = std::env::var("GEMINI_API_KEY")
            .ok()
            .filter(|key| !key.trim().is_empty())
        else {
            self.error = Some("请先在本机设置 GEMINI_API_KEY，再重启 BDM。");
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (tx, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        let worker = std::thread::Builder::new()
            .name("aesthetic-screen".into())
            .spawn(move || {
                let result = Client::new(key).and_then(|client| {
                    for (id, path, sha) in candidates {
                        if worker_cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let result = match client.screen(&path, &sha) {
                            Ok(value) => Ok(value),
                            Err(ScreenError::Local(error)) => Err(error),
                            Err(ScreenError::Service(error)) => return Err(error),
                        };
                        if tx.send(DecisionUpdate::Item(id, sha, result)).is_err() {
                            break;
                        }
                        repaint.request_repaint();
                    }
                    Ok(())
                });
                let _ = tx.send(DecisionUpdate::Done(result.err()));
                repaint.request_repaint();
            });
        if worker.is_ok() {
            self.job = Some(DecisionJob { receiver, cancel });
        } else {
            self.error = Some("无法启动美学分析任务");
        }
    }

    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        loop {
            match job.receiver.try_recv() {
                Ok(DecisionUpdate::Item(id, sha, verdict)) => {
                    self.results.insert(id, ScreeningResult { sha, verdict });
                }
                Ok(DecisionUpdate::Done(error)) => {
                    self.error = error;
                    break;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.error = Some("美学分析已中断");
                    break;
                }
            }
        }
        self.job = None;
    }
}

#[derive(Default)]
pub(crate) struct Center {
    scores: Scores,
    screening: Screening,
    report: Option<Report>,
    pending: Option<Receiver<Update>>,
    error: Option<String>,
    total: usize,
    done: usize,
    mode: usize,
    minimum: u32,
    filter: usize,
    rating_filter: usize,
    rating_min: f64,
    rating_sort: usize,
    page: usize,
    term: Option<(bool, String)>,
    query: String,
}

impl Center {
    fn start(app: &BdmApp, ctx: &egui::Context, mode: usize) -> Self {
        let media = if app.ingest.pages.is_some() {
            let Some(ids) = app.displayed_ids() else {
                return Self {
                    error: Some("请等待图库筛选完成后再检查。".into()),
                    ..Self::default()
                };
            };
            ids.into_iter()
                .filter_map(|id| app.review_media(id))
                .collect()
        } else if app.gallery {
            app.filtered_media()
        } else {
            app.library.media.iter().collect()
        };
        let mut center = Self {
            total: media.len(),
            minimum: app.prefs.minimum_short_side,
            mode,
            ..Default::default()
        };
        if app.demo || app.is_capture() {
            let rows = media
                .iter()
                .map(|m| Row {
                    id: m.id,
                    size: (m.width as u32, m.height as u32),
                    keep: m.keep,
                    texts: Text::ALL.map(|kind| match kind {
                        Text::Caption => m.caption,
                        Text::Tags => m.optimized,
                        _ => false,
                    }),
                    duplicate: false,
                    pixels: Pixels::Good,
                    hits: [false; RULES.len()],
                    source: None,
                    aesthetics: None,
                    tags: m.tags.iter().cloned().collect(),
                    characters: app
                        .library
                        .characters
                        .iter()
                        .filter(|c| Some(c.id) == m.character)
                        .map(|c| c.tag.clone())
                        .collect(),
                })
                .collect();
            center.report = Some(Report::new(rows));
            return center;
        }
        if media.is_empty() {
            center.report = Some(Report::new(Vec::new()));
            return center;
        }
        let Some(path) = app.catalog.path.clone() else {
            center.error = Some("请先打开本地图库。".into());
            return center;
        };
        let ids = media.iter().map(|m| m.id).collect();
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        let worker = std::thread::Builder::new()
            .name("quality-scan".into())
            .spawn(move || {
                let result = scan(&path, &ids, |n| {
                    if n.is_multiple_of(8) {
                        repaint.request_repaint();
                    }
                    tx.send(Update::Progress(n)).is_ok()
                });
                let _ = tx.send(Update::Done(result));
                repaint.request_repaint();
            });
        match worker {
            Ok(_) => center.pending = Some(rx),
            Err(error) => center.error = Some(error.to_string()),
        }
        center
    }

    fn poll(&mut self) {
        let Some(rx) = &self.pending else { return };
        loop {
            match rx.try_recv() {
                Ok(Update::Progress(n)) => self.done = n,
                Ok(Update::Done(result)) => {
                    match result {
                        Ok(report) => self.report = Some(report),
                        Err(message) => self.error = Some(message),
                    }
                    break;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.error = Some("检查中断，请重试。".into());
                    break;
                }
            }
        }
        self.pending = None;
    }
}

fn distribution(
    ui: &mut egui::Ui,
    title: &str,
    values: &[(String, usize)],
    total: usize,
    query: &str,
) -> Option<String> {
    let mut selected = None;
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).font(medium(15.0)));
        ui.label(RichText::new(format!("{} 项", values.len())).color(MUTED));
    });
    let mut shown = 0;
    for (name, count) in values.iter().filter(|(s, _)| s.contains(query)).take(6) {
        let percent = *count as f32 * 100.0 / total as f32;
        let max = ((ui.available_width() - 150.0) / 8.0).max(6.0) as usize;
        let mut label: String = name.chars().take(max).collect();
        if label.len() < name.len() {
            label.push('…');
        }
        let label = format!("{percent:.1}%   {label}");
        let width = ui.available_width();
        if coverage_bar(ui, *count, total, &label, name, width).clicked() {
            selected = Some(name.clone());
        }
        shown += 1;
    }
    if shown == 0 {
        hint(ui, "没有匹配的来源信息");
    }
    selected
}

impl BdmApp {
    pub(crate) fn open_quality(&mut self, ctx: &egui::Context) {
        if let Some(ids) = self.displayed_ids() {
            if let Err(error) = self.cache_rows(&ids) {
                self.form_error = error;
                return;
            }
        }
        self.quality = Some(Center::start(self, ctx, 1));
    }

    pub(crate) fn quality_page(&mut self, ui: &mut egui::Ui) {
        let Some(mut center) = self.quality.take() else {
            return;
        };
        center.poll();
        center.screening.poll();
        let mut exit = false;
        let mut refresh = false;
        ui.horizontal(|ui| {
            exit = icon_button(ui, "back", "返回", false).clicked();
            ui.heading("数据集质量中心");
            let scope = if self.ingest.pages.is_some() {
                if self.gallery
                    && self.installed_gallery_ids().is_some()
                    && !self.prefs.gallery_paged
                {
                    "打开时可见的图片"
                } else if self.gallery {
                    "当前图库页"
                } else {
                    "最近入库页"
                }
            } else if self.gallery {
                "图库筛选结果"
            } else {
                "全库"
            };
            badge(ui, scope, ACCENT);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if center.pending.is_none() && center.screening.job.is_none() {
                    refresh = tool_button(ui, "refresh", "重新检查", false).clicked();
                } else if center.pending.is_some()
                    && tool_button(ui, "close", "停止检查", false).clicked()
                {
                    exit = true;
                }
            });
        });
        if exit {
            return;
        }
        if refresh {
            let mut next = Center::start(self, ui.ctx(), center.mode);
            center
                .screening
                .results
                .retain(|_, result| result.verdict.is_ok());
            next.screening = center.screening;
            self.quality = Some(next);
            return;
        }
        ui.add_space(16.0);
        if let Some(message) = &center.error {
            ui.colored_label(DANGER, message);
        } else if center.pending.is_some() {
            let fraction = center.done as f32 / center.total.max(1) as f32;
            let text = format!("正在核对本地图片  {} / {}", center.done, center.total);
            ui.add(egui::ProgressBar::new(fraction).text(text));
            hint(ui, "检查文件哈希、像素尺寸与标注，不会改动原图。");
        } else if center.report.as_ref().is_some_and(|r| r.rows.is_empty()) {
            empty(ui, "当前范围没有图片", "返回图库调整筛选条件。", "image");
        } else if let Some(report) = &center.report {
            let total = report.rows.len();
            let demo = self.demo || self.is_capture();
            ui.horizontal_wrapped(|ui| {
                ui.label("训练文本");
                egui::ComboBox::from_id_salt("quality-training-text")
                    .selected_text(Text::ALL[center.mode].label())
                    .show_ui(ui, |ui| {
                        for kind in Text::ALL {
                            if ui
                                .selectable_value(&mut center.mode, kind as usize, kind.label())
                                .changed()
                            {
                                center.page = 0;
                            }
                        }
                    });
                ui.separator();
                ui.label(format!("短边 ≥ {} px", center.minimum));
                if demo {
                    badge(ui, "示例数据 · 未检查文件", AMBER);
                } else {
                    hint(ui, "按检查时的状态统计，编辑后请重新检查。");
                }
            });
            center.scores.update(
                &report.rows,
                center.mode,
                center.minimum,
                &self.pending_deletion,
            );
            let mut items: Vec<_> = center
                .scores
                .order
                .iter()
                .map(|(i, score, reasons)| (&report.rows[*i], *score, reasons))
                .collect();
            let ready = items.iter().filter(|(_, s, _)| *s == 100).count();
            let missing = items
                .iter()
                .filter(|(r, _, _)| !r.texts[center.mode])
                .count();
            ui.add_space(14.0);
            ui.columns(4, |cols| {
                let cards = [
                    (total, "全部图片", "image"),
                    (ready, "检查通过", "check"),
                    (total - ready, "需要复核", "clock"),
                    (missing, "文本未就绪", "text"),
                ];
                for (i, (n, title, icon)) in cards.into_iter().enumerate() {
                    if count_card(&mut cols[i], n, title, icon).clicked() {
                        center.filter = i;
                        center.term = None;
                        center.page = 0;
                    }
                }
            });
            ui.add_space(12.0);
            egui::CollapsingHeader::new("训练准备度评分规则").show(ui, |ui| {
                ui.label("原图缺失、无法解码、哈希或尺寸不一致、待删除均记 0 分。");
                ui.label("满分 100。未保留和文本未就绪各扣 30，短边不足扣 20，疑似重复和明暗变化小各扣 10。");
                ui.label("明暗检查取 96 像素缩略图的灰度极差，低于 8 提醒复核。重复检查只读取现有待确认配对。");
                ui.label("分数用于训练前筛查，不评价画风和审美。点击下方分布条可定位图片。");
            });
            ui.add_space(16.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("来源分布").font(medium(16.0)));
                search(ui, &mut center.query, "搜索来源标签或角色", 215.0);
                hint(ui, "按图片去重 · 显示前 6 项 · 多角色可重复计入");
            });
            ui.add_space(8.0);
            let query = center.query.trim().to_lowercase();
            ui.columns(2, |cols| {
                let ranks = [("来源标签", &report.tags), ("角色占比", &report.characters)];
                for (i, (title, values)) in ranks.into_iter().enumerate() {
                    let tag = distribution(&mut cols[i], title, values, total, &query);
                    if let Some(name) = tag {
                        center.term = Some((i == 1, name));
                        center.page = 0;
                    }
                }
            });
            ui.add_space(16.0);
            ui.horizontal_wrapped(|ui| {
                for (i, label) in ["全部", "检查通过", "需要复核", "文本未就绪"]
                    .iter()
                    .enumerate()
                {
                    if ui.selectable_value(&mut center.filter, i, *label).changed() {
                        center.page = 0;
                    }
                }
                if let Some((_, name)) = &center.term {
                    if ui.link(format!("{name}  ×")).clicked() {
                        center.term = None;
                        center.page = 0;
                    }
                }
            });
            let screening = &mut center.screening;
            egui::CollapsingHeader::new("本地质量 → 标签预筛 → Gemini 内容与美学")
                .default_open(true)
                .show(ui, |ui| {
                    hint(ui, "只发送本地质量通过的图片；不要求先有标注。评分未过、未评或异常的图片不进入下方流程，也不会删除。");
                    ui.add(
                        egui::Slider::new(&mut screening.minimum, 0.0..=10.0)
                            .step_by(0.1)
                            .text("美学通过线"),
                    );
                    ui.add_enabled_ui(screening.job.is_none(), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("排除");
                        for (i, (_, label, _)) in RULES.iter().enumerate() {
                            if ui.checkbox(&mut screening.enabled[i], *label).changed() {
                                screening.approved_upload = false;
                                center.page = 0;
                            }
                        }
                    });
                });
                let local_count = report.rows.iter().filter(|row| row.technical_pass(center.minimum, self.pending_deletion.contains(&row.id)) && local_reason(row.hits, screening.enabled).is_some()).count();
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("本地标签拦下 {local_count} 张，免上传"));
                    if ui.checkbox(&mut screening.held_only, "只看偏好排除、低分和待复核").changed() {
                        center.page = 0;
                    }
                });
                hint(ui, "兽耳娘、校园题材、完整黑白插画可通过。启用的排除项概率 ≥ 75% 则排除，超过 25% 且不足 75% 待复核。筛选不删除原图。");
                let candidates: Vec<_> = report
                        .rows
                        .iter()
                        .filter(|row| {
                            row.technical_pass(
                                center.minimum,
                                self.pending_deletion.contains(&row.id),
                            )
                                && local_reason(row.hits, screening.enabled).is_none()
                                && screening.result(row).is_none()
                        })
                        .filter_map(|row| {
                            row.source
                                .as_ref()
                                .map(|(path, sha)| (row.id, path.clone(), sha.clone()))
                        })
                        .take(DECISION_BATCH)
                        .collect();
                    if let Some(job) = &screening.job {
                        if ui.button("停止后续请求").clicked() {
                            job.cancel.store(true, Ordering::Relaxed);
                        }
                    } else if !demo && !candidates.is_empty() {
                        ui.checkbox(
                            &mut screening.approved_upload,
                            format!(
                                "同意把本批 {} 张原图发给 Google（可能产生 API 费用）",
                                candidates.len()
                            ),
                        );
                        if ui
                            .add_enabled(
                                screening.approved_upload,
                                egui::Button::new("开始内容与美学筛选"),
                            )
                            .clicked()
                        {
                            screening.start(ui.ctx(), candidates);
                        }
                    }
                    if let Some(error) = screening.error {
                        ui.colored_label(DANGER, error);
                    }
                });
            let rated = items
                .iter()
                .filter(|(r, _, _)| r.rating().is_some())
                .count();
            hint(ui, "美学分来自 V4 联合标注。不同模型的尺度可能不同，评分不影响准备度。编辑后请重新检查。");
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("美学 · {rated}/{total} 已评分"));
                for (i, label) in ["全部评分状态", "已评分", "未评分"].iter().enumerate()
                {
                    if ui
                        .selectable_value(&mut center.rating_filter, i, *label)
                        .changed()
                    {
                        center.page = 0;
                    }
                }
                if center.rating_filter == 1
                    && ui
                        .add(
                            egui::Slider::new(&mut center.rating_min, 0.0..=10.0)
                                .step_by(0.1)
                                .text("最低美学分"),
                        )
                        .changed()
                {
                    center.page = 0;
                }
            });
            ui.horizontal_wrapped(|ui| {
                for (i, label) in ["准备度从低到高", "美学从高到低", "美学从低到高"]
                    .iter()
                    .enumerate()
                {
                    if ui
                        .selectable_value(&mut center.rating_sort, i, *label)
                        .changed()
                    {
                        center.page = 0;
                    }
                }
            });
            items.retain(|(row, score, _)| {
                let state = match center.filter {
                    1 => *score == 100,
                    2 => *score < 100,
                    3 => !row.texts[center.mode],
                    _ => true,
                };
                state
                    && (!screening.held_only
                        || local_reason(row.hits, screening.enabled).is_some()
                        || screening.decision(row).is_some_and(|d| {
                            d.hold(screening.minimum, screening.enabled).is_some()
                        }))
                    && rating_matches(row.rating(), center.rating_filter, center.rating_min)
                    && center.term.as_ref().is_none_or(|(character, name)| {
                        if *character {
                            row.characters.contains(name)
                        } else {
                            row.tags.contains(name)
                        }
                    })
            });
            if center.rating_sort != 0 {
                items.sort_by(|a, b| {
                    rating_order(a.0.rating(), b.0.rating(), center.rating_sort == 1)
                });
            }
            let pages = items.len().div_ceil(16).max(1);
            center.page = center.page.min(pages - 1);
            ui.horizontal(|ui| {
                ui.label(format!("{} 张", items.len()));
                if icon_button(ui, "back", "上一页", false).clicked() {
                    center.page = center.page.saturating_sub(1);
                }
                ui.label(format!("{} / {pages}", center.page + 1));
                if icon_button(ui, "forward", "下一页", false).clicked() {
                    center.page = (center.page + 1).min(pages - 1);
                }
                if !demo
                    && screening.job.is_none()
                    && !self.workflow_active()
                    && !self.ingest_active()
                {
                    let passes = |row: &Row| {
                        row.screened_pass(
                            center.minimum,
                            self.pending_deletion.contains(&row.id),
                            screening.decision(row),
                            screening.minimum,
                            screening.enabled,
                        )
                    };
                    let passed: Vec<_> = items.iter().filter(|(row, _, _)| passes(row)).collect();
                    let ready = passed.iter().filter(|(_, score, _)| *score == 100).count();
                    let action = if !passed.is_empty()
                        && ui
                            .button(format!("标注质量和美学均通过的图 · {}", passed.len()))
                            .clicked()
                    {
                        Some("优化")
                    } else if ready > 0
                        && ui
                            .button(format!("导出质量和美学均通过的图 · {ready}"))
                            .clicked()
                    {
                        Some("导出")
                    } else {
                        None
                    };
                    if let Some(kind) = action {
                        let snapshot: BTreeMap<_, _> = passed
                            .into_iter()
                            .filter(|(_, score, _)| kind != "导出" || *score == 100)
                            .filter_map(|(row, _, _)| {
                                row.source.clone().map(|source| (row.id, source))
                            })
                            .collect();
                        if !snapshot.is_empty() {
                            self.open_action(kind);
                            if kind == "导出" {
                                self.action_mode = center.mode;
                            }
                            self.action_snapshot = snapshot.keys().copied().collect();
                            self.action_screened = snapshot;
                        }
                    }
                }
            });
            for (row, score, reasons) in items.iter().skip(center.page * 16).take(16) {
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(48.0, 48.0), Sense::hover());
                    self.paint_media(ui, rect, row.id);
                    if ui.link(format!("#{}", row.id)).clicked() {
                        self.open_media(row.id);
                        self.review_order = items.iter().map(|(r, _, _)| r.id).collect();
                    }
                    ui.label(format!("{} × {}", row.size.0, row.size.1));
                    let color = if *score == 100 { ACCENT } else { AMBER };
                    badge(ui, &format!("准备度 {score}"), color);
                    if let Some(label) = local_reason(row.hits, screening.enabled) {
                        badge(ui, &format!("标签排除 · {label}"), AMBER);
                    } else if let Some((label, uncertain)) = screening
                        .decision(row)
                        .and_then(|d| d.hold(screening.minimum, screening.enabled))
                    {
                        let status = if uncertain { "待复核" } else { "未通过" };
                        badge(ui, &format!("{status} · {label}"), AMBER);
                    }
                    match screening.result(row) {
                        Some(Ok(result)) => {
                            let passes = row.screened_pass(
                                center.minimum,
                                self.pending_deletion.contains(&row.id),
                                Some(*result),
                                screening.minimum,
                                screening.enabled,
                            );
                            badge(
                                ui,
                                &format!(
                                    "Gemini {:.1}/10 · {}",
                                    result.score,
                                    if passes { "通过" } else { "不放行" }
                                ),
                                if passes { ACCENT } else { AMBER },
                            );
                        }
                        Some(Err(message)) => {
                            ui.colored_label(AMBER, *message);
                        }
                        None => {
                            ui.weak("Gemini 未评");
                        }
                    }
                    if let Some(score) = row.rating() {
                        badge(ui, &format!("联合标注 {score:.1}/10"), ACCENT);
                    } else {
                        ui.label("未评分");
                    }
                    if reasons.is_empty() {
                        ui.colored_label(ACCENT, "检查通过");
                    } else {
                        ui.label(reasons.join(" · "));
                    }
                });
                if let Some(review) = &row.aesthetics {
                    let r = &review.rating;
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!(
                            "构图 {:.1} · 细节 {:.1} · 完成度 {:.1}",
                            r.composition_score, r.detail_score, r.completion_score
                        ));
                        for (flag, label) in [
                            (r.is_sketch, "草稿"),
                            (r.is_comic, "漫画"),
                            (r.watermark, "水印"),
                        ] {
                            if flag {
                                badge(ui, label, AMBER);
                            }
                        }
                        ui.weak(&review.model);
                        ui.label(&r.reason);
                    });
                }
            }
        }
        self.quality = Some(center);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Page, Preferences};

    #[test]
    fn quality_page_ignores_unrelated_corrupt_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gallery.sqlite");
        let _db = SqliteCatalog::open(&path).unwrap();
        let connection = rusqlite::Connection::open(&path).unwrap();
        let template = serde_json::json!({
            "id": 0, "path": dir.path().join("missing.png"), "thumbnail": "thumb.png",
            "sha256":"0".repeat(64), "collections":[], "keep":false, "post":{
                "id":1, "file_size":1024, "image_width":1024, "image_height":1024,
                "tag_string":"artist sky", "tag_string_artist":"artist",
                "tag_string_character":"", "rating":"g","is_deleted":false
            }
        });
        connection
            .execute(
                "INSERT INTO media(id,md5,metadata) VALUES(1,'valid',?1),(2,'other','broken')",
                [template.to_string()],
            )
            .unwrap();
        let report = scan(&path, &BTreeSet::from([1]), |_| true).unwrap();
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].id, 1);
        assert!(report.rows[0].pixels == Pixels::Missing);
        assert!(scan(&path, &BTreeSet::from([2]), |_| true).is_err());
    }

    #[test]
    fn unrated_is_distinct_from_zero_and_always_sorts_last() {
        assert!(rating_matches(None, 2, 0.0));
        assert!(!rating_matches(None, 1, 0.0));
        assert!(rating_matches(Some(0.0), 1, 0.0));
        assert!(!rating_matches(Some(7.9), 1, 8.0));
        let mut scores = [None, Some(0.0), Some(8.0)];
        scores.sort_by(|a, b| rating_order(*a, *b, true));
        assert_eq!(scores, [Some(8.0), Some(0.0), None]);
        scores.sort_by(|a, b| rating_order(*a, *b, false));
        assert_eq!(scores, [Some(0.0), Some(8.0), None]);
    }

    fn sample() -> Row {
        Row {
            id: 7,
            size: (1024, 768),
            keep: true,
            texts: Text::ALL.map(|kind| kind == Text::Tags),
            duplicate: false,
            pixels: Pixels::Good,
            hits: [false; RULES.len()],
            source: None,
            aesthetics: None,
            tags: BTreeSet::from(["sky".into()]),
            characters: BTreeSet::from(["alice".into(), "bob".into()]),
        }
    }

    #[test]
    fn screen_runs_before_text_and_requires_a_current_passing_decision() {
        let mut row = sample();
        row.texts.fill(false);
        row.keep = false;
        let passed = Decision {
            score: 8.0,
            passes_probability: 0.9,
            exclusions: [0.0; RULES.len()],
        };
        let unsure = Decision {
            score: 8.0,
            passes_probability: 0.6,
            exclusions: [0.0; RULES.len()],
        };
        assert!(row.technical_pass(768, false));
        assert!(row.screened_pass(768, false, Some(passed), 7.0, ALL));
        assert!(!row.screened_pass(768, false, None, 7.0, ALL));
        assert!(!row.screened_pass(768, false, Some(unsure), 7.0, ALL));
        assert!(!row.screened_pass(768, false, Some(passed), 9.0, ALL));
        assert!(!row.screened_pass(768, true, Some(passed), 7.0, ALL));
        row.hits = tag_hits("comic");
        assert!(!row.screened_pass(768, false, Some(passed), 7.0, ALL));
        row.hits = tag_hits("1girl cat_ears school_uniform");
        assert!(row.screened_pass(768, false, Some(passed), 7.0, ALL));
        row.duplicate = true;
        assert!(!row.screened_pass(768, false, Some(passed), 7.0, ALL));
        row.duplicate = false;
        row.pixels = Pixels::Changed;
        assert!(!row.screened_pass(768, false, Some(passed), 7.0, ALL));
    }

    #[test]
    fn screening_score_is_bound_to_the_checked_pixels() {
        let mut screening = Screening::default();
        let mut row = sample();
        row.source = Some((PathBuf::from("test.png"), "original".into()));
        screening.results.insert(
            row.id,
            ScreeningResult {
                sha: "original".into(),
                verdict: Ok(Decision {
                    score: 8.0,
                    passes_probability: 0.9,
                    exclusions: [0.0; RULES.len()],
                }),
            },
        );
        assert!(screening.decision(&row).is_some());
        row.source = Some((PathBuf::from("test.png"), "modified".into()));
        assert!(screening.decision(&row).is_none());
    }

    #[test]
    fn scoring_respects_text_mode_resolution_duplicate_and_file_gates() {
        let mut row = sample();
        assert_eq!(row.assess(Text::Long as usize, 768, false).0, 70);
        row.texts[Text::Long as usize] = true;
        assert_eq!(row.assess(Text::Long as usize, 768, false).0, 100);
        assert_eq!(row.assess(Text::MixedLong as usize, 768, false).0, 70);
        assert_eq!(row.assess(1, 768, false).0, 100);
        assert_eq!(row.assess(0, 768, false).0, 70);
        assert_eq!(row.assess(1, 769, false).0, 80);
        assert_eq!(row.assess(1, 768, true).0, 0);
        row.duplicate = true;
        row.keep = false;
        assert_eq!(row.assess(1, 768, false).0, 60);
        row.pixels = Pixels::Missing;
        assert_eq!(row.assess(1, 768, false).0, 0);
    }

    #[test]
    fn rescoring_tracks_text_mode_and_pending_deletions() {
        let mut scores = Scores::default();
        let rows = vec![sample()];
        let mut deleting = BTreeSet::new();
        scores.update(&rows, 1, 768, &deleting);
        assert_eq!(scores.order[0].1, 100);
        scores.update(&rows, 0, 768, &deleting);
        assert_eq!(scores.order[0].1, 70);
        deleting.insert(7);
        scores.update(&rows, 0, 768, &deleting);
        assert_eq!(scores.order[0].1, 0);
    }

    #[test]
    fn distributions_count_each_character_once_per_image() {
        let first = sample();
        let mut second = sample();
        second.id = 8;
        second.characters = ["bob", "bob"].into_iter().map(String::from).collect();
        let report = Report::new(vec![first, second]);
        assert_eq!(report.tags, vec![("sky".into(), 2)]);
        let expected = vec![("bob".to_owned(), 2), ("alice".to_owned(), 1)];
        assert_eq!(report.characters, expected);
    }

    #[test]
    fn inspection_detects_flat_changed_unreadable_and_missing_files_without_writes() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("test.png");
        image::RgbImage::new(128, 128).save(&file).unwrap();
        let sha = hash(&file).unwrap();
        let size = (128, 128);
        assert!(inspect(&file, &sha, size) == Pixels::Flat);
        assert!(inspect(&file, &sha, (64, 64)) == Pixels::Changed);
        assert_eq!(hash(&file).unwrap(), sha);
        std::fs::write(&file, b"not an image").unwrap();
        assert!(inspect(&file, &sha, size) == Pixels::Changed);
        let broken = hash(&file).unwrap();
        assert!(inspect(&file, &broken, size) == Pixels::Unreadable);
        std::fs::remove_file(&file).unwrap();
        assert!(inspect(&file, &sha, size) == Pixels::Missing);
    }

    #[test]
    fn quality_page_renders_filtered_scope_and_navigation_closes_it() {
        let ctx = egui::Context::default();
        crate::theme::setup(&ctx);
        let mut app = BdmApp::from_preferences(Preferences::default(), true, None);
        app.navigate(Page::Artist);
        app.gallery = true;
        app.query = "ocean".into();
        app.open_quality(&ctx);
        assert_eq!(app.quality.as_ref().unwrap().total, 12);
        let output = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.quality_page(ui));
        });
        assert!(!output.shapes.is_empty());
        app.navigate(Page::Dashboard);
        assert!(app.quality.is_none());
    }
}
