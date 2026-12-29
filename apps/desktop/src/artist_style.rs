//! Gallery-only analysis. The worker owns a read-only connection and a new report directory.
pub(crate) mod timeline;
use crate::{app::BdmApp, model::Page, theme::*, widgets::*};
use bdm_domain::sources::SourceProvider;
use eframe::egui;
use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(serde::Deserialize)]
struct Summary {
    threshold: f32,
    images: usize,
    groups: usize,
    review: usize,
    skipped: usize,
    #[serde(skip)]
    output: PathBuf,
}

enum Update {
    Progress(String),
    Done(Result<Summary, String>),
}

struct Request {
    artist: String,
    catalog: PathBuf,
    library: PathBuf,
    threshold: Option<f32>,
    minimum: u32,
    lookup: bool,
}

impl Request {
    fn run(self, sender: &Sender<Update>) -> Result<Summary, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let agent = exe.with_file_name(if cfg!(windows) { "bdm.exe" } else { "bdm" });
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let output = crate::paths::data_directory()
            .join("artist-style")
            .join(stamp.to_string());
        let mut cmd = Command::new(agent);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        cmd.args(["artist-style", "--catalog"])
            .arg(self.catalog)
            .arg("--library-root")
            .arg(self.library)
            .arg(format!("--artist={}", self.artist))
            .arg("--min-samples")
            .arg(self.minimum.to_string())
            .arg("--output")
            .arg(&output)
            .args(["--allow-writes", "--progress"])
            .env("PYTHONUTF8", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(threshold) = self.threshold {
            cmd.arg("--min-similarity").arg(threshold.to_string());
        }
        if self.lookup {
            cmd.arg("--lookup-years");
        }
        let mut child = cmd.spawn().map_err(|_| "找不到同目录下的 BDM 命令行程序")?;
        let stderr = child.stderr.take().ok_or("无法读取分析进度")?;
        let mut last = String::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            last = line.chars().take(250).collect();
            let _ = sender.send(Update::Progress(last.clone()));
        }
        let result = child.wait_with_output().map_err(|e| e.to_string())?;
        if !result.status.success() {
            return Err(format!("分析失败，请检查运行环境和图库。{last}"));
        }
        let mut summary: Summary =
            serde_json::from_slice(&result.stdout).map_err(|_| "无法读取聚类结果")?;
        // Python resolves path casing and verbatim prefixes differently on Windows.
        // Only open the new file in the directory we chose ourselves.
        if !output.join("timeline.html").is_file() {
            return Err("报告目录无效".into());
        }
        summary.output = output;
        Ok(summary)
    }
}

pub(crate) struct Panel {
    pub(crate) visible: bool,
    artist: String,
    automatic: bool,
    threshold: f32,
    minimum: u32,
    lookup: bool,
    receiver: Option<Receiver<Update>>,
    status: String,
    result: Option<Summary>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            visible: false,
            artist: String::new(),
            automatic: true,
            threshold: 0.4,
            minimum: 3,
            lookup: false,
            receiver: None,
            status: String::new(),
            result: None,
        }
    }
}

impl Panel {
    fn poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.receiver else { return };
        ctx.request_repaint_after(Duration::from_millis(250));
        loop {
            match rx.try_recv() {
                Ok(Update::Progress(line)) => self.status = line,
                Ok(Update::Done(result)) => {
                    self.receiver = None;
                    self.status.clear();
                    match result {
                        Ok(summary) => self.result = Some(summary),
                        Err(error) => self.status = error,
                    }
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.receiver = None;
                    self.status = "画风分析意外结束".into();
                    return;
                }
            }
        }
    }

    fn start(&mut self, catalog: PathBuf, library: PathBuf) {
        let job = Request {
            artist: self.artist.clone(),
            catalog,
            library,
            threshold: (!self.automatic).then_some(self.threshold),
            minimum: self.minimum,
            lookup: self.lookup,
        };
        let (tx, rx) = mpsc::channel();
        self.status = "正在启动本地分析".into();
        self.result = None;
        self.receiver = Some(rx);
        std::thread::spawn(move || {
            let result = job.run(&tx);
            let _ = tx.send(Update::Done(result));
        });
    }
}

impl BdmApp {
    pub(crate) fn style_button(&mut self, ui: &mut egui::Ui) {
        if self.prefs.page != Page::Artist {
            return;
        }
        let Some(id) = self.context else { return };
        let Some(item) = self.library.artists.iter().find(|item| item.id == id) else {
            return;
        };
        if self.library.is_query(item.id) {
            return;
        }
        if ui.button("画风时间轴").clicked() {
            self.surface.artist_detail = true;
            ui.close_menu();
        }
        if item.provider != SourceProvider::Danbooru {
            return;
        }
        let panel = &mut self.artist_style;
        if tool_button(ui, "spark", "画风聚类", panel.visible).clicked() {
            panel.visible = !panel.visible;
        }
    }

    pub(crate) fn style_panel(&mut self, ui: &mut egui::Ui) {
        let panel = &mut self.artist_style;
        panel.poll(ui.ctx());
        if !panel.visible || self.prefs.page != Page::Artist {
            return;
        }
        let Some(id) = self.context else { return };
        let Some(item) = self.library.artists.iter().find(|c| c.id == id) else {
            return;
        };
        if item.provider != SourceProvider::Danbooru {
            return;
        }
        let busy = panel.receiver.is_some();
        if panel.artist != item.tag && !busy {
            panel.artist.clone_from(&item.tag);
            panel.lookup = false;
            panel.status.clear();
            panel.result = None;
        }
        let catalog = self.catalog.path.clone();
        let library = PathBuf::from(&self.prefs.root);
        ui.add_space(10.0);
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.strong(format!("画风时间轴  ·  @{}", panel.artist));
                ui.colored_label(MUTED, "单画师 General 报告 · 2020–2026");
            });
            ui.add_enabled_ui(!busy, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut panel.automatic, "按画师自动选阈值");
                    if !panel.automatic {
                        ui.label("最低相似度");
                        let slider = egui::Slider::new(&mut panel.threshold, 0.0..=1.0);
                        let slider = slider.step_by(0.01).fixed_decimals(2);
                        ui.add(slider.trailing_fill(true));
                    }
                    ui.label("最少张数");
                    ui.add(egui::DragValue::new(&mut panel.minimum).range(2..=999));
                    ui.checkbox(&mut panel.lookup, "联网补查上传年份")
                        .on_hover_text("仅向 Danbooru 查询此画师标签，不发送本地图片。");
                });
            });
            ui.horizontal_wrapped(|ui| {
                if busy {
                    ui.spinner();
                    ui.label(&panel.status);
                } else {
                    let enabled = catalog.is_some();
                    let start = ui.add_enabled_ui(enabled, |ui| primary(ui, "开始分析"));
                    if let Some(path) = catalog.filter(|_| start.inner.clicked()) {
                        panel.start(path, library);
                    } else if !enabled {
                        ui.label("请打开本地图库后分析");
                    }
                    if let Some(r) = &panel.result {
                        ui.label(format!("阈值 {:.2}", r.threshold));
                        let (n, g, pending, skip) = (r.images, r.groups, r.review, r.skipped);
                        ui.label(format!("{n} 张 · {g} 组 · 待复核 {pending} · 跳过 {skip}"));
                        let file = r.output.join("timeline.html");
                        if ui
                            .add_enabled(!self.sfw, egui::Button::new("打开交互报告"))
                            .on_disabled_hover_text("交互报告包含未过滤的图片。")
                            .clicked()
                        {
                            if let Ok(url) = url::Url::from_file_path(&file) {
                                let target = egui::OpenUrl::new_tab(url.to_string());
                                ui.ctx().open_url(target);
                            }
                        }
                    }
                }
            });
            if !busy && !panel.status.is_empty() {
                ui.colored_label(DANGER, &panel.status);
            }
            if let Some(r) = &panel.result {
                ui.monospace(r.output.display().to_string());
            }
            ui.colored_label(MUTED, "报告可调阈值、对比代表作。不会修改图库和训练标签。");
        });
    }
}
