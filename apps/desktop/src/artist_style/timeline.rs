use super::*;
use bdm_infrastructure::catalog::{
    desktop_queue::Intent,
    style::{self, Report},
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

fn artist_key(c: &crate::model::Collection) -> String {
    format!(
        "{}:{}",
        if c.provider == SourceProvider::Pixiv {
            "pixiv"
        } else {
            "booru"
        },
        c.tag
    )
}

struct Active {
    stop: Arc<AtomicBool>,
    receiver: Receiver<Result<String, String>>,
}

#[derive(Default)]
pub(crate) struct Timelines {
    waiting: VecDeque<usize>,
    active: BTreeMap<usize, Active>,
    paused: BTreeSet<usize>,
    messages: BTreeMap<usize, (bool, String)>,
    report: Option<(usize, Option<Report>)>,
    edit: Option<(usize, u16)>,
}

impl Timelines {
    pub(crate) fn busy(&self) -> bool {
        !self.waiting.is_empty() || !self.active.is_empty()
    }
    fn contains(&self, id: usize) -> bool {
        self.waiting.contains(&id) || self.active.contains_key(&id)
    }
    pub(crate) fn restore(&mut self, id: usize, paused: bool) {
        if paused {
            self.paused.insert(id);
        } else if !self.contains(id) {
            self.waiting.push_back(id);
        }
    }
}

fn analyze(
    path: PathBuf,
    root: PathBuf,
    artist: String,
    stop: &AtomicBool,
) -> Result<String, String> {
    let mut cmd = bdm_infrastructure::visual::python_command();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let (None, Some(local)) = (
            std::env::var_os("BDM_ANALYSIS_PYTHON"),
            std::env::var_os("LOCALAPPDATA"),
        ) {
            let runtime = PathBuf::from(local).join("BDM/artist-style/runtime/Scripts/python.exe");
            if runtime.is_file() {
                cmd = Command::new(runtime);
            }
        }
        cmd.creation_flags(0x08000000);
    }
    let request = serde_json::json!({
        "catalog":path,"root":root,"artist":artist,"minimum":3,
        "style":include_str!("../../../../scripts/artist_style.py"),
        "preflight":include_str!("../../../../scripts/artist_dataset_preflight.py")
    });
    let mut child = cmd
        .args(["-I", "-B", "-X", "utf8", "-c", include_str!("timeline.py")])
        .env("HF_HUB_OFFLINE", "1")
        .env("TRANSFORMERS_OFFLINE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "本地画风分析环境不可用。")?;
    let sent = child
        .stdin
        .take()
        .is_some_and(|writer| serde_json::to_writer(writer, &request).is_ok());
    if !sent {
        let _ = child.kill();
        let _ = child.wait();
        return Err("无法向本地画风分析程序传递任务。".into());
    }
    loop {
        if stop.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("画风分析已暂停。".into());
        }
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(180));
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("画风分析失败，请检查本地 Kaloscope 模型、图片目录和文件版本。".into());
    }
    let result: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|_| "无法读取画风分析结果。")?;
    match result["state"].as_str() {
        Some("complete") => Ok(format!(
            "{} 组 · 新提取 {} 张",
            result["groups"], result["extracted"]
        )),
        Some("cached") => Ok("分组已是最新".into()),
        Some("incomplete") => Err("仍有待审作品或没有已保留作品，未聚类。".into()),
        _ => Err("审核结果有变化，未覆盖现有分组。".into()),
    }
}

impl BdmApp {
    fn timeline_queue(&mut self, id: usize) -> Result<(), String> {
        if self.demo || self.is_capture() || id == 0 || self.timelines.contains(id) {
            return Ok(());
        }
        self.queue_journal()?
            .put(false, -(id as i64), Intent::Run)?;
        self.timelines.paused.remove(&id);
        self.timelines.messages.remove(&id);
        self.timelines.waiting.push_back(id);
        Ok(())
    }
    fn timeline_pause(&mut self, id: usize) -> Result<(), String> {
        self.queue_journal()?
            .put(false, -(id as i64), Intent::Pause)?;
        self.timelines.waiting.retain(|x| *x != id);
        self.timelines.paused.insert(id);
        if let Some(active) = self.timelines.active.get(&id) {
            active.stop.store(true, Ordering::Release);
        }
        Ok(())
    }
    pub(crate) fn poll_timelines(&mut self, ctx: &egui::Context) {
        if self.demo || self.is_capture() || !self.timelines.busy() {
            return;
        }
        let finished = self
            .timelines
            .active
            .iter()
            .filter_map(|(&id, a)| match a.receiver.try_recv() {
                Ok(msg) => Some((id, msg)),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some((id, Err("画风分析意外中断。".into())))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            })
            .collect::<Vec<_>>();
        for (id, result) in finished {
            self.timelines.active.remove(&id);
            if self.timelines.paused.contains(&id) {
                continue;
            }
            if let Some(j) = &self.schedule {
                if let Err(e) = j.finish(false, -(id as i64)) {
                    self.workflows.error = Some(e);
                }
            }
            self.timelines
                .messages
                .insert(id, (result.is_ok(), result.unwrap_or_else(|e| e)));
            self.timelines.report = None;
            self.ingest.dashboard.invalidate();
        }
        while self.timelines.active.len() < self.prefs.style_slots {
            let Some(id) = self.timelines.waiting.pop_front() else {
                break;
            };
            let Some(path) = self.catalog.path.clone() else {
                break;
            };
            let Some(item) = self.library.artists.iter().find(|item| item.id == id) else {
                if let Some(j) = &self.schedule {
                    let _ = j.finish(false, -(id as i64));
                }
                continue;
            };
            let artist = artist_key(item);
            let root = PathBuf::from(&self.prefs.root);
            let (tx, receiver) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let cancel = stop.clone();
            let repaint = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(analyze(path, root, artist, &cancel));
                repaint.request_repaint();
            });
            self.timelines.active.insert(id, Active { stop, receiver });
        }
        if self.timelines.busy() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    pub(crate) fn style_jobs(&self) -> Vec<(usize, String, &'static str)> {
        if self.demo || self.is_capture() {
            return Vec::new();
        }
        self.library
            .artists
            .iter()
            .filter_map(|c| {
                let t = &self.timelines;
                let state = if t.active.contains_key(&c.id) {
                    "running"
                } else if t.waiting.contains(&c.id) {
                    "queued"
                } else if t.paused.contains(&c.id) {
                    "paused"
                } else if let Some((ok, _)) = t.messages.get(&c.id) {
                    if *ok {
                        "completed"
                    } else {
                        "failed"
                    }
                } else {
                    return None;
                };
                Some((c.id, c.tag.clone(), state))
            })
            .collect()
    }
    pub(crate) fn style_task_rows(&mut self, ui: &mut egui::Ui) {
        for (id, tag, state) in self.style_jobs() {
            if !self.task_matches("style", &tag, state) {
                continue;
            }
            ui.horizontal_wrapped(|ui| {
                task_badge(ui, state);
                ui.label(format!("画风聚类 · {tag}"));
                if let Some((_, message)) = self.timelines.messages.get(&id) {
                    ui.weak(message);
                }
                if state != "completed" {
                    let running = self.timelines.contains(id);
                    if ui
                        .small_button(if running {
                            "暂停"
                        } else if state == "paused" {
                            "继续"
                        } else {
                            "重试"
                        })
                        .clicked()
                    {
                        let result = if running {
                            self.timeline_pause(id)
                        } else {
                            self.timeline_queue(id)
                        };
                        if let Err(e) = result {
                            self.workflows.error = Some(e);
                        }
                    }
                }
            });
        }
    }

    /// Inspect the updated image decisions once on exit. The background
    /// inventory totals can still represent the previous frame at this point.
    pub(crate) fn completed_artists(&self, changed: &BTreeSet<usize>) -> BTreeSet<usize> {
        use bdm_infrastructure::catalog::projection::inventory::{KEPT, PENDING};
        let mut ready = BTreeSet::new();
        let data = &self.ingest.dashboard.index.data;
        for c in self.library.gallery_cards(Page::Artist, "") {
            if self.library.is_query(c.id) {
                continue;
            }
            let scope = self
                .library
                .gallery_scope(Page::Artist, &BTreeSet::from([c.id]));
            let mut ids = scope.iter().filter_map(|key| data.links.get(key)).flatten();
            if ids.clone().any(|id| changed.contains(id))
                && ids
                    .clone()
                    .any(|id| data.get(*id).is_some_and(|p| p.review == KEPT))
                && ids.all(|id| data.get(*id).is_some_and(|p| p.review != PENDING))
            {
                ready.insert(c.id);
            }
        }
        ready
    }
    pub(crate) fn confirm_review_strip(&mut self, ui: &mut egui::Ui) {
        if self.surface.finished_review.is_empty() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!(
                "{} 位画师已审完",
                self.surface.finished_review.len()
            ));
            if ui
                .button("完成审核")
                .on_hover_text("保存本轮结果，为已审完的画师自动聚类。待删除清单单独确认。")
                .clicked()
            {
                for id in self.surface.finished_review.clone() {
                    if self.timelines.paused.contains(&id) {
                        continue;
                    }
                    if let Err(e) = self.timeline_queue(id) {
                        self.notify(ui.ctx(), &e);
                        return;
                    }
                }
                self.surface.finished_review.clear();
            }
            if ui.button("稍后处理").clicked() {
                self.surface.finished_review.clear();
            }
        });
    }

    pub(crate) fn timeline_panel(&mut self, ui: &mut egui::Ui) {
        if self.demo || self.is_capture() || self.prefs.page != Page::Artist {
            return;
        }
        let Some(id) = self.context.filter(|i| !self.library.is_query(*i)) else {
            return;
        };
        let Some(item) = self.library.artists.iter().find(|item| item.id == id) else {
            return;
        };
        let key = artist_key(item);
        let Some(path) = self.catalog.path.clone() else {
            return;
        };
        if self.timelines.report.as_ref().map(|p| p.0) != Some(id) {
            self.timelines.edit = None;
            let report = match style::get(&path, &key) {
                Ok(r) => r,
                Err(e) => {
                    self.notify(ui.ctx(), &format!("无法读取画风时间轴 · {e}"));
                    None
                }
            };
            self.timelines.report = Some((id, report));
        }
        let counts = self.ingest.dashboard.index.stock(Page::Artist, id);
        let complete = counts.kept() > 0 && counts.review[2] == 0;
        ui.horizontal_wrapped(|ui| {
            ui.strong("画风时间轴");
            if self.timelines.contains(id) {
                ui.spinner();
                ui.weak("正在处理");
            } else {
                if let Some((ok, msg)) = self.timelines.messages.get(&id) {
                    ui.colored_label(if *ok { MUTED } else { DANGER }, msg);
                }
                if complete {
                    if ui
                        .button(if self.timelines.paused.contains(&id) {
                            "继续聚类"
                        } else if self
                            .timelines
                            .report
                            .as_ref()
                            .is_some_and(|(_, r)| r.is_some())
                        {
                            "更新分组"
                        } else {
                            "完成审核并聚类"
                        })
                        .clicked()
                    {
                        if let Err(e) = self.timeline_queue(id) {
                            self.notify(ui.ctx(), &e);
                        }
                    }
                } else {
                    ui.weak("画师全部审完后可聚类");
                }
            }
            if self.surface.style_members.is_some() && ui.link("查看全部画风 ×").clicked() {
                self.surface.style_members = None;
                self.surface.reset_scope();
            }
        });
        let Some((_, Some(report))) = self.timelines.report.as_ref() else {
            return;
        };
        let mut cards = Vec::new();
        for (k, g) in report.groups.iter().enumerate() {
            let members = g
                .members
                .iter()
                .filter_map(|(id, sha)| {
                    let p = self.ingest.dashboard.index.data.get(*id)?;
                    (p.review == bdm_infrastructure::catalog::projection::inventory::KEPT
                        && Some(p.stamp)
                            == sha.get(..16).and_then(|s| u64::from_str_radix(s, 16).ok()))
                    .then_some(*id)
                })
                .collect::<BTreeSet<_>>();
            if members.is_empty() {
                continue;
            }
            let cover = g
                .representatives
                .iter()
                .chain(&members)
                .find(|id| members.contains(*id) && self.can_display(**id))
                .copied();
            cards.push((k, g.year, g.manual, members, cover));
        }
        if cards.is_empty() {
            return;
        }
        cards.sort_by_key(|c| std::cmp::Reverse(c.1));
        let mut adjust = None;
        egui::ScrollArea::horizontal()
            .id_salt(("timeline", id))
            .max_height(85.)
            .show_viewport(ui, |ui, view| {
                let step = 164.;
                let start = ((view.left() / step).floor() as usize).min(cards.len());
                let end = (((view.right() / step).ceil() as usize) + 1).min(cards.len());
                let ids = cards[start..end]
                    .iter()
                    .filter_map(|c| c.4)
                    .collect::<Vec<_>>();
                if let Err(e) = self.cache_rows(&ids) {
                    ui.weak(e);
                    return;
                }
                ui.set_min_size(egui::vec2(cards.len() as f32 * step, 74.));
                let origin = ui.cursor().min;
                for (offset, (k, year, manual, members, cover)) in
                    cards[start..end].iter().enumerate()
                {
                    let r = egui::Rect::from_min_size(
                        origin + egui::vec2((start + offset) as f32 * step, 0.),
                        egui::vec2(step - 7., 69.),
                    );
                    ui.painter().rect_filled(
                        r,
                        8.,
                        if self.surface.style_members.as_ref() == Some(members) {
                            NAV
                        } else {
                            BG
                        },
                    );
                    let picture =
                        egui::Rect::from_min_size(r.min + egui::vec2(4., 4.), egui::vec2(51., 61.));
                    if let Some(m) = cover {
                        self.paint_media(ui, picture, *m);
                    }
                    let label = year.map_or_else(|| "年代待定".into(), |y| format!("{y} 年"));
                    ui.painter().text(
                        r.min + egui::vec2(60., 5.),
                        egui::Align2::LEFT_TOP,
                        label,
                        medium(13.),
                        INK,
                    );
                    ui.painter().text(
                        r.min + egui::vec2(60., 25.),
                        egui::Align2::LEFT_TOP,
                        format!("组 {} · {} 张", k + 1, members.len()),
                        egui::FontId::proportional(12.),
                        MUTED,
                    );
                    let edit = egui::Rect::from_min_max(r.min + egui::vec2(58., 44.), r.max);
                    if ui
                        .put(
                            edit,
                            egui::Button::new(if *manual {
                                "修正年份 · 已改"
                            } else {
                                "修正年份"
                            })
                            .small()
                            .frame(false),
                        )
                        .clicked()
                    {
                        let default_year = self
                            .ingest
                            .dashboard
                            .index
                            .data
                            .photos
                            .iter()
                            .filter_map(|p| p.year)
                            .max()
                            .unwrap_or(2000);
                        self.timelines.edit = Some((*k, year.unwrap_or(default_year)));
                    }
                    let hit = egui::Rect::from_min_max(r.min, egui::pos2(r.right(), edit.top()));
                    if ui
                        .interact(hit, ui.id().with(("group", k)), egui::Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.clear_gallery_filters();
                        self.review_filter = 1;
                        self.surface.style_members = Some(members.clone());
                    }
                }
            });
        if let Some((group, mut year)) = self.timelines.edit {
            ui.horizontal(|ui| {
                ui.label(format!("第 {} 组", group + 1));
                ui.add(egui::DragValue::new(&mut year).range(1800..=2200));
                self.timelines.edit = Some((group, year));
                if ui.button("保存年份").clicked() {
                    adjust = Some((group, Some(year)));
                }
                if ui.button("年代待定").clicked() {
                    adjust = Some((group, None));
                }
                if ui.button("取消").clicked() {
                    self.timelines.edit = None;
                }
            });
        }
        if let (Some((group, year)), Some((_, Some(expected)))) = (adjust, &self.timelines.report) {
            match style::set_year(&path, &key, expected, group, year) {
                Ok(updated) => {
                    self.timelines.report = Some((id, Some(updated)));
                    self.ingest.dashboard.invalidate();
                }
                Err(e) => {
                    self.timelines.report = None;
                    self.notify(ui.ctx(), &e);
                }
            }
            self.timelines.edit = None;
        }
    }
}
