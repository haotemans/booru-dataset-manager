//! Subpages share the task's catalog identity. Background work can outlive a
//! frame, but cannot follow a path that has been replaced by a different library.
use super::{recipe::CatalogBinding, BdmApp, SqliteCatalog};
use crate::{theme::*, widgets::icon_button};
use eframe::egui;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::Duration,
};

pub(super) enum Page {
    History(Box<super::history::Pane>),
    Delegation(Box<super::delegation::Pane>),
}
impl Page {
    pub(super) fn show(&mut self, app: &mut BdmApp, ui: &mut egui::Ui) -> bool {
        match self {
            Self::History(p) => p.show(app, ui),
            Self::Delegation(p) => p.show(app, ui),
        }
    }
}

#[derive(Clone)]
pub(super) struct Scope {
    pub job: i64,
    pub path: PathBuf,
    pub project: PathBuf,
    pub library: PathBuf,
    binding: Option<CatalogBinding>,
}
impl Scope {
    pub(super) fn binding_current(&self) -> bool {
        self.binding
            .as_ref()
            .is_some_and(CatalogBinding::still_current)
    }
    pub(super) fn sample() -> Self {
        Self {
            job: 36,
            path: PathBuf::new(),
            project: PathBuf::new(),
            library: PathBuf::new(),
            binding: None,
        }
    }
    pub(super) fn visible(&self, app: &BdmApp) -> bool {
        (self.binding.is_none() && app.is_capture()) || self.live(app)
    }
    pub(super) fn new(app: &BdmApp, job: i64, binding: &CatalogBinding) -> Option<Self> {
        let path = app.catalog.path.clone()?;
        if app.demo || app.is_capture() || !binding.matches_path(&path) {
            return None;
        }
        Some(Self {
            job,
            path,
            project: crate::paths::project_root(),
            library: PathBuf::from(&app.prefs.root),
            binding: Some(binding.clone()),
        })
    }
    pub(super) fn live(&self, app: &BdmApp) -> bool {
        !app.demo
            && !app.is_capture()
            && app.catalog.path.as_ref() == Some(&self.path)
            && std::path::Path::new(&app.prefs.root) == self.library
            && self.binding_current()
    }
    pub(super) fn connect(&self, read: bool) -> Result<SqliteCatalog, String> {
        if !self.binding_current() {
            return Err(super::recipe::REFRESH_CATALOG.into());
        }
        let repo = SqliteCatalog::connect_existing_metadata(&self.path, read)
            .map_err(|_| "无法读取图库，请稍后刷新。")?;
        if !self.binding_current() {
            return Err(super::recipe::REFRESH_CATALOG.into());
        }
        Ok(repo)
    }
}

pub(super) struct Task<T>(Receiver<Result<T, String>>);
impl<T: Send + 'static> Task<T> {
    pub(super) fn new(
        scope: &Scope,
        ctx: &egui::Context,
        work: impl FnOnce(Scope) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let (send, receive) = mpsc::channel();
        let scope = scope.clone();
        let context = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(work(scope));
            context.request_repaint();
        });
        Task(receive)
    }
    pub(super) fn take(slot: &mut Option<Self>, ui: &mut egui::Ui) -> Option<Result<T, String>> {
        let result = match slot.as_ref()?.0.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => {
                ui.ctx().request_repaint_after(Duration::from_millis(200));
                return None;
            }
            Err(TryRecvError::Disconnected) => Err("操作中断，请刷新核对实际结果。".into()),
        };
        *slot = None;
        Some(result)
    }
}

pub(super) fn header(ui: &mut egui::Ui, title: &str, job: i64, busy: bool) -> bool {
    let mut close = false;
    ui.horizontal_wrapped(|ui| {
        close = ui
            .add_enabled_ui(!busy, |ui| icon_button(ui, "back", "返回", false))
            .inner
            .clicked();
        ui.label(egui::RichText::new(title).font(medium(21.0)));
        if job > 0 {
            ui.colored_label(MUTED, format!("批次  #{job}"));
        }
        if busy {
            ui.spinner();
        }
    });
    ui.add_space(8.0);
    close
}
pub(super) fn chip(ui: &mut egui::Ui, label: &str, tone: StatusTone) {
    let (ink, fill) = tone.colors(false);
    egui::Frame::none()
        .fill(fill)
        .rounding(12.0)
        .inner_margin(egui::vec2(9.0, 3.0))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(label).size(12.0).color(ink));
        });
}
