//! Read-only list shared by the dashboard and the native task center.
//! Only opening a batch starts the more detailed per-image monitor.
use super::{label, monitor, recipe, subscriptions, BdmApp, Board};
use crate::model::Page;
use eframe::egui;
use monitor::TaskSummary;
use std::{
    collections::BTreeSet,
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

type IndexRead = Result<Vec<TaskSummary>, &'static str>;

#[derive(Default)]
pub(crate) struct TaskIndex {
    binding: Option<recipe::CatalogBinding>,
    worker: Option<Receiver<IndexRead>>,
    last: Option<Instant>,
    history: bool,
    pub(crate) rows: Vec<TaskSummary>,
    pub(crate) error: Option<&'static str>,
    downloads: BTreeSet<i64>,
    workflows: BTreeSet<i64>,
}

impl TaskIndex {
    pub(crate) fn capture_sample(&mut self) {
        let sample = |tag: &str, key: i64, state: &str, total: usize, done: usize| TaskSummary {
            batch: monitor::Batch {
                key,
                label: tag.to_owned(),
                phase: "curate".to_owned(),
                state: state.to_owned(),
                job: Some(key + 8),
                ..Default::default()
            },
            active: usize::from(state == "running"),
            total,
            completed: done,
            ..Default::default()
        };
        self.rows = vec![
            sample("blue_archive", 28, "running", 24, 14),
            sample("nvl", 29, "queued", 50, 0),
            sample("choco_chip", 30, "paused", 50, 21),
        ];
    }

    pub(crate) fn poll(&mut self, ctx: &egui::Context, path: Option<&Path>, history: bool) {
        let Some(path) = path else {
            if self.binding.is_some() {
                *self = Self::default();
            }
            return;
        };
        if !self.binding.as_ref().is_some_and(|b| b.matches_path(path)) {
            *self = Self::default();
            self.binding = recipe::CatalogBinding::capture(path);
            if self.binding.is_none() {
                self.error = Some("无法核实图库，暂不显示 Agent 任务。");
                return;
            }
        }
        ctx.request_repaint_after(Duration::from_secs(2));
        if let Some(rx) = &self.worker {
            match rx.try_recv() {
                Ok(Ok(rows)) => {
                    self.downloads = rows
                        .iter()
                        .map(|r| r.batch.key)
                        .filter(|&k| k > 0)
                        .collect();
                    self.workflows = rows.iter().filter_map(|r| r.batch.job).collect();
                    self.rows = rows;
                    self.error = None;
                }
                Ok(Err(error)) => self.error = Some(error),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.error = Some("读取任务中断，请刷新。"),
            }
            self.worker = None;
        }
        if history == self.history
            && self
                .last
                .is_some_and(|t| t.elapsed() < Duration::from_secs(if history { 12 } else { 2 }))
        {
            return;
        }
        let path = path.to_owned();
        let repaint = ctx.clone();
        let (tx, rx) = mpsc::channel();
        self.worker = Some(rx);
        self.last = Some(Instant::now());
        self.history = history;
        std::thread::spawn(move || {
            let rows =
                monitor::task_index(&path, history).map_err(|_| "未能同步 Agent 任务，请刷新。");
            let _ = tx.send(rows);
            repaint.request_repaint();
        });
    }

    pub(crate) fn refresh(&mut self) {
        self.worker = None;
        self.last = None;
    }

    pub(crate) fn has_download(&self, id: i64) -> bool {
        self.downloads.contains(&id)
    }

    pub(crate) fn has_workflow(&self, id: i64) -> bool {
        self.workflows.contains(&id)
    }
}

pub(crate) fn task_name(row: &TaskSummary) -> String {
    let b = &row.batch;
    if b.key > 0 {
        let step = match b.phase.as_str() {
            "download" => "下载",
            "prepare" => "去重检查",
            "screen" => "图片筛选",
            _ => "筛选与标注",
        };
        format!("{} · {step}", b.label)
    } else if let Some(name) = &b.collection {
        format!("{name} · {}", label(&b.label))
    } else {
        format!("{} · #{}", label(&b.label), -b.key)
    }
}

impl BdmApp {
    pub(crate) fn open_task_center(&mut self) {
        if self.board.as_ref().is_some_and(|b| b.manual.is_some()) {
            return;
        }
        if self.surface.show_tasks {
            self.board = None;
            self.surface.agent_index.refresh();
            return;
        }
        self.navigate(Page::Dashboard);
        self.open_tasks(0);
    }

    pub(crate) fn open_agent_batch(&mut self, key: i64) {
        let index = &self.surface.agent_index;
        if index.error.is_some()
            || !index.binding.as_ref().is_some_and(|b| {
                self.catalog
                    .path
                    .as_deref()
                    .is_some_and(|p| b.matches_path(p))
            })
        {
            self.surface.agent_index.refresh();
            return;
        }
        self.open_board();
        if let Some(board) = self.board.as_mut() {
            board.pinned = Some(key);
            board.open_issues = self.surface.tasks_tab == 1;
        }
    }

    pub(crate) fn task_tools(&mut self, ui: &mut egui::Ui) {
        let live = !self.demo && !self.is_capture();
        if ui
            .add_enabled(
                live && self.catalog.path.is_some(),
                egui::Button::new("筛选配方"),
            )
            .clicked()
        {
            match recipe::Panel::open(self, ui.ctx(), None, None) {
                Ok(recipe) => {
                    self.board = Some(Board {
                        recipe: Some(recipe),
                        return_to_list: true,
                        ..Default::default()
                    });
                }
                Err(msg) => self.notify(ui.ctx(), msg),
            }
        }
        if !crate::paths::viewing_received_catalog()
            && ui
                .add_enabled(live, egui::Button::new("下载订阅"))
                .clicked()
        {
            self.board = Some(Board {
                subscriptions: Some(subscriptions::Panel::new(self)),
                return_to_list: true,
                ..Default::default()
            });
        }
    }
}
